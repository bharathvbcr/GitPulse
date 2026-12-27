// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Unified shell lease shim (`waylode-hook waylode-lease-env`) and shell
//! startup bootstrap wrappers (`ZDOTDIR`, `BASH_ENV`, `ENV`).
//!
//! # Why this exists
//!
//! Claude Code supports `CLAUDE_ENV_FILE` to re-prepend `<config>/lease-bin`
//! before each Bash command, but Codex, Antigravity, Cursor, and Gemini CLI do
//! not. On workstations whose `~/.zshenv`, `~/.zshrc`, or `~/.bashrc` prepends
//! `~/.cargo/bin`, `nvm`, or custom Python/Node paths, `lease-bin` is shadowed
//! unless Waylode injects a non-destructive shell bootstrap hook that delegates
//! to the user's real dotfiles and then re-prepends `<config>/lease-bin`.
//!
//! In addition, when invoked directly as
//! `waylode-hook waylode-lease-env [--] <program> [args...]` for non-interactive
//! tool commands, the shim places the command in a dedicated OS process group
//! (`setpgid(0, 0)`, plus an optional unprivileged Linux cgroup v2 leaf) and
//! records its metadata in `<config>/relief/pgroups/` tagged with
//! `WAYLODE_SESSION_ID` before `exec`. Interactive PTY sessions preserve
//! terminal job control (`TIOCSPGRP`) and are never isolated into a background
//! process group.

use std::ffi::{CString, OsStr, OsString};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use super::lease_env::{
    BIN_ENV, LEGACY_BIN_ENV, ORIG_BASH_ENV, ORIG_ENV, ORIG_ZDOTDIR_ENV, SHIM_ACTIVE_ENV,
    SHIM_SUBCOMMAND,
};
use crate::procguard::pgroup_registry::{self, PgroupRecord, RECORD_VERSION};
use crate::sysload::lease;

/// The `waylode-hook` mode name advertised in `hooks::BINARY_MODES`.
pub const SUBCOMMAND: &str = SHIM_SUBCOMMAND;

/// Paths to the materialized shell bootstrap wrappers under `<config>/lease-shim`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShimBootstrapPaths {
    pub root: PathBuf,
    pub zdotdir: PathBuf,
    pub bash_env: PathBuf,
    pub sh_env: PathBuf,
}

/// Directory holding the shell bootstrap wrappers: `<config>/lease-shim`.
pub fn shim_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("lease-shim")
}

/// Materializes non-destructive shell startup wrappers under
/// `<config>/lease-shim/`.
///
/// User dotfiles (`~/.zshenv`, `~/.zshrc`, `~/.bashrc`, etc.) are NEVER
/// modified. Each wrapper delegates to the user's original dotfile first and
/// then re-prepends `$WAYLODE_LEASE_BIN` to `PATH`.
pub fn ensure_bootstrap_files(config_dir: &Path) -> Result<ShimBootstrapPaths, String> {
    let root = shim_dir(config_dir);
    let zdotdir = root.join("zdotdir");
    let bash_env = root.join("bash_env.sh");
    let sh_env = root.join("sh_env.sh");

    fs::create_dir_all(config_dir)
        .map_err(|e| format!("cannot create {}: {e}", config_dir.display()))?;
    super::advisory_once::private_dir(&root)
        .map_err(|e| format!("cannot prepare {}: {e}", root.display()))?;
    super::advisory_once::private_dir(&zdotdir)
        .map_err(|e| format!("cannot prepare {}: {e}", zdotdir.display()))?;

    let zdot_str = zdotdir.to_string_lossy();
    let bash_str = bash_env.to_string_lossy();
    let sh_str = sh_env.to_string_lossy();

    // Common POSIX snippet that re-prepends WAYLODE_LEASE_BIN (or legacy
    // GITPULSE_LEASE_BIN) ahead of any paths added by user startup files.
    let prepend_snippet = r#"_wl_bin="${WAYLODE_LEASE_BIN:-${GITPULSE_LEASE_BIN:-}}"
if [ -n "$_wl_bin" ] && [ -d "$_wl_bin" ]; then
  case ":$PATH:" in
    "$_wl_bin:"*) ;;
    *) export PATH="$_wl_bin:$PATH" ;;
  esac
