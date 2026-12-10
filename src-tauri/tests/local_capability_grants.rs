#![cfg(unix)]
//! End-to-end security integration tests for unified Ed25519 local capability
//! grants across all three Waylode local control planes:
//! 1. `waylode-ptyd` (terminal host Unix socket)
//! 2. `waylode-mcp` (MCP `tools/call` dispatch)
//! 3. Desktop IPC (`desktop::instance` single-instance mailbox)

use std::io::BufReader;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;
use tempfile::TempDir;

use waylode_lib::desktop::instance::{self, Claim, Request as IpcRequest};
use waylode_lib::local_grant::{
    now_unix_secs, IssueGrantParams, LocalGrantAuthority, LocalGrantVerifier, McpGrantContext,
};
use waylode_lib::mcp::{self, Accepted, Era, JsonRpcRequest};
use waylode_lib::repository_trust;
use waylode_lib::terminal::host::proto::{
    self, ClientRole, Envelope as PtydEnvelope, HostFrame, Request as PtydRequest, PROTOCOL,
};
use waylode_lib::terminal::host::server::{serve_for_integration_test, ServeConfig};
use waylode_lib::terminal::orchestrate::OrchestrateCall;
use waylode_lib::terminal::{Place, SpawnRequest};
use waylode_protocol::crypto::sign_local_capability_grant;
use waylode_protocol::wire::{LocalCapabilityGrant, LocalGrantRole};

fn test_authority(seed_byte: u8) -> LocalGrantAuthority {
    LocalGrantAuthority::from_seed([seed_byte; 32])
}

fn issue_test_grant(
    authority: &LocalGrantAuthority,
    caller_id: &str,
    role: LocalGrantRole,
    allowed_mcp_profiles: Vec<String>,
    allowed_repos: Vec<String>,
    allowed_ipc_ops: Vec<String>,
    ttl_secs: i64,
) -> LocalCapabilityGrant {
    authority
        .issue_grant(IssueGrantParams {
            caller_id: caller_id.into(),
            role,
            allowed_mcp_profiles,
            allowed_repos,
            allowed_ipc_ops,
            ttl_secs,
        })
        .expect("issue test grant")
}

fn sign_expired_grant(seed_byte: u8, mut grant: LocalCapabilityGrant) -> LocalCapabilityGrant {
    let now = now_unix_secs();
    grant.issued_at = now - 600;
    grant.expires_at = now - 60;
    grant.signature_b64.clear();
    sign_local_capability_grant(&[seed_byte; 32], &grant).expect("sign expired grant")
}

fn init_git_repo(dir: &Path) {
    std::fs::create_dir_all(dir).expect("create repo dir");
    let status = Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir)
        .status()
        .expect("git init");
    assert!(status.success(), "git init failed");
}

fn trust_repo_in_memory(dir: &Path) {
    let canonical = dir.canonicalize().expect("canonicalize repo");
    let path_str = canonical.to_string_lossy().to_string();
    let inspection = repository_trust::inspect(&path_str).expect("inspect repo");
    repository_trust::grant(&path_str, &inspection.identity, false).expect("grant session trust");
}

fn dummy_spawn_request(session_id: &str) -> SpawnRequest {
    SpawnRequest {
        session_id: session_id.into(),
        place: Place::Task { cwd: "/tmp".into() },
        rows: 24,
        cols: 80,
        program: None,
        args: None,
        env: None,
        run_id: None,
        parent_session_id: None,
        child_launcher: None,
        child_title: None,
        token_hash_hex: None,
        isolation: None,
    }
}

