//! POSIX-compatible `$SHELL` proxy for Waylode-launched agent sessions.
//!
//! # Why a `$SHELL` proxy
//!
//! Non-Claude coding agents (Codex, Grok, Antigravity) — and subshells spawned
//! via `$SHELL -c` — do not all run Waylode's `PreToolUse` hook. Injecting
//! `SHELL=<config>/shell-proxy/waylode-shell-proxy` (a symlink to
//! `waylode-hook`) alongside `WAYLODE_REAL_SHELL=<real-shell>` routes every
//! `$SHELL -c <command>` invocation through [`super::gate_child_command`]
//! before `exec`ing the user's real shell, while plain user-opened shell tabs
//! keep their unmodified `SHELL`, `BASH_ENV`, and `ZDOTDIR`.
//!
//! # Process transparency
//!
//! When a command is allowed (or when an interactive shell is passed through),
//! this module replaces the process image with `WAYLODE_REAL_SHELL` via
//! `exec`, preserving exit codes, stdin/stdout/stderr descriptors, and signal
//! delivery natively.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Explicit subcommand name: `waylode-hook shell-proxy -c <command>`.
pub const SUBCOMMAND: &str = "shell-proxy";

/// Symlink basename placed in `<config>/shell-proxy/` and exported as `$SHELL`.
pub const PROXY_BIN_NAME: &str = "waylode-shell-proxy";

/// Original user shell preserved across agent launches.
pub const REAL_SHELL_ENV: &str = "WAYLODE_REAL_SHELL";

/// Recursion guard set while gating or inside an already-proxied shell.
pub const ACTIVE_ENV: &str = "WAYLODE_SHELL_PROXY_ACTIVE";

/// Saved user `BASH_ENV` sourced before installing the bash preexec gate.
pub const USER_BASH_ENV: &str = "WAYLODE_PROXY_USER_BASH_ENV";

/// Saved user `ZDOTDIR` sourced before installing the zsh preexec gate.
pub const USER_ZDOTDIR_ENV: &str = "WAYLODE_PROXY_USER_ZDOTDIR";

/// Path to the materialized bash preexec gate script.
pub const PROXY_BASH_ENV_PATH: &str = "WAYLODE_PROXY_BASH_ENV";

/// Path to the materialized zsh `ZDOTDIR` preexec gate directory.
pub const PROXY_ZDOTDIR_PATH: &str = "WAYLODE_PROXY_ZDOTDIR";

/// POSIX exit status for a command refused by policy.
pub const EXIT_BLOCKED: i32 = 126;

/// POSIX exit status when the underlying real shell cannot be executed.
pub const EXIT_NOT_FOUND: i32 = 127;

const FALLBACK_SHELL: &str = "/bin/sh";

const BASH_ENV_SCRIPT: &str = r#"# Managed by Waylode shell-proxy preexec gate.
if [ -n "${WAYLODE_PROXY_USER_BASH_ENV:-}" ] && [ -r "${WAYLODE_PROXY_USER_BASH_ENV}" ]; then
  . "${WAYLODE_PROXY_USER_BASH_ENV}"
fi
if [ -z "${__WAYLODE_SHELL_PROXY_HOOK:-}" ] && [ -n "${BASH_VERSION:-}" ]; then
  __WAYLODE_SHELL_PROXY_HOOK=1
  __waylode_shell_proxy_bin="${WAYLODE_SHELL_PROXY_BIN:-${SHELL:-}}"
  __waylode_preexec_gate() {
    local cmd="$1"
    case "$cmd" in
      ""|__waylode_*|PROMPT_COMMAND*) return 0 ;;
    esac
    if [ -n "$__waylode_shell_proxy_bin" ] && [ -x "$__waylode_shell_proxy_bin" ]; then
      "$__waylode_shell_proxy_bin" --check "$cmd" || return 1
    fi
    return 0
  }
  if [[ $- == *i* ]]; then
    shopt -s extdebug 2>/dev/null || true
    trap '__waylode_preexec_gate "$BASH_COMMAND"' DEBUG
  fi
fi
"#;

const ZSH_ENV_SCRIPT: &str = r#"# Managed by Waylode shell-proxy preexec gate.
__wl_proxy_zdotdir="${ZDOTDIR:-}"
__wl_user_zdotdir="${WAYLODE_PROXY_USER_ZDOTDIR:-}"
if [[ -n "$__wl_user_zdotdir" ]]; then
  export ZDOTDIR="$__wl_user_zdotdir"
