// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration tests verifying Mavi SSH unification onto `RunnerService` and
//! `runner::ssh::SshEnv`: host-key pinning, ControlMaster multiplexing across
//! probe / list / read / diff, remote path containment, and multi-backend
//! (Claude / Codex / ACP / Manvi) SSH launch + unattended-mode refusal.

use super::*;
use crate::runner::service::RunnerService;
use crate::runner::ssh::SshEnv;
use std::os::unix::fs::PermissionsExt as _;

fn write_executable(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn mavi_ssh_has_zero_duplicated_ssh_option_lists() {
    let src = include_str!("ssh.rs");
    assert!(
        !src.contains("const SSH_OPTIONS"),
        "mavi/ssh.rs must not duplicate SSH_OPTIONS; use runner::ssh::SshEnv"
    );
    assert!(
        !src.contains("StrictHostKeyChecking=yes"),
        "mavi/ssh.rs must delegate SSH security flags to runner::ssh::SshEnv"
    );
}

#[test]
fn mavi_target_ssh_backward_compat_deserialization() {
    let legacy: MaviTarget = serde_json::from_value(serde_json::json!({
        "kind": "ssh",
        "host": "devbox",
        "dir": "/srv/app"
    }))
    .expect("legacy SSH target without runner_id deserializes");
    assert_eq!(
        legacy,
        MaviTarget::Ssh {
            host: "devbox".into(),
            dir: "/srv/app".into(),
            runner_id: None,
        }
    );

    let linked: MaviTarget = serde_json::from_value(serde_json::json!({
        "kind": "ssh",
        "host": "devbox",
        "dir": "/srv/app",
        "runner_id": "runner-123"
    }))
    .expect("SSH target with runner_id deserializes");
    assert_eq!(
        linked,
        MaviTarget::Ssh {
            host: "devbox".into(),
            dir: "/srv/app".into(),
            runner_id: Some("runner-123".into()),
        }
    );
}

#[test]
fn runner_service_pins_host_key_and_resolves_ssh_env_for_mavi() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let fake_ssh = root.join("fake-ssh");
    let fake_keyscan = root.join("fake-ssh-keyscan");
    write_executable(&fake_ssh, "#!/bin/sh\nexit 0\n");
    write_executable(
        &fake_keyscan,
        "#!/bin/sh\nprintf 'devbox ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKeyForMaviUnify\\n'\n",
    );

    let svc = RunnerService::for_test(root.join("runners"), fake_ssh.clone());
    let summary = svc
        .add_with_pins(
            "devbox",
            Some("Dev Box"),
            crate::runner::service::AddPins {
                host_public_key: Some("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKeyForMaviUnify"),
                host_ca_line: None,
            },
        )
        .expect("add_with_pins succeeds");
    assert_eq!(summary.alias, "devbox");

    // Resolve explicitly by runner_id
    let (env_by_id, resolved_id) = svc
        .ssh_env_for_mavi(Some(&summary.id), "devbox")
        .expect("ssh_env_for_mavi by runner_id");
    assert_eq!(resolved_id.as_deref(), Some(summary.id.as_str()));
    assert_eq!(env_by_id.ssh, fake_ssh);
    assert!(env_by_id.known_hosts_file.is_some());
    assert!(env_by_id.control_dir.is_some());

    // Backward-compatible auto-match by host alias when runner_id is None
    let (env_by_alias, matched_id) = svc
        .ssh_env_for_mavi(None, "devbox")
        .expect("ssh_env_for_mavi auto-match by alias");
    assert_eq!(matched_id.as_deref(), Some(summary.id.as_str()));
    assert_eq!(env_by_alias.known_hosts_file, env_by_id.known_hosts_file);
    assert_eq!(env_by_alias.control_dir, env_by_id.control_dir);

    // Batch argv uses ControlMaster=auto; stream argv uses ControlMaster=no
    let batch = ssh::batch_ssh_args(&env_by_id, "devbox", "true").unwrap();
    assert!(batch.iter().any(|a| a == "ControlMaster=auto"), "{batch:?}");
    assert!(
        batch.iter().any(|a| a == "StrictHostKeyChecking=yes"),
        "{batch:?}"
    );
    assert!(
        batch.iter().any(|a| a.starts_with("UserKnownHostsFile=")),
        "{batch:?}"
    );

    let stream = ssh::stream_ssh_args(&env_by_id, "devbox", "true").unwrap();
    assert!(stream.iter().any(|a| a == "ControlMaster=no"), "{stream:?}");
    assert!(
        stream.iter().any(|a| a == "StrictHostKeyChecking=yes"),
        "{stream:?}"
    );
}

