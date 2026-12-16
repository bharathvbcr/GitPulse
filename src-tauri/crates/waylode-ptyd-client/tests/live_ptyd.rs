//! Live integration test against a real `waylode-ptyd --dir <tempdir>` process.
//!
//! Locates `waylode-ptyd` via `WAYLODE_PTYD` or `src-tauri/target/{debug,release}/waylode-ptyd`.
//! Runs completely isolated in a temporary `--dir`, `HOME`, `XDG_CONFIG_HOME`, and
//! `WAYLODE_LOG_DIR` so it never touches the user's real daemon or config.

#![cfg(unix)]
// Standalone crate has zero `waylode_lib` dependencies, so `procguard` is not available here.
#![allow(clippy::disallowed_methods)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use waylode_ptyd_client::{
    socket_name, ClientError, Place, PtydClient, Retired, SpawnRequest, TranscriptRead, PROTOCOL,
};

fn find_ptyd_binary() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("WAYLODE_PTYD") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest_dir.join("../..").join("target"));
    for profile in ["debug", "release"] {
        let candidate = target_dir.join(profile).join("waylode-ptyd");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn short_tempdir() -> tempfile::TempDir {
    let base = std::env::temp_dir().canonicalize().unwrap();
    tempfile::Builder::new()
        .prefix("lp")
        .tempdir_in(base)
        .unwrap()
}

struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn wait_for_socket(socket: &Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if socket.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    socket.exists()
}

#[test]
fn live_waylode_ptyd_dir_round_trip_and_retire() {
    let Some(binary) = find_ptyd_binary() else {
        eprintln!(
            "skipping live waylode-ptyd test: binary not found (build with \
             `cargo build --manifest-path src-tauri/Cargo.toml --no-default-features --bin waylode-ptyd` \
             or set WAYLODE_PTYD)"
        );
        return;
    };

    let root = short_tempdir();
    let host_dir = root.path().join("host");
    let home_dir = root.path().join("home");
    let config_dir = root.path().join("config");
    let log_dir = root.path().join("logs");
    let repo_dir = root.path().join("repo");
    std::fs::create_dir_all(&host_dir).unwrap();
    std::fs::create_dir_all(&home_dir).unwrap();
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::create_dir_all(&log_dir).unwrap();
    std::fs::create_dir_all(&repo_dir).unwrap();

    // Create a clean temporary git repo to exercise protocol 6 SpawnRequest wire
    // validation against the real daemon.
    let git_status = Command::new("git")
        .args(["init", "-q"])
        .arg(&repo_dir)
        .status()
        .expect("git init");
    assert!(git_status.success());

    let child = Command::new(&binary)
        .arg("--dir")
        .arg(&host_dir)
        .arg("--idle-exit-ms")
        .arg("5000")
        .env("HOME", &home_dir)
        .env("XDG_CONFIG_HOME", &config_dir)
        .env("WAYLODE_LOG_DIR", &log_dir)
        .env("GITPULSE_LOG_DIR", &log_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("failed to spawn {}: {e}", binary.display()));
    let mut guard = ChildGuard(Some(child));

    let sock = host_dir.join(socket_name(PROTOCOL));
    assert!(
        wait_for_socket(&sock, Duration::from_secs(5)),
        "waylode-ptyd did not create {} within 5s",
        sock.display()
    );

    // 1. Connect and verify Hello handshake.
    let (mut client, _events) = PtydClient::connect_dir(&host_dir, "stage1-live-test").unwrap();
    assert_eq!(client.hello().protocol, PROTOCOL);
    assert_eq!(client.hello().sessions, 0);
    assert!(client.hello().pid > 0);

    // 2. List sessions on fresh host -> empty.
    assert!(client.list().unwrap().is_empty());

    // 3. Transcript for unknown session -> Missing.
    let transcript = client.transcript("term-1-999", 4096, false, None).unwrap();
    assert_eq!(transcript, TranscriptRead::Missing);

    // 4. SpawnRequest reaches real protocol 6 handler and fails cleanly on untrusted repo.
    let spawn_err = client
        .spawn(SpawnRequest::new(
            "term-1-1",
            Place::Repo {
                repo_path: repo_dir.to_string_lossy().into_owned(),
                start_dir: None,
            },
            24,
            80,
        ))
        .unwrap_err();
    match &spawn_err {
        ClientError::HostError(msg) => {
            assert!(
                msg.contains("REPOSITORY_TRUST_REQUIRED"),
                "expected REPOSITORY_TRUST_REQUIRED from untrusted temp repo, got: {msg}"
            );
        }
        other => panic!("expected HostError, got: {other:?}"),
    }

    // 5. Idempotent Kill / Detach / Ack and HostError on Resize for unknown session.
    client.kill("term-1-999").unwrap();
    assert!(!client.detach("term-1-999").unwrap());
    client.ack("term-1-999", 1).unwrap();
    assert!(matches!(
        client.resize("term-1-999", 24, 80),
        Err(ClientError::HostError(_))
    ));

    // 6. Close client connection and retire the idle host cleanly.
    client.close();

    // Give the host a brief moment to finish disconnect cleanup if needed; `Retire`
    // itself waits for departing cleanup (`DEPARTING_SETTLE`), so it succeeds directly.
    let retired = PtydClient::retire_dir(&host_dir).unwrap();
    assert_eq!(
        retired,
        Retired {
            retired: true,
            sessions: 0
        }
    );

    // Wait for waylode-ptyd to exit cleanly with status 0.
    let mut child = guard.0.take().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "waylode-ptyd did not exit after Retire"
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    assert!(status.success(), "waylode-ptyd exited with {status}");
}
