//! End-to-end headless tests verifying that `waylode-ptyd` (and `start_session_with`)
//! strictly enforces `effective_isolation_policy_with_floor()` on every `Request::Spawn`.
#![cfg(unix)]

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use waylode_lib::procguard::LockedSpawn;

fn ptyd_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_waylode-ptyd"))
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn write_frame(stream: &mut UnixStream, header: &Value) {
    let header_bytes = serde_json::to_vec(header).expect("serialize frame header");
    let header_len = u32::try_from(header_bytes.len()).expect("header fits u32");
    stream.write_all(&header_len.to_be_bytes()).unwrap();
    stream.write_all(&header_bytes).unwrap();
    stream.write_all(&0u32.to_be_bytes()).unwrap();
    stream.flush().unwrap();
}

fn read_frame(stream: &mut UnixStream) -> Value {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf).unwrap();
    let header_len = u32::from_be_bytes(len_buf) as usize;
    let mut header_bytes = vec![0u8; header_len];
    stream.read_exact(&mut header_bytes).unwrap();
    stream.read_exact(&mut len_buf).unwrap();
    let payload_len = u32::from_be_bytes(len_buf) as usize;
    if payload_len > 0 {
        let mut payload = vec![0u8; payload_len];
        stream.read_exact(&mut payload).unwrap();
    }
    serde_json::from_slice(&header_bytes).expect("parse reply header")
}

fn call_rpc(stream: &mut UnixStream, id: u64, mut req: Value) -> Value {
    req["id"] = json!(id);
    write_frame(stream, &req);
    loop {
        let msg = read_frame(stream);
        if msg.get("id").and_then(Value::as_u64) == Some(id) {
            return msg;
        }
    }
}

fn config_dir_for_home(home: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        home.join("Library")
            .join("Application Support")
            .join("Waylode")
    }
    #[cfg(not(target_os = "macos"))]
    {
        home.join(".config").join("waylode")
    }
}

fn init_trusted_repo(repo_dir: &Path, home: &Path) {
    let status = Command::new("git")
        .args(["init", "-q"])
        .arg(repo_dir)
        .status_locked()
        .expect("git init");
    assert!(status.success(), "git init failed");

    // Grant persistent trust inside the isolated test HOME/XDG_CONFIG_HOME so
    // `place.resolve()` succeeds and execution reaches isolation policy checks.
    let xdg_cfg = home.join(".config");
    let prev_home = std::env::var_os("HOME");
    let prev_xdg = std::env::var_os("XDG_CONFIG_HOME");
    std::env::set_var("HOME", home);
    std::env::set_var("XDG_CONFIG_HOME", &xdg_cfg);
    let path_str = repo_dir.to_str().unwrap();
    let preview = waylode_lib::repository_trust::inspect(path_str).unwrap();
    waylode_lib::repository_trust::grant(path_str, &preview.identity, true).unwrap();
    match prev_home {
        Some(v) => std::env::set_var("HOME", v),
        None => std::env::remove_var("HOME"),
    }
    match prev_xdg {
        Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
        None => std::env::remove_var("XDG_CONFIG_HOME"),
    }
}