fi
unset _wl_bin
"#;

    // Delegate every standard zsh startup file to the user's real ZDOTDIR (or
    // $HOME) while preventing recursion, then re-prepend lease-bin.
    for rc in [".zshenv", ".zprofile", ".zshrc", ".zlogin"] {
        let script = format!(
            "# Managed by Waylode (waylode-lease-env); never edits user dotfiles.\n\
             _wl_orig_zdot=\"${{{ORIG_ZDOTDIR_ENV}:-$HOME}}\"\n\
             if [ -n \"$_wl_orig_zdot\" ] && [ \"$_wl_orig_zdot\" != '{zdot}' ] && [ -r \"$_wl_orig_zdot/{rc}\" ]; then\n\
               . \"$_wl_orig_zdot/{rc}\"\n\
             fi\n\
             unset _wl_orig_zdot\n\
             {prepend_snippet}",
            zdot = shell_single_quote(&zdot_str),
        );
        write_if_changed(&zdotdir.join(rc), script.as_bytes())?;
    }

    let bash_script = format!(
        "# Managed by Waylode (waylode-lease-env); never edits user dotfiles.\n\
         if [ -n \"${{{ORIG_BASH_ENV}:-}}\" ] && [ \"${{{ORIG_BASH_ENV}}}\" != '{self_path}' ] && [ -r \"${{{ORIG_BASH_ENV}}}\" ]; then\n\
           . \"${{{ORIG_BASH_ENV}}}\"\n\
         fi\n\
         {prepend_snippet}",
        self_path = shell_single_quote(&bash_str),
    );
    write_if_changed(&bash_env, bash_script.as_bytes())?;

    let sh_script = format!(
        "# Managed by Waylode (waylode-lease-env); never edits user dotfiles.\n\
         if [ -n \"${{{ORIG_ENV}:-}}\" ] && [ \"${{{ORIG_ENV}}}\" != '{self_path}' ] && [ -r \"${{{ORIG_ENV}}}\" ]; then\n\
           . \"${{{ORIG_ENV}}}\"\n\
         fi\n\
         {prepend_snippet}",
        self_path = shell_single_quote(&sh_str),
    );
    write_if_changed(&sh_env, sh_script.as_bytes())?;

    Ok(ShimBootstrapPaths {
        root,
        zdotdir,
        bash_env,
        sh_env,
    })
}

/// Environment variables injected for a Waylode-launched agent when the
/// `waylode-lease-env` shell shim is enabled.
///
/// Preserves any existing user `ZDOTDIR`, `BASH_ENV`, or `ENV` in
/// `WAYLODE_ORIG_*` so the bootstrap wrappers delegate cleanly.
pub fn shim_launch_env(
    config_dir: &Path,
    existing_zdotdir: Option<&OsStr>,
    existing_bash_env: Option<&OsStr>,
    existing_env: Option<&OsStr>,
) -> Vec<(&'static str, Option<OsString>)> {
    let Ok(paths) = ensure_bootstrap_files(config_dir) else {
        return vec![(SHIM_ACTIVE_ENV, None)];
    };
    let mut vars: Vec<(&'static str, Option<OsString>)> = vec![
        (SHIM_ACTIVE_ENV, Some(OsString::from("1"))),
        ("ZDOTDIR", Some(paths.zdotdir.clone().into_os_string())),
        ("BASH_ENV", Some(paths.bash_env.clone().into_os_string())),
        ("ENV", Some(paths.sh_env.clone().into_os_string())),
    ];
    if let Some(orig) = existing_zdotdir {
        if Path::new(orig) != paths.zdotdir {
            vars.push((ORIG_ZDOTDIR_ENV, Some(orig.to_os_string())));
        }
    }
    if let Some(orig) = existing_bash_env {
        if Path::new(orig) != paths.bash_env {
            vars.push((ORIG_BASH_ENV, Some(orig.to_os_string())));
        }
    }
    if let Some(orig) = existing_env {
        if Path::new(orig) != paths.sh_env {
            vars.push((ORIG_ENV, Some(orig.to_os_string())));
        }
    }
    vars
}

