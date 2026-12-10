//! The `gate-bin` PATH wrapper for high-risk binaries (`git`, `rm`, `mv`, `dd`,
//! `chmod`, `chown`, `kill`, `pkill`, `killall`, `curl`, `wget`).
//!
//! # Why a wrapper on PATH
//!
//! Non-Claude agent sessions (`codex`, `grok`, `agy`, `manvi`) and Antigravity
//! IDE `<= 2.32.1` do not all support a blocking `PreToolUse` hook. Prepending
//! `<config>/gate-bin` (symlinks to `waylode-hook`) to an agent session's `PATH`
//! routes high-risk commands through [`super::gate_child_command`] (Signal Guard
//! and destructive-command policy) before `exec`ing the real binary past
//! `gate-bin`.
//!
//! # Recursion safety
//!
//! Before calling `gate_child_command` and before `exec`ing the real binary, the
//! wrapper sets `WAYLODE_GATE_HELD=1` and resolves the target binary skipping
//! `<config>/gate-bin`, `WAYLODE_GATE_BIN`, and `waylode-hook` itself. Nested
//! invocations (such as `git` spawned internally during policy evaluation) see
//! `WAYLODE_GATE_HELD` and `exec` the real binary immediately without looping.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};

pub use super::gate_env::{bin_dir, BIN_ENV, HELD_ENV, PROGRAMS, SUBCOMMAND};
use super::lease_wrapper::{exec, exec_env, resolve_program};

/// Exit code returned when `gate_child_command` refuses a command.
pub const EXIT_DENIED: i32 = 126;

/// `(program, args)` when this process was started as a command-gate wrapper:
/// via a symlink in `gate-bin` (e.g. `git`, `rm`) or as
/// `waylode-hook gate [--] <program> [args...]`.
#[must_use]
pub fn invocation(argv: &[OsString]) -> Option<(String, Vec<OsString>)> {
    let name = Path::new(argv.first()?)
        .file_name()?
        .to_string_lossy()
        .into_owned();
    if PROGRAMS.contains(&name.as_str()) {
        return Some((name, argv[1..].to_vec()));
    }
    if argv.get(1).map(OsString::as_os_str) != Some(OsStr::new(SUBCOMMAND)) {
        return None;
    }
    let rest = &argv[2..];
    let rest = match rest.first() {
        Some(first) if first == "--" => &rest[1..],
        _ => rest,
    };
    let program = rest.first()?.to_string_lossy().into_owned();
    let program = Path::new(&program)
        .file_name()?
        .to_string_lossy()
        .into_owned();
    Some((program, rest[1..].to_vec()))
}

/// Formats `program` and `args` into a command line string suitable for
/// [`super::gate_child_command`]. Arguments containing whitespace or shell
/// metacharacters are single-quoted so command parsers preserve token boundaries.
#[must_use]
pub fn format_command(program: &str, args: &[OsString]) -> String {
    let mut out = String::from(program);
    for arg in args {
        out.push(' ');
        let word = arg.to_string_lossy();
        if word.is_empty()
            || word.chars().any(|c| {
                c.is_whitespace()
                    || matches!(
                        c,
                        '\'' | '"'
                            | '\\'
                            | '$'
                            | '`'
                            | ';'
                            | '&'
                            | '|'
                            | '<'
                            | '>'
                            | '('
                            | ')'
                            | '*'
                            | '?'
                            | '['
                            | ']'
                    )
            })
        {
            out.push('\'');
            for ch in word.chars() {
                if ch == '\'' {
                    out.push_str("'\\''");
                } else {
                    out.push(ch);
                }
            }
            out.push('\'');
        } else {
            out.push_str(&word);
        }
    }
    out
}

/// Returns `true` when every binary in [`PROGRAMS`] exists in `bin` and
/// resolves to a regular file.
#[must_use]
pub fn links_ready(bin: &Path) -> bool {
    PROGRAMS.iter().all(|name| {
        let link = bin.join(name);
        link.symlink_metadata().is_ok()
            && std::fs::canonicalize(&link).is_ok_and(|target| target.is_file())
    })
}