fn spawn_ptyd(home: &Path, host_dir: &Path) -> (ChildGuard, UnixStream) {
    let xdg_cfg = home.join(".config");
    let child = Command::new(ptyd_binary())
        .arg("--dir")
        .arg(host_dir)
        .arg("--idle-exit-ms")
        .arg("10000")
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("GITPULSE_LOG_DIR", host_dir.join("logs"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn_locked()
        .expect("spawn waylode-ptyd");
    let guard = ChildGuard(child);

    let sock_path = host_dir.join("ptyd-v6.sock");
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut stream = loop {
        if let Ok(s) = UnixStream::connect(&sock_path) {
            break s;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {}",
            sock_path.display()
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();

    let hello = call_rpc(
        &mut stream,
        1,
        json!({ "op": "hello", "protocol": 6, "build": "isolation-test" }),
    );
    assert!(
        hello.get("error").is_none(),
        "hello handshake failed: {hello}"
    );
    (guard, stream)
}

#[test]
fn ptyd_enforces_isolation_policy_and_enterprise_floor_strictly() {
    let temp = tempfile::Builder::new()
        .prefix("iso")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    let home = temp.path().join("home");
    let host_dir = temp.path().join("host");
    let repo_dir = temp.path().join("repo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&host_dir).unwrap();
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_trusted_repo(&repo_dir, &home);

    let cfg_dir = config_dir_for_home(&home);
    std::fs::create_dir_all(&cfg_dir).unwrap();
    let policy_path = cfg_dir.join("isolation-policy.json");
    std::fs::write(
        &policy_path,
        r#"{"posture":"contained","egress":{"mode":"deny_all"},"deny_read":["/etc/secret"]}"#,
    )
    .unwrap();

    let (_daemon, mut stream) = spawn_ptyd(&home, &host_dir);
    let repo_str = repo_dir.to_string_lossy().into_owned();
    let canary = temp.path().join("canary-escaped");
    let canary_str = canary.to_string_lossy().into_owned();
    let touch_bin = if Path::new("/usr/bin/touch").exists() {
        "/usr/bin/touch"
    } else {
        "/bin/touch"
    };

    // 1. isolation: None under Contained policy MUST fail and never spawn.
    let reply = call_rpc(
        &mut stream,
        2,
        json!({
            "op": "spawn",
            "request": {
                "session_id": "term-1-1",
                "place": { "kind": "repo", "repo_path": repo_str, "start_dir": null },
                "rows": 24,
                "cols": 80,
                "program": touch_bin,
                "args": [canary_str],
                "env": null,
                "run_id": null,
                "isolation": null,
            }
        }),
    );
    let err = reply
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or_else(|| {
            panic!("expected error for isolation=None under contained policy, got: {reply}")
        });
    assert!(
        err.contains("Isolation policy requires 'contained' posture"),
        "unexpected error for isolation=None: {err}"
    );
    assert!(!canary.exists(), "canary file must not be created");

    // 2. Weakened spec: egress=open under deny_all policy MUST fail.
    let reply = call_rpc(
        &mut stream,
        3,
        json!({
            "op": "spawn",
            "request": {
                "session_id": "term-1-2",
                "place": { "kind": "repo", "repo_path": repo_str, "start_dir": null },
                "rows": 24,
                "cols": 80,
                "program": touch_bin,
                "args": [canary_str],
                "env": null,
                "run_id": null,
                "isolation": {
                    "posture": "contained",
                    "owner": "waylode_bwrap",
                    "egress": { "mode": "open" },
                    "deny_read": ["/etc/secret"],
                    "allow_write": [repo_str],
                },
            }
        }),
    );
    let err = reply
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("expected error for weakened egress, got: {reply}"));
    assert!(
        err.contains("Isolation policy requires egress mode 'deny_all'"),
        "unexpected error for weakened egress: {err}"
    );
    assert!(!canary.exists());

    // 3. Spoofed ProviderCodex on /usr/bin/touch MUST fail.
    let reply = call_rpc(
        &mut stream,
        4,
        json!({
            "op": "spawn",
            "request": {
                "session_id": "term-1-3",
                "place": { "kind": "repo", "repo_path": repo_str, "start_dir": null },
                "rows": 24,
                "cols": 80,
                "program": touch_bin,
                "args": [canary_str],
                "env": null,
                "run_id": null,
                "isolation": {
                    "posture": "contained",
                    "owner": "provider_codex",
                    "egress": { "mode": "deny_all" },
                    "deny_read": ["/etc/secret"],
                    "allow_write": [repo_str],
                },
            }
        }),
    );
    let err = reply
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("expected error for spoofed provider_codex owner, got: {reply}"));
    assert!(
        err.contains("Isolation policy rejected sandbox owner 'provider_codex'"),
        "unexpected error for spoofed provider_codex: {err}"
    );
    assert!(!canary.exists());

    // 4. Weakened spec: missing required deny_read path MUST fail.
    let reply = call_rpc(
        &mut stream,
        5,
        json!({
            "op": "spawn",
            "request": {
                "session_id": "term-1-4",
                "place": { "kind": "repo", "repo_path": repo_str, "start_dir": null },
                "rows": 24,
                "cols": 80,
                "program": touch_bin,
                "args": [canary_str],
                "env": null,
                "run_id": null,
                "isolation": {
                    "posture": "contained",
                    "owner": "waylode_bwrap",
                    "egress": { "mode": "deny_all" },
                    "deny_read": [],
                    "allow_write": [repo_str],
                },
            }
        }),
    );
    let err = reply
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("expected error for missing deny_read, got: {reply}"));
    assert!(
        err.contains("missing required deny_read"),
        "unexpected error for missing deny_read: {err}"
    );
    assert!(!canary.exists());

    // 5. Weakened spec: unauthorized allow_write path MUST fail.
    let reply = call_rpc(
        &mut stream,
        6,
        json!({
            "op": "spawn",
            "request": {
                "session_id": "term-1-5",
                "place": { "kind": "repo", "repo_path": repo_str, "start_dir": null },
                "rows": 24,
                "cols": 80,
                "program": touch_bin,
                "args": [canary_str],
                "env": null,
                "run_id": null,
                "isolation": {
                    "posture": "contained",
                    "owner": "waylode_bwrap",
                    "egress": { "mode": "deny_all" },
                    "deny_read": ["/etc/secret"],
                    "allow_write": [repo_str, "/tmp"],
                },
            }
        }),
    );
    let err = reply
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("expected error for unauthorized allow_write, got: {reply}"));
    assert!(
        err.contains("allow_write path"),
        "unexpected error for unauthorized allow_write: {err}"
    );
    assert!(!canary.exists());

    // 6. Corrupt isolation-policy.json MUST fail closed.
    std::fs::write(&policy_path, "{corrupt-json").unwrap();
    let reply = call_rpc(
        &mut stream,
        7,
        json!({
            "op": "spawn",
            "request": {
                "session_id": "term-1-6",
                "place": { "kind": "repo", "repo_path": repo_str, "start_dir": null },
                "rows": 24,
                "cols": 80,
                "program": touch_bin,
                "args": [canary_str],
                "env": null,
                "run_id": null,
                "isolation": null,
            }
        }),
    );
    let err = reply
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or_else(|| {
            panic!("expected fail-closed error on corrupt policy JSON, got: {reply}")
        });
    assert!(
        err.contains("failed to parse isolation policy"),
        "unexpected error for corrupt policy JSON: {err}"
    );
    assert!(!canary.exists());

    // 7. Signed Enterprise Posture Floor requiring Container overrides saved Native policy.
    std::fs::write(&policy_path, r#"{"posture":"native"}"#).unwrap();
    let signing_key = SigningKey::from_bytes(&[7u8; 32]);
    let verifying_key = signing_key.verifying_key();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let mut bundle = waylode_lib::isolation::policy::SignedEnterpriseFloorBundle {
        org_id: "acme-corp".into(),
        floor: waylode_lib::isolation::policy::EnterprisePostureFloor {
            min_posture: waylode_lib::isolation::policy::IsolationPosture::Container,
            mandatory_deny_read: vec!["/etc/corp-secret".into()],
            allowed_domains_cap: vec!["api.anthropic.com".into()],
            allow_break_glass_devcontainer: false,
        },
        issued_at: now - 60,
        expires_at: now + 3600,
        key_id: "key-1".into(),
        sig_ed25519_b64: String::new(),
    };
    let sig = signing_key.sign(&bundle.signing_bytes());
    bundle.sig_ed25519_b64 = STANDARD.encode(sig.to_bytes());
    std::fs::write(
        cfg_dir.join("enterprise-isolation-floor.json"),
        serde_json::to_string(&bundle).unwrap(),
    )
    .unwrap();
    std::fs::write(
        cfg_dir.join("enterprise-isolation-pubkey.b64"),
        format!("key-1:{}", STANDARD.encode(verifying_key.to_bytes())),
    )
    .unwrap();

    // Contained spec is rejected when Enterprise Floor requires Container.
    let reply = call_rpc(
        &mut stream,
        8,
        json!({
            "op": "spawn",
            "request": {
                "session_id": "term-1-7",
                "place": { "kind": "repo", "repo_path": repo_str, "start_dir": null },
                "rows": 24,
                "cols": 80,
                "program": touch_bin,
                "args": [canary_str],
                "env": null,
                "run_id": null,
                "isolation": {
                    "posture": "contained",
                    "owner": "waylode_bwrap",
                    "egress": { "mode": "allowlist", "allowed_domains": ["api.anthropic.com"] },
                    "deny_read": ["/etc/corp-secret"],
                    "allow_write": [repo_str],
                },
            }
        }),
    );
    let err = reply
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or_else(|| {
            panic!(
                "expected error for contained spec under container enterprise floor, got: {reply}"
            )
        });
    assert!(
        err.contains("Isolation policy requires 'container' posture"),
        "unexpected error for container enterprise floor: {err}"
    );
    assert!(!canary.exists());

    // Container spec violating allowed_domains_cap is rejected before container startup.
    let reply = call_rpc(
        &mut stream,
        9,
        json!({
            "op": "spawn",
            "request": {
                "session_id": "term-1-8",
                "place": { "kind": "repo", "repo_path": repo_str, "start_dir": null },
                "rows": 24,
                "cols": 80,
                "program": touch_bin,
                "args": [canary_str],
                "env": null,
                "run_id": null,
                "isolation": {
                    "posture": "container",
                    "owner": "oci_container",
                    "egress": { "mode": "allowlist", "allowed_domains": ["evil.example.com"] },
                    "deny_read": ["/etc/corp-secret"],
                    "allow_write": [],
                },
            }
        }),
    );
    let err = reply
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or_else(|| {
            panic!("expected error for domain outside enterprise cap, got: {reply}")
        });
    assert!(
        err.contains("not in allowed_domains") || err.contains("exceeds allowed_domains_cap"),
        "unexpected error for domain cap: {err}"
    );
    assert!(!canary.exists());

    let _ = call_rpc(&mut stream, 10, json!({ "op": "retire" }));
}
