// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Pre-execution shell wrapper mode (`waylode-shell-gate`) for `waylode-hook`.
//!
//! Non-Claude local agents (`codex`, `grok`, ACP) do not accept Claude Code's
//! inline `--settings` `PreToolUse` hooks. When `waylode-hook` is verified,
//! Waylode launches those local agents with `SHELL` pointing at
//! `<state_dir>/shell-gate/waylode-shell-gate` (a symlink to `waylode-hook`)
//! and records the real shell in [`REAL_SHELL_ENV`].
//!
//! On every invocation:
//! 1. If [`ACTIVE_ENV`] is `"1"` (recursion sentinel set while `waylode-hook`
//!    itself evaluates a command), immediately `exec` the real shell.
//! 2. Interactive / login shells or script invocations without `-c` immediately
//!    `exec` the real shell untouched.
//! 3. For `sh -c <cmd>` / `bash -c <cmd>` / `$SHELL -c <cmd>` (including
//!    combined short flags like `-lc`), submit `<cmd>` and `cwd` to
//!    `command_gate_call_with_steward`.
//!    - On [`PermissionDecision::Deny`], print the refusal to stderr and exit
//!      with code [`EXEC_DENIED_EXIT_CODE`] (`126`) before executing the shell.
//!    - Otherwise, `exec` the real shell with the exact original arguments,
//!      preserving stdout, stderr, TTY, quoting, and exit code.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// Explicit subcommand / symlink basename for invoking the shell gate:
/// `waylode-hook waylode-shell-gate [sh|bash] -c <command>`.
pub const SUBCOMMAND: &str = super::BINARY_MODE_SHELL_GATE;

/// Environment variable recording the real shell path to delegate to once the
/// gate allows execution (or for interactive / recursive invocations).
pub const REAL_SHELL_ENV: &str = "WAYLODE_SHELL_GATE_REAL_SHELL";

/// Re-entrancy sentinel set while `waylode-hook` is evaluating a command so
/// internal subprocesses (such as `git` or `manvi`) never recurse back through
/// `waylode-shell-gate`.
pub const ACTIVE_ENV: &str = "WAYLODE_SHELL_GATE_ACTIVE";

/// POSIX exit code for "command invoked cannot execute" (permission / gate refusal).
pub const EXEC_DENIED_EXIT_CODE: i32 = 126;

/// Subdirectory under Waylode's state directory holding the `waylode-shell-gate` symlink.
const BIN_DIR_NAME: &str = "shell-gate";

/// Returns `<config_dir>/shell-gate`.
pub fn bin_dir(config_dir: &Path) -> PathBuf {
    config_dir.join(BIN_DIR_NAME)
}

/// Returns `<config_dir>/shell-gate/waylode-shell-gate`.
pub fn shim_path(config_dir: &Path) -> PathBuf {
    bin_dir(config_dir).join(SUBCOMMAND)
}

/// Whether `path` points to this wrapper or `waylode-hook` itself, so we never
/// recursively delegate to ourselves.
fn is_self_wrapper(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            matches!(
                name,
                SUBCOMMAND | "waylode-hook" | "waylode-hook.exe" | "gitpulse-hook"
            )
        })
}

/// Resolves the real shell executable to delegate to, ensuring it never points
/// back to `waylode-shell-gate` or `waylode-hook`.
pub fn resolve_real_shell(
    explicit_real_shell: Option<&OsStr>,
    current_shell: Option<&OsStr>,
    invocation_shell: Option<&str>,
) -> PathBuf {
    if let Some(shell) = invocation_shell.filter(|s| !s.is_empty()) {
        let candidate = match shell {
            "sh" => PathBuf::from("/bin/sh"),
            "bash" => {
                if Path::new("/bin/bash").is_file() {
                    PathBuf::from("/bin/bash")
                } else {
                    PathBuf::from("bash")
                }
            }
            other => PathBuf::from(other),
        };
        if !is_self_wrapper(&candidate) {
            return candidate;
        }
    }
    for candidate in [explicit_real_shell, current_shell].into_iter().flatten() {
        if candidate.is_empty() {
            continue;
        }
        let path = PathBuf::from(candidate);
        if !is_self_wrapper(&path) {
            return path;
        }
    }
    PathBuf::from("/bin/sh")
}

