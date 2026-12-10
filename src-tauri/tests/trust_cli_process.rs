//! `waylode-mcp trust`, at the real executable boundary.
//!
//! The grant logic and every refusal are unit-tested in `trust_cli` with
//! injected terminals. These run the shipped binary, which is the only place
//! that proves the build wires the command to the right behaviour: the desktop
//! build points at the app, the headless build grants.

// The hermetic test environment: a per-process home, git config and trust
// store, rewritten before `main`. See `src/test_support/env.rs`.
#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use std::process::{Command, Output, Stdio};
use waylode_lib::procguard::LockedSpawn;

fn mcp(args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_waylode-mcp"));
    command.args(args).stdin(Stdio::null());
    // The binary logs into a directory this call owns, never the user's real log.
    let log_dir = tempfile::tempdir().unwrap();
    command.env(waylode_lib::logging::LOG_DIR_ENV, log_dir.path());
    // The agent session running these tests must not decide their outcome, and
    // `trust` now refuses every form under any agent marker, `--yes` included.
    for name in waylode_lib::agent_env::AGENT_MARKERS {
        command.env_remove(name);
    }
    for (key, value) in env {
        command.env(key, value);
    }
    command.output_locked().unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn the_version_line_lists_trust_among_the_commands() {
    let out = mcp(&["--version"], &[]);
    assert_eq!(out.status.code(), Some(0));
    let commands = stdout(&out);
    let commands = commands
        .lines()
        .find_map(|line| line.strip_prefix("commands: "))
        .expect("a commands line");
    assert!(commands.split(", ").any(|c| c == "trust"), "{commands}");
}

/// A path that is not valid UTF-8 (a Latin-1 directory on a Linux host) is a usage error with
/// the documented status 2, not a panic and status 101.
#[cfg(unix)]
#[test]
fn a_non_unicode_argument_exits_2_with_a_usage_message_in_every_build() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    let mut command = Command::new(env!("CARGO_BIN_EXE_waylode-mcp"));
    command
        .arg("trust")
        .arg(OsString::from_vec(b"/srv/repos/caf\xe9".to_vec()))
        .stdin(Stdio::null());
    for name in waylode_lib::agent_env::CLAUDE_CODE_ENV {
        command.env_remove(name);
    }
    let out = command.output_locked().unwrap();
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("argument 2 is not valid UTF-8"),
        "{}",
        stderr(&out)
    );
    assert!(!stderr(&out).contains("panicked"), "{}", stderr(&out));
    assert!(stdout(&out).is_empty());
}

/// The owner's rule (2026-11-29): no text an agent reads names the flag that
/// skips the terminal. `--help` is read before any gate runs, so it is told
/// apart by the same markers the gate uses; a person still reads all of it.
#[test]
fn help_names_the_unattended_grant_to_a_person_and_never_to_an_agent() {
    let person = mcp(&["--help"], &[]);
    assert_eq!(person.status.code(), Some(0), "{}", stderr(&person));
    assert!(
        stdout(&person).contains("--yes <path>"),
        "{}",
        stdout(&person)
    );
    for marker in waylode_lib::agent_env::AGENT_MARKERS {
        let agent = mcp(&["--help"], &[(marker, "1")]);
        assert_eq!(agent.status.code(), Some(0), "{marker}: {}", stderr(&agent));
        let text = format!("{}{}", stdout(&agent), stderr(&agent));
        assert!(!text.contains("--yes"), "{marker}: {text}");
        assert!(text.contains("the person's step"), "{marker}: {text}");
        assert!(text.contains("trust --list"), "{marker}: {text}");
    }
}

mod trust_commands {
    use super::*;
    use std::io::Write;

