//! Which build a binary is, as the sentences it hands a person say it.
//!
//! The pure halves take a `headless: bool` (`refusal_text`, `untrusted_note`,
//! `unreached_spawn_outcome`), and the unit tests drive both values in one
//! build. What they cannot show is that the *callers* pass the right one:
//! `repository_trust::HEADLESS` is `false` in every default-feature run, so a
//! caller wired to the wrong constant tells a person on a Linux host to open an
//! app that is not there, or reports a kickoff as queued for a desktop that can
//! never come, while every default test stays green.
//!
//! These run the real executables and expect literals per build, never a
//! comparison against `cfg!` (which would pass whichever way the wiring
//! pointed). They assert on stable markers (the `REPOSITORY_TRUST_REQUIRED`
//! code, the trust command, the outcome name), not on the prose around them.
//! The `not(gui)` arms run under `bun run check:headless-tests`; the `gui` arms
//! run in the ordinary suite. The lib's own test target does not compile
//! headless, which is why this lives in an integration test.

// The hermetic test environment: a per-process home, git config and trust
// store, rewritten before `main`. See `src/test_support/env.rs`.
#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use waylode_lib::procguard::LockedSpawn;

/// The same exit the worktree launcher falls back on: Waylode did nothing.
const EXIT_UNAVAILABLE: i32 = 75;

/// A command that is not inside any agent session, whatever session runs this.
fn clean(mut command: Command, log_dir: &Path) -> Command {
    for (name, _) in std::env::vars() {
        let agent = ["CLAUDE", "CODEX", "CURSOR", "ANTIGRAVITY"]
            .iter()
            .any(|prefix| name.starts_with(prefix));
        if agent {
            command.env_remove(&name);
        }
    }
    for name in [
        "WAYLODE_AGENT_KIND",
        "GITPULSE_AGENT_KIND",
        "WAYLODE_TERMINAL_SESSION",
        "GITPULSE_TERMINAL_SESSION",
        "WAYLODE_SESSION_TOKEN",
        "GITPULSE_SESSION_TOKEN",
    ] {
        command.env_remove(name);
    }
    command.env("GITPULSE_LOG_DIR", log_dir);
    command
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args([
            "-c",
            "user.name=Wiring Fixture",
            "-c",
            "user.email=wiring@fixture.invalid",
        ])
        .args(args)
        .current_dir(dir)
        .status_locked()
        .expect("run git");
    assert!(status.success(), "git {args:?} failed");
}

/// A repository whose own Git config names a program, the way a hostile clone
/// would: only a person's approval admits it, so the refusal text is reached.
fn hostile_repository() -> tempfile::TempDir {
    let repo = tempfile::tempdir().expect("repo");
    git(repo.path(), &["init", "-q"]);
    git(
        repo.path(),
        &["commit", "-q", "--allow-empty", "-m", "first"],
    );
    std::fs::OpenOptions::new()
        .append(true)
        .open(repo.path().join(".git/config"))
        .expect("the repository's config")
        .write_all(b"[core]\n\thooksPath = hooks-elsewhere\n")
        .expect("name a program");
    repo
}

fn path_of(repo: &tempfile::TempDir) -> &str {
    repo.path().to_str().expect("utf-8 path")
}

#[test]
fn the_mcp_refusal_names_this_builds_trust_route() {
    let repo = hostile_repository();
    let log = tempfile::tempdir().expect("log dir");
    let mut command = clean(Command::new(env!("CARGO_BIN_EXE_waylode-mcp")), log.path());
    command
        .args(["call", "waylode_status"])
        .arg(format!("repo_path={}", path_of(&repo)))
        .stdin(Stdio::null());
    let shown = text(&command.output_locked().expect("run waylode-mcp"));

    assert!(shown.contains("REPOSITORY_TRUST_REQUIRED"), "{shown}");
    #[cfg(not(feature = "gui"))]
    {
        assert!(shown.contains("waylode-mcp trust"), "{shown}");
        assert!(!shown.contains("--yes"), "{shown}");
        assert!(!shown.contains("in Waylode and trust it"), "{shown}");
    }
    #[cfg(feature = "gui")]
    {
        assert!(shown.contains("in Waylode and trust it"), "{shown}");
        assert!(!shown.contains("waylode-mcp trust"), "{shown}");
    }
}