/// Checks whether `link` reaches a verified `waylode-hook` binary advertising
/// `waylode-shell-gate`.
#[cfg(unix)]
fn check_link(link: &Path) -> crate::sysload::lease::HookCheck {
    use crate::sysload::lease::{check_hook_mode, HookCheck};
    match std::fs::canonicalize(link) {
        Ok(target) if target.is_file() => check_hook_mode(&target, SUBCOMMAND),
        Ok(_) => HookCheck::NotAWrapper(format!("{} does not point at a file", link.display())),
        Err(e) => HookCheck::NotAWrapper(format!("cannot follow {}: {e}", link.display())),
    }
}

/// Ensures `<config_dir>/shell-gate/waylode-shell-gate` is an atomic symlink
/// pointing to `hook`, after verifying that `hook` serves `waylode-shell-gate`.
#[cfg(unix)]
pub fn ensure_link(config_dir: &Path, hook: &Path) -> Result<PathBuf, String> {
    use crate::sysload::lease::HookCheck;
    let bin = bin_dir(config_dir);
    let link = bin.join(SUBCOMMAND);
    match check_link(hook) {
        HookCheck::Serves => {}
        HookCheck::Unverified(why) => {
            return Err(format!(
                "{} could not be verified as a shell gate wrapper: {why}",
                hook.display()
            ));
        }
        HookCheck::NotAWrapper(why) => {
            if link.symlink_metadata().is_ok()
                && matches!(check_link(&link), HookCheck::NotAWrapper(_))
            {
                let _ = std::fs::remove_file(&link);
            }
            return Err(why);
        }
    }
    std::fs::create_dir_all(config_dir)
        .map_err(|e| format!("cannot create {}: {e}", config_dir.display()))?;
    super::advisory_once::private_dir(&bin)
        .map_err(|why| format!("cannot use {}: {why}", bin.display()))?;
    if std::fs::read_link(&link).is_ok_and(|target| target == hook) {
        return Ok(link);
    }
    let tmp = bin.join(format!(".{SUBCOMMAND}.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    std::os::unix::fs::symlink(hook, &tmp)
        .map_err(|e| format!("cannot link {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &link).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("cannot replace {}: {e}", link.display())
    })?;
    Ok(link)
}

/// Materializes the `waylode-shell-gate` symlink for `hook` and returns the
/// `SHELL` and [`REAL_SHELL_ENV`] overrides to attach to a local non-Claude
/// agent launch.
pub fn launch_env_for_binary(
    config_dir: Option<&Path>,
    hook: &Path,
    current_shell: Option<&OsStr>,
    existing_real_shell: Option<&OsStr>,
) -> Result<Vec<(String, String)>, String> {
    #[cfg(unix)]
    {
        let dir = config_dir.ok_or_else(|| {
            "Waylode state directory is unavailable for shell gate shim".to_owned()
        })?;
        let link = ensure_link(dir, hook)?;
        let real_shell = resolve_real_shell(existing_real_shell, current_shell, None);
        Ok(vec![
            ("SHELL".to_owned(), link.to_string_lossy().into_owned()),
            (
                REAL_SHELL_ENV.to_owned(),
                real_shell.to_string_lossy().into_owned(),
            ),
        ])
    }
    #[cfg(not(unix))]
    {
        let _ = (config_dir, hook, current_shell, existing_real_shell);
        Err("shell wrapper gating is only supported on Unix".to_owned())
    }
}

/// Parsed `waylode-shell-gate` invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedShellCall {
    /// Optional explicit shell (`sh`, `bash`, `/bin/sh`, `/bin/bash`) when
    /// invoked via `waylode-hook waylode-shell-gate <shell> -c <cmd>`.
    pub explicit_shell: Option<String>,
    /// Exact arguments to pass to the real shell on allow or passthrough.
    pub shell_args: Vec<OsString>,
    /// Command string extracted from `-c` (or combined short flags like `-lc`),
    /// or `None` for interactive/login shells and script files.
    pub command: Option<String>,
}

/// Recognizes whether `argv` invokes `waylode-shell-gate` (either via the
/// `waylode-shell-gate` symlink basename or `waylode-hook waylode-shell-gate`).
pub fn parse_invocation(argv: &[OsString]) -> Option<ParsedShellCall> {
    let name = Path::new(argv.first()?)
        .file_name()?
        .to_string_lossy()
        .into_owned();
    let (explicit_mode, raw_args) = if name == SUBCOMMAND {
        (false, &argv[1..])
    } else if argv.get(1).map(OsString::as_os_str) == Some(OsStr::new(SUBCOMMAND)) {
        let rest = &argv[2..];
        let rest = match rest.first() {
            Some(first) if first == "--" => &rest[1..],
            _ => rest,
        };
        (true, rest)
    } else {
        return None;
    };

    let (explicit_shell, shell_args) = if explicit_mode {
        if let Some(first) = raw_args.first().and_then(|s| s.to_str()) {
            if is_supported_shell_token(first) {
                (Some(first.to_owned()), raw_args[1..].to_vec())
            } else {
                (None, raw_args.to_vec())
            }
        } else {
            (None, raw_args.to_vec())
        }
    } else {
        (None, raw_args.to_vec())
    };

    let command = extract_dash_c_command(&shell_args);
    Some(ParsedShellCall {
        explicit_shell,
        shell_args,
        command,
    })
}

fn is_supported_shell_token(token: &str) -> bool {
    matches!(
        token,
        "sh" | "bash" | "/bin/sh" | "/bin/bash" | "/usr/bin/sh" | "/usr/bin/bash"
    )
}

/// Extracts the command string from a POSIX `sh`/`bash` `-c` invocation
/// (including combined short flags such as `-lc`, `-cl`, `-ec`, `-xc`).
/// Returns `None` for interactive shells, login shells without `-c`, or script
/// file executions.
pub fn extract_dash_c_command(args: &[OsString]) -> Option<String> {
    let mut i = 0usize;
    while i < args.len() {
        let word = args[i].to_string_lossy();
        if word == "--" {
            return None;
        }
        if word.starts_with("--") {
            // Long shell flags like `--login`, `--noprofile`, `--norc`.
            i += 1;
            continue;
        }
        if word.starts_with('-') && word.len() > 1 {
            let flags = &word[1..];
            if flags.contains('c') {
                // Command string is the next argument (skipping an optional `--`
                // option terminator right after `-c`).
                let mut next = i + 1;
                if args.get(next).is_some_and(|arg| arg == "--") {
                    next += 1;
                }
                return args.get(next).map(|arg| arg.to_string_lossy().into_owned());
            }
            if flags.contains('o') {
                // `-o <option_name>` consumes the following argument.
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        // First non-option token before `-c` is a script filename.
        return None;
    }
    None
}

/// Extracts the denial message if `output` carries `PermissionDecision::Deny`.
pub(crate) fn denial_reason(output: &super::HookOutput) -> Option<String> {
    let specific = output.hook_specific_output.as_ref()?;
    if specific.permission_decision != Some(super::PermissionDecision::Deny) {
        return None;
    }
    let reason = specific
        .permission_decision_reason
        .as_deref()
        .or(output.system_message.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Command blocked by Waylode command gate.");
    Some(reason.to_owned())
}

/// Entrypoint called from `waylode-hook`'s `main()` before `start_deadline()`.
/// Returns `Some(exit_code)` when this process was invoked as
/// `waylode-shell-gate` (or `waylode-hook waylode-shell-gate`), and `None`
/// otherwise.
#[cfg(unix)]
pub fn maybe_run() -> Option<i32> {
    let argv: Vec<OsString> = std::env::args_os().collect();
    let parsed = parse_invocation(&argv)?;
    Some(unix_impl::run(parsed))
}

#[cfg(unix)]
mod unix_impl {
    use super::*;
    use std::io::Write;
    use std::os::unix::process::CommandExt;

    pub(super) fn run(parsed: ParsedShellCall) -> i32 {
        let explicit_real = std::env::var_os(REAL_SHELL_ENV);
        let current_shell = std::env::var_os("SHELL");
        let real_shell = resolve_real_shell(
            explicit_real.as_deref(),
            current_shell.as_deref(),
            parsed.explicit_shell.as_deref(),
        );

        // Recursion sentinel: any subprocess spawned while `waylode-hook` is
        // evaluating a command delegates straight to the real shell.
        if std::env::var_os(ACTIVE_ENV).is_some_and(|v| v == "1") {
            return exec_real_shell(&real_shell, &parsed.shell_args, false);
        }

        // Interactive / login shells and script files delegate directly.
        let Some(command) = parsed.command else {
            return exec_real_shell(&real_shell, &parsed.shell_args, true);
        };

        // Guard against recursive shell-gate calls from any child process
        // spawned while the command gate evaluates this command.
        std::env::set_var(ACTIVE_ENV, "1");
        super::super::start_deadline();

        let cwd = std::env::current_dir()
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let session_id = crate::env_compat::var_compat("WAYLODE_SESSION_ID", "GITPULSE_SESSION_ID")
            .unwrap_or_default();
        let input = super::super::HookInput {
            hook_event_name: super::super::PRE_TOOL_USE.to_string(),
            session_id,
            cwd,
            tool_name: "Bash".to_string(),
            command,
            ..Default::default()
        };

        let output = super::super::command_gate_call_for_shell_gate(&input);
        crate::harness::sidecar::shutdown_for_hook_exit();
        let _ = crate::procguard::reap_all(crate::procguard::CHILD_GRACE);

        if let Some(reason) = denial_reason(&output) {
            let _ = writeln!(std::io::stderr(), "waylode-shell-gate: {reason}");
            return EXEC_DENIED_EXIT_CODE;
        }

        exec_real_shell(&real_shell, &parsed.shell_args, true)
    }

    fn exec_real_shell(real_shell: &Path, args: &[OsString], clear_active: bool) -> i32 {
        let mut cmd = std::process::Command::new(real_shell);
        cmd.args(args);
        if clear_active {
            cmd.env_remove(ACTIVE_ENV);
        }
        let err = cmd.exec();
        let _ = writeln!(
            std::io::stderr(),
            "waylode-shell-gate: failed to exec {}: {err}",
            real_shell.display()
        );
        127
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn parse_invocation_recognizes_symlink_and_subcommand_forms() {
        let via_symlink = parse_invocation(&os(&[
            "/tmp/shell-gate/waylode-shell-gate",
            "-lc",
            "echo hello",
        ]))
        .expect("symlink invocation");
        assert_eq!(via_symlink.explicit_shell, None);
        assert_eq!(via_symlink.shell_args, os(&["-lc", "echo hello"]));
        assert_eq!(via_symlink.command.as_deref(), Some("echo hello"));

        let via_subcommand = parse_invocation(&os(&[
            "/usr/local/bin/waylode-hook",
            "waylode-shell-gate",
            "sh",
            "-c",
            "rm -rf /",
        ]))
        .expect("subcommand invocation");
        assert_eq!(via_subcommand.explicit_shell.as_deref(), Some("sh"));
        assert_eq!(via_subcommand.shell_args, os(&["-c", "rm -rf /"]));
        assert_eq!(via_subcommand.command.as_deref(), Some("rm -rf /"));

        let via_bash = parse_invocation(&os(&[
            "waylode-hook",
            "waylode-shell-gate",
            "bash",
            "-c",
            "printf hi",
        ]))
        .expect("bash subcommand invocation");
        assert_eq!(via_bash.explicit_shell.as_deref(), Some("bash"));
        assert_eq!(via_bash.command.as_deref(), Some("printf hi"));

        assert!(parse_invocation(&os(&["waylode-hook", "command-gate"])).is_none());
    }

    #[test]
    fn interactive_login_and_script_invocations_bypass_command_extraction() {
        assert_eq!(extract_dash_c_command(&os(&[])), None);
        assert_eq!(extract_dash_c_command(&os(&["-l"])), None);
        assert_eq!(extract_dash_c_command(&os(&["-i"])), None);
        assert_eq!(extract_dash_c_command(&os(&["--login"])), None);
        assert_eq!(
            extract_dash_c_command(&os(&["script.sh", "-c", "hi"])),
            None
        );
        assert_eq!(extract_dash_c_command(&os(&["--", "-c", "hi"])), None);
        assert_eq!(
            extract_dash_c_command(&os(&["-o", "pipefail", "-c", "echo ok"])).as_deref(),
            Some("echo ok")
        );
        assert_eq!(
            extract_dash_c_command(&os(&["-c", "--", "echo ok"])).as_deref(),
            Some("echo ok")
        );
    }

    #[test]
    fn resolve_real_shell_never_selects_wrapper_itself() {
        let shim = OsStr::new("/Users/me/.waylode/shell-gate/waylode-shell-gate");
        let hook = OsStr::new("/Applications/Waylode.app/Contents/MacOS/waylode-hook");
        assert_eq!(
            resolve_real_shell(Some(shim), Some(hook), None),
            PathBuf::from("/bin/sh")
        );
        assert_eq!(
            resolve_real_shell(Some(OsStr::new("/bin/zsh")), Some(shim), None),
            PathBuf::from("/bin/zsh")
        );
        assert_eq!(
            resolve_real_shell(None, Some(OsStr::new("/bin/bash")), Some("sh")),
            PathBuf::from("/bin/sh")
        );
    }
}