    /// A command line `trust` cannot parse prints its usage after the message,
    /// at exit 2. A person reads every form; an agent reads none that names the
    /// flag that skips the terminal, and the exit status is the same.
    #[test]
    fn a_usage_error_names_the_unattended_grant_to_a_person_and_never_to_an_agent() {
        for args in [
            &["trust"][..],
            &["trust", "--nope"][..],
            &["trust", "/a", "/b"][..],
        ] {
            let person = mcp(args, &[]);
            assert_eq!(
                person.status.code(),
                Some(2),
                "{args:?}: {}",
                stderr(&person)
            );
            assert!(
                stderr(&person).contains("trust --yes <path>"),
                "{args:?}: {}",
                stderr(&person)
            );
            for marker in waylode_lib::agent_env::AGENT_MARKERS {
                let agent = mcp(args, &[(marker, "1")]);
                assert_eq!(agent.status.code(), Some(2), "{marker} {args:?}");
                let text = format!("{}{}", stdout(&agent), stderr(&agent));
                assert!(!text.contains("--yes"), "{marker} {args:?}: {text}");
                assert!(
                    text.contains("the person's step"),
                    "{marker} {args:?}: {text}"
                );
                assert!(text.contains("trust --list"), "{marker} {args:?}: {text}");
            }
        }
    }