else
  unset ZDOTDIR
fi
if [[ -f "${ZDOTDIR:-$HOME}/.zshenv" ]]; then
  builtin source "${ZDOTDIR:-$HOME}/.zshenv"
fi
if [[ -o interactive ]]; then
  export __WAYLODE_PROXY_REAL_ZDOTDIR="${ZDOTDIR:-$HOME}"
  export ZDOTDIR="${WAYLODE_PROXY_ZDOTDIR:-$__wl_proxy_zdotdir}"
fi
unset __wl_proxy_zdotdir __wl_user_zdotdir
"#;

const ZSH_PROFILE_SCRIPT: &str = r#"# Managed by Waylode shell-proxy preexec gate.
if [[ -f "${__WAYLODE_PROXY_REAL_ZDOTDIR:-$HOME}/.zprofile" ]]; then
  ZDOTDIR="${__WAYLODE_PROXY_REAL_ZDOTDIR:-$HOME}" builtin source "${__WAYLODE_PROXY_REAL_ZDOTDIR:-$HOME}/.zprofile"
fi
"#;

const ZSH_LOGIN_SCRIPT: &str = r#"# Managed by Waylode shell-proxy preexec gate.
__wl_user_zdotdir="${WAYLODE_PROXY_USER_ZDOTDIR:-}"
if [[ -n "${__WAYLODE_PROXY_REAL_ZDOTDIR:-}" ]]; then
  if [[ "${__WAYLODE_PROXY_REAL_ZDOTDIR}" == "${HOME}" && -z "$__wl_user_zdotdir" ]]; then
    unset ZDOTDIR
  else
    export ZDOTDIR="${__WAYLODE_PROXY_REAL_ZDOTDIR}"
  fi
fi
unset __wl_user_zdotdir
if [[ -f "${__WAYLODE_PROXY_REAL_ZDOTDIR:-$HOME}/.zlogin" ]]; then
  builtin source "${__WAYLODE_PROXY_REAL_ZDOTDIR:-$HOME}/.zlogin"
fi
unset __WAYLODE_PROXY_REAL_ZDOTDIR
"#;

const ZSH_RC_SCRIPT: &str = r#"# Managed by Waylode shell-proxy preexec gate.
__wl_user_zdotdir="${WAYLODE_PROXY_USER_ZDOTDIR:-}"
if [[ -n "${__WAYLODE_PROXY_REAL_ZDOTDIR:-}" ]]; then
  if [[ "${__WAYLODE_PROXY_REAL_ZDOTDIR}" == "${HOME}" && -z "$__wl_user_zdotdir" ]]; then
    unset ZDOTDIR
  else
    export ZDOTDIR="${__WAYLODE_PROXY_REAL_ZDOTDIR}"
  fi
fi
unset __wl_user_zdotdir
if [[ -f "${__WAYLODE_PROXY_REAL_ZDOTDIR:-$HOME}/.zshrc" ]]; then
  builtin source "${__WAYLODE_PROXY_REAL_ZDOTDIR:-$HOME}/.zshrc"
fi
if [[ -o interactive && -z "${__WAYLODE_SHELL_PROXY_HOOK:-}" ]]; then
  typeset -g __WAYLODE_SHELL_PROXY_HOOK=1
  __waylode_zsh_preexec_gate() {
    local cmd="$1"
    local proxy_bin="${WAYLODE_SHELL_PROXY_BIN:-${SHELL:-}}"
    if [[ -n "$cmd" && -n "$proxy_bin" && -x "$proxy_bin" ]]; then
      if ! "$proxy_bin" --check "$cmd"; then
        kill -INT $$
      fi
    fi
  }
  autoload -Uz add-zsh-hook
  add-zsh-hook preexec __waylode_zsh_preexec_gate
fi
"#;

/// Materialized on-disk proxy wrapper and preexec scripts under `<config>/shell-proxy`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyAssets {
    pub proxy_bin: PathBuf,
    pub bash_env: PathBuf,
    pub zsh_dir: PathBuf,
}

/// Runs the shell proxy if this process was invoked as `waylode-shell-proxy`
/// or `waylode-hook shell-proxy`.
///
/// Returns `None` when this process is a normal hook invocation so
/// `waylode-hook` proceeds to its hook dispatcher. Returns `Some(exit_code)`
/// when handled (allowed commands `exec` the real shell and never return).
pub fn maybe_run() -> Option<i32> {
    let argv: Vec<OsString> = std::env::args_os().collect();
    let args = invocation(&argv)?;
    Some(run(&args))
}