#[test]
fn the_worktree_hook_note_names_this_builds_trust_route() {
    let repo = hostile_repository();
    let log = tempfile::tempdir().expect("log dir");
    let mut command = clean(Command::new(env!("CARGO_BIN_EXE_waylode-hook")), log.path());
    command
        .arg("worktree-create")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn_locked().expect("spawn waylode-hook");
    let payload = serde_json::json!({
        "hook_event_name": "WorktreeCreate",
        "cwd": path_of(&repo),
        "name": "wiring-probe",
    });
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(payload.to_string().as_bytes())
        .expect("write the payload");
    let output = child.wait_with_output().expect("wait for waylode-hook");
    let shown = text(&output);

    // Waylode did nothing and said why; plain git makes the worktree.
    assert_eq!(output.status.code(), Some(EXIT_UNAVAILABLE), "{shown}");
    assert!(shown.contains("is not trusted in Waylode"), "{shown}");
    #[cfg(not(feature = "gui"))]
    {
        assert!(shown.contains("waylode-mcp trust"), "{shown}");
        assert!(!shown.contains("--yes"), "{shown}");
        assert!(!shown.contains("in Waylode and trust it"), "{shown}");
    }
    #[cfg(feature = "gui")]
    {
        assert!(shown.contains("in Waylode and trust it"), "{shown}");
        assert!(!shown.contains("waylode-mcp trust"), "{shown}");
    }
}

/// A host with no desktop app must say the spawn was not made, not that it was
/// queued for an owner that can never come. Headless only: a desktop build has
/// no CLI route to trust a repository for the kickoff to run in, and its arm is
/// the literal in `mcp::a2a_tests`.
#[cfg(not(feature = "gui"))]
#[test]
fn a_kickoff_on_a_host_with_no_desktop_says_no_desktop_on_host() {
    let repo = tempfile::tempdir().expect("repo");
    git(repo.path(), &["init", "-q"]);
    git(
        repo.path(),
        &["commit", "-q", "--allow-empty", "-m", "first"],
    );
    let log = tempfile::tempdir().expect("log dir");

    let mut trust = clean(Command::new(env!("CARGO_BIN_EXE_waylode-mcp")), log.path());
    trust
        .args(["trust", "--yes", path_of(&repo)])
        .stdin(Stdio::null());
    let granted = trust.output_locked().expect("run waylode-mcp trust");
    assert_eq!(granted.status.code(), Some(0), "{}", text(&granted));

    let mut kickoff = clean(Command::new(env!("CARGO_BIN_EXE_waylode-mcp")), log.path());
    kickoff
        .args([
            "call",
            "waylode_kickoff_agent",
            &format!("repo_path={}", path_of(&repo)),
            "from_agent=wiring-orchestrator",
            "to_agent=agy",
            "task_id=wiring-probe",
            "spawn=terminal",
            "provider=agy",
            "isolate_worktree=false",
            "--write",
        ])
        .stdin(Stdio::null());
    let output = kickoff.output_locked().expect("run waylode-mcp call");
    let answer: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("not JSON ({error}): {}", text(&output)));
    assert_eq!(output.status.code(), Some(0), "{}", text(&output));
    assert_eq!(answer["spawn_outcome"], "no_desktop_on_host", "{answer}");
    assert_eq!(answer["started"], false, "{answer}");
}