    fn untrusted_repo() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        let status = Command::new("git")
            .args(["init", "-q"])
            .arg(dir.path())
            .status_locked()
            .unwrap();
        assert!(status.success());
        // A plain repository is inert and answers reads without approval (spec
        // 004 T-52); "untrusted" is one whose own Git config names a program.
        std::fs::OpenOptions::new()
            .append(true)
            .open(dir.path().join(".git/config"))
            .unwrap()
            .write_all(b"[core]\n\thooksPath = hooks-elsewhere\n")
            .unwrap();
        let path = dir.path().to_str().unwrap().to_owned();
        (dir, path)
    }

    fn status_answer(repo: &str) -> String {
        let out = mcp(
            &["call", "waylode_status", &format!("repo_path={repo}")],
            &[],
        );
        format!("{}{}", stdout(&out), stderr(&out))
    }

    #[test]
    fn the_refusal_names_the_command_and_yes_then_lets_the_server_answer() {
        let (_keep, repo) = untrusted_repo();

        let before = status_answer(&repo);
        assert!(before.contains("REPOSITORY_TRUST_REQUIRED"), "{before}");
        assert!(before.contains("waylode-mcp trust"), "{before}");
        #[cfg(feature = "gui")]
        assert!(before.contains("in Waylode and trust it"), "{before}");
        #[cfg(not(feature = "gui"))]
        assert!(!before.contains("in Waylode and trust it"), "{before}");

        // No terminal: the interactive form refuses and records nothing.
        let refused = mcp(&["trust", &repo], &[]);
        assert_eq!(refused.status.code(), Some(1), "{}", stderr(&refused));
        assert!(
            stderr(&refused).contains("terminal"),
            "{}",
            stderr(&refused)
        );
        assert!(status_answer(&repo).contains("REPOSITORY_TRUST_REQUIRED"));

        // Every agent marker is refused before the terminal question is asked,
        // and `--yes` does not get past it: the refusal does not name the flag,
        // and nothing is recorded.
        for marker in waylode_lib::agent_env::AGENT_MARKERS {
            let agent = mcp(&["trust", &repo], &[(marker, "1")]);
            assert_eq!(agent.status.code(), Some(1), "{marker}: {}", stderr(&agent));
            assert!(
                stderr(&agent).contains(marker),
                "{marker}: {}",
                stderr(&agent)
            );
            assert!(
                !stderr(&agent).contains("--yes"),
                "{marker}: {}",
                stderr(&agent)
            );
            let agent_yes = mcp(&["trust", "--yes", &repo], &[(marker, "1")]);
            assert_eq!(
                agent_yes.status.code(),
                Some(1),
                "{marker}: {}",
                stderr(&agent_yes)
            );
            assert!(
                !stderr(&agent_yes).contains("--yes"),
                "{marker}: {}",
                stderr(&agent_yes)
            );
        }
        assert!(status_answer(&repo).contains("REPOSITORY_TRUST_REQUIRED"));
        // The error an agent reads when it calls a tool does not offer it either.
        let before_text = status_answer(&repo);
        assert!(!before_text.contains("--yes"), "{before_text}");
        assert!(!before_text.contains("yourself"), "{before_text}");

        let scripted = mcp(&["trust", "--yes", &repo], &[]);
        assert_eq!(scripted.status.code(), Some(0), "{}", stderr(&scripted));
        assert!(
            stderr(&scripted).contains("scripted"),
            "{}",
            stderr(&scripted)
        );

        let after = status_answer(&repo);
        assert!(!after.contains("REPOSITORY_TRUST_REQUIRED"), "{after}");

        let listed = mcp(&["trust", "--list"], &[]);
        assert_eq!(listed.status.code(), Some(0), "{}", stderr(&listed));
        assert!(
            stdout(&listed).contains("cli_scripted"),
            "{}",
            stdout(&listed)
        );

        let revoked = mcp(&["trust", "--revoke", &repo], &[]);
        assert_eq!(revoked.status.code(), Some(0), "{}", stderr(&revoked));
        assert!(status_answer(&repo).contains("REPOSITORY_TRUST_REQUIRED"));
    }

    /// Standard GitHub Actions `actions/checkout` writes
    /// `http.https://github.com/.extraheader` into `.git/config`. Read-only
    /// collision checks must succeed on that checkout without prior trust.
    #[test]
    fn actions_checkout_extraheader_admits_read_only_collision_tools_without_trust() {
        let dir = tempfile::tempdir().unwrap();
        let init = Command::new("git")
            .args(["init", "-q"])
            .arg(dir.path())
            .status_locked()
            .unwrap();
        assert!(init.success());
        let commit = Command::new("git")
            .args([
                "-c",
                "user.name=CI Fixture",
                "-c",
                "user.email=ci@fixture.invalid",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "initial",
            ])
            .current_dir(dir.path())
            .status_locked()
            .unwrap();
        assert!(commit.success());
        std::fs::OpenOptions::new()
            .append(true)
            .open(dir.path().join(".git/config"))
            .unwrap()
            .write_all(
                b"[http \"https://github.com/\"]\n\textraheader = AUTHORIZATION: basic ***\n",
            )
            .unwrap();
        let repo = dir.path().to_str().unwrap();

        for tool in [
            "waylode_collision_risk",
            "waylode_merge_conflicts",
            "waylode_worktree_radar",
        ] {
            let out = mcp(&["call", tool, &format!("repo_path={repo}")], &[]);
            let combined = format!("{}{}", stdout(&out), stderr(&out));
            assert_eq!(out.status.code(), Some(0), "{tool}: {combined}");
            assert!(
                !combined.contains("REPOSITORY_TRUST_REQUIRED"),
                "{tool}: {combined}"
            );
        }
        assert!(
            !dir.path().join(".git/gitpulse").exists(),
            "read-only inert checks must not write under .git/gitpulse/"
        );
    }
}

#[cfg(not(feature = "gui"))]
mod headless_build {
    use super::*;
    use std::io::Write;

    /// A headless build has no Waylode desktop app to open, so its refusal
    /// names `waylode-mcp trust` and never points at the desktop app.
    #[test]
    fn the_headless_refusal_omits_the_desktop_app() {
        let dir = tempfile::tempdir().unwrap();
        let status = Command::new("git")
            .args(["init", "-q"])
            .arg(dir.path())
            .status_locked()
            .unwrap();
        assert!(status.success());
        std::fs::OpenOptions::new()
            .append(true)
            .open(dir.path().join(".git/config"))
            .unwrap()
            .write_all(b"[core]\n\thooksPath = hooks-elsewhere\n")
            .unwrap();
        let repo = dir.path().to_str().unwrap();
        let out = mcp(
            &["call", "waylode_status", &format!("repo_path={repo}")],
            &[],
        );
        let text = format!("{}{}", stdout(&out), stderr(&out));
        assert!(text.contains("REPOSITORY_TRUST_REQUIRED"), "{text}");
        assert!(text.contains("waylode-mcp trust"), "{text}");
        assert!(!text.contains("in Waylode and trust it"), "{text}");
        assert!(!text.contains("--yes"), "{text}");
    }
}
