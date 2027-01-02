// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Unit and integration tests for local-only `crate::remote::*` stubs,
//! configuration loading, workspace discovery, and `codex_app_server`.

#[cfg(unix)]
use super::codex_app_server::{
    refuse_remote_policy_change, reject_remote_policy_overrides, CodexApprovalPolicy, CodexError,
    CodexSandboxMode,
};
use super::codex_app_server::{CodexAppServerClient, CodexLaunchConfig};
use super::config::{
    acquire_relay_lock, discover_trusted_repositories, relay_running, RemoteControlConfig, Tier,
    EXIT_CODE_FREE_OR_DISABLED, REMOTE_CONFIG_FILE, REMOTE_CONFIG_SCHEMA_VERSION,
};
use super::{run_relay_mode, run_relay_mode_with_runtime, LocalOnlyRelayRuntime, RelayRuntime};
use crate::procguard::LockedSpawn;
#[cfg(unix)]
use serde_json::json;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(unix)]
use std::time::Duration;
#[cfg(unix)]
use waylode_protocol::wire::ApprovalDecisionKind;

#[test]
fn local_only_relay_stub_refuses_with_exit_4_before_acquiring_locks_or_writing_files() {
    let dir = tempfile::tempdir().expect("config dir");
    let code = run_relay_mode(dir.path(), true);
    assert_eq!(code, EXIT_CODE_FREE_OR_DISABLED);
    assert_eq!(code, 4);
    assert!(
        !dir.path().join("wayloded/wayloded-relay.lock").exists(),
        "local stub must exit 4 before acquiring any lock"
    );
    assert!(
        std::fs::read_dir(dir.path()).unwrap().next().is_none(),
        "local stub must not create any files or sockets in config_dir"
    );
}

#[test]
fn relay_runtime_trait_allows_downstream_pluggable_runtime() {
    struct StubCommercialRuntime {
        invoked: AtomicBool,
    }

    impl RelayRuntime for StubCommercialRuntime {
        fn run_relay(&self, _config_dir: &Path, once: bool) -> i32 {
            self.invoked.store(true, Ordering::SeqCst);
            if once {
                0
            } else {
                2
            }
        }
    }

    let dir = tempfile::tempdir().expect("config dir");
    let runtime = StubCommercialRuntime {
        invoked: AtomicBool::new(false),
    };
    assert_eq!(run_relay_mode_with_runtime(&runtime, dir.path(), true), 0);
    assert!(runtime.invoked.load(Ordering::SeqCst));
    assert_eq!(
        run_relay_mode_with_runtime(&LocalOnlyRelayRuntime, dir.path(), false),
        EXIT_CODE_FREE_OR_DISABLED
    );
}

#[test]
fn free_tier_never_allows_remote_control() {
    let tier = Tier::default();
    assert_eq!(tier, Tier::Free);
    assert_eq!(tier.as_str(), "free");
    assert!(!tier.allows_remote_control());
}

#[test]
fn relay_lock_is_independent_of_catchup_lock_and_single_owner() {
    let dir = tempfile::tempdir().unwrap();
    let catchup = crate::daemon_lock::acquire(dir.path(), "0.2.0");
    assert!(matches!(catchup, crate::daemon_lock::Acquire::Held(_)));

    let relay1 = acquire_relay_lock(dir.path(), "0.2.0");
    assert!(matches!(relay1, crate::daemon_lock::Acquire::Held(_)));

    let relay2 = acquire_relay_lock(dir.path(), "0.2.0");
    assert!(matches!(relay2, crate::daemon_lock::Acquire::Occupied(_)));
    assert!(relay_running(dir.path()).unwrap().is_some());

    drop(relay1);
    assert!(relay_running(dir.path()).unwrap().is_none());
}

