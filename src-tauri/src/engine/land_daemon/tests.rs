use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use crate::engine::git_cli::git_text;
use crate::engine::land_daemon::client::{ClientConfig, LandDaemonClient};
use crate::engine::land_daemon::proto::{WireLandRequest, PROTOCOL};
use crate::engine::land_daemon::server::{exit_code, serve, ServeConfig};
use crate::engine::land_daemon::wal::LandWal;
use crate::engine::land_daemon::{socket_path, wal_path};
use crate::engine::land_queue::{LandQueueConfig, LandQueueRegistry, LandRequest, ScratchVerifier};

fn git(repo: &Path, args: &[&str]) -> String {
    git_text(repo, args)
        .unwrap_or_else(|e| panic!("git {args:?}: {}", e.message()))
        .trim()
        .to_string()
}

fn init_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    crate::test_support::git_in(repo, &["init", "-q", "-b", "main", "."]);
    git(repo, &["config", "user.email", "test@gitpulse.local"]);
    git(repo, &["config", "user.name", "GitPulse Tester"]);
    std::fs::write(repo.join("shared.txt"), "base\n").unwrap();
    git(repo, &["add", "shared.txt"]);
    git(repo, &["commit", "-q", "-m", "initial"]);
    crate::test_support::trust_repo(repo);
    dir
}

fn make_branch_commit(repo: &Path, branch: &str, file: &str, content: &str, base: &str) -> String {
    git(repo, &["checkout", "-q", "-b", branch, base]);
    std::fs::write(repo.join(file), content).unwrap();
    git(repo, &["add", file]);
    git(
        repo,
        &["commit", "-q", "-m", &format!("commit on {branch}")],
    );
    let oid = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-q", "main"]);
    oid
}

fn wait_for_socket(dir: &Path) {
    let path = socket_path(dir, PROTOCOL);
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if path.exists() && LandDaemonClient::connect_once(dir, PROTOCOL).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    panic!(
        "coordinator socket never became ready at {}",
        path.display()
    );
}

#[test]
fn concurrent_clients_coalesce_into_single_quarantine_and_cas_publish() {
    let repo_dir = init_repo();
    let repo = repo_dir.path();
    let base = git(repo, &["rev-parse", "refs/heads/main"]);
    let oid_a = make_branch_commit(repo, "desktop-lane", "desktop.txt", "from-desktop\n", &base);
    let oid_b = make_branch_commit(repo, "mcp-lane", "mcp.txt", "from-mcp\n", &base);

    let daemon_dir = tempfile::tempdir().unwrap();
    let shutdown = Arc::new(AtomicBool::new(false));
    let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig {
        window: Duration::from_millis(120),
        ..LandQueueConfig::default()
    }));

    let mut cfg = ServeConfig::new(daemon_dir.path().to_path_buf());
    cfg.idle_exit = Duration::from_secs(10);
    cfg.registry = Some(registry);
    cfg.shutdown = Some(Arc::clone(&shutdown));

    let server_handle = std::thread::spawn(move || serve(cfg));
    wait_for_socket(daemon_dir.path());

    // Verify 0700 directory and 0600 socket permissions.
    let dir_mode = std::fs::metadata(daemon_dir.path())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700, "daemon dir must be 0700");
    let sock_mode = std::fs::metadata(socket_path(daemon_dir.path(), PROTOCOL))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(sock_mode, 0o600, "daemon socket must be 0600");

    // Two independent RPC clients submit concurrently (simulating desktop + waylode-mcp).
    let barrier = Arc::new(Barrier::new(2));
    let dir1 = daemon_dir.path().to_path_buf();
    let dir2 = daemon_dir.path().to_path_buf();
    let repo1 = repo.to_path_buf();
    let repo2 = repo.to_path_buf();
    let b1 = Arc::clone(&barrier);
    let b2 = Arc::clone(&barrier);

    let t1 = std::thread::spawn(move || {
        let mut client = LandDaemonClient::connect_once(&dir1, PROTOCOL).expect("client1");
        let req = LandRequest::new(&repo1, "desktop-lane", "main", &oid_a);
        b1.wait();
        client
            .submit_batch(None, &[req])
            .expect("submit1")
            .1
            .remove(0)
    });
    let t2 = std::thread::spawn(move || {
        let mut client = LandDaemonClient::connect_once(&dir2, PROTOCOL).expect("client2");
        let req = LandRequest::new(&repo2, "mcp-lane", "main", &oid_b);
        b2.wait();
        client
            .submit_batch(None, &[req])
            .expect("submit2")
            .1
            .remove(0)
    });

    let out1 = t1.join().unwrap().expect("desktop-lane landed");
    let out2 = t2.join().unwrap().expect("mcp-lane landed");

    assert_eq!(
        out1.batch_tip, out2.batch_tip,
        "both clients must coalesce into one CAS tip"
    );
    assert_eq!(out1.telemetry.batch_members, 2);
    assert_eq!(out2.telemetry.batch_members, 2);
    assert_eq!(out1.telemetry.quarantine_runs, 1);
    assert_eq!(out1.telemetry.cas_attempts, 1);
    assert_eq!(git(repo, &["show", "main:desktop.txt"]), "from-desktop");
    assert_eq!(git(repo, &["show", "main:mcp.txt"]), "from-mcp");

    shutdown.store(true, Ordering::Release);
    assert_eq!(server_handle.join().unwrap(), exit_code::IDLE);
}

