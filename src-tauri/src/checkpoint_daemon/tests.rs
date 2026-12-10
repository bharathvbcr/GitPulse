//! Unit and integration tests for the standalone cross-platform checkpoint
//! daemon (`checkpoint_daemon`).
//!
//! All tests run headlessly with zero Tauri/GUI dependency and verify:
//! - End-to-end authenticated capture (`turn_start` / `turn_end`) and restore
//! - Auto-spawn via custom spawner (including bounded deadline)
//! - Global concurrency cap (`MAX_CHECKPOINT_HANDLERS = 2`) with busy refusal
//! - Per-worktree `CaptureGuard` coalescing
//! - Idle timeout clean exit and socket cleanup
//! - Single-owner PID/lockfile ownership (`exit_code::OCCUPIED`)
//! - Protocol version negotiation (older daemon retired & replaced; newer refused)
//! - Recovery after a stale socket file
//! - `turn_checkpoints.enabled = false` and untrusted repo enforcement
//! - Windows named pipe naming determinism and CLI argument parsing

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::client::{ping, record_turn_checkpoint_with_spawner, retire};
use super::protocol::{
    TurnCheckpointRequest, LOCK_FILE, MAX_CHECKPOINT_HANDLERS, PROTOCOL, SOCKET_FILE,
};
use super::server::{exit_code, spawn_in_process, ServeConfig};
use super::transport::windows_pipe_name;
use crate::engine::turn_checkpoint::{
    list_turn_checkpoints, restore_turn_checkpoint, CaptureGuard,
};
use crate::procguard::LockedSpawn;

