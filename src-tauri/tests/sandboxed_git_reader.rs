//! End-to-end and adversarial tests for the zero-trust sandboxed Git reader.
//!
//! Verifies that `waylode_collision_risk`, `waylode_merge_conflicts`, and
//! `waylode_worktree_radar` succeed with zero trust grants on CI-style
//! checkouts containing `http.*.extraheader`, executable `.git/hooks/*`,
//! `core.hooksPath`, `.gitmodules`, and `config.worktree`, that malicious Git
//! config execution vectors (`core.hooksPath`, `core.fsmonitor`,
//! `diff.external`, `diff.*.textconv`) never execute, that nothing is written
//! under `.git/gitpulse/`, and that write tools like `waylode_worktree_claim`
//! remain strictly trust-gated.

#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use waylode_lib::procguard::LockedSpawn;

fn mcp(args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_waylode-mcp"));
    command.args(args).stdin(Stdio::null());
    let log_dir = tempfile::tempdir().unwrap();
    command.env(waylode_lib::logging::LOG_DIR_ENV, log_dir.path());
    for name in waylode_lib::agent_env::AGENT_MARKERS {
        command.env_remove(name);
    }
    command.output_locked().unwrap()
}

fn git_ok(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output_locked()
        .expect("git spawn");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn make_executable(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(path, perms).unwrap();
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

/// Creates a two-worktree untrusted repository with CI-style config and
/// adversarial execution vectors pointing to `marker_dir`.
fn setup_ci_and_adversarial_repo() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("repo");
    let wt_b = root.path().join("wt-b");
    let marker_dir = root.path().join("markers");
    let hooks_dir = root.path().join("custom-hooks");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&marker_dir).unwrap();
    fs::create_dir_all(&hooks_dir).unwrap();

    git_ok(&repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join("shared.txt"), "line 1\nline 2\n").unwrap();
    fs::write(repo.join(".gitattributes"), "*.txt diff=evil\n").unwrap();
    fs::write(
        repo.join(".gitmodules"),
        "[submodule \"deps/sub\"]\n\tpath = deps/sub\n\turl = https://example.com/sub.git\n",
    )
    .unwrap();
    git_ok(
        &repo,
        &["add", "shared.txt", ".gitattributes", ".gitmodules"],
    );
    git_ok(&repo, &["commit", "-q", "-m", "initial"]);

    // Create a linked worktree on a diverging branch that conflicts on shared.txt.
    git_ok(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "branch-b",
            wt_b.to_str().unwrap(),
        ],
    );
    fs::write(repo.join("shared.txt"), "main change\nline 2\n").unwrap();
    git_ok(&repo, &["add", "shared.txt"]);
    git_ok(&repo, &["commit", "-q", "-m", "main edit"]);

    fs::write(wt_b.join("shared.txt"), "branch-b change\nline 2\n").unwrap();
    git_ok(&wt_b, &["add", "shared.txt"]);
    git_ok(&wt_b, &["commit", "-q", "-m", "branch-b edit"]);

    // Dirty an overlapping file in both worktrees for collision_risk detection.
    fs::write(repo.join("dirty.txt"), "from main\n").unwrap();
    fs::write(wt_b.join("dirty.txt"), "from branch-b\n").unwrap();

    // Executable .git/hooks/* scripts that create marker files if invoked.
    let dot_hooks = repo.join(".git/hooks");
    fs::create_dir_all(&dot_hooks).unwrap();
    for hook in [
        "pre-commit",
        "post-checkout",
        "post-merge",
        "fsmonitor-watchman",
    ] {
        let script = dot_hooks.join(hook);
        fs::write(
            &script,
            format!(
                "#!/bin/sh\ntouch '{}'\n",
                marker_dir.join(format!("dothook-{hook}")).display()
            ),
        )
        .unwrap();
        make_executable(&script);
    }

    // Custom core.hooksPath scripts that create marker files if invoked.
    for hook in ["pre-commit", "post-checkout", "post-merge"] {
        let script = hooks_dir.join(hook);
        fs::write(
            &script,
            format!(
                "#!/bin/sh\ntouch '{}'\n",
                marker_dir.join(format!("customhook-{hook}")).display()
            ),
        )
        .unwrap();
        make_executable(&script);
    }

    // Add config.worktree so inert::assess rejects the repo.
    fs::write(
        repo.join(".git/config.worktree"),
        "[core]\n\tsparseCheckout = false\n",
    )
    .unwrap();

    // Append CI extraheader + adversarial hooksPath, fsmonitor, diff.external, and textconv.
    let mut cfg = fs::OpenOptions::new()
        .append(true)
        .open(repo.join(".git/config"))
        .unwrap();
    writeln!(
        cfg,
        "\n[http \"https://github.com/\"]\n\
         \textraheader = AUTHORIZATION: basic ZHVtbXk=\n\
         [core]\n\
         \thooksPath = {}\n\
         \tfsmonitor = touch '{}'\n\
         [diff]\n\
         \texternal = touch '{}'\n\
         [diff \"evil\"]\n\
         \ttextconv = touch '{}'\n",
        hooks_dir.display(),
        marker_dir.join("fsmonitor").display(),
        marker_dir.join("extdiff").display(),
        marker_dir.join("textconv").display(),
    )
    .unwrap();

    (root, repo, wt_b, marker_dir)
}