/// The file-tool hook's unscoped note is built by `announce_unscoped`, a
/// different caller of `repository_trust::HEADLESS` than the worktree hook's
/// `untrusted()`: a write into a checkout Waylode does not trust is judged
/// without a task scope and says how to trust it. Neither the harness nor a
/// bound task is needed to reach it, so the real binary answers it here.
#[test]
fn the_write_hook_unscoped_note_names_this_builds_trust_route() {
    let repo = hostile_repository();
    let log = tempfile::tempdir().expect("log dir");
    let target = repo.path().join("probe.txt");
    let mut command = clean(Command::new(env!("CARGO_BIN_EXE_waylode-hook")), log.path());
    command
        .arg("collision-guard")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn_locked().expect("spawn waylode-hook");
    // A session id no other run shares: the note is told once per session.
    let session = format!("wiring-{}-{}", std::process::id(), path_of(&repo).len());
    let payload = serde_json::json!({
        "hook_event_name": "PreToolUse",
        "session_id": session,
        "cwd": path_of(&repo),
        "tool_name": "Write",
        "tool_input": { "file_path": target, "content": "x" },
    });
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(payload.to_string().as_bytes())
        .expect("write the payload");
    let output = child.wait_with_output().expect("wait for waylode-hook");
    let shown = text(&output);

    assert_eq!(output.status.code(), Some(0), "{shown}");
    let answer: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("not JSON ({error}): {shown}"));
    let message = answer["systemMessage"].as_str().unwrap_or_default();
    assert!(message.contains("repository not trusted"), "{shown}");
    #[cfg(not(feature = "gui"))]
    {
        assert!(message.contains("waylode-mcp trust"), "{shown}");
        assert!(!message.contains("--yes"), "{shown}");
        assert!(
            !message.contains("Trust the repository in Waylode"),
            "{shown}"
        );
    }
    #[cfg(feature = "gui")]
    {
        assert!(
            message.contains("Trust the repository in Waylode"),
            "{shown}"
        );
        assert!(!message.contains("waylode-mcp trust"), "{shown}");
    }
}

/// In a headless build (`--no-default-features`), the unified `waylode` binary
/// supports non-GUI CLI subcommands (`status`, `doctor`, `worktree`, `daemon`)
/// and refuses GUI-only launches (`waylode open` and bare `waylode`) with a
/// clear headless notice and non-zero exit code.
#[cfg(not(feature = "gui"))]
#[test]
fn headless_waylode_cli_runs_subcommands_and_refuses_gui_launches() {
    let log = tempfile::tempdir().expect("log dir");
    let bin = env!("CARGO_BIN_EXE_waylode");

    let status_out = clean(Command::new(bin), log.path())
        .args(["status", "--json"])
        .stdin(Stdio::null())
        .output_locked()
        .expect("run waylode status --json");
    let status_text = text(&status_out);
    assert_eq!(status_out.status.code(), Some(0), "{status_text}");
    let status_json: serde_json::Value = serde_json::from_slice(&status_out.stdout)
        .unwrap_or_else(|err| panic!("status not JSON ({err}): {status_text}"));
    assert_eq!(status_json["ok"], true, "{status_json}");

    let doctor_out = clean(Command::new(bin), log.path())
        .args(["doctor", "--json"])
        .stdin(Stdio::null())
        .output_locked()
        .expect("run waylode doctor --json");
    let doctor_text = text(&doctor_out);
    assert!(
        matches!(doctor_out.status.code(), Some(0) | Some(1)),
        "expected doctor exit 0 (healthy) or 1 (issues found): {doctor_text}"
    );
    let doctor_json: serde_json::Value = serde_json::from_slice(&doctor_out.stdout)
        .unwrap_or_else(|err| panic!("doctor not JSON ({err}): {doctor_text}"));
    assert_eq!(
        doctor_json["ok"].as_bool(),
        Some(doctor_out.status.code() == Some(0)),
        "{doctor_json}"
    );
    assert!(doctor_json["binaries"].is_array(), "{doctor_json}");

    let bare_out = clean(Command::new(bin), log.path())
        .stdin(Stdio::null())
        .output_locked()
        .expect("run bare waylode");
    let bare_stderr = String::from_utf8_lossy(&bare_out.stderr);
    assert_ne!(
        bare_out.status.code(),
        Some(0),
        "bare waylode must exit non-zero"
    );
    assert!(
        bare_stderr.to_lowercase().contains("headless"),
        "expected headless notice on stderr: {bare_stderr}"
    );

    let open_out = clean(Command::new(bin), log.path())
        .args(["open", "."])
        .stdin(Stdio::null())
        .output_locked()
        .expect("run waylode open .");
    let open_stderr = String::from_utf8_lossy(&open_out.stderr);
    assert_ne!(
        open_out.status.code(),
        Some(0),
        "waylode open must exit non-zero"
    );
    assert!(
        open_stderr.to_lowercase().contains("headless"),
        "expected headless notice on stderr: {open_stderr}"
    );
}