/// Extracts the shell arguments if `argv` invokes the shell proxy via either
/// the `waylode-shell-proxy` symlink or the `shell-proxy` subcommand.
pub fn invocation(argv: &[OsString]) -> Option<Vec<OsString>> {
    let prog_name = argv
        .first()
        .and_then(|arg| Path::new(arg).file_name())
        .and_then(OsStr::to_str);
    if prog_name == Some(PROXY_BIN_NAME) {
        return Some(argv.get(1..).unwrap_or_default().to_vec());
    }
    if argv.get(1).and_then(|arg| arg.to_str()) == Some(SUBCOMMAND) {
        return Some(argv.get(2..).unwrap_or_default().to_vec());
    }
    None
}

/// Extracts the command string passed to a POSIX `-c` shell invocation.
///
/// Recognizes standalone `-c`, combined short flags such as `-lc` or `-ec`,
/// option arguments such as `-o pipefail -c <cmd>`, long flags such as
/// `--login -c <cmd>`, and `--` option terminators. Returns `None` for
/// interactive shells or script-file invocations.
pub fn extract_c_command(args: &[OsString]) -> Option<String> {
    let mut found_c = false;
    let mut expect_opt_arg = false;
    let mut after_double_dash = false;

    for raw in args {
        let arg = raw.to_string_lossy();
        if after_double_dash {
            return found_c.then(|| arg.into_owned());
        }
        if expect_opt_arg {
            expect_opt_arg = false;
            continue;
        }
        if arg == "--" {
            after_double_dash = true;
            continue;
        }
        if arg.starts_with("--") {
            if matches!(arg.as_ref(), "--rcfile" | "--init-file") {
                expect_opt_arg = true;
            }
            continue;
        }
        if arg.len() > 1 && (arg.starts_with('-') || arg.starts_with('+')) {
            let is_minus = arg.starts_with('-');
            for ch in arg[1..].chars() {
                if is_minus && ch == 'c' {
                    found_c = true;
                }
                if ch == 'o' {
                    expect_opt_arg = true;
                }
            }
            continue;
        }
        return found_c.then(|| arg.into_owned());
    }
    None
}

fn say_stderr(line: &str) {
    let mut stderr = std::io::stderr().lock();
    let _ = writeln!(stderr, "{line}");
}

fn is_proxy_path(candidate: &Path, own_exe: Option<&Path>) -> bool {
    if candidate
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| name == PROXY_BIN_NAME)
    {
        return true;
    }
    if let (Some(own), Ok(cand_canon)) = (own_exe, std::fs::canonicalize(candidate)) {
        if let Ok(own_canon) = std::fs::canonicalize(own) {
            if cand_canon == own_canon {
                return true;
            }
        }
    }
    false
}

/// Resolves the underlying real shell to `exec`, guarding against empty values
/// or accidental loops back into the proxy binary.
pub fn resolve_real_shell(explicit: Option<&OsStr>, own_exe: Option<&Path>) -> PathBuf {
    if let Some(raw) = explicit.filter(|s| !s.is_empty()) {
        let candidate = PathBuf::from(raw);
        if !is_proxy_path(&candidate, own_exe) {
            return candidate;
        }
    }
    PathBuf::from(FALLBACK_SHELL)
}

fn shell_stem(path: &Path) -> Option<&str> {
    path.file_stem().and_then(OsStr::to_str)
}

fn shell_is_zsh(path: &Path) -> bool {
    shell_stem(path) == Some("zsh")
}

fn shell_is_bash(path: &Path) -> bool {
    shell_stem(path) == Some("bash")
}

fn is_active() -> bool {
    std::env::var_os(ACTIVE_ENV)
        .and_then(|v| v.into_string().ok())
        .is_some_and(|v| v == "1")
}

fn gate_command(command: &str) -> Result<Option<String>, String> {
    let cwd = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    // Prevent any subprocess spawned while evaluating the policy from
    // recursively re-entering the shell proxy.
    std::env::set_var(ACTIVE_ENV, "1");
    super::gate_child_command(&cwd, command)
}

fn has_script_positional_arg(args: &[OsString]) -> bool {
    let mut expect_opt_arg = false;
    for raw in args {
        let arg = raw.to_string_lossy();
        if expect_opt_arg {
            expect_opt_arg = false;
            continue;
        }
        if arg == "--" {
            return true;
        }
        if arg.starts_with("--") {
            if matches!(arg.as_ref(), "--rcfile" | "--init-file") {
                expect_opt_arg = true;
            }
            continue;
        }
        if arg.len() > 1 && (arg.starts_with('-') || arg.starts_with('+')) {
            if arg[1..].contains('o') {
                expect_opt_arg = true;
            }
            continue;
        }
        return true;
    }
    false
}