/// Creates `<config>/gate-bin/<program>` symlinks to `hook` for every binary in
/// [`PROGRAMS`], replacing stale or missing links atomically via rename.
pub fn ensure_links(config_dir: &Path, hook: &Path) -> Result<(), String> {
    if !hook.is_file() {
        return Err(format!(
            "{} does not exist, so gate-bin links cannot point at it",
            hook.display()
        ));
    }
    let bin = bin_dir(config_dir);
    std::fs::create_dir_all(config_dir)
        .map_err(|e| format!("cannot create {}: {e}", config_dir.display()))?;
    super::advisory_once::private_dir(&bin)
        .map_err(|why| format!("cannot use {}: {why}", bin.display()))?;
    for name in PROGRAMS {
        let link = bin.join(name);
        if std::fs::read_link(&link).is_ok_and(|target| target == hook) {
            continue;
        }
        let tmp = bin.join(format!(".{name}.{}.tmp", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        std::os::unix::fs::symlink(hook, &tmp)
            .map_err(|e| format!("cannot link {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &link).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("cannot replace {}: {e}", link.display())
        })?;
    }
    Ok(())
}

fn say_stderr(line: &str) {
    let _ = writeln!(std::io::stderr(), "{line}");
}

fn finish(err: std::io::Error, real: &Path) -> i32 {
    say_stderr(&format!(
        "waylode-hook gate: could not run {}: {err}",
        real.display()
    ));
    if err.kind() == std::io::ErrorKind::NotFound {
        127
    } else {
        126
    }
}

/// Runs the command-gate wrapper if this process was invoked as one. Returns
/// `None` when the binary was invoked as a normal hook subcommand.
pub fn maybe_run() -> Option<i32> {
    let argv: Vec<OsString> = std::env::args_os().collect();
    let (program, args) = invocation(&argv)?;
    Some(run(&program, &args))
}

fn run(program: &str, args: &[OsString]) -> i32 {
    let config = crate::tool_config::default_config_dir();
    let own_exe = std::env::current_exe().unwrap_or_default();
    let mut skip: Vec<PathBuf> = Vec::new();
    if let Some(config) = &config {
        skip.push(bin_dir(config));
    }
    if let Some(bin) = std::env::var_os(BIN_ENV) {
        skip.push(PathBuf::from(bin));
    }
    let real =
        std::env::var_os("PATH").and_then(|path| resolve_program(program, &path, &skip, &own_exe));
    let Some(real) = real else {
        say_stderr(&format!(
            "waylode-hook gate: no {program} found on PATH (past Waylode's gate-bin); nothing was run"
        ));
        return 127;
    };

    let base_env: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    let nested = std::env::var_os(HELD_ENV).is_some_and(|v| !v.is_empty());
    if nested {
        return finish(exec(&real, program, args, base_env), &real);
    }

    // Set the recursion guard before calling `gate_child_command` so any
    // internal subprocess (such as `git` invoked during policy evaluation)
    // passes straight through without looping back into `gate-bin`.
    std::env::set_var(HELD_ENV, "1");

    let cwd = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let command = format_command(program, args);
    if let Err(reason) = super::gate_child_command(&cwd, &command) {
        say_stderr(&format!("waylode-hook gate: blocked `{command}`: {reason}"));
        return EXIT_DENIED;
    }

    let env = exec_env(base_env, &[(HELD_ENV, "1".to_string())], &[]);
    finish(exec(&real, program, args, env), &real)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn os(words: &[&str]) -> Vec<OsString> {
        words.iter().map(OsString::from).collect()
    }

    #[test]
    fn invocation_matches_all_high_risk_symlinks_and_explicit_subcommand() {
        for prog in PROGRAMS {
            let argv = os(&[&format!("/x/gate-bin/{prog}"), "--version"]);
            assert_eq!(
                invocation(&argv),
                Some((prog.to_string(), os(&["--version"])))
            );
        }
        assert_eq!(
            invocation(&os(&[
                "waylode-hook",
                "gate",
                "--",
                "git",
                "push",
                "--force"
            ])),
            Some(("git".to_string(), os(&["push", "--force"])))
        );
        assert_eq!(
            invocation(&os(&["waylode-hook", "gate", "rm", "-rf", "/"])),
            Some(("rm".to_string(), os(&["-rf", "/"])))
        );
        assert_eq!(invocation(&os(&["waylode-hook", "command-gate"])), None);
        assert_eq!(invocation(&os(&["/x/lease-bin/cargo", "build"])), None);
    }

    #[test]
    fn format_command_preserves_plain_flags_and_quotes_special_args() {
        assert_eq!(
            format_command("git", &os(&["push", "--force", "origin", "main"])),
            "git push --force origin main"
        );
        assert_eq!(format_command("rm", &os(&["-rf", "/"])), "rm -rf /");
        assert_eq!(
            format_command("git", &os(&["commit", "-m", "hello world"])),
            "git commit -m 'hello world'"
        );
        assert_eq!(
            format_command("git", &os(&["commit", "-m", "don't"])),
            "git commit -m 'don'\\''t'"
        );
    }

    #[test]
    fn ensure_links_creates_all_program_symlinks_and_launch_env_prepends_gate_bin() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let fake_hook = dir.path().join("waylode-hook");
        std::fs::write(&fake_hook, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&fake_hook, std::fs::Permissions::from_mode(0o755)).unwrap();

        ensure_links(&config, &fake_hook).unwrap();
        let gate_bin = bin_dir(&config);
        assert!(links_ready(&gate_bin));
        for prog in PROGRAMS {
            assert_eq!(std::fs::read_link(gate_bin.join(prog)).unwrap(), fake_hook);
        }

        let env = super::super::gate_env::launch_env(
            Some(&config),
            Some(OsStr::new("/usr/bin:/bin")),
            true,
        );
        let path_val = env
            .iter()
            .find(|(k, _)| *k == "PATH")
            .and_then(|(_, v)| v.as_ref())
            .expect("PATH set");
        let first = std::env::split_paths(path_val).next().unwrap();
        assert_eq!(first, gate_bin);
        assert!(env
            .iter()
            .any(|(k, v)| *k == BIN_ENV && v.as_deref() == Some(gate_bin.as_os_str())));
        assert!(env.iter().any(|(k, v)| *k == HELD_ENV && v.is_none()));
    }

    #[test]
    fn resolve_program_skips_gate_bin_and_finds_real_binary() {
        let dir = tempfile::tempdir().unwrap();
        let gate_bin = dir.path().join("gate-bin");
        let real_bin = dir.path().join("real-bin");
        std::fs::create_dir_all(&gate_bin).unwrap();
        std::fs::create_dir_all(&real_bin).unwrap();

        let fake_hook = dir.path().join("waylode-hook");
        std::fs::write(&fake_hook, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&fake_hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(&fake_hook, gate_bin.join("git")).unwrap();

        let real_git = real_bin.join("git");
        std::fs::write(&real_git, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&real_git, std::fs::Permissions::from_mode(0o755)).unwrap();

        let path = std::env::join_paths([&gate_bin, &real_bin]).unwrap();
        let resolved = resolve_program("git", &path, &[gate_bin], &fake_hook).unwrap();
        assert_eq!(resolved, real_git);
    }
}
