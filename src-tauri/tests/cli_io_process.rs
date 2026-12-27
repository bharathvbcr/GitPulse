// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Exercise inherited OS streams at the real executable boundary.
// The hermetic test environment: a per-process home, git config and trust
// store, rewritten before `main`. See `src/test_support/env.rs`.
#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use std::fs::{self, File};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};
use waylode_lib::procguard::LockedSpawn;

fn wait(child: &mut Child, timeout: Duration) -> ExitStatus {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("CLI exceeded its I/O deadline");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn hook_refuses_oversized_json_before_parsing_it() {
    let input = format!(r#"{{"cwd":"{}"}}"#, "a".repeat(4 * 1024 * 1024));
    assert!(waylode_lib::hooks::parse_input(&input).is_err());
    assert!(waylode_lib::hooks::parse_input("{\n  \"cwd\": \"\"\n}\n").is_ok());
}

#[test]
fn hook_bounds_an_open_input_pipe_without_emitting_a_decision() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("stdout");
    let mut child = Command::new(env!("CARGO_BIN_EXE_waylode-hook"))
        .arg("collision-guard")
        .env(waylode_lib::logging::LOG_DIR_ENV, dir.path())
        .stdin(Stdio::piped())
        .stdout(File::create(&output).unwrap())
        .stderr(Stdio::null())
        .spawn_locked()
        .unwrap();
    // Keep stdin open without EOF: a host disconnect deadline cannot depend
    // on a newline, valid JSON, or the host closing its descriptor.
    let held_input = child.stdin.take().unwrap();
    assert_eq!(wait(&mut child, Duration::from_secs(8)).code(), Some(0));
    drop(held_input);
    assert!(fs::read(output).unwrap().is_empty());
    assert!(fs::read_to_string(dir.path().join("waylode-hook.log"))
        .unwrap()
        .contains("stdin"));
}

/// Antigravity reads the hook's stdout as JSON on every event, so an empty
/// payload must still get a JSON object, never zero bytes. Started from the
/// binary this build produced: a shard of the macOS CI archive has no cargo
/// fingerprints, and asking cargo for the path there was a cold build of the
/// crate that ran into the 600 s slow-timeout.
#[test]
fn hook_peer_inbox_emits_a_json_object_under_antigravity_on_an_empty_payload() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_waylode-hook"))
        .arg("peer-inbox")
        .env("WAYLODE_HOST", "antigravity")
        .env(waylode_lib::logging::LOG_DIR_ENV, dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn_locked()
        .unwrap_or_else(|e| panic!("spawn waylode-hook: {e}"));
    {
        use std::io::Write;
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(b"{}")
            .expect("write {} stdin");
    }
    let output = child.wait_with_output().expect("wait waylode-hook");
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "{}\n",
        "Antigravity hook must never emit 0-byte stdout under WAYLODE_HOST=antigravity"
    );
}

