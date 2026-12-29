// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration tests verifying Mavi SSH unification onto
//! `runner::ssh::SshEnv`: ControlMaster multiplexing across probe / list / read /
//! diff, and remote path containment. Starting agents there is tested in
//! `ssh_launch_tests`, and the choice of the host in `runner::runner_tests`.

use super::*;
use crate::runner::ssh::SshEnv;
use std::os::unix::fs::PermissionsExt as _;

fn write_executable(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn mavi_ssh_has_zero_duplicated_ssh_option_lists() {
    // What runs: not the module's notes, nor the tests of the options.
    let (src, _) = include_str!("ssh.rs").split_once("\nmod tests {").unwrap();
    let src: String = src
        .lines()
        .filter(|line| !line.starts_with("//!"))
        .collect();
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

    // Put fake claude and codex binaries on PATH via a fake bin dir
    let bin_dir = root.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    for tool in ["claude", "codex"] {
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

    // 1. Probe for Claude and Codex
    for backend in [MaviBackend::Claude, MaviBackend::Codex] {
        let agent = ssh::AgentProgram::of(backend, None).unwrap();
        let probe = ssh::probe_in_env(&env, "devbox", &repo_str, &agent);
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

    // A thread in a folder of the repository: its agent works from that folder,
    // so files are named from there, and nothing above it is listed or read.
    let src = repo.join("src").to_string_lossy().into_owned();
    let listed = ssh::list_remote_files_in_env(&env, "devbox", &src).unwrap();
    assert_eq!(listed.files, ["main.rs"]);
    let main = repo.join("src/main.rs");
    for path in ["main.rs", main.to_str().unwrap()] {
        let read = ssh::read_remote_file_in_env(&env, "devbox", &src, path).unwrap();
        assert!(read.content.contains("hello remote"), "{read:?}");
    }
    let above = repo.join("notes.txt");
    for path in ["notes.txt", "src/main.rs", above.to_str().unwrap()] {
        assert!(
            ssh::read_remote_file_in_env(&env, "devbox", &src, path).is_err(),
            "{path}"
        );
    }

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