#[test]
fn client_disconnect_mid_batch_still_completes_and_persists_wal_outcomes() {
    let repo_dir = init_repo();
    let repo = repo_dir.path();
    let base = git(repo, &["rev-parse", "refs/heads/main"]);
    let oid = make_branch_commit(repo, "bg-lane", "bg.txt", "background-ok\n", &base);

    let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
    let verifier: ScratchVerifier = Arc::new(move |scratch, _candidate| {
        assert!(scratch.join("bg.txt").is_file());
        let _ = entered_tx.send(());
        let _ = release_rx
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5));
        Ok(())
    });

    let daemon_dir = tempfile::tempdir().unwrap();
    let shutdown = Arc::new(AtomicBool::new(false));
    let registry = Arc::new(LandQueueRegistry::with_verifier(
        LandQueueConfig::default(),
        verifier,
    ));

    let mut cfg = ServeConfig::new(daemon_dir.path().to_path_buf());
    cfg.idle_exit = Duration::from_secs(10);
    cfg.registry = Some(registry);
    cfg.shutdown = Some(Arc::clone(&shutdown));

    let server_handle = std::thread::spawn(move || serve(cfg));
    wait_for_socket(daemon_dir.path());

    // Client submits verified batch and immediately disconnects while scratch CI is running.
    let batch_id = {
        let mut client = LandDaemonClient::connect_once(daemon_dir.path(), PROTOCOL).unwrap();
        let mut req = LandRequest::new(repo, "bg-lane", "main", &oid);
        req.verify_in_scratch = true;
        let (bid, _job_ids) = client.submit_batch_async(None, &[req]).expect("accepted");
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("verifier started");
        // Drop client connection mid-batch!
        bid
    };

    // Release verifier now that client is gone.
    let _ = release_tx.send(());

    // Reconnect and poll persisted WAL outcomes until completed.
    let mut client2 = LandDaemonClient::connect_once(daemon_dir.path(), PROTOCOL).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut final_jobs = Vec::new();
    while Instant::now() < deadline {
        final_jobs = client2.query_batch(&batch_id).expect("query_batch");
        if final_jobs.len() == 1 && final_jobs[0].state == "completed" {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    assert_eq!(final_jobs.len(), 1);
    assert_eq!(final_jobs[0].state, "completed");
    let landed = final_jobs[0]
        .outcome
        .as_ref()
        .expect("outcome persisted")
        .as_ref()
        .expect("landed ok");
    assert_eq!(
        git(repo, &["rev-parse", "refs/heads/main"]),
        landed.landed_oid
    );
    assert_eq!(git(repo, &["show", "main:bg.txt"]), "background-ok");

    shutdown.store(true, Ordering::Release);
    assert_eq!(server_handle.join().unwrap(), exit_code::IDLE);
}

#[test]
fn restart_recovers_unfinished_wal_without_duplicating_land_identities() {
    let repo_dir = init_repo();
    let repo = repo_dir.path();
    let base = git(repo, &["rev-parse", "refs/heads/main"]);
    let oid_done = make_branch_commit(repo, "already-done", "done.txt", "done\n", &base);
    let oid_pending = make_branch_commit(repo, "pending-lane", "pending.txt", "pending\n", &base);

    // Land `already-done` first so its commit is recorded in `land_identities`.
    let pre_registry = Arc::new(LandQueueRegistry::new(LandQueueConfig::default()));
    let mut pre_req = LandRequest::new(repo, "already-done", "main", &oid_done);
    pre_req.squash = true;
    let first_outcome = pre_registry.submit(pre_req.clone()).expect("initial land");
    let count_after_first: usize = git(repo, &["rev-list", "--count", "refs/heads/main"])
        .parse()
        .unwrap();

    // Simulate a crash by writing both jobs into `land_wal.sqlite` as 'queued'.
    let daemon_dir = tempfile::tempdir().unwrap();
    let wal = LandWal::open(wal_path(daemon_dir.path())).unwrap();
    let mut pending_req = LandRequest::new(repo, "pending-lane", "main", &oid_pending);
    pending_req.squash = true;
    wal.insert_batch(
        "crash-batch-1",
        &[
            ("job-done".into(), 0, WireLandRequest::from(&pre_req)),
            ("job-pending".into(), 1, WireLandRequest::from(&pending_req)),
        ],
    )
    .unwrap();
    drop(wal);

    // Start coordinator — it must reconcile `job-done` via land_identities and replay `job-pending`.
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut cfg = ServeConfig::new(daemon_dir.path().to_path_buf());
    cfg.idle_exit = Duration::from_secs(10);
    cfg.shutdown = Some(Arc::clone(&shutdown));

    let server_handle = std::thread::spawn(move || serve(cfg));
    wait_for_socket(daemon_dir.path());

    let mut client = LandDaemonClient::connect_once(daemon_dir.path(), PROTOCOL).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut jobs = Vec::new();
    while Instant::now() < deadline {
        jobs = client.query_batch("crash-batch-1").unwrap();
        if jobs.len() == 2 && jobs.iter().all(|j| j.state == "completed") {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    assert_eq!(jobs.len(), 2);
    let done_outcome = jobs[0].outcome.as_ref().unwrap().as_ref().unwrap();
    assert!(
        done_outcome.already_landed,
        "must reconcile via land_identities"
    );
    assert_eq!(done_outcome.landed_oid, first_outcome.landed_oid);

    let pending_outcome = jobs[1].outcome.as_ref().unwrap().as_ref().unwrap();
    assert!(!pending_outcome.already_landed);
    assert_eq!(git(repo, &["show", "main:pending.txt"]), "pending");

    // Only ONE new commit (for `pending-lane`), zero duplicate commit for `already-done`.
    let count_after_recovery: usize = git(repo, &["rev-list", "--count", "refs/heads/main"])
        .parse()
        .unwrap();
    assert_eq!(count_after_recovery, count_after_first + 1);

    shutdown.store(true, Ordering::Release);
    assert_eq!(server_handle.join().unwrap(), exit_code::IDLE);
}

#[test]
fn protocol_mismatch_and_unauthorized_peer_uid_are_rejected_before_submission() {
    // 1. Protocol version mismatch is rejected during Hello handshake.
    let daemon_dir = tempfile::tempdir().unwrap();
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut cfg = ServeConfig::new(daemon_dir.path().to_path_buf());
    cfg.idle_exit = Duration::from_secs(10);
    cfg.shutdown = Some(Arc::clone(&shutdown));
    let server_handle = std::thread::spawn(move || serve(cfg));
    wait_for_socket(daemon_dir.path());

    let err = LandDaemonClient::connect_once(daemon_dir.path(), PROTOCOL + 99)
        .err()
        .expect("mismatched protocol must be rejected");
    assert!(err.contains("protocol version mismatch"), "got: {err}");

    shutdown.store(true, Ordering::Release);
    assert_eq!(server_handle.join().unwrap(), exit_code::IDLE);

    // 2. Unauthorized peer UID is rejected at accept before reading any frame.
    let daemon_dir2 = tempfile::tempdir().unwrap();
    let shutdown2 = Arc::new(AtomicBool::new(false));
    let mut cfg2 = ServeConfig::new(daemon_dir2.path().to_path_buf());
    cfg2.idle_exit = Duration::from_secs(10);
    cfg2.shutdown = Some(Arc::clone(&shutdown2));
    // Pick a UID guaranteed not to match current euid.
    let my_uid = unsafe { libc::geteuid() };
    cfg2.expected_uid_override = Some(my_uid.wrapping_add(1));

    let server_handle2 = std::thread::spawn(move || serve(cfg2));
    let sock2 = socket_path(daemon_dir2.path(), PROTOCOL);
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !sock2.exists() {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(sock2.exists(), "socket should be bound");

    let uid_err = LandDaemonClient::connect_once(daemon_dir2.path(), PROTOCOL)
        .err()
        .expect("unauthorized peer UID must be rejected");
    assert!(
        !uid_err.is_empty(),
        "expected connection close/rejection error for mismatched UID"
    );

    shutdown2.store(true, Ordering::Release);
    assert_eq!(server_handle2.join().unwrap(), exit_code::IDLE);
}

#[test]
fn idle_shutdown_exits_cleanly_and_removes_socket() {
    let daemon_dir = tempfile::tempdir().unwrap();
    let mut cfg = ServeConfig::new(daemon_dir.path().to_path_buf());
    cfg.idle_exit = Duration::from_millis(120);

    let server_handle = std::thread::spawn(move || serve(cfg));
    wait_for_socket(daemon_dir.path());

    // Client connects and disconnects; idle clock starts ticking.
    {
        let client = LandDaemonClient::connect_or_spawn(&ClientConfig::for_dir(
            daemon_dir.path().to_path_buf(),
        ))
        .expect("connect");
        assert!(client.server_pid > 0);
    }

    let code = server_handle.join().unwrap();
    assert_eq!(code, exit_code::IDLE);
    assert!(
        !socket_path(daemon_dir.path(), PROTOCOL).exists(),
        "socket must be cleaned up on idle shutdown"
    );
}