fn has_explicit_rcfile_or_norc(args: &[OsString]) -> bool {
    args.iter().any(|raw| {
        let arg = raw.to_string_lossy();
        matches!(arg.as_ref(), "--rcfile" | "--init-file" | "--norc")
    })
}

fn run(args: &[OsString]) -> i32 {
    if args.first().and_then(|a| a.to_str()) == Some("--check") {
        let command = args
            .get(1)
            .map(|a| a.to_string_lossy().into_owned())
            .unwrap_or_default();
        let trimmed = command.trim();
        if trimmed.is_empty() {
            return 0;
        }
        return match gate_command(trimmed) {
            Ok(_) => 0,
            Err(reason) => {
                say_stderr(&format!("waylode-hook shell-proxy: blocked: {reason}"));
                EXIT_BLOCKED
            }
        };
    }

    let own_exe = std::env::current_exe().ok();
    let real_shell = resolve_real_shell(
        std::env::var_os(REAL_SHELL_ENV).as_deref(),
        own_exe.as_deref(),
    );

    if is_active() {
        return exec_real_shell(&real_shell, args, false);
    }

    if let Some(command) = extract_c_command(args) {
        let trimmed = command.trim();
        if !trimmed.is_empty() {
            if let Err(reason) = gate_command(trimmed) {
                say_stderr(&format!("waylode-hook shell-proxy: blocked: {reason}"));
                return EXIT_BLOCKED;
            }
        }
        return exec_real_shell(&real_shell, args, false);
    }

    // Non-`-c` invocation (interactive shell or script): pass through to the
    // real shell with preexec gating enabled and the recursion guard active.
    exec_real_shell(&real_shell, args, true)
}

fn exec_real_shell(real_shell: &Path, args: &[OsString], interactive_passthrough: bool) -> i32 {
    let mut final_args: Vec<OsString> = Vec::with_capacity(args.len() + 2);
    let mut cmd = Command::new(real_shell);
    cmd.env(ACTIVE_ENV, "1");

    if interactive_passthrough {
        if shell_is_zsh(real_shell) {
            if let Some(zsh_dir) = std::env::var_os(PROXY_ZDOTDIR_PATH) {
                if !zsh_dir.is_empty() {
                    cmd.env("ZDOTDIR", zsh_dir);
                }
            }
        } else if shell_is_bash(real_shell) {
            if let Some(bash_env) = std::env::var_os(PROXY_BASH_ENV_PATH) {
                if !bash_env.is_empty() {
                    cmd.env("BASH_ENV", &bash_env);
                    if !has_script_positional_arg(args) && !has_explicit_rcfile_or_norc(args) {
                        final_args.push(OsString::from("--rcfile"));
                        final_args.push(bash_env);
                    }
                }
            }
        }
    }

    final_args.extend(args.iter().cloned());
    cmd.args(&final_args);

    let err = cmd.exec();
    say_stderr(&format!(
        "waylode-hook shell-proxy: failed to exec {}: {err}",
        real_shell.display()
    ));
    if err.kind() == std::io::ErrorKind::NotFound {
        EXIT_NOT_FOUND
    } else {
        EXIT_BLOCKED
    }
}

fn ensure_private_dir(path: &Path) -> Result<(), String> {
    std::fs::create_dir_all(path).map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("cannot chmod {}: {e}", path.display()))?;
    Ok(())
}

fn write_private_file(path: &Path, content: &str) -> Result<(), String> {
    if let Ok(existing) = std::fs::read_to_string(path) {
        if existing == content {
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
            return Ok(());
        }
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    std::fs::write(&tmp, content).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("cannot chmod {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("cannot install {}: {e}", path.display())
    })
}

fn ensure_symlink(link: &Path, target: &Path) -> Result<(), String> {
    if let Ok(existing) = std::fs::read_link(link) {
        if existing == target {
            return Ok(());
        }
    }
    let tmp = link.with_extension(format!("tmp.{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    std::os::unix::fs::symlink(target, &tmp).map_err(|e| {
        format!(
            "cannot symlink {} -> {}: {e}",
            tmp.display(),
            target.display()
        )
    })?;
    std::fs::rename(&tmp, link).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("cannot install {}: {e}", link.display())
    })
}