#[test]
fn dynamic_workspace_discovery_filters_untrusted_repos() {
    let temp = tempfile::tempdir().unwrap();
    let trusted_repo = temp.path().join("trusted");
    let untrusted_repo = temp.path().join("untrusted");
    std::fs::create_dir_all(&trusted_repo).unwrap();
    std::fs::create_dir_all(&untrusted_repo).unwrap();

    for dir in [&trusted_repo, &untrusted_repo] {
        let out = std::process::Command::new("git")
            .args(["init", "-b", "main"])
            .current_dir(dir)
            .output_locked()
            .unwrap();
        assert!(out.status.success());
    }

    for dir in [&trusted_repo, &untrusted_repo] {
        let view = crate::repository_trust::inspect(dir.to_str().unwrap()).unwrap();
        crate::repository_trust::grant(dir.to_str().unwrap(), &view.identity, false).unwrap();
    }

    let trusted_canon = trusted_repo.canonicalize().unwrap();
    let untrusted_canon = untrusted_repo.canonicalize().unwrap();
    let _ = crate::workspace_registry::register(
        trusted_canon.to_str().unwrap(),
        trusted_canon.to_str().unwrap(),
        None,
    )
    .unwrap();
    let _ = crate::workspace_registry::register(
        trusted_canon.to_str().unwrap(),
        untrusted_canon.to_str().unwrap(),
        None,
    )
    .unwrap();

    crate::repository_trust::revoke(untrusted_canon.to_str().unwrap()).unwrap();

    let discovery = discover_trusted_repositories(std::slice::from_ref(&trusted_canon));
    assert_eq!(discovery.trusted.len(), 1);
    assert_eq!(discovery.trusted[0].root, trusted_canon);
    assert_eq!(discovery.skipped_untrusted.len(), 1);
    assert_eq!(
        std::path::PathBuf::from(&discovery.skipped_untrusted[0]),
        untrusted_canon
    );
}

#[cfg(unix)]
#[tokio::test]
async fn codex_mock_app_server_handles_approval_idle_wake_interrupt_and_refuses_policy_relaxation()
{
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let script_path = temp.path().join("mock-codex-app-server.sh");
    let script = r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":1,"result":{"serverInfo":{"name":"mock-codex","version":"0.153.4"}}}\n'
      ;;
    *'"method":"thread/start"'*)
      printf '{"jsonrpc":"2.0","id":2,"result":{"threadId":"thr-101"}}\n'
      ;;
    *'"method":"turn/start"'*)
      printf '{"jsonrpc":"2.0","id":3,"result":{"turnId":"turn-202"}}\n'
      printf '{"jsonrpc":"2.0","id":"srv-apr-1","method":"item/commandExecution/requestApproval","params":{"itemId":"item-99","threadId":"thr-101","turnId":"turn-202","command":"cargo test --lib"}}\n'
      ;;
    *'"id":"srv-apr-1"'*'"decision":"accept"'*)
      printf '{"jsonrpc":"2.0","method":"turn/completed","params":{"threadId":"thr-101","turnId":"turn-202","status":"completed","approvedItem":"item-99"}}\n'
      ;;
    *'"method":"turn/interrupt"'*)
      printf '{"jsonrpc":"2.0","id":4,"result":{"interrupted":true}}\n'
      ;;
  esac
done
"#;
    std::fs::write(&script_path, script).unwrap();
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let cfg = CodexLaunchConfig {
        program: script_path,
        args: vec![],
        cwd: temp.path().to_path_buf(),
        approval_policy: CodexApprovalPolicy::OnRequest,
        sandbox_mode: CodexSandboxMode::WorkspaceWrite,
        rpc_timeout: Duration::from_secs(5),
        ..CodexLaunchConfig::default_for_repo(temp.path())
    };

    let client = CodexAppServerClient::spawn(cfg).expect("spawn mock codex app-server");
    let init = client.initialize().await.expect("initialize");
    assert_eq!(init["serverInfo"]["name"], "mock-codex");

    let thread_id = client.thread_start().await.expect("thread/start");
    assert_eq!(thread_id, "thr-101");

    let relax_attempt = json!({ "approval_policy": "never" });
    assert!(matches!(
        client
            .turn_start(&thread_id, "hello", Some(&relax_attempt))
            .await,
        Err(CodexError::PolicyRelaxationForbidden { .. })
    ));
    let nested_sandbox_relax = json!({ "override": { "sandboxMode": "danger-full-access" } });
    assert!(matches!(
        reject_remote_policy_overrides(&nested_sandbox_relax),
        Err(CodexError::PolicyRelaxationForbidden { .. })
    ));
    assert!(matches!(
        refuse_remote_policy_change(
            CodexApprovalPolicy::OnRequest,
            Some(CodexApprovalPolicy::Never),
            CodexSandboxMode::WorkspaceWrite,
            None,
        ),
        Err(CodexError::PolicyRelaxationForbidden { .. })
    ));

    let turn_id = client
        .turn_start(&thread_id, "Run unit tests", None)
        .await
        .expect("turn/start wakes idle thread");
    assert_eq!(turn_id, "turn-202");

    let approval = tokio::time::timeout(Duration::from_secs(5), client.next_approval_request())
        .await
        .expect("approval timeout")
        .expect("approval request received");
    assert_eq!(approval.item_id, "item-99");
    assert_eq!(approval.thread_id, "thr-101");
    assert_eq!(approval.summary, "cargo test --lib");
    assert_eq!(approval.input_sha256.len(), 64);
    assert_eq!(client.open_approvals().len(), 1);

    // A number the client did not give this request resolves nothing.
    assert!(client
        .resolve_approval(
            "item-99",
            approval.serial + 1,
            ApprovalDecisionKind::AllowOnce
        )
        .await
        .is_err());
    client
        .resolve_approval("item-99", approval.serial, ApprovalDecisionKind::AllowOnce)
        .await
        .expect("resolve approval");
    assert!(client.open_approvals().is_empty());

    assert!(matches!(
        client
            .resolve_approval("item-99", approval.serial, ApprovalDecisionKind::AllowOnce)
            .await,
        Err(CodexError::ApprovalNotFoundOrResolved { .. })
    ));

    let notif = tokio::time::timeout(Duration::from_secs(5), client.next_notification())
        .await
        .expect("notification timeout")
        .expect("turn/completed notification");
    assert_eq!(notif.method, "turn/completed");
    assert_eq!(notif.params["approvedItem"], "item-99");

    let intr = client
        .turn_interrupt(&thread_id, &turn_id)
        .await
        .expect("turn/interrupt");
    assert_eq!(intr["interrupted"], true);

    client.shutdown().await;
}