/// A host that ignores the exec form's `args` starts the hook with none. That
/// must block (exit 2, reason on stderr), never read as an allow.
#[test]
fn hook_with_no_subcommand_blocks_with_a_reason() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_waylode-hook"))
        .env(waylode_lib::logging::LOG_DIR_ENV, dir.path())
        .stdin(Stdio::null())
        .output_locked()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("no subcommand"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// `--help` and `-h` print the subcommand list on stdout and exit 0, without
/// reading the stdin they are handed and without the "unknown subcommand" log.
#[test]
fn hook_help_flags_list_the_subcommands_on_stdout() {
    for flag in ["--help", "-h"] {
        let dir = tempfile::tempdir().unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_waylode-hook"))
            .arg(flag)
            .env(waylode_lib::logging::LOG_DIR_ENV, dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn_locked()
            .unwrap();
        let held_input = child.stdin.take().unwrap();
        let out = child.wait_with_output().unwrap();
        drop(held_input);
        assert_eq!(out.status.code(), Some(0), "{flag}");
        let printed = String::from_utf8(out.stdout).unwrap();
        for name in waylode_lib::hooks::SUBCOMMANDS {
            assert!(
                printed.contains(name),
                "{flag}: stdout omits {name}: {printed:?}"
            );
        }
        assert_eq!(printed, waylode_lib::hooks::usage());
        let log = fs::read_to_string(dir.path().join("waylode-hook.log")).unwrap_or_default();
        assert!(!log.contains("unknown hook subcommand"), "{flag}: {log}");
    }
}

#[test]
fn hook_identity_answers_without_waiting_for_stdin() {
    // `npm run mcp:doctor` asks the installed binary who it is. Every other
    // invocation of this executable reads a hook payload to EOF, so if the
    // identity path shared that read, a doctor whose stdin nobody closes would
    // hang for the whole 4 MiB budget instead of answering.
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("stdout");
    let mut child = Command::new(env!("CARGO_BIN_EXE_waylode-hook"))
        .arg("--version")
        .env(waylode_lib::logging::LOG_DIR_ENV, dir.path())
        // Held open and never written to: the state a probe leaves stdin in.
        .stdin(Stdio::piped())
        .stdout(File::create(&output).unwrap())
        .stderr(Stdio::null())
        .spawn_locked()
        .unwrap();
    let held_input = child.stdin.take().unwrap();
    assert_eq!(wait(&mut child, Duration::from_secs(8)).code(), Some(0));
    drop(held_input);

    let printed = fs::read_to_string(&output).unwrap();
    assert!(
        printed.starts_with(&format!("waylode-hook {}", waylode_lib::hooks::VERSION)),
        "identity did not lead with this build's version: {printed:?}"
    );
    for name in waylode_lib::hooks::SUBCOMMANDS {
        assert!(
            printed.contains(name),
            "identity does not advertise {name}: {printed:?}"
        );
    }
}

#[test]
fn an_unknown_argument_stays_silent_rather_than_answering_like_an_identity() {
    // Exit 0 with empty stdout is the documented "no decision". A build that
    // printed something here would put non-protocol bytes on the channel a
    // host parses as hook JSON.
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("stdout");
    let mut child = Command::new(env!("CARGO_BIN_EXE_waylode-hook"))
        .arg("--not-a-flag")
        .env(waylode_lib::logging::LOG_DIR_ENV, dir.path())
        .stdin(Stdio::null())
        .stdout(File::create(&output).unwrap())
        .stderr(Stdio::null())
        .spawn_locked()
        .unwrap();
    assert_eq!(wait(&mut child, Duration::from_secs(8)).code(), Some(0));
    assert!(fs::read(output).unwrap().is_empty());
}

#[cfg(unix)]
fn pipe_output(full: bool) -> (Stdio, Option<File>) {
    use std::io::Write;
    use std::os::fd::{AsRawFd, FromRawFd};
    let mut descriptors = [-1; 2];
    // SAFETY: pipe initializes two owned descriptors on success.
    assert_eq!(unsafe { libc::pipe(descriptors.as_mut_ptr()) }, 0);
    let reader = unsafe { File::from_raw_fd(descriptors[0]) };
    let mut writer = unsafe { File::from_raw_fd(descriptors[1]) };
    // posix_spawn needs a live read end to attach the write end as stdout.
    // The child must not inherit that reader: it would keep the pipe readable
    // and `--help` would exit 0 instead of reporting a broken stdout.
    let reader_flags = unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_GETFD) };
    assert!(reader_flags >= 0);
    assert_eq!(
        unsafe {
            libc::fcntl(
                reader.as_raw_fd(),
                libc::F_SETFD,
                reader_flags | libc::FD_CLOEXEC,
            )
        },
        0
    );
    if !full {
        return (Stdio::from(writer), Some(reader));
    }
    let fd = writer.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    assert!(flags >= 0);
    assert_eq!(
        unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) },
        0
    );
    let mut saturated = false;
    for _ in 0..1024 {
        match writer.write(&[0; 4096]) {
            Ok(_) => (),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                saturated = true;
                break;
            }
            Err(error) => panic!("fill pipe: {error}"),
        }
    }
    assert!(saturated);
    assert_eq!(unsafe { libc::fcntl(fd, libc::F_SETFL, flags) }, 0);
    (Stdio::from(writer), Some(reader))
}

#[cfg(unix)]
#[test]
fn daemon_output_failure_has_a_controlled_exit_instead_of_panicking_or_hanging() {
    let dir = tempfile::tempdir().unwrap();
    // `--help` is smaller than the pipe buffer. An empty reader dropped after
    // posix_spawn still lets USAGE land, so the child exits 0 and the probe
    // never sees a broken pipe. Saturating the pipe is the hang/EPIPE stand-in
    // that cannot succeed by buffering.
    let (stdout, held_reader) = pipe_output(true);
    let mut child = Command::new(env!("CARGO_BIN_EXE_wayloded"))
        .arg("--help")
        .env(waylode_lib::logging::LOG_DIR_ENV, dir.path())
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(Stdio::null())
        .spawn_locked()
        .unwrap();
    assert_eq!(wait(&mut child, Duration::from_secs(5)).code(), Some(1));
    drop(held_reader);
    let log = fs::read_to_string(dir.path().join("wayloded.log")).unwrap();
    assert!(log.contains("stdout"));
    assert!(!log.contains("[panic]"));
}