/// Materializes `<config_dir>/shell-proxy/` with the `waylode-shell-proxy`
/// symlink pointing to `hook_binary` and the bash/zsh preexec gate scripts.
pub fn ensure_proxy_assets(config_dir: &Path, hook_binary: &Path) -> Result<ProxyAssets, String> {
    if !hook_binary.is_file() {
        return Err(format!(
            "hook binary {} does not exist",
            hook_binary.display()
        ));
    }
    let root = config_dir.join("shell-proxy");
    let zsh_dir = root.join("zsh");
    ensure_private_dir(&root)?;
    ensure_private_dir(&zsh_dir)?;

    let proxy_bin = root.join(PROXY_BIN_NAME);
    ensure_symlink(&proxy_bin, hook_binary)?;

    let bash_env = root.join("bash_env.sh");
    write_private_file(&bash_env, BASH_ENV_SCRIPT)?;
    write_private_file(&zsh_dir.join(".zshenv"), ZSH_ENV_SCRIPT)?;
    write_private_file(&zsh_dir.join(".zprofile"), ZSH_PROFILE_SCRIPT)?;
    write_private_file(&zsh_dir.join(".zshrc"), ZSH_RC_SCRIPT)?;
    write_private_file(&zsh_dir.join(".zlogin"), ZSH_LOGIN_SCRIPT)?;

    Ok(ProxyAssets {
        proxy_bin,
        bash_env,
        zsh_dir,
    })
}