/// Parses `waylode-hook waylode-lease-env [--] <program> [args...]`.
pub fn invocation(argv: &[OsString]) -> Option<(OsString, Vec<OsString>)> {
    let mode = argv.get(1)?.to_str()?;
    if mode != SUBCOMMAND {
        return None;
    }
    let rest = &argv[2..];
    let rest = match rest.first().and_then(|a| a.to_str()) {
        Some("--") => &rest[1..],
        _ => rest,
    };
    let program = rest.first()?.clone();
    Some((program, rest[1..].to_vec()))
}

/// Runs the `waylode-lease-env` shim if this process was invoked in that mode.
///
/// Returns `None` when not invoked as `waylode-lease-env`, or `Some(exit_code)`
/// on exec failure. On success, `execvp` replaces the current process.
pub fn maybe_run() -> Option<i32> {
    let argv: Vec<OsString> = std::env::args_os().collect();
    let (program, args) = invocation(&argv)?;
    Some(run(&program, &args))
}

fn run(program: &OsStr, args: &[OsString]) -> i32 {
    let config = crate::path_layout::state_dir();

    // 1. Ensure <config>/lease-bin stays first on PATH and mark shim active.
    let bin = crate::env_compat::var_os_compat(BIN_ENV, LEGACY_BIN_ENV)
        .map(PathBuf::from)
        .or_else(|| config.as_deref().map(lease::bin_dir));
    if let Some(ref bin_path) = bin {
        if bin_path.is_dir() {
            let new_path =
                lease::path_with_bin_first(bin_path, std::env::var_os("PATH").as_deref());
            // SAFETY: single-threaded early dispatch in `waylode-hook` before
            // any threads are spawned.
            unsafe {
                std::env::set_var("PATH", new_path);
                std::env::set_var(BIN_ENV, bin_path);
                std::env::set_var(LEGACY_BIN_ENV, bin_path);
                std::env::set_var(SHIM_ACTIVE_ENV, "1");
            }
        }
    }

    // 2. For non-interactive commands, isolate into a dedicated OS process
    //    group (and optional unprivileged Linux cgroup v2 leaf) and record
    //    metadata in `<config>/relief/pgroups/` before `exec`.
    //    Interactive PTYs preserve terminal job control (`TIOCSPGRP`).
    if !is_interactive_tty() {
        if let Some(ref config_dir) = config {
            isolate_and_register(config_dir, program);
        }
    }

    // 3. Exec the target command directly (zero lingering shim process).
    exec_program(program, args)
}

/// Returns `true` when both stdin and stdout are attached to an interactive
/// terminal (PTY), in which case calling `setpgid(0, 0)` would break job
/// control (`TIOCSPGRP`) and cause `SIGTTIN`/`SIGTTOU`.
pub fn is_interactive_tty() -> bool {
    // SAFETY: `isatty` takes plain file descriptor integers.
    unsafe { libc::isatty(libc::STDIN_FILENO) == 1 && libc::isatty(libc::STDOUT_FILENO) == 1 }
}

fn isolate_and_register(config_dir: &Path, program: &OsStr) {
    // SAFETY: `getpid` and `setpgid(0, 0)` take no pointers. `setpgid` may
    // return EPERM if this process is already a session leader, which is safe
    // to ignore because its pgid is already its pid.
    let pid = unsafe { libc::getpid() };
    let _ = unsafe { libc::setpgid(0, 0) };
    let pgid = unsafe { libc::getpgid(0) };
    if pid <= 1 || pgid <= 1 {
        return;
    }
    let session_id = crate::env_compat::var_compat(
        crate::alerts::bridge::SESSION_ENV,
        crate::alerts::bridge::LEGACY_SESSION_ENV,
    )
    .unwrap_or_default();
    if session_id.is_empty() {
        return;
    }
    let start_us = u32::try_from(pid)
        .ok()
        .and_then(crate::sysload::process_start_us)
        .unwrap_or(0);
    let cgroup_path = pgroup_registry::try_join_unprivileged_cgroup(&session_id, pid)
        .map(|p| p.to_string_lossy().into_owned());
    let command = Path::new(program)
        .file_name()
        .unwrap_or(program)
        .to_string_lossy()
        .into_owned();
    let rec = PgroupRecord {
        version: RECORD_VERSION,
        pid,
        pgid,
        start_us,
        session_id,
        command,
        cgroup_path,
        created_unix_ms: pgroup_registry::now_unix_ms(),
    };
    let _ = pgroup_registry::register(config_dir, &rec);
}