#[test]
fn multiplexed_probe_list_read_and_diff_reuse_control_socket_and_enforce_containment() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let repo = root.join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    crate::test_support::git_in(&repo, &["init", "-q"]);
    crate::test_support::git_in(&repo, &["config", "user.email", "test@example.com"]);
    crate::test_support::git_in(&repo, &["config", "user.name", "Test"]);
    std::fs::write(
        repo.join("src/main.rs"),
        "fn main() {\n    println!(\"hi\");\n}\n",
    )
    .unwrap();
    crate::test_support::git_in(&repo, &["add", "src/main.rs"]);
    crate::test_support::git_in(&repo, &["commit", "-q", "-m", "init"]);
    // Modify tracked file and add an untracked file
    std::fs::write(
        repo.join("src/main.rs"),
        "fn main() {\n    println!(\"hello remote\");\n}\n",
    )
    .unwrap();
    std::fs::write(repo.join("notes.txt"), "untracked note\n").unwrap();
    // Secret file outside the repository
    let outside = root.join("secret.txt");
    std::fs::write(&outside, "TOP_SECRET_VALUE\n").unwrap();
    std::os::unix::fs::symlink(&outside, repo.join("escape_link.txt")).unwrap();

    // Put fake claude / codex / manvi binaries on PATH via a fake bin dir
    let bin_dir = root.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    for tool in ["claude", "codex", "manvi"] {
        write_executable(&bin_dir.join(tool), "#!/bin/sh\necho '1.0.0'\n");
    }

    let log_file = root.join("ssh-calls.log");
    let fake_ssh = root.join("fake-ssh");
    let script = format!(
        r#"#!/bin/sh
printf '%s\t' "$@" >> '{}'
printf '\n' >> '{}'
PATH="{}:$PATH"
export PATH
for last; do :; done
exec sh -c "$last"
"#,
        log_file.display(),
        log_file.display(),
        bin_dir.display(),
    );
    write_executable(&fake_ssh, &script);

    let control_dir = root.join("ctl");
    std::fs::create_dir_all(&control_dir).unwrap();
    let env = SshEnv {
        ssh: fake_ssh,
        config_file: None,
        known_hosts_file: None,
        control_dir: Some(control_dir.clone()),
    };
    let repo_str = repo.to_string_lossy().into_owned();

    // 1. Probe for Claude, Codex, and Manvi
    for backend in [MaviBackend::Claude, MaviBackend::Codex, MaviBackend::Manvi] {
        let probe = ssh::probe_in_env(&env, "devbox", &repo_str, Some(backend));
        assert_eq!(
            probe.kind,
            ssh::MaviProbeKind::Ok,
            "probe failed for {backend:?}: {}",
            probe.message
        );
    }

    // 2. List remote files
    let listed = ssh::list_remote_files_in_env(&env, "devbox", &repo_str).unwrap();
    assert!(
        listed.files.contains(&"src/main.rs".to_string()),
        "{listed:?}"
    );
    assert!(
        listed.files.contains(&"notes.txt".to_string()),
        "{listed:?}"
    );
    assert!(!listed.truncated);

    // 3. Read remote file inside repo
    let preview = ssh::read_remote_file_in_env(&env, "devbox", &repo_str, "src/main.rs").unwrap();
    assert!(preview.content.contains("hello remote"), "{preview:?}");
    assert!(!preview.truncated);

    // 4. Reject traversal, outside absolute path, and escaping symlink
    assert!(ssh::read_remote_file_in_env(&env, "devbox", &repo_str, "../secret.txt").is_err());
    assert!(
        ssh::read_remote_file_in_env(&env, "devbox", &repo_str, &outside.to_string_lossy())
            .is_err()
    );
    let sym_res = ssh::read_remote_file_in_env(&env, "devbox", &repo_str, "escape_link.txt");
    assert!(
        sym_res.is_err(),
        "symlink escaping repo top-level must be refused: {sym_res:?}"
    );

    // 5. Diff inside repo over same SshEnv
    let (ok, bytes, _) = ssh::run_remote_in_env(
        &env,
        "devbox",
        &ssh::remote_diff_command(&repo_str, "src/main.rs"),
        Duration::from_secs(15),
        worktree::MAX_DIFF_BYTES,
    )
    .unwrap();
    assert!(ok);
    let patch = String::from_utf8_lossy(&bytes);
    assert!(patch.contains("hello remote"), "{patch}");

    // 6. Verify all invocations reused the exact same ControlPath under control_dir
    let log = std::fs::read_to_string(&log_file).unwrap();
    let control_paths: Vec<String> = log
        .lines()
        .filter_map(|line| {
            line.split('\t')
                .find(|arg| arg.starts_with("ControlPath="))
                .map(str::to_owned)
        })
        .collect();
    assert!(
        control_paths.len() >= 6,
        "expected >=6 multiplexed ssh calls, got {}",
        control_paths.len()
    );
    let first = &control_paths[0];
    assert!(
        first.contains(&control_dir.to_string_lossy().into_owned()),
        "ControlPath must live in control_dir: {first}"
    );
    assert!(
        control_paths.iter().all(|p| p == first),
        "all multiplexed ssh calls must share one ControlPath: {control_paths:?}"
    );
}

