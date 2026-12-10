//! End-to-end verification that `waylode-hook` defers startup work and uses
//! non-blocking I/O without regressing fail-open or SIGTERM child reaping.

#![cfg(unix)]

mod common;
#[path = "common/process_trust.rs"]
mod process_trust;

use std::fs::File;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use waylode_lib::procguard::{LockedSpawn, Ownership};

const HOOK: &str = env!("CARGO_BIN_EXE_waylode-hook");

fn recorded_pid(text: &str) -> Option<i32> {
    text.trim().parse::<i32>().ok().filter(|pid| *pid > 1)
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only probes for existence and permission.
    unsafe { libc::kill(pid, 0) == 0 }
}

fn is_the_fixture_sleep(pid: i32) -> bool {
    Command::new("ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .output_locked()
        .is_ok_and(|out| String::from_utf8_lossy(&out.stdout).trim() == "sleep 60")
}

#[test]
fn quiet_invocations_create_no_log_or_lock_files() {
    let logs = tempfile::tempdir().unwrap();

    for flag in ["--version", "--help"] {
        let out = Command::new(HOOK)
            .arg(flag)
            .env(waylode_lib::logging::LOG_DIR_ENV, logs.path())
            .env_remove(waylode_lib::logging::LEGACY_LOG_DIR_ENV)
            .stdin(Stdio::null())
            .output_locked()
            .unwrap();
        assert!(out.status.success(), "{flag} failed: {:?}", out.status);
        assert!(!out.stdout.is_empty(), "{flag} produced empty stdout");
    }

    // Quiet `notify tool_finished` outside a GitPulse terminal does no socket I/O
    // and emits no warnings, so it must not touch the durable log or its lock.
    let notify_out = Command::new(HOOK)
        .args(["notify", "tool_finished"])
        .env(waylode_lib::logging::LOG_DIR_ENV, logs.path())
        .env_remove(waylode_lib::logging::LEGACY_LOG_DIR_ENV)
        .env_remove(waylode_lib::alerts::bridge::SESSION_ENV)
        .env_remove(waylode_lib::alerts::bridge::LEGACY_SESSION_ENV)
        .stdin(Stdio::null())
        .output_locked()
        .unwrap();
    assert!(
        notify_out.status.success(),
        "quiet notify failed: {:?}",
        notify_out.status
    );
    assert!(notify_out.stdout.is_empty());

    assert!(
        !logs.path().join("waylode-hook.log").exists(),
        "quiet invocations created waylode-hook.log"
    );
    assert!(
        !logs.path().join("waylode-hook.log.lock").exists(),
        "quiet invocations created waylode-hook.log.lock"
    );
}

#[test]
fn warning_invocation_writes_session_marker_and_warning_line() {
    let logs = tempfile::tempdir().unwrap();
    let out = Command::new(HOOK)
        .arg("nonexistent-subcommand-for-log-test")
        .env(waylode_lib::logging::LOG_DIR_ENV, logs.path())
        .env_remove(waylode_lib::logging::LEGACY_LOG_DIR_ENV)
        .stdin(Stdio::null())
        .output_locked()
        .unwrap();
    assert!(
        out.status.success(),
        "unknown subcommand must fail open with exit 0: {:?}",
        out.status
    );

    let log_path = logs.path().join("waylode-hook.log");
    let contents = std::fs::read_to_string(&log_path)
        .expect("warning invocation must create waylode-hook.log");
    assert!(
        contents.contains("--- waylode-hook start pid "),
        "expected session start marker in log, got:\n{contents}"
    );
    assert!(
        contents.contains("nonexistent-subcommand-for-log-test"),
        "expected warning line in log, got:\n{contents}"
    );
}

#[test]
fn lazy_signal_handlers_stay_unarmed_until_first_spawn() {
    waylode_lib::procguard::enable_lazy_signal_handlers();
    assert!(
        !waylode_lib::procguard::signal_handlers_installed(),
        "lazy mode must not arm signal handlers before the first procguard::spawn"
    );

    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "exit 0"]);
    let (mut child, _reg) =
        waylode_lib::procguard::spawn(&mut cmd, "lazy-arm-test", Ownership::Owned)
            .expect("spawn should succeed");
    let status = child.wait().expect("wait should succeed");
    assert!(status.success());

    assert!(
        waylode_lib::procguard::signal_handlers_installed(),
        "first procguard::spawn in lazy mode must arm signal handlers"
    );
}