/// Computes the environment variables to inject when spawning an agent
/// launcher so its subshells pass through the gated `$SHELL` proxy.
///
/// Returns an empty list if `config_dir` or `hook_binary` is unavailable or
/// proxy assets cannot be materialized, so an agent is never handed a broken
/// `SHELL`.
pub fn launch_env(
    config_dir: Option<&Path>,
    hook_binary: Option<&Path>,
    existing_shell: Option<&OsStr>,
    existing_real_shell: Option<&OsStr>,
    existing_bash_env: Option<&OsStr>,
    existing_zdotdir: Option<&OsStr>,
) -> Vec<(&'static str, Option<OsString>)> {
    let (Some(config_dir), Some(hook_binary)) = (config_dir, hook_binary) else {
        return Vec::new();
    };
    let Ok(assets) = ensure_proxy_assets(config_dir, hook_binary) else {
        return Vec::new();
    };

    let candidate_shell = existing_real_shell
        .filter(|s| !s.is_empty())
        .or_else(|| existing_shell.filter(|s| !s.is_empty()));
    let real_shell = resolve_real_shell(candidate_shell, Some(hook_binary));

    let mut env: Vec<(&'static str, Option<OsString>)> = vec![
        ("SHELL", Some(assets.proxy_bin.clone().into_os_string())),
        (
            "WAYLODE_SHELL_PROXY_BIN",
            Some(assets.proxy_bin.into_os_string()),
        ),
        (REAL_SHELL_ENV, Some(real_shell.clone().into_os_string())),
        (
            PROXY_BASH_ENV_PATH,
            Some(assets.bash_env.clone().into_os_string()),
        ),
        (
            PROXY_ZDOTDIR_PATH,
            Some(assets.zsh_dir.clone().into_os_string()),
        ),
        // Clear any inherited recursion guard so the newly launched agent's
        // subshells are actively gated.
        (ACTIVE_ENV, None),
    ];

    if shell_is_zsh(&real_shell) {
        if let Some(prev) = existing_zdotdir.filter(|s| !s.is_empty()) {
            if Path::new(prev) != assets.zsh_dir {
                env.push((USER_ZDOTDIR_ENV, Some(prev.to_os_string())));
            }
        }
        env.push(("ZDOTDIR", Some(assets.zsh_dir.into_os_string())));
    } else {
        if let Some(prev) = existing_bash_env.filter(|s| !s.is_empty()) {
            if Path::new(prev) != assets.bash_env {
                env.push((USER_BASH_ENV, Some(prev.to_os_string())));
            }
        }
        env.push(("BASH_ENV", Some(assets.bash_env.into_os_string())));
    }

    env
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn invocation_recognizes_subcommand_and_symlink() {
        assert_eq!(
            invocation(&os(&[
                "/usr/local/bin/waylode-hook",
                "shell-proxy",
                "-c",
                "echo ok"
            ])),
            Some(os(&["-c", "echo ok"]))
        );
        assert_eq!(
            invocation(&os(&["/tmp/shell-proxy/waylode-shell-proxy", "-lc", "ls"])),
            Some(os(&["-lc", "ls"]))
        );
        assert_eq!(
            invocation(&os(&["/usr/local/bin/waylode-hook", "command-gate"])),
            None
        );
    }

    #[test]
    fn extract_c_command_handles_posix_flag_forms() {
        assert_eq!(
            extract_c_command(&os(&["-c", "echo ok"])),
            Some("echo ok".to_string())
        );
        assert_eq!(
            extract_c_command(&os(&["-lc", "echo ok | cat"])),
            Some("echo ok | cat".to_string())
        );
        assert_eq!(
            extract_c_command(&os(&[
                "-l",
                "-c",
                "/bin/rm -rf /tmp/test && git push --force"
            ])),
            Some("/bin/rm -rf /tmp/test && git push --force".to_string())
        );
        assert_eq!(
            extract_c_command(&os(&["-o", "pipefail", "-c", "echo hi"])),
            Some("echo hi".to_string())
        );
        assert_eq!(
            extract_c_command(&os(&["--login", "-c", "--", "echo hi"])),
            Some("echo hi".to_string())
        );
        assert_eq!(extract_c_command(&os(&["-i"])), None);
        assert_eq!(extract_c_command(&os(&[])), None);
        assert_eq!(extract_c_command(&os(&["script.sh"])), None);
    }

    #[test]
    fn resolve_real_shell_avoids_proxy_loop() {
        let dir = tempfile::tempdir().unwrap();
        let fake_hook = dir.path().join("waylode-hook");
        std::fs::write(&fake_hook, "#!/bin/sh\n").unwrap();
        let proxy = dir.path().join(PROXY_BIN_NAME);
        std::os::unix::fs::symlink(&fake_hook, &proxy).unwrap();

        assert_eq!(
            resolve_real_shell(Some(proxy.as_os_str()), Some(&fake_hook)),
            PathBuf::from(FALLBACK_SHELL)
        );
        assert_eq!(
            resolve_real_shell(Some(fake_hook.as_os_str()), Some(&fake_hook)),
            PathBuf::from(FALLBACK_SHELL)
        );
        assert_eq!(
            resolve_real_shell(Some(OsStr::new("/bin/zsh")), Some(&fake_hook)),
            PathBuf::from("/bin/zsh")
        );
    }

    #[test]
    fn launch_env_sets_shell_real_shell_and_preexec_hook() {
        let dir = tempfile::tempdir().unwrap();
        let hook = dir.path().join("waylode-hook");
        std::fs::write(&hook, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

        let zsh_env = launch_env(
            Some(dir.path()),
            Some(&hook),
            Some(OsStr::new("/bin/zsh")),
            None,
            None,
            Some(OsStr::new("/home/user/.zsh")),
        );
        let get = |env: &[(&str, Option<OsString>)], k: &str| {
            env.iter()
                .find(|(name, _)| *name == k)
                .and_then(|(_, v)| v.clone())
        };
        let proxy_path = dir.path().join("shell-proxy").join(PROXY_BIN_NAME);
        assert_eq!(
            get(&zsh_env, "SHELL"),
            Some(proxy_path.clone().into_os_string())
        );
        assert_eq!(
            get(&zsh_env, REAL_SHELL_ENV),
            Some(OsString::from("/bin/zsh"))
        );
        assert_eq!(
            get(&zsh_env, "ZDOTDIR"),
            Some(dir.path().join("shell-proxy").join("zsh").into_os_string())
        );
        assert_eq!(
            get(&zsh_env, USER_ZDOTDIR_ENV),
            Some(OsString::from("/home/user/.zsh"))
        );

        let bash_env = launch_env(
            Some(dir.path()),
            Some(&hook),
            Some(OsStr::new("/bin/bash")),
            None,
            Some(OsStr::new("/home/user/.bash_env")),
            None,
        );
        assert_eq!(get(&bash_env, "SHELL"), Some(proxy_path.into_os_string()));
        assert_eq!(
            get(&bash_env, REAL_SHELL_ENV),
            Some(OsString::from("/bin/bash"))
        );
        assert_eq!(
            get(&bash_env, "BASH_ENV"),
            Some(
                dir.path()
                    .join("shell-proxy")
                    .join("bash_env.sh")
                    .into_os_string()
            )
        );
        assert_eq!(
            get(&bash_env, USER_BASH_ENV),
            Some(OsString::from("/home/user/.bash_env"))
        );
    }
}