#[cfg(unix)]
#[test]
fn a_codex_app_servers_builds_take_leases() {
    let serial = crate::test_support::env::env_serial();
    let (home, _env, bin) = crate::test_support::lease_links(&serial);
    let config = CodexLaunchConfig::default_for_repo(home.path());
    let command = CodexAppServerClient::launch_command(&config);
    let path = crate::test_support::command_path(&command).unwrap();
    assert_eq!(path[0], bin);
    // What it would have inherited is still there behind the links.
    assert!(path.len() > 1, "{path:?}");

    // A thread's launch names its own PATH; the links still come first.
    let mut config = config;
    config.env.push(("PATH".into(), "/own/bin".into()));
    let command = CodexAppServerClient::launch_command(&config);
    let path = crate::test_support::command_path(&command).unwrap();
    assert_eq!(path, [bin, "/own/bin".into()]);
}

#[test]
fn a_codex_over_ssh_gets_only_what_ssh_needs() {
    let mut config = CodexLaunchConfig::default_for_repo("/srv/app");
    config.env.push(("SECRET".into(), "x".into()));
    config.confine_ssh_env = true;
    let command = CodexAppServerClient::launch_command(&config);
    assert_eq!(command.get_current_dir(), None, "a folder of the host");
    for (name, value) in command.get_envs() {
        let kept = crate::runner::ssh::kept_env_names().any(|kept| name == kept);
        assert!(kept && value.is_some(), "{name:?} reaches ssh");
    }
}