fn exec_program(program: &OsStr, args: &[OsString]) -> i32 {
    let Ok(c_prog) = CString::new(program.as_bytes()) else {
        let _ = std::io::Write::write_all(
            &mut std::io::stderr(),
            b"waylode-lease-env: program contains NUL byte\n",
        );
        return 126;
    };
    let mut c_args: Vec<CString> = Vec::with_capacity(args.len() + 1);
    c_args.push(c_prog.clone());
    for arg in args {
        let Ok(c_arg) = CString::new(arg.as_bytes()) else {
            let _ = std::io::Write::write_all(
                &mut std::io::stderr(),
                b"waylode-lease-env: argument contains NUL byte\n",
            );
            return 126;
        };
        c_args.push(c_arg);
    }
    let mut ptrs: Vec<*const libc::c_char> = c_args.iter().map(|s| s.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    // SAFETY: `c_prog` and every string in `c_args` stay alive for the call,
    // and `ptrs` is NUL-terminated.
    unsafe {
        libc::execvp(c_prog.as_ptr(), ptrs.as_ptr());
    }
    let err = std::io::Error::last_os_error();
    let _ = std::io::Write::write_all(
        &mut std::io::stderr(),
        format!(
            "waylode-lease-env: failed to exec {}: {err}\n",
            Path::new(program).display()
        )
        .as_bytes(),
    );
    if err.kind() == std::io::ErrorKind::NotFound {
        127
    } else {
        126
    }
}

fn shell_single_quote(s: &str) -> String {
    s.replace('\'', r"'\''")
}

fn write_if_changed(path: &Path, desired: &[u8]) -> Result<(), String> {
    if fs::read(path).ok().as_deref() == Some(desired) {
        return Ok(());
    }
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| format!("cannot open {}: {e}", tmp.display()))?;
    f.write_all(desired)
        .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("cannot replace {}: {e}", path.display())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;

    #[test]
    fn invocation_parses_with_and_without_separator() {
        let os = |s: &[&str]| s.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(
            invocation(&os(&[
                "waylode-hook",
                "waylode-lease-env",
                "--",
                "cargo",
                "test"
            ])),
            Some((OsString::from("cargo"), os(&["test"])))
        );
        assert_eq!(
            invocation(&os(&["waylode-hook", "waylode-lease-env", "pytest", "-q"])),
            Some((OsString::from("pytest"), os(&["-q"])))
        );
        assert_eq!(
            invocation(&os(&["waylode-hook", "lease", "--", "cargo"])),
            None
        );
        assert_eq!(
            invocation(&os(&["waylode-hook", "waylode-lease-env"])),
            None
        );
    }

    #[test]
    fn bootstrap_survives_synthetic_zshenv_and_bash_env_path_prepend() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let fake_home = temp.path().join("home");
        let custom_bin = temp.path().join("custom-cargo-bin");
        let lease_bin = lease::bin_dir(&config);
        fs::create_dir_all(&fake_home).unwrap();
        fs::create_dir_all(&custom_bin).unwrap();
        fs::create_dir_all(&lease_bin).unwrap();

        // Synthetic user ~/.zshenv that prepends a custom toolchain directory.
        let user_zshenv = fake_home.join(".zshenv");
        let zshenv_content = format!(
            "export PATH=\"{}:$PATH\"\nexport USER_ZSHENV_RAN=1\n",
            custom_bin.display()
        );
        fs::write(&user_zshenv, &zshenv_content).unwrap();

        // Synthetic user BASH_ENV that prepends a custom toolchain directory.
        let user_bash_env = fake_home.join("custom_bash_env.sh");
        let bash_env_content = format!(
            "export PATH=\"{}:$PATH\"\nexport USER_BASH_ENV_RAN=1\n",
            custom_bin.display()
        );
        fs::write(&user_bash_env, &bash_env_content).unwrap();

        let paths = ensure_bootstrap_files(&config).unwrap();

        // Verify user dotfiles were never modified.
        assert_eq!(fs::read_to_string(&user_zshenv).unwrap(), zshenv_content);
        assert_eq!(
            fs::read_to_string(&user_bash_env).unwrap(),
            bash_env_content
        );

        // Exercise the generated .zshenv under POSIX sh (and real zsh if present).
        let out = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                &format!(
                    ". '{}' && printf '%s|%s' \"$PATH\" \"$USER_ZSHENV_RAN\"",
                    paths.zdotdir.join(".zshenv").display()
                ),
            ])
            .env("HOME", &fake_home)
            .env(BIN_ENV, &lease_bin)
            .env("PATH", "/usr/bin:/bin")
            .env_remove(ORIG_ZDOTDIR_ENV)
            .output_locked()
            .unwrap();
        assert!(
            out.status.success(),
            "{:?}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8_lossy(&out.stdout);
        let (resulting_path, ran) = text.split_once('|').unwrap();
        assert_eq!(ran, "1", "user ~/.zshenv must still be sourced");
        assert!(
            resulting_path.starts_with(&format!("{}:", lease_bin.display())),
            "lease-bin must remain first on PATH after user ~/.zshenv prepend; got: {resulting_path}"
        );
        assert!(
            resulting_path.contains(&custom_bin.display().to_string()),
            "user custom bin must remain on PATH behind lease-bin; got: {resulting_path}"
        );

        // Exercise BASH_ENV under real bash if available.
        if Path::new("/bin/bash").exists() {
            let out = std::process::Command::new("/bin/bash")
                .args(["-c", "printf '%s|%s' \"$PATH\" \"$USER_BASH_ENV_RAN\""])
                .env("HOME", &fake_home)
                .env(BIN_ENV, &lease_bin)
                .env("BASH_ENV", &paths.bash_env)
                .env(ORIG_BASH_ENV, &user_bash_env)
                .env("PATH", "/usr/bin:/bin")
                .env_remove("SSH_CLIENT")
                .env_remove("SSH_CONNECTION")
                .output_locked()
                .unwrap();
            assert!(
                out.status.success(),
                "{:?}",
                String::from_utf8_lossy(&out.stderr)
            );
            let text = String::from_utf8_lossy(&out.stdout);
            let (resulting_path, ran) = text.split_once('|').unwrap();
            assert_eq!(ran, "1", "user BASH_ENV must still be sourced");
            assert!(
                resulting_path.starts_with(&format!("{}:", lease_bin.display())),
                "lease-bin must remain first on PATH under BASH_ENV; got: {resulting_path}"
            );
        }

        // Exercise real zsh with ZDOTDIR if installed on this host.
        if let Ok(status) = std::process::Command::new("zsh")
            .args(["-c", "printf '%s|%s' \"$PATH\" \"$USER_ZSHENV_RAN\""])
            .env("HOME", &fake_home)
            .env("ZDOTDIR", &paths.zdotdir)
            .env(BIN_ENV, &lease_bin)
            .env("PATH", "/usr/bin:/bin")
            .env_remove(ORIG_ZDOTDIR_ENV)
            .output_locked()
        {
            if status.status.success() {
                let text = String::from_utf8_lossy(&status.stdout);
                let (resulting_path, ran) = text.split_once('|').unwrap();
                assert_eq!(ran, "1", "real zsh must source user ~/.zshenv");
                assert!(
                    resulting_path.starts_with(&format!("{}:", lease_bin.display())),
                    "lease-bin must remain first on PATH in real zsh; got: {resulting_path}"
                );
            }
        }
    }
}