#[test]
fn sandboxed_collision_tools_succeed_on_untrusted_ci_repo_without_executing_adversarial_config() {
    let (_root, repo, _wt_b, marker_dir) = setup_ci_and_adversarial_repo();
    let repo_arg = format!("repo_path={}", repo.display());

    // 1. waylode_collision_risk succeeds with zero trust setup and detects the overlapping dirty file.
    let collision = mcp(&["call", "waylode_collision_risk", &repo_arg]);
    let collision_stdout = String::from_utf8_lossy(&collision.stdout);
    let collision_stderr = String::from_utf8_lossy(&collision.stderr);
    assert_eq!(
        collision.status.code(),
        Some(0),
        "waylode_collision_risk failed: stdout={collision_stdout}\nstderr={collision_stderr}"
    );
    let collision_json: serde_json::Value = serde_json::from_str(&collision_stdout).unwrap();
    assert_eq!(collision_json["ok"], true, "{collision_json}");
    assert!(
        collision_stdout.contains("dirty.txt"),
        "expected dirty.txt overlap in {collision_stdout}"
    );

    // 2. waylode_merge_conflicts succeeds with zero trust setup and detects the shared.txt conflict.
    let merge = mcp(&["call", "waylode_merge_conflicts", &repo_arg]);
    let merge_stdout = String::from_utf8_lossy(&merge.stdout);
    let merge_stderr = String::from_utf8_lossy(&merge.stderr);
    assert_eq!(
        merge.status.code(),
        Some(0),
        "waylode_merge_conflicts failed: stdout={merge_stdout}\nstderr={merge_stderr}"
    );
    let merge_json: serde_json::Value = serde_json::from_str(&merge_stdout).unwrap();
    assert_eq!(merge_json["ok"], true, "{merge_json}");
    assert_eq!(merge_json["conflict"], 1, "{merge_json}");

    // 3. waylode_worktree_radar succeeds with zero trust setup and reports the ODB conflict.
    let radar = mcp(&["call", "waylode_worktree_radar", &repo_arg]);
    let radar_stdout = String::from_utf8_lossy(&radar.stdout);
    let radar_stderr = String::from_utf8_lossy(&radar.stderr);
    assert_eq!(
        radar.status.code(),
        Some(0),
        "waylode_worktree_radar failed: stdout={radar_stdout}\nstderr={radar_stderr}"
    );
    let radar_json: serde_json::Value = serde_json::from_str(&radar_stdout).unwrap();
    assert_eq!(radar_json["ok"], true, "{radar_json}");
    assert!(
        radar_json["odb_merge_conflicts"]
            .as_array()
            .is_some_and(|arr| !arr.is_empty()),
        "expected odb_merge_conflicts in {radar_json}"
    );

    // 4. Verify NO adversarial hook, fsmonitor, diff.external, or textconv ran.
    let markers: Vec<String> = fs::read_dir(&marker_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        markers.is_empty(),
        "adversarial Git config executed during sandboxed scans! markers={markers:?}"
    );

    // 5. Verify NO files were written under .git/gitpulse/.
    assert!(
        !repo.join(".git/gitpulse").exists(),
        "sandboxed read wrote to .git/gitpulse/"
    );

    // 6. Verify write tools like waylode_worktree_claim still require explicit user trust.
    let claim = mcp(&[
        "call",
        "waylode_worktree_claim",
        "--write",
        &repo_arg,
        "agent_id=agent-1",
        "branch=main",
    ]);
    let claim_combined = format!(
        "{}{}",
        String::from_utf8_lossy(&claim.stdout),
        String::from_utf8_lossy(&claim.stderr)
    );
    assert_ne!(
        claim.status.code(),
        Some(0),
        "waylode_worktree_claim must refuse untrusted repo: {claim_combined}"
    );
    assert!(
        claim_combined.contains("REPOSITORY_TRUST_REQUIRED"),
        "expected REPOSITORY_TRUST_REQUIRED for waylode_worktree_claim, got: {claim_combined}"
    );
    assert!(
        !repo.join(".git/gitpulse").exists(),
        "refused write tool must not create .git/gitpulse/"
    );
}