#[cfg(unix)]
#[test]
fn argument_errors_keep_their_exit_contract_when_stderr_is_closed() {
    for (binary, expected) in [
        // No subcommand: the hook blocks (2) rather than allow, since a host
        // that ignored the exec form's `args` would start it bare.
        (env!("CARGO_BIN_EXE_waylode-hook"), 2),
        (env!("CARGO_BIN_EXE_wayloded"), 2),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (stderr, reader) = pipe_output(false);
        let mut child = Command::new(binary)
            .env(waylode_lib::logging::LOG_DIR_ENV, dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr)
            .spawn_locked()
            .unwrap();
        drop(reader);
        assert_eq!(
            wait(&mut child, Duration::from_secs(5)).code(),
            Some(expected)
        );
    }
}

#[cfg(unix)]
#[test]
fn mcp_stops_when_the_host_keeps_stdout_open_but_stops_reading() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let (stdout, held_reader) = pipe_output(true);
    let mut child = Command::new(env!("CARGO_BIN_EXE_waylode-mcp"))
        .env(waylode_lib::logging::LOG_DIR_ENV, dir.path())
        // The window past which a client that stopped reading is judged stalled
        // (default 10 s); short here so the test measures the ending, not the wait.
        .env("GITPULSE_MCP_WRITE_TIMEOUT_MS", "500")
        .stdin(Stdio::piped())
        .stdout(stdout)
        .stderr(Stdio::null())
        .spawn_locked()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"{invalid json}\n")
        .unwrap();
    assert_eq!(wait(&mut child, Duration::from_secs(5)).code(), Some(0));
    drop(held_reader);
    let saved = fs::read_to_string(dir.path().join("waylode-mcp.log")).unwrap();
    assert!(saved.contains("stdout"));
    assert!(!saved.contains("[panic]"));
}

#[cfg(unix)]
#[test]
fn mcp_output_failure_interrupts_an_idle_input_reader() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let (stdout, held_reader) = pipe_output(true);
    let mut child = Command::new(env!("CARGO_BIN_EXE_waylode-mcp"))
        .env(waylode_lib::logging::LOG_DIR_ENV, dir.path())
        // The window past which a client that stopped reading is judged stalled
        // (default 10 s); short here so the test measures the ending, not the wait.
        .env("GITPULSE_MCP_WRITE_TIMEOUT_MS", "500")
        .stdin(Stdio::piped())
        .stdout(stdout)
        .stderr(Stdio::null())
        .spawn_locked()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let request = serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": waylode_lib::mcp::PROTOCOL_VERSION,
                "io.modelcontextprotocol/clientInfo": { "name": "idle-input-probe", "version": "0" },
                "io.modelcontextprotocol/clientCapabilities": {}
            }
        }
    });
    assert!(
        matches!(
            waylode_lib::mcp::accept(
                serde_json::from_value(request.clone()).unwrap(),
                &mut waylode_lib::mcp::Era::Unknown
            ),
            waylode_lib::mcp::Accepted::Ready(_)
        ),
        "this regression must exercise an asynchronous request"
    );
    writeln!(input, "{request}").unwrap();
    assert_eq!(wait(&mut child, Duration::from_secs(5)).code(), Some(0));
    drop(input);
    drop(held_reader);
}

/// `wl policy install` is run with sudo, so it opens no log: a file written
/// then could belong to root. A file that is not there stops it before it looks
/// for a place to install to, whoever runs the test.
#[test]
fn policy_install_opens_no_log() {
    let logs = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_wl"))
            .args(args)
            .env(waylode_lib::logging::LOG_DIR_ENV, logs.path())
            .output_locked()
            .unwrap()
    };
    let written = || fs::read_dir(logs.path()).unwrap().count();

    let refused = run(&["policy", "install", "no-such-policy.json"]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(!refused.stderr.is_empty());
    assert_eq!(written(), 0, "policy install wrote a log");

    // Any other command does write one, so an empty folder means something.
    run(&["policy", "check", "no-such-policy.json"]);
    assert_ne!(written(), 0, "the probe cannot see a log");
}