fn git(dir: &Path, args: &[&str]) {
    let mut cmd = std::process::Command::new("git");
    crate::test_support::pin_git(&mut cmd);
    let out = cmd
        .args(args)
        .current_dir(dir)
        .output_locked()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn temp_repo(trusted: bool) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["config", "user.name", "t"]);
    git(&root, &["config", "user.email", "t@t"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    std::fs::write(root.join("a.txt"), "v1\n").unwrap();
    git(&root, &["add", "a.txt"]);
    git(&root, &["commit", "-q", "-m", "init"]);
    if trusted {
        crate::test_support::trust_repo(&root);
    }
    (dir, root)
}

fn write_tools_json(dir: &Path, enabled: bool) {
    std::fs::write(
        dir.join("tools.json"),
        format!(r#"{{"version":1,"turn_checkpoints":{{"enabled":{enabled}}}}}"#),
    )
    .unwrap();
}

fn req(root: &Path, event: &str) -> TurnCheckpointRequest {
    TurnCheckpointRequest {
        cwd: root.to_string_lossy().into_owned(),
        session_id: Some("daemon-test-sess".into()),
        event: event.into(),
        label: Some("test label".into()),
    }
}

#[test]
fn end_to_end_capture_list_and_restore_without_gui() {
    let profile = tempfile::tempdir().unwrap();
    write_tools_json(profile.path(), true);
    let _daemon = spawn_in_process(ServeConfig::new(profile.path().to_path_buf())).unwrap();

    let (_repo_dir, root) = temp_repo(true);
    std::fs::write(root.join("a.txt"), "v2\n").unwrap();

    let reply = record_turn_checkpoint_with_spawner(
        profile.path(),
        &req(&root, "turn_end"),
        Duration::from_secs(10),
        |_| Err("should not spawn when daemon is already running".into()),
    )
    .unwrap();
    assert_eq!(reply["outcome"], "captured", "{reply}");

    let listed = list_turn_checkpoints(root.to_str().unwrap(), 10).unwrap();
    assert_eq!(listed.entries.len(), 1);
    let cp_ref = listed.entries[0].ref_name.clone();

    // Mutate and commit, then restore the checkpoint captured by the daemon.
    std::fs::write(root.join("a.txt"), "v3\n").unwrap();
    git(&root, &["add", "a.txt"]);
    git(&root, &["commit", "-q", "-m", "advance"]);

    let restored = restore_turn_checkpoint(&root, &root, &cp_ref, false).unwrap();
    assert_eq!(restored.checkpoint_ref, cp_ref);
    assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "v2\n");
}

#[test]
fn client_auto_spawns_daemon_on_cold_start_inside_deadline() {
    let profile = tempfile::tempdir().unwrap();
    write_tools_json(profile.path(), true);
    let (_repo_dir, root) = temp_repo(true);
    std::fs::write(root.join("work.txt"), "hello\n").unwrap();

    let spawned_count = AtomicUsize::new(0);
    let holder = Mutex::new(None);
    let started = Instant::now();
    let reply = record_turn_checkpoint_with_spawner(
        profile.path(),
        &req(&root, "turn_start"),
        Duration::from_secs(5),
        |dir| {
            spawned_count.fetch_add(1, Ordering::SeqCst);
            let d = spawn_in_process(ServeConfig::new(dir.to_path_buf()))?;
            *holder.lock().unwrap() = Some(d);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(spawned_count.load(Ordering::SeqCst), 1);
    assert_eq!(reply["outcome"], "captured", "{reply}");
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn global_slot_cap_refuses_third_concurrent_capture_as_busy_and_recovers() {
    let profile = tempfile::tempdir().unwrap();
    let entered = Arc::new(AtomicUsize::new(0));
    let release = Arc::new((Mutex::new(false), Condvar::new()));

    let mut cfg = ServeConfig::new(profile.path().to_path_buf());
    {
        let entered = Arc::clone(&entered);
        let release = Arc::clone(&release);
        cfg.handler = Some(Arc::new(move |_dir, _req| {
            entered.fetch_add(1, Ordering::AcqRel);
            let (mu, cv) = &*release;
            let mut open = mu.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
            Ok(serde_json::json!({"outcome": "captured"}))
        }));
    }
    let _daemon = spawn_in_process(cfg).unwrap();

    let (_repo_dir, root) = temp_repo(true);
    let held: Vec<_> = (0..MAX_CHECKPOINT_HANDLERS)
        .map(|_| {
            let dir = profile.path().to_path_buf();
            let r = req(&root, "turn_start");
            std::thread::spawn(move || {
                record_turn_checkpoint_with_spawner(&dir, &r, Duration::from_secs(15), |_| {
                    Err("no spawn".into())
                })
            })
        })
        .collect();

    assert!(
        crate::test_support::env::wait_until(Duration::from_secs(5), || {
            entered.load(Ordering::Acquire) >= MAX_CHECKPOINT_HANDLERS
        }),
        "expected {MAX_CHECKPOINT_HANDLERS} concurrent handlers to enter"
    );

    // 3rd concurrent capture must be refused immediately as busy.
    let over = record_turn_checkpoint_with_spawner(
        profile.path(),
        &req(&root, "turn_end"),
        Duration::from_secs(3),
        |_| Err("no spawn".into()),
    )
    .expect_err("3rd concurrent capture must be refused");
    assert!(over.contains("busy"), "{over}");

    // Release the held slots.
    {
        let (mu, cv) = &*release;
        *mu.lock().unwrap() = true;
        cv.notify_all();
    }
    for worker in held {
        let reply = worker.join().unwrap().unwrap();
        assert_eq!(reply["outcome"], "captured");
    }

    // Subsequent capture succeeds once slots are freed.
    let after = record_turn_checkpoint_with_spawner(
        profile.path(),
        &req(&root, "turn_end"),
        Duration::from_secs(5),
        |_| Err("no spawn".into()),
    )
    .unwrap();
    assert_eq!(after["outcome"], "captured");
}

#[test]
fn idle_timeout_exits_cleanly_and_removes_socket() {
    let profile = tempfile::tempdir().unwrap();
    let mut cfg = ServeConfig::new(profile.path().to_path_buf());
    cfg.idle_exit = Duration::from_millis(150);
    let daemon = spawn_in_process(cfg).unwrap();

    // Confirm it is alive first.
    let hello = ping(profile.path(), Duration::from_secs(2)).unwrap();
    assert_eq!(hello.v, PROTOCOL);

    let code = daemon.wait();
    assert_eq!(code, exit_code::OK);
    #[cfg(unix)]
    assert!(
        !profile.path().join(SOCKET_FILE).exists(),
        "Unix socket should be removed on clean idle exit"
    );
}

#[test]
fn second_daemon_in_same_dir_exits_occupied() {
    let profile = tempfile::tempdir().unwrap();
    let _first = spawn_in_process(ServeConfig::new(profile.path().to_path_buf())).unwrap();

    // A second serve() call in the same directory must not steal the lock.
    let code = super::server::serve(ServeConfig::new(profile.path().to_path_buf()));
    assert_eq!(code, exit_code::OCCUPIED);
    assert!(profile.path().join(LOCK_FILE).exists());
}

#[test]
fn older_protocol_daemon_is_retired_and_replaced_cleanly() {
    let profile = tempfile::tempdir().unwrap();
    write_tools_json(profile.path(), true);
    let (_repo_dir, root) = temp_repo(true);
    std::fs::write(root.join("upgrade.txt"), "v1\n").unwrap();

    // Start an older (v0) daemon.
    let mut old_cfg = ServeConfig::new(profile.path().to_path_buf());
    old_cfg.protocol_version = 0;
    let old_daemon = spawn_in_process(old_cfg).unwrap();

    let new_holder = Mutex::new(None);
    let spawned_new = AtomicBool::new(false);
    let reply = record_turn_checkpoint_with_spawner(
        profile.path(),
        &req(&root, "turn_start"),
        Duration::from_secs(5),
        |dir| {
            spawned_new.store(true, Ordering::SeqCst);
            // Wait briefly for the old daemon to release the lockfile.
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                match spawn_in_process(ServeConfig::new(dir.to_path_buf())) {
                    Ok(d) => {
                        *new_holder.lock().unwrap() = Some(d);
                        return Ok(());
                    }
                    Err(e) if Instant::now() < deadline => {
                        let _ = e;
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(e) => return Err(e),
                }
            }
        },
    )
    .unwrap();

    assert!(spawned_new.load(Ordering::SeqCst));
    assert_eq!(reply["outcome"], "captured", "{reply}");
    assert_eq!(old_daemon.wait(), exit_code::OK);
    let hello = ping(profile.path(), Duration::from_secs(2)).unwrap();
    assert_eq!(hello.v, PROTOCOL);
}

#[test]
fn newer_protocol_daemon_is_refused_without_retiring_it() {
    let profile = tempfile::tempdir().unwrap();
    let (_repo_dir, root) = temp_repo(true);

    let mut future_cfg = ServeConfig::new(profile.path().to_path_buf());
    future_cfg.protocol_version = PROTOCOL + 1;
    let future_daemon = spawn_in_process(future_cfg).unwrap();

    let err = record_turn_checkpoint_with_spawner(
        profile.path(),
        &req(&root, "turn_start"),
        Duration::from_secs(2),
        |_| Err("must not spawn when daemon is newer".into()),
    )
    .unwrap_err();
    assert!(err.contains("newer protocol"), "{err}");

    // The newer daemon must still be alive.
    let hello = ping(profile.path(), Duration::from_secs(2)).unwrap();
    assert_eq!(hello.v, PROTOCOL + 1);
    assert_eq!(future_daemon.shutdown(), exit_code::OK);
}

#[test]
fn untrusted_repo_and_disabled_setting_are_enforced_by_daemon() {
    let profile = tempfile::tempdir().unwrap();
    let _daemon = spawn_in_process(ServeConfig::new(profile.path().to_path_buf())).unwrap();

    // 1. Setting disabled -> skipped, no ref written.
    write_tools_json(profile.path(), false);
    let (_trusted_dir, trusted_root) = temp_repo(true);
    let reply = record_turn_checkpoint_with_spawner(
        profile.path(),
        &req(&trusted_root, "turn_start"),
        Duration::from_secs(5),
        |_| Err("no spawn".into()),
    )
    .unwrap();
    assert_eq!(reply["outcome"], "skipped", "{reply}");

    // 2. Setting enabled, untrusted repo -> skipped by daemon with no ref written.
    write_tools_json(profile.path(), true);
    let (_untrusted_dir, untrusted_root) = temp_repo(false);
    let reply = record_turn_checkpoint_with_spawner(
        profile.path(),
        &req(&untrusted_root, "turn_start"),
        Duration::from_secs(5),
        |_| Err("no spawn".into()),
    )
    .unwrap();
    assert_eq!(reply["outcome"], "skipped", "{reply}");
    assert!(
        reply["reason"]
            .as_str()
            .unwrap_or("")
            .to_ascii_lowercase()
            .contains("trust"),
        "expected repository trust reason, got: {reply}"
    );
    // Trust the repo only AFTER the skipped attempt so we can inspect its refs
    // via `list_turn_checkpoints` and confirm nothing was written.
    crate::test_support::trust_repo(&untrusted_root);
    let listed = list_turn_checkpoints(untrusted_root.to_str().unwrap(), 10).unwrap();
    assert!(listed.entries.is_empty());
}

#[test]
fn per_worktree_capture_guard_coalesces_through_daemon() {
    let profile = tempfile::tempdir().unwrap();
    write_tools_json(profile.path(), true);
    let _daemon = spawn_in_process(ServeConfig::new(profile.path().to_path_buf())).unwrap();

    let (_repo_dir, root) = temp_repo(true);
    let _guard = CaptureGuard::try_acquire(&root).unwrap();
    let reply = record_turn_checkpoint_with_spawner(
        profile.path(),
        &req(&root, "turn_end"),
        Duration::from_secs(5),
        |_| Err("no spawn".into()),
    )
    .unwrap();
    assert_eq!(reply["outcome"], "coalesced", "{reply}");
}

#[test]
fn retire_shuts_down_running_daemon_cleanly() {
    let profile = tempfile::tempdir().unwrap();
    let daemon = spawn_in_process(ServeConfig::new(profile.path().to_path_buf())).unwrap();
    retire(profile.path(), Duration::from_secs(2)).unwrap();
    assert_eq!(daemon.wait(), exit_code::OK);
}

#[cfg(unix)]
#[test]
fn stale_socket_file_is_recovered_on_daemon_start() {
    let profile = tempfile::tempdir().unwrap();
    let sock = profile.path().join(SOCKET_FILE);
    // Simulate a crashed daemon that left an orphaned Unix socket file behind.
    let stale = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    drop(stale);
    assert!(sock.exists());
    let daemon = spawn_in_process(ServeConfig::new(profile.path().to_path_buf())).unwrap();
    let hello = ping(profile.path(), Duration::from_secs(2)).unwrap();
    assert_eq!(hello.v, PROTOCOL);
    assert_eq!(daemon.shutdown(), exit_code::OK);
}

#[test]
fn windows_pipe_name_is_deterministic_and_distinct_per_dir() {
    let a = windows_pipe_name(Path::new("/tmp/waylode-profile-a"));
    let a2 = windows_pipe_name(Path::new("/tmp/waylode-profile-a"));
    let b = windows_pipe_name(Path::new("/tmp/waylode-profile-b"));
    assert_eq!(a, a2);
    assert_ne!(a, b);
    assert!(a.starts_with(r"\\.\pipe\waylode-checkpointd-"), "{a}");
}
