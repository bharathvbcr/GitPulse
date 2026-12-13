use std::path::Path;
use std::process::Command;

fn run_git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn profile_env(home: &Path) -> Vec<(&'static str, std::ffi::OsString)> {
    let xdg_config = home.join(".config");
    let xdg_data = home.join(".local/share");
    let xdg_cache = home.join(".cache");
    std::fs::create_dir_all(&xdg_config).unwrap();
    std::fs::create_dir_all(&xdg_data).unwrap();
    std::fs::create_dir_all(&xdg_cache).unwrap();
    vec![
        ("HOME", home.as_os_str().to_os_string()),
        ("USERPROFILE", home.as_os_str().to_os_string()),
        ("XDG_CONFIG_HOME", xdg_config.into_os_string()),
        ("XDG_DATA_HOME", xdg_data.into_os_string()),
        ("XDG_CACHE_HOME", xdg_cache.into_os_string()),
    ]
}

fn approve_in_isolated_home(repo: &Path, home: &Path) {
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "approve_cross_process_fixture_helper",
            "--ignored",
        ])
        .envs(profile_env(home))
        .env("GITPULSE_CROSS_PROC_GRANT_REPO", repo)
        .status()
        .expect("spawn trust helper");
    assert!(status.success(), "isolated trust grant failed");
}

#[test]
#[ignore = "subprocess helper invoked by approve_in_isolated_home"]
fn approve_cross_process_fixture_helper() {
    let repo = std::env::var("GITPULSE_CROSS_PROC_GRANT_REPO").expect("fixture repo");
    let view = waylode_lib::repository_trust::inspect(&repo).expect("inspect trust");
    waylode_lib::repository_trust::grant(&repo, &view.identity, true)
        .expect("grant persisted trust");
}

#[test]
fn two_os_processes_land_batch_via_shared_sqlite_wal_queue() {
    let home_dir = tempfile::tempdir().expect("home tempdir");
    let repo_dir = tempfile::tempdir().expect("repo tempdir");
    let repo = repo_dir.path();

    run_git(repo, &["init", "-q", "-b", "main"]);
    run_git(repo, &["config", "user.name", "CrossProc Tester"]);
    run_git(repo, &["config", "user.email", "crossproc@example.test"]);
    std::fs::write(repo.join("base.txt"), "base\n").unwrap();
    run_git(repo, &["add", "base.txt"]);
    run_git(repo, &["commit", "-q", "-m", "base"]);
    let base_oid = run_git(repo, &["rev-parse", "HEAD"]);

    // Create two independent branches that can cleanly land onto main.
    run_git(repo, &["checkout", "-q", "-b", "proc/alpha", &base_oid]);
    std::fs::write(repo.join("alpha.txt"), "alpha\n").unwrap();
    run_git(repo, &["add", "alpha.txt"]);
    run_git(repo, &["commit", "-q", "-m", "alpha"]);

    run_git(repo, &["checkout", "-q", "-b", "proc/beta", &base_oid]);
    std::fs::write(repo.join("beta.txt"), "beta\n").unwrap();
    run_git(repo, &["add", "beta.txt"]);
    run_git(repo, &["commit", "-q", "-m", "beta"]);

    run_git(repo, &["checkout", "-q", "main"]);

    let repo_str = repo.to_str().unwrap().to_string();
    approve_in_isolated_home(repo, home_dir.path());

    let bin = env!("CARGO_BIN_EXE_waylode-worktree");
    let envs = profile_env(home_dir.path());

    let child_a = Command::new(bin)
        .envs(envs.iter().map(|(k, v)| (*k, v)))
        .args([
            "land-batch",
            "--repo",
            &repo_str,
            "--branch",
            "proc/alpha",
            "--target",
            "main",
            "--squash",
            "--json",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn process A");

    let child_b = Command::new(bin)
        .envs(envs.iter().map(|(k, v)| (*k, v)))
        .args([
            "land-batch",
            "--repo",
            &repo_str,
            "--branch",
            "proc/beta",
            "--target",
            "main",
            "--squash",
            "--json",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn process B");

    let out_a = child_a.wait_with_output().expect("wait process A");
    let out_b = child_b.wait_with_output().expect("wait process B");

    assert!(
        out_a.status.success(),
        "process A failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out_a.stdout),
        String::from_utf8_lossy(&out_a.stderr)
    );
    assert!(
        out_b.status.success(),
        "process B failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out_b.stdout),
        String::from_utf8_lossy(&out_b.stderr)
    );

    let json_a: serde_json::Value =
        serde_json::from_slice(&out_a.stdout).expect("parse process A JSON");
    let json_b: serde_json::Value =
        serde_json::from_slice(&out_b.stdout).expect("parse process B JSON");
    assert_eq!(json_a["ok"], serde_json::json!(true), "json_a={json_a:#}");
    assert_eq!(json_b["ok"], serde_json::json!(true), "json_b={json_b:#}");

    // Both branches landed onto main cleanly without race loss.
    assert_eq!(run_git(repo, &["show", "main:alpha.txt"]), "alpha");
    assert_eq!(run_git(repo, &["show", "main:beta.txt"]), "beta");

    // Durable SQLite WAL database was created under <common>/gitpulse/land_queue.sqlite.
    let db_path = repo.join(".git/gitpulse/land_queue.sqlite");
    assert!(
        db_path.is_file(),
        "expected durable queue DB at {}",
        db_path.display()
    );

    // queue-status reports the durable queue state cleanly.
    let status_out = Command::new(bin)
        .envs(envs.iter().map(|(k, v)| (*k, v)))
        .args([
            "queue-status",
            "--repo",
            &repo_str,
            "--branch",
            "main",
            "--json",
        ])
        .output()
        .expect("run queue-status");
    assert!(
        status_out.status.success(),
        "queue-status failed: {}",
        String::from_utf8_lossy(&status_out.stderr)
    );
    let status_json: serde_json::Value =
        serde_json::from_slice(&status_out.stdout).expect("parse queue-status JSON");
    assert_eq!(status_json["ok"], serde_json::json!(true));
    assert_eq!(status_json["status"]["db_exists"], serde_json::json!(true));
}