fn spawn_ptyd(
    verifier: Arc<LocalGrantVerifier>,
) -> (TempDir, PathBuf, std::thread::JoinHandle<i32>) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("ptyd");
    std::fs::create_dir_all(&dir).expect("mkdir ptyd");
    let sock = dir.join(waylode_lib::terminal::host::socket_name(PROTOCOL));
    let serve_dir = dir.clone();
    let handle = std::thread::spawn(move || {
        serve_for_integration_test(
            ServeConfig {
                dir: serve_dir,
                idle_exit: Duration::from_secs(30),
                wakeups: None,
            },
            Some(verifier),
        )
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while !sock.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(sock.exists(), "ptyd socket did not appear at {sock:?}");
    (tmp, sock, handle)
}

fn ptyd_rpc(
    stream: &mut UnixStream,
    reader: &mut BufReader<UnixStream>,
    id: u64,
    request: PtydRequest,
    payload: &[u8],
) -> Result<serde_json::Value, String> {
    let env = PtydEnvelope { id, request };
    proto::write_frame(stream, &env, payload).map_err(|e| format!("write_frame: {e}"))?;
    loop {
        let (hdr, _pl) = proto::read_frame(reader)
            .map_err(|e| format!("read_frame: {e}"))?
            .ok_or_else(|| "EOF waiting for ptyd reply".to_string())?;
        let frame: HostFrame = proto::decode(&hdr).map_err(|e| format!("decode: {e}"))?;
        if let HostFrame::Reply {
            id: reply_id,
            ok,
            error,
        } = frame
        {
            if reply_id == id {
                return match (ok, error) {
                    (Some(val), None) => Ok(val),
                    (None, Some(err)) => Err(err),
                    _ => Err("malformed reply".into()),
                };
            }
        }
    }
}

fn retire_ptyd(sock: &Path, handle: std::thread::JoinHandle<i32>) {
    if let Ok(mut stream) = UnixStream::connect(sock) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let _ = ptyd_rpc(&mut stream, &mut reader, 999, PtydRequest::Retire, &[]);
    }
    let _ = handle.join();
}

fn mcp_call(
    grant_ctx: Option<&McpGrantContext>,
    tool_name: &str,
    arguments: serde_json::Value,
) -> mcp::JsonRpcResponse {
    let mut era = Era::Legacy;
    let req = JsonRpcRequest {
        jsonrpc: "2.0".into(),
        id: Some(json!(1)),
        method: "tools/call".into(),
        params: json!({
            "name": tool_name,
            "arguments": arguments,
        }),
    };
    let ready = match mcp::accept(req, &mut era) {
        Accepted::Ready(ready) => ready,
        Accepted::Silent => panic!("expected Accepted::Ready, got Accepted::Silent"),
        Accepted::Answered(resp) => {
            panic!("expected Accepted::Ready, got Accepted::Answered({resp:?})")
        }
    };
    mcp::run_with_grant(ready, grant_ctx)
}

fn mcp_err_code(resp: &mcp::JsonRpcResponse) -> Option<i64> {
    resp.error
        .as_ref()
        .and_then(|e| e.get("code"))
        .and_then(|v| v.as_i64())
}