#[test]
fn remote_codex_acp_and_manvi_refuse_unattended_modes_and_launch_over_ssh_env() {
    let serial = crate::test_support::env::env_serial();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let tools_file = root.join("tools.json");
    std::fs::write(
        &tools_file,
        serde_json::json!({
            "version": 1,
            "customLaunchers": [{
                "id": "remote-acp",
                "name": "Remote ACP",
                "mode": "acp",
                "binary": "my-acp-agent",
                "args": ["--stdio"]
            }]
        })
        .to_string(),
    )
    .unwrap();
    let _env = crate::test_support::env::bind_env(&serial)
        .set(crate::tool_config::TOOL_CONFIG_ENV, &tools_file)
        .set("WAYLODE_CONFIG_DIR", root.join("config"))
        .invalidating(crate::tool_config::invalidate_cache);

    let state = MaviState::default();
    let emit: session::Emit = Arc::new(|_, _| {});

    // Unattended modes must be refused for every backend over SSH.
    for backend in [
        MaviBackend::Claude,
        MaviBackend::Codex,
        MaviBackend::Acp,
        MaviBackend::Manvi,
    ] {
        for mode in ["bypass", "preapproved", "auto_review"] {
            let mut req = StartRequest {
                repo_path: None,
                host: Some("devbox".into()),
                dir: Some("/srv/app".into()),
                runner_id: None,
                signin_account: None,
                mode: mode.into(),
                acknowledged: mode == "bypass",
                model: None,
                effort: None,
                resume: None,
                thread_key: None,
                backend,
                launcher_id: (backend == MaviBackend::Acp).then(|| "remote-acp".into()),
                worktree_edits: false,
                one_of_many: false,
                parent_key: None,
            };
            let err = state
                .start_with_options(req.clone(), emit.clone(), None, None)
                .expect_err("unattended mode must be refused on SSH");
            assert_eq!(err.message(), SSH_UNGATED_REFUSAL, "{backend:?} {mode}");
            req.mode = "ask".into();
        }
    }

    // Launching Manvi over SSH with a fake ssh binary records SshEnv stream args and remote `manvi`.
    let argv_file = root.join("manvi-ssh-argv.txt");
    let fake_ssh = root.join("fake-ssh-manvi");
    write_executable(
        &fake_ssh,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{0}.part'\nmv '{0}.part' '{0}'\nsleep 15\n",
            argv_file.display()
        ),
    );
    let manvi_req = StartRequest {
        repo_path: None,
        host: Some("devbox".into()),
        dir: Some("/srv/app".into()),
        runner_id: None,
        signin_account: None,
        mode: "ask".into(),
        acknowledged: false,
        model: None,
        effort: None,
        resume: None,
        thread_key: None,
        backend: MaviBackend::Manvi,
        launcher_id: None,
        worktree_edits: false,
        one_of_many: false,
        parent_key: None,
    };
    let summary = state
        .start_with_options(
            manvi_req,
            emit,
            Some(fake_ssh.to_string_lossy().into_owned()),
            None,
        )
        .expect("Manvi SSH start succeeds");
    assert_eq!(summary.backend, MaviBackend::Manvi);
    assert!(crate::test_support::wait_until(
        Duration::from_secs(10),
        || { argv_file.exists() }
    ));
    state.stop_session(&summary.id);
    let captured = std::fs::read_to_string(&argv_file).unwrap();
    assert!(captured.contains("ControlMaster=no"), "{captured}");
    assert!(captured.contains("StrictHostKeyChecking=yes"), "{captured}");
    assert!(captured.contains("'manvi'"), "{captured}");
}