#[test]
fn remote_config_reads_legacy_unversioned_and_refuses_future_version_and_oversized_and_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join(REMOTE_CONFIG_FILE);

    // Legacy unversioned file defaults to version 1.
    std::fs::write(
        &cfg_path,
        r#"{"tier":"free","remote_control_enabled":false}"#,
    )
    .unwrap();
    let loaded = RemoteControlConfig::load_from_dir(dir.path()).unwrap();
    assert_eq!(loaded.version, REMOTE_CONFIG_SCHEMA_VERSION);
    assert_eq!(loaded.tier, Tier::Free);

    // Paid tiers are rejected in the local-only open-source build.
    std::fs::write(&cfg_path, r#"{"version":1,"tier":"pro"}"#).unwrap();
    assert!(
        RemoteControlConfig::load_from_dir(dir.path()).is_err(),
        "paid tier must not deserialize in local-only config"
    );

    // Future schema version 2 is refused with actionable error.
    std::fs::write(&cfg_path, r#"{"version":2,"tier":"free"}"#).unwrap();
    let err = RemoteControlConfig::load_from_dir(dir.path())
        .expect_err("future remote-control.json version must be refused");
    assert!(err.contains("newer than this build supports"), "{err}");

    // Oversized (> 1 MiB) is refused.
    let big = format!(
        r#"{{"version":1,"extra":"{}"}}"#,
        "a".repeat(1024 * 1024 + 64)
    );
    std::fs::write(&cfg_path, big).unwrap();
    let big_err = RemoteControlConfig::load_from_dir(dir.path())
        .expect_err("oversized remote-control.json must be refused");
    assert!(big_err.contains("exceeds"), "{big_err}");

    #[cfg(unix)]
    {
        let sym_dir = tempfile::tempdir().unwrap();
        let target = sym_dir.path().join("target.json");
        std::fs::write(&target, r#"{"version":1}"#).unwrap();
        std::os::unix::fs::symlink(&target, sym_dir.path().join(REMOTE_CONFIG_FILE)).unwrap();
        let sym_err = RemoteControlConfig::load_from_dir(sym_dir.path())
            .expect_err("symlinked remote-control.json must be refused");
        assert!(sym_err.contains("symlink"), "{sym_err}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn codex_app_server_turn_steer_sends_expected_turn_id_and_rejects_missing_turn() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let script_path = temp.path().join("mock-codex-steer.sh");
    let log_path = temp.path().join("steer.jsonl");
    let script = format!(
        r#"#!/bin/sh
LOG="{}"
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":1,"result":{{"serverInfo":{{"name":"mock-codex"}}}}}}\n'
      ;;
    *'"method":"thread/start"'*)
      printf '{{"jsonrpc":"2.0","id":2,"result":{{"threadId":"thr-steer-1"}}}}\n'
      ;;
    *'"method":"turn/start"'*)
      printf '{{"jsonrpc":"2.0","id":3,"result":{{"turnId":"turn-steer-1"}}}}\n'
      ;;
    *'"method":"turn/steer"'*)
      printf '%s\n' "$line" >> "$LOG"
      case "$line" in
        *'"expectedTurnId":"turn-steer-1"'*)
          printf '{{"jsonrpc":"2.0","id":4,"result":{{"steered":true}}}}\n'
          ;;
        *)
          printf '{{"jsonrpc":"2.0","id":5,"error":{{"code":-32000,"message":"no active turn matching expectedTurnId"}}}}\n'
          ;;
      esac
      ;;
  esac
done
"#,
        log_path.display()
    );
    std::fs::write(&script_path, script).unwrap();
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let cfg = CodexLaunchConfig {
        program: script_path,
        args: vec![],
        cwd: temp.path().to_path_buf(),
        approval_policy: CodexApprovalPolicy::OnRequest,
        sandbox_mode: CodexSandboxMode::WorkspaceWrite,
        rpc_timeout: Duration::from_secs(5),
        ..CodexLaunchConfig::default_for_repo(temp.path())
    };

    let client = CodexAppServerClient::spawn(cfg).expect("spawn mock codex app-server");
    client.initialize().await.expect("initialize");
    let thread_id = client.thread_start().await.expect("thread/start");
    let turn_id = client
        .turn_start(&thread_id, "Initial prompt", None)
        .await
        .expect("turn/start");

    // Empty expectedTurnId is rejected locally with a clear error.
    let empty_err = client
        .turn_steer(&thread_id, "", "Redirect")
        .await
        .expect_err("empty expectedTurnId must fail");
    assert!(
        empty_err.to_string().contains("active turnId"),
        "{empty_err}"
    );

    // Matching expectedTurnId succeeds and sends threadId, expectedTurnId, and input.
    let res = client
        .turn_steer(&thread_id, &turn_id, "Use bun instead")
        .await
        .expect("turn/steer succeeds");
    assert_eq!(res["steered"], true);

    // Stale expectedTurnId returns an RPC error cleanly.
    let stale_err = client
        .turn_steer(&thread_id, "turn-stale", "Too late")
        .await
        .expect_err("stale expectedTurnId must fail");
    assert!(
        matches!(stale_err, CodexError::RpcError { .. }),
        "{stale_err:?}"
    );

    let logged = std::fs::read_to_string(&log_path).expect("steer log written");
    let first: serde_json::Value = serde_json::from_str(logged.lines().next().unwrap()).unwrap();
    assert_eq!(first["method"], "turn/steer");
    assert_eq!(first["params"]["threadId"], "thr-steer-1");
    assert_eq!(first["params"]["expectedTurnId"], "turn-steer-1");
    assert_eq!(
        first["params"]["input"],
        json!([{ "type": "text", "text": "Use bun instead" }])
    );

    client.shutdown().await;
}