fn mcp_err_message(resp: &mcp::JsonRpcResponse) -> String {
    resp.error
        .as_ref()
        .and_then(|e| e.get("message"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

fn connect_secondary(dir: &Path) -> instance::Secondary {
    match instance::claim(dir, Duration::from_secs(2)) {
        Claim::Secondary(sec) => sec,
        Claim::Primary(_) => panic!("expected secondary claim while primary holds lock"),
        Claim::Unavailable(err) => panic!("expected secondary claim, got Unavailable({err})"),
        Claim::Blocked { pid, reason } => {
            panic!("expected secondary claim, got Blocked(pid={pid:?}, reason={reason})")
        }
    }
}

fn ipc_browse(
    dir: &Path,
    repo: &str,
    url: &str,
    grant: Option<LocalCapabilityGrant>,
) -> Result<(), String> {
    let req = IpcRequest::Browse {
        repo: repo.to_string(),
        url: url.to_string(),
    };
    connect_secondary(dir).forward_with_grant(&req, grant)
}

fn ipc_agent_deliver(
    dir: &Path,
    repo: &str,
    grant: Option<LocalCapabilityGrant>,
) -> Result<serde_json::Value, String> {
    let req = IpcRequest::AgentDeliver {
        id: "deliver-1".into(),
        repo: repo.to_string(),
        peer_id: "claude".into(),
        msg_id: "msg-1".into(),
        spawn: None,
        provider: None,
        branch: None,
        prompt: None,
        task_id: None,
    };
    connect_secondary(dir).agent_deliver_with_grant(&req, Duration::from_secs(2), grant)
}

fn ipc_orchestrate(
    dir: &Path,
    repo: &str,
    grant: Option<LocalCapabilityGrant>,
) -> Result<serde_json::Value, String> {
    let call = OrchestrateCall::List {
        repo_path: repo.to_string(),
        caller_session_id: Some("sess-1".into()),
        caller_token: Some("tok-1".into()),
        external_caller_id: None,
        include_repo_shells: None,
        label: None,
    };
    connect_secondary(dir).orchestrate_with_grant("orch-1", call, grant)
}

#[test]
fn criterion_1_tampered_expired_and_unsigned_grants_rejected_on_all_three_planes() {
    let seed = 0x11u8;
    let authority = test_authority(seed);
    let verifier = authority.verifier();

    let valid_grant = issue_test_grant(
        &authority,
        "caller-1",
        LocalGrantRole::Controller,
        vec!["core".into()],
        vec![],
        vec![
            "browse".into(),
            "agent_deliver".into(),
            "terminal_orchestrate".into(),
        ],
        300,
    );

    let mut tampered = valid_grant.clone();
    tampered.caller_id = "attacker".into();

    let mut unsigned = valid_grant.clone();
    unsigned.signature_b64.clear();

    let expired = sign_expired_grant(seed, valid_grant.clone());

    // 1) waylode-ptyd rejects missing, tampered, unsigned, and expired grants.
    let (_tmp, sock, ptyd_handle) = spawn_ptyd(verifier.clone());
    for (label, bad_grant) in [
        ("missing", None),
        ("tampered", Some(tampered.clone())),
        ("unsigned", Some(unsigned.clone())),
        ("expired", Some(expired.clone())),
    ] {
        let mut stream = UnixStream::connect(&sock).expect("connect ptyd");
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let err = ptyd_rpc(
            &mut stream,
            &mut reader,
            1,
            PtydRequest::Hello {
                protocol: PROTOCOL,
                build: "test".into(),
                grant: bad_grant,
            },
            &[],
        )
        .expect_err(&format!("ptyd must reject {label} grant"));
        assert!(
            err.contains("authorization_error["),
            "expected structured ptyd auth error for {label}, got: {err}"
        );
    }
    retire_ptyd(&sock, ptyd_handle);

    // 2) waylode-mcp rejects missing, tampered, unsigned, and expired grants.
    for (label, bad_grant) in [
        ("missing", None),
        ("tampered", Some(tampered.clone())),
        ("unsigned", Some(unsigned.clone())),
        ("expired", Some(expired.clone())),
    ] {
        let ctx = McpGrantContext::new(verifier.clone(), bad_grant);
        let resp = mcp_call(Some(&ctx), "waylode_sessions", json!({}));
        assert_eq!(
            mcp_err_code(&resp),
            Some(-32001),
            "expected -32001 for {label}, got: {:?}",
            resp.error
        );
        let msg = mcp_err_message(&resp);
        assert!(
            msg.contains("authorization_error["),
            "expected structured mcp auth error for {label}, got: {msg}"
        );
    }

    // 3) Desktop IPC rejects missing, tampered, unsigned, and expired grants.
    let ipc_tmp = tempfile::tempdir().expect("ipc tempdir");
    let primary = match instance::claim(ipc_tmp.path(), Duration::from_secs(2)) {
        Claim::Primary(p) => p,
        _ => panic!("expected primary claim"),
    };
    primary.attach_grant_verifier(verifier.clone());
    primary.attach(|_| {});

    let repo_dir = ipc_tmp.path().join("repo");
    init_git_repo(&repo_dir);
    trust_repo_in_memory(&repo_dir);
    let repo_str = repo_dir
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .to_string();

    for (label, bad_grant) in [
        ("missing", None),
        ("tampered", Some(tampered)),
        ("unsigned", Some(unsigned)),
        ("expired", Some(expired)),
    ] {
        let err = ipc_browse(
            ipc_tmp.path(),
            &repo_str,
            "http://127.0.0.1:3000",
            bad_grant,
        )
        .expect_err(&format!("desktop IPC must reject {label} grant"));
        assert!(
            err.contains("authorization_error["),
            "expected structured desktop IPC auth error for {label}, got: {err}"
        );
    }

    primary.shutdown();
}

#[test]
fn criterion_2_ptyd_observer_and_observer_resize_roles_enforced_over_unix_socket() {
    let authority = test_authority(0x22);
    let verifier = authority.verifier();
    let (_tmp, sock, ptyd_handle) = spawn_ptyd(verifier);

    let observer_grant = issue_test_grant(
        &authority,
        "mobile-observer",
        LocalGrantRole::Observer,
        vec![],
        vec![],
        vec![],
        300,
    );

    let observer_resize_grant = issue_test_grant(
        &authority,
        "mobile-observer-fit",
        LocalGrantRole::ObserverResize,
        vec![],
        vec![],
        vec![],
        300,
    );

    // Part A: Pure Observer grant connects via HelloPeer(Observer), then attempts
    // SetRole(Controller), Write, Resize, Spawn, and Kill — all must fail.
    {
        let mut stream = UnixStream::connect(&sock).expect("connect observer");
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());

        ptyd_rpc(
            &mut stream,
            &mut reader,
            1,
            PtydRequest::HelloPeer {
                protocol: PROTOCOL,
                build: "test".into(),
                role: ClientRole::Observer,
                grant: Some(observer_grant.clone()),
            },
            &[],
        )
        .expect("observer HelloPeer should succeed");

        // SetRole(Controller) must be denied.
        let err = ptyd_rpc(
            &mut stream,
            &mut reader,
            2,
            PtydRequest::SetRole {
                role: ClientRole::Controller,
                grant: Some(observer_grant),
            },
            &[],
        )
        .expect_err("observer must not elevate to Controller");
        assert!(err.contains("grant_role_denied"), "got: {err}");

        // Write must be denied.
        let err = ptyd_rpc(
            &mut stream,
            &mut reader,
            3,
            PtydRequest::Write {
                session: "s1".into(),
            },
            b"echo pwned\n",
        )
        .expect_err("observer must not Write");
        assert!(
            err.contains("observer") || err.contains("grant_role_denied"),
            "got: {err}"
        );

        // Resize must be denied.
        let err = ptyd_rpc(
            &mut stream,
            &mut reader,
            4,
            PtydRequest::Resize {
                session: "s1".into(),
                rows: 40,
                cols: 120,
            },
            &[],
        )
        .expect_err("observer must not Resize");
        assert!(
            err.contains("observer") || err.contains("grant_role_denied"),
            "got: {err}"
        );

        // Spawn must be denied.
        let err = ptyd_rpc(
            &mut stream,
            &mut reader,
            5,
            PtydRequest::Spawn {
                request: dummy_spawn_request("s-bad"),
            },
            &[],
        )
        .expect_err("observer must not Spawn");
        assert!(
            err.contains("observer") || err.contains("grant_role_denied"),
            "got: {err}"
        );

        // Kill must be denied.
        let err = ptyd_rpc(
            &mut stream,
            &mut reader,
            6,
            PtydRequest::Kill {
                session: "s1".into(),
            },
            &[],
        )
        .expect_err("observer must not Kill");
        assert!(
            err.contains("observer") || err.contains("grant_role_denied"),
            "got: {err}"
        );
    }

    // Part B: ObserverResize grant can elevate via SetRole(Controller) for FitToPhone
    // Resize (reaching session lookup rather than auth denial), while Write, Spawn,
    // and Kill remain blocked by capability grant enforcement.
    {
        let mut stream = UnixStream::connect(&sock).expect("connect observer_resize");
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());

        ptyd_rpc(
            &mut stream,
            &mut reader,
            10,
            PtydRequest::HelloPeer {
                protocol: PROTOCOL,
                build: "test".into(),
                role: ClientRole::Observer,
                grant: Some(observer_resize_grant.clone()),
            },
            &[],
        )
        .expect("observer_resize HelloPeer should succeed");

        ptyd_rpc(
            &mut stream,
            &mut reader,
            11,
            PtydRequest::SetRole {
                role: ClientRole::Controller,
                grant: Some(observer_resize_grant),
            },
            &[],
        )
        .expect("observer_resize SetRole(Controller) should succeed for FitToPhone");

        // Resize passes capability authorization (fails only because session "nonexistent" does not exist).
        let resize_res = ptyd_rpc(
            &mut stream,
            &mut reader,
            12,
            PtydRequest::Resize {
                session: "nonexistent".into(),
                rows: 30,
                cols: 90,
            },
            &[],
        );
        if let Err(err) = resize_res {
            assert!(
                !err.contains("authorization_error["),
                "ObserverResize must pass grant authorization for Resize, got: {err}"
            );
        }

        // Write is still blocked by grant authorization even after SetRole(Controller).
        let err = ptyd_rpc(
            &mut stream,
            &mut reader,
            13,
            PtydRequest::Write {
                session: "s1".into(),
            },
            b"echo blocked\n",
        )
        .expect_err("ObserverResize must not Write");
        assert!(err.contains("grant_role_denied"), "got: {err}");

        // Spawn is still blocked.
        let err = ptyd_rpc(
            &mut stream,
            &mut reader,
            14,
            PtydRequest::Spawn {
                request: dummy_spawn_request("s-blocked"),
            },
            &[],
        )
        .expect_err("ObserverResize must not Spawn");
        assert!(err.contains("grant_role_denied"), "got: {err}");

        // Kill is still blocked.
        let err = ptyd_rpc(
            &mut stream,
            &mut reader,
            15,
            PtydRequest::Kill {
                session: "s1".into(),
            },
            &[],
        )
        .expect_err("ObserverResize must not Kill");
        assert!(err.contains("grant_role_denied"), "got: {err}");
    }

    retire_ptyd(&sock, ptyd_handle);
}

#[test]
fn criterion_3_mcp_grant_scopes_profiles_aliases_and_repositories() {
    let authority = test_authority(0x33);
    let verifier = authority.verifier();

    let tmp = tempfile::tempdir().unwrap();
    let allowed_repo = tmp.path().join("repo-a");
    let other_repo = tmp.path().join("repo-b");
    let sibling_prefix = tmp.path().join("repo-a-evil");
    init_git_repo(&allowed_repo);
    init_git_repo(&other_repo);
    init_git_repo(&sibling_prefix);

    let allowed_str = allowed_repo
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let other_str = other_repo
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let sibling_str = sibling_prefix
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .to_string();

    let grant = issue_test_grant(
        &authority,
        "mcp-agent",
        LocalGrantRole::Observer,
        vec!["core".into()],
        vec![allowed_str.clone()],
        vec![],
        300,
    );

    let ctx = McpGrantContext::new(verifier, Some(grant));

    // 1) Tool outside `core` profile is rejected (both waylode_* and legacy gitpulse_* alias).
    for forbidden_tool in [
        "waylode_worktree_create",
        "gitpulse_worktree_create",
        "waylode_terminal_spawn",
    ] {
        let resp = mcp_call(
            Some(&ctx),
            forbidden_tool,
            json!({ "repo_path": allowed_str }),
        );
        assert_eq!(
            mcp_err_code(&resp),
            Some(-32001),
            "{forbidden_tool} must be rejected with -32001: {:?}",
            resp.error
        );
        let msg = mcp_err_message(&resp);
        assert!(msg.contains("grant_scope_denied"), "got: {msg}");
    }

    // 2) Core tool targeting another repository (or prefix-spoofed sibling dir) is rejected.
    for forbidden_path in [&other_str, &sibling_str] {
        let resp = mcp_call(
            Some(&ctx),
            "waylode_sessions",
            json!({ "repo_path": forbidden_path }),
        );
        assert_eq!(
            mcp_err_code(&resp),
            Some(-32001),
            "path {forbidden_path} must be rejected with -32001: {:?}",
            resp.error
        );
        let msg = mcp_err_message(&resp);
        assert!(msg.contains("grant_repo_denied"), "got: {msg}");
    }

    // 3) Core tool targeting the granted repository passes authorization (no -32001).
    let resp = mcp_call(
        Some(&ctx),
        "waylode_sessions",
        json!({ "repo_path": allowed_str }),
    );
    assert_ne!(
        mcp_err_code(&resp),
        Some(-32001),
        "authorized core tool in granted repo should not fail with -32001: {:?}",
        resp.error
    );
}

#[test]
fn criterion_4_desktop_ipc_enforces_op_claims_and_repository_trust() {
    let authority = test_authority(0x44);
    let verifier = authority.verifier();

    let tmp = tempfile::tempdir().unwrap();
    let trusted_repo = tmp.path().join("trusted");
    let untrusted_repo = tmp.path().join("untrusted");
    init_git_repo(&trusted_repo);
    init_git_repo(&untrusted_repo);
    trust_repo_in_memory(&trusted_repo);

    let trusted_str = trusted_repo
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let untrusted_str = untrusted_repo
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .to_string();

    let primary = match instance::claim(tmp.path(), Duration::from_secs(2)) {
        Claim::Primary(p) => p,
        _ => panic!("expected primary claim"),
    };
    primary.attach_grant_verifier(verifier);

    let delivered = Arc::new(AtomicUsize::new(0));
    let delivered_cb = delivered.clone();
    primary.attach(move |req| {
        if let IpcRequest::Browse { .. } = req {
            delivered_cb.fetch_add(1, Ordering::SeqCst);
        }
    });
    primary.attach_agent_deliver(Arc::new(|_req| Ok(json!({ "delivered": true }))));
    primary.attach_terminal_orchestrate(Arc::new(|_call| Ok(json!({ "ok": true }))));

    // Grant with NO ipc ops: AgentDeliver, Browse, and TerminalOrchestrate all fail.
    let no_ops_grant = issue_test_grant(
        &authority,
        "no-ops",
        LocalGrantRole::Observer,
        vec![],
        vec![trusted_str.clone(), untrusted_str.clone()],
        vec![],
        300,
    );

    let err = ipc_browse(
        tmp.path(),
        &trusted_str,
        "http://127.0.0.1:3000",
        Some(no_ops_grant.clone()),
    )
    .expect_err("Browse without browse op must fail");
    assert!(err.contains("ipc_op_not_allowed"), "got: {err}");

    let err = ipc_agent_deliver(tmp.path(), &trusted_str, Some(no_ops_grant.clone()))
        .expect_err("AgentDeliver without agent_deliver op must fail");
    assert!(err.contains("ipc_op_not_allowed"), "got: {err}");

    let err = ipc_orchestrate(tmp.path(), &trusted_str, Some(no_ops_grant))
        .expect_err("TerminalOrchestrate without terminal_orchestrate op must fail");
    assert!(err.contains("ipc_op_not_allowed"), "got: {err}");

    // Grant with ALL ipc ops + both repos, but untrusted_repo is NOT trusted in repository_trust.
    let full_ops_grant = issue_test_grant(
        &authority,
        "full-ops",
        LocalGrantRole::Controller,
        vec![],
        vec![trusted_str.clone(), untrusted_str.clone()],
        vec![
            "browse".into(),
            "agent_deliver".into(),
            "terminal_orchestrate".into(),
        ],
        300,
    );

    let err = ipc_browse(
        tmp.path(),
        &untrusted_str,
        "http://127.0.0.1:3000",
        Some(full_ops_grant.clone()),
    )
    .expect_err("Browse on untrusted repo must fail");
    assert!(err.contains("repo_untrusted"), "got: {err}");

    let err = ipc_agent_deliver(tmp.path(), &untrusted_str, Some(full_ops_grant.clone()))
        .expect_err("AgentDeliver on untrusted repo must fail");
    assert!(err.contains("repo_untrusted"), "got: {err}");

    // Trusted repo with full_ops_grant succeeds for all three operations!
    ipc_browse(
        tmp.path(),
        &trusted_str,
        "http://127.0.0.1:3000",
        Some(full_ops_grant.clone()),
    )
    .expect("Browse on trusted repo with browse op should succeed");

    let deliv = ipc_agent_deliver(tmp.path(), &trusted_str, Some(full_ops_grant.clone()))
        .expect("AgentDeliver on trusted repo with agent_deliver op should succeed");
    assert_eq!(deliv["delivered"], true);

    let orch = ipc_orchestrate(tmp.path(), &trusted_str, Some(full_ops_grant))
        .expect("TerminalOrchestrate with terminal_orchestrate op should succeed");
    assert_eq!(orch["ok"], true);

    primary.shutdown();
}

#[test]
fn criterion_5_revocation_takes_effect_immediately_on_all_three_planes() {
    let authority = test_authority(0x55);
    let ptyd_verifier = authority.verifier();
    let mcp_verifier = Arc::new(LocalGrantVerifier::new(authority.verifying_key()));
    let ipc_verifier = Arc::new(LocalGrantVerifier::new(authority.verifying_key()));

    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path().join("repo");
    init_git_repo(&repo_dir);
    trust_repo_in_memory(&repo_dir);
    let repo_str = repo_dir
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .to_string();

    let grant = issue_test_grant(
        &authority,
        "revocable-caller",
        LocalGrantRole::Controller,
        vec!["core".into()],
        vec![repo_str.clone()],
        vec!["browse".into()],
        300,
    );

    // 1) waylode-ptyd: connect -> RevokeGrant -> immediately next request fails.
    let (_ptyd_tmp, sock, ptyd_handle) = spawn_ptyd(ptyd_verifier);
    {
        let mut stream = UnixStream::connect(&sock).expect("connect ptyd");
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());

        ptyd_rpc(
            &mut stream,
            &mut reader,
            1,
            PtydRequest::Hello {
                protocol: PROTOCOL,
                build: "test".into(),
                grant: Some(grant.clone()),
            },
            &[],
        )
        .expect("Hello with valid grant should succeed");

        ptyd_rpc(&mut stream, &mut reader, 2, PtydRequest::List, &[])
            .expect("List before revocation should succeed");

        ptyd_rpc(
            &mut stream,
            &mut reader,
            3,
            PtydRequest::RevokeGrant {
                grant_id: grant.grant_id.clone(),
                expires_at: grant.expires_at,
            },
            &[],
        )
        .expect("RevokeGrant should succeed");

        let err = ptyd_rpc(&mut stream, &mut reader, 4, PtydRequest::List, &[])
            .expect_err("immediately next ptyd request after RevokeGrant must fail");
        assert!(err.contains("grant_revoked"), "got: {err}");
    }
    retire_ptyd(&sock, ptyd_handle);

    // 2) waylode-mcp: tools/call succeeds -> verifier.revoke() -> next tools/call fails immediately.
    let mcp_ctx = McpGrantContext::new(mcp_verifier, Some(grant.clone()));
    let before = mcp_call(
        Some(&mcp_ctx),
        "waylode_sessions",
        json!({ "repo_path": repo_str }),
    );
    assert_ne!(mcp_err_code(&before), Some(-32001));

    mcp_ctx.verifier().revoke(&grant.grant_id, grant.expires_at);

    let after = mcp_call(
        Some(&mcp_ctx),
        "waylode_sessions",
        json!({ "repo_path": repo_str }),
    );
    assert_eq!(mcp_err_code(&after), Some(-32001));
    let msg = mcp_err_message(&after);
    assert!(msg.contains("grant_revoked"), "got: {msg}");

    // 3) Desktop IPC: Browse succeeds -> primary.revoke_grant() -> next Browse fails immediately.
    let primary = match instance::claim(tmp.path(), Duration::from_secs(2)) {
        Claim::Primary(p) => p,
        _ => panic!("expected primary claim"),
    };
    primary.attach_grant_verifier(ipc_verifier);
    primary.attach(|_| {});

    ipc_browse(
        tmp.path(),
        &repo_str,
        "http://127.0.0.1:3000",
        Some(grant.clone()),
    )
    .expect("Browse before revocation should succeed");

    primary.revoke_grant(&grant.grant_id, grant.expires_at);

    let err = ipc_browse(tmp.path(), &repo_str, "http://127.0.0.1:3000", Some(grant))
        .expect_err("immediately next Desktop IPC request after revoke_grant must fail");
    assert!(err.contains("grant_revoked"), "got: {err}");

    primary.shutdown();
}