#[test]
fn lazily_armed_hook_reaps_child_process_group_on_sigterm() {
    let repo = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let status = Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(repo.path())
        .status_locked()
        .unwrap();
    assert!(status.success());
    process_trust::approve(repo.path(), home.path());

    let bin = tempfile::tempdir().unwrap();
    let pids = bin.path().join("pids");
    let fake = bin.path().join("git");
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\necho $$ >> '{}'\nexec sleep 60\n",
            pids.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        bin.path().display(),
        std::env::var("PATH").unwrap()
    );

    let logs = tempfile::tempdir().unwrap();
    let mut child = Command::new(HOOK)
        .arg("session-brief")
        .env("PATH", &path)
        .envs(process_trust::profile_env(home.path()))
        .env(waylode_lib::logging::LOG_DIR_ENV, logs.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn_locked()
        .unwrap();

    let payload = serde_json::json!({
        "hook_event_name": "SessionStart",
        "session_id": "lazy-sigterm",
        "cwd": repo.path(),
        "source": "startup",
    })
    .to_string();
    {
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(payload.as_bytes()).unwrap();
    }

    // Wait for the hook to spawn the fake git child.
    let wait_deadline = Instant::now() + common::env::coverage_relaxed(Duration::from_secs(10));
    let mut spawned_pids = Vec::new();
    while Instant::now() < wait_deadline {
        if let Ok(text) = std::fs::read_to_string(&pids) {
            spawned_pids = text.lines().filter_map(recorded_pid).collect();
            if !spawned_pids.is_empty() {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !spawned_pids.is_empty(),
        "hook never spawned fake git child before SIGTERM"
    );

    // Send SIGTERM to the hook; its lazily installed procguard handler must reap the child.
    // SAFETY: `child.id()` is the live child pid we spawned.
    assert_eq!(
        unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) },
        0
    );

    let exit_deadline = Instant::now() + common::env::coverage_relaxed(Duration::from_secs(10));
    loop {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        assert!(
            Instant::now() < exit_deadline,
            "hook did not exit after SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    let reap_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < reap_deadline {
        let any_alive = spawned_pids
            .iter()
            .any(|&pid| alive(pid) && is_the_fixture_sleep(pid));
        if !any_alive {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    for pid in spawned_pids {
        let still_ours = alive(pid) && is_the_fixture_sleep(pid);
        if still_ours {
            // SAFETY: best-effort cleanup of leaked fixture child before failing assertion.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        assert!(
            !still_ours,
            "child pid {pid} survived SIGTERM to lazily-armed waylode-hook"
        );
    }
}

#[test]
fn stalled_stdin_pipe_times_out_and_fails_open() {
    let logs = tempfile::tempdir().unwrap();
    let mut child = Command::new(HOOK)
        .args(["notify", "permission_needed"])
        .env(waylode_lib::logging::LOG_DIR_ENV, logs.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn_locked()
        .unwrap();

    // Hold stdin open without writing or closing it so the poll(2) loop hits NOTIFY_BUDGET (1.5s).
    let _held_stdin = child.stdin.take().unwrap();
    let started = Instant::now();
    let deadline = started + common::env::coverage_relaxed(Duration::from_secs(6));
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "waylode-hook hung on stalled stdin pipe"
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    assert!(
        status.success(),
        "stalled stdin must fail open with exit 0, got {status:?}"
    );
}

#[test]
fn undrained_full_stdout_pipe_times_out_and_fails_open() {
    let logs = tempfile::tempdir().unwrap();

    // Create a pipe and fill its kernel buffer completely so any write blocks until timeout.
    let (_reader, writer) = waylode_lib::procguard::with_inheritance_lock(|| {
        let mut fds = [-1; 2];
        // SAFETY: pipe initializes two owned descriptors on success.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) }
    });
    let orig_flags = unsafe { libc::fcntl(writer.as_raw_fd(), libc::F_GETFL) };
    assert!(orig_flags >= 0);
    assert_eq!(
        unsafe {
            libc::fcntl(
                writer.as_raw_fd(),
                libc::F_SETFL,
                orig_flags | libc::O_NONBLOCK,
            )
        },
        0
    );
    let fill = [b'a'; 4096];
    loop {
        let n = unsafe { libc::write(writer.as_raw_fd(), fill.as_ptr().cast(), fill.len()) };
        if n <= 0 {
            break;
        }
    }
    assert_eq!(
        unsafe { libc::fcntl(writer.as_raw_fd(), libc::F_SETFL, orig_flags) },
        0
    );

    let started = Instant::now();
    let mut child = Command::new(HOOK)
        .arg("--help")
        .env(waylode_lib::logging::LOG_DIR_ENV, logs.path())
        .stdin(Stdio::null())
        .stdout(Stdio::from(writer))
        .stderr(Stdio::null())
        .spawn_locked()
        .unwrap();

    let deadline = started + common::env::coverage_relaxed(Duration::from_secs(5));
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "waylode-hook hung on full undrained stdout pipe"
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    assert!(
        status.success(),
        "undrained stdout pipe must fail open with exit 0, got {status:?}"
    );
}
