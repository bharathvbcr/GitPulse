// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! PATH `git` wrapper mode for `waylode-hook`.
//!
//! Off unless the person turns it on (`agent_git_wrapper` in `tools.json`,
//! **Settings → Agents**). While it is on, managed Waylode agent terminals
//! prepend `<state_dir>/git-bin` (containing a `git` symlink to `waylode-hook`)
//! to `PATH`. The setting is read again at each commit, so turning it off also
//! stops the notes of terminals that are already open. When an agent runs a plain
//! `git commit` (including `git commit --no-verify`) under `WAYLODE_SESSION_ID`,
//! this wrapper:
//!
//! 1. Records `HEAD` before the commit.
//! 2. Executes the real `git` binary with untouched argv, stdio, TTY, and exit
//!    status (`WAYLODE_GIT_WRAPPER_ACTIVE=1` prevents nested interception).
//! 3. If `git commit` succeeds and advances `HEAD`, writes a deterministic
//!    [`SessionEpisodeNote`] (`attribution: "recorded"`) to
//!    `refs/notes/gitpulse/sessions` under the repository mutation lock. The
//!    commit is done by then, so a lock another process keeps past
//!    [`NOTE_LOCK_WAIT`] costs the note, not the agent's time.
//!
//! For all non-`commit` invocations, missing `WAYLODE_SESSION_ID`, or nested
//! calls (`WAYLODE_GIT_WRAPPER_ACTIVE=1`), the wrapper immediately `execve`s
//! the real `git` binary with zero parent-process overhead.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// Explicit subcommand for invoking the git wrapper directly:
/// `waylode-hook git-wrapper [--] <git-args...>`.
pub const SUBCOMMAND: &str = super::BINARY_MODE_GIT_WRAPPER;

/// Environment variable set on managed agent terminals naming the `git-bin`
/// directory prepended to `PATH`.
pub const BIN_ENV: &str = "WAYLODE_GIT_WRAPPER_BIN";

/// Re-entrancy guard set in child `git` processes spawned by the wrapper so
/// hooks and internal plumbing bypass interception immediately.
pub const ACTIVE_ENV: &str = "WAYLODE_GIT_WRAPPER_ACTIVE";

/// Subdirectory under Waylode's state directory holding the `git` symlink.
const BIN_DIR_NAME: &str = "git-bin";

/// How long a finished commit waits for the repository lock before its note is
/// left out.
pub const NOTE_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Returns `<config_dir>/git-bin`.
pub fn bin_dir(config_dir: &Path) -> PathBuf {
    config_dir.join(BIN_DIR_NAME)
}

/// Whether the binary `link` reaches serves wrapper mode
/// ([`crate::sysload::lease::check_hook_mode`]). An older `waylode-hook` run as
/// `git` does nothing and exits 0, so every `git` call would look like it
/// worked: only a binary that says it has the mode counts.
#[cfg(unix)]
fn check_link(link: &Path) -> crate::sysload::lease::HookCheck {
    use crate::sysload::lease::{check_hook_mode, HookCheck};
    match std::fs::canonicalize(link) {
        Ok(target) if target.is_file() => check_hook_mode(&target, SUBCOMMAND),
        Ok(_) => HookCheck::NotAWrapper(format!("{} does not point at a file", link.display())),
        Err(e) => HookCheck::NotAWrapper(format!("cannot follow {}: {e}", link.display())),
    }
}

/// Ensures `<config_dir>/git-bin/git` is a symlink pointing to `hook`.
///
/// Replaces a missing or stale link via atomic rename so running terminals
/// never observe a missing `git` symlink.
///
/// `hook` must say that it serves wrapper mode ([`check_link`]). When it says
/// it does not, nothing is linked to it, and a link already there that
/// certainly reaches no wrapper is removed, so a session whose `PATH` starts
/// with the folder finds the real `git` behind it. When it could not be asked,
/// nothing changes.
#[cfg(unix)]
pub fn ensure_link(config_dir: &Path, hook: &Path) -> Result<(), String> {
    use crate::sysload::lease::HookCheck;
    let bin = bin_dir(config_dir);
    let link = bin.join("git");
    match check_link(hook) {
        HookCheck::Serves => {}
        HookCheck::Unverified(why) => {
            return Err(format!(
                "{} could not be verified as a git wrapper, so no link was made or changed for it: {why}",
                hook.display()
            ));
        }
        HookCheck::NotAWrapper(why) => {
            if link.symlink_metadata().is_err()
                || !matches!(check_link(&link), HookCheck::NotAWrapper(_))
            {
                return Err(why);
            }
            return Err(match std::fs::remove_file(&link) {
                Ok(()) => format!("{why}; removed the git link that did not reach a git wrapper"),
                Err(e) => format!(
                    "{why}; and could NOT remove {}, so git through it may do nothing: {e}",
                    link.display()
                ),
            });
        }
    }
    std::fs::create_dir_all(config_dir)
        .map_err(|e| format!("cannot create {}: {e}", config_dir.display()))?;
    super::advisory_once::private_dir(&bin)
        .map_err(|why| format!("cannot use {}: {why}", bin.display()))?;
    if std::fs::read_link(&link).is_ok_and(|target| target == hook) {
        return Ok(());
    }
    let tmp = bin.join(format!(".git.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    std::os::unix::fs::symlink(hook, &tmp)
        .map_err(|e| format!("cannot link {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &link).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("cannot replace {}: {e}", link.display())
    })?;
    Ok(())
}

/// Environment mutations that prepend `<config_dir>/git-bin` to `PATH` when
/// `enabled` is set and the `git` symlink reaches a binary that says it is a
/// git wrapper.
pub fn launch_env(
    config_dir: Option<&Path>,
    existing_path: Option<&OsStr>,
    enabled: bool,
) -> Vec<(&'static str, Option<OsString>)> {
    #[cfg(unix)]
    {
        let bin = config_dir.map(bin_dir);
        let usable = enabled
            && bin.as_deref().is_some_and(|dir| {
                check_link(&dir.join("git")) == crate::sysload::lease::HookCheck::Serves
            });
        if let (true, Some(bin)) = (usable, bin) {
            let new_path = crate::sysload::lease::path_with_bin_first(&bin, existing_path);
            return vec![
                ("PATH", Some(new_path)),
                (BIN_ENV, Some(bin.into_os_string())),
            ];
        }
    }
    #[cfg(not(unix))]
    let _ = (config_dir, existing_path, enabled);
    vec![(BIN_ENV, None)]
}

/// [`launch_env`] for a host-local managed agent terminal: nothing is added
/// unless the person turned the wrapper on.
pub fn agent_launch_env(existing_path: Option<&OsStr>) -> Vec<(&'static str, Option<OsString>)> {
    let config = crate::path_layout::state_dir();
    launch_env(
        config.as_deref(),
        existing_path,
        crate::tool_config::agent_git_wrapper(),
    )
}

/// Extracts git arguments when this process was invoked as `git` (via the
/// `git-bin/git` symlink) or as `waylode-hook git-wrapper [--] <args...>`.
pub fn invocation(argv: &[OsString]) -> Option<Vec<OsString>> {
    let name = Path::new(argv.first()?)
        .file_name()?
        .to_string_lossy()
        .into_owned();
    if name == "git" {
        return Some(argv[1..].to_vec());
    }
    if argv.get(1).map(OsString::as_os_str) != Some(OsStr::new(SUBCOMMAND)) {
        return None;
    }
    let rest = &argv[2..];
    let rest = match rest.first() {
        Some(first) if first == "--" => &rest[1..],
        _ => rest,
    };
    Some(rest.to_vec())
}

/// If `args` invokes `git commit` (not `--dry-run`, `--help`, or `--version`),
/// returns the repo-locating global options (`-C`, `--git-dir`, `--work-tree`)
/// that preceded `commit`. Returns `None` for all other subcommands.
pub fn parse_commit_invocation(args: &[OsString]) -> Option<Vec<OsString>> {
    const GLOBAL_VALUE_FLAGS: &[&str] = &[
        "-c",
        "-C",
        "--git-dir",
        "--work-tree",
        "--namespace",
        "--config-env",
        "--super-prefix",
        "--attr-source",
    ];
    let mut repo_global_args: Vec<OsString> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i].to_string_lossy();
        if arg == "--" {
            return None;
        }
        if GLOBAL_VALUE_FLAGS.contains(&arg.as_ref()) {
            let val = args.get(i + 1)?;
            if matches!(arg.as_ref(), "-C" | "--git-dir" | "--work-tree") {
                repo_global_args.push(args[i].clone());
                repo_global_args.push(val.clone());
            }
            i += 2;
            continue;
        }
        if arg.starts_with("-C") && arg.len() > 2
            || arg.starts_with("--git-dir=")
            || arg.starts_with("--work-tree=")
        {
            repo_global_args.push(args[i].clone());
            i += 1;
            continue;
        }
        if arg.starts_with('-') {
            i += 1;
            continue;
        }
        // First non-option token is the git subcommand.
        if arg != "commit" {
            return None;
        }
        for commit_arg in &args[i + 1..] {
            let word = commit_arg.to_string_lossy();
            if word == "--" {
                break;
            }
            if matches!(word.as_ref(), "--dry-run" | "-h" | "--help" | "--version") {
                return None;
            }
        }
        return Some(repo_global_args);
    }
    None
}

#[cfg(unix)]
mod unix_impl {
    use super::*;
    use crate::engine::git_writer::{repo_mutation_lock, AskerDeadline};
    use crate::engine::provenance::{SessionEpisodeNote, SESSION_NOTES_REF};
    use crate::procguard::LockedSpawn;
    use std::ffi::CString;
    use std::io::Write;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::os::unix::process::ExitStatusExt;
    use std::process::Command;
    use std::time::Instant;

    /// Runs the PATH `git` wrapper if this process was invoked as `git` or
    /// `waylode-hook git-wrapper`. Returns `None` for normal hook invocations.
    pub fn maybe_run() -> Option<i32> {
        let argv: Vec<OsString> = std::env::args_os().collect();
        let args = invocation(&argv)?;
        Some(run(&argv[0], &args))
    }

    fn run(argv0: &OsStr, args: &[OsString]) -> i32 {
        let config = crate::path_layout::state_dir();
        let own_exe = std::env::current_exe().unwrap_or_default();
        let mut skip: Vec<PathBuf> = Vec::new();
        if let Some(config) = &config {
            skip.push(bin_dir(config));
        }
        if let Some(bin) = std::env::var_os(BIN_ENV) {
            skip.push(PathBuf::from(bin));
        }
        if let Some(parent) = Path::new(argv0).parent() {
            if !parent.as_os_str().is_empty() {
                skip.push(parent.to_path_buf());
            }
        }
        let real = std::env::var_os("PATH").and_then(|path| {
            super::super::lease_wrapper::resolve_program("git", &path, &skip, &own_exe)
        });
        let Some(real) = real else {
            let _ = writeln!(
                std::io::stderr(),
                "waylode-hook git-wrapper: no git found on PATH (past Waylode's own link)"
            );
            return 127;
        };

        let session_id = crate::env_compat::var_compat(
            crate::alerts::bridge::SESSION_ENV,
            crate::alerts::bridge::LEGACY_SESSION_ENV,
        )
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

        let nested = std::env::var_os(ACTIVE_ENV).is_some_and(|v| !v.is_empty());
        let commit_global_args = if !nested && session_id.is_some() {
            parse_commit_invocation(args).filter(|_| crate::tool_config::agent_git_wrapper())
        } else {
            None
        };

        let (Some(session_id), Some(repo_global_args)) = (session_id, commit_global_args) else {
            let err = exec_git(&real, args, std::env::vars_os().collect());
            let _ = writeln!(
                std::io::stderr(),
                "waylode-hook git-wrapper: failed to exec {}: {err}",
                real.display()
            );
            return 126;
        };

        let head_before = read_git_stdout(
            &real,
            &repo_global_args,
            &["rev-parse", "--verify", "--quiet", "HEAD"],
        );

        let status = Command::new(&real)
            .args(args)
            .env(ACTIVE_ENV, "1")
            .status_locked();

        let status = match status {
            Ok(status) => status,
            Err(err) => {
                let _ = writeln!(
                    std::io::stderr(),
                    "waylode-hook git-wrapper: failed to spawn {}: {err}",
                    real.display()
                );
                return 126;
            }
        };

        let exit_code = status
            .code()
            .or_else(|| status.signal().map(|sig| 128 + sig))
            .unwrap_or(1);

        if status.success() {
            let head_after = read_git_stdout(
                &real,
                &repo_global_args,
                &["rev-parse", "--verify", "--quiet", "HEAD"],
            );
            if let Some(new_sha) = head_after {
                if head_before.as_deref() != Some(new_sha.as_str()) {
                    record_wrapped_commit_note(&real, &repo_global_args, &new_sha, &session_id);
                }
            }
        }

        exit_code
    }

    fn read_git_stdout(
        real_git: &Path,
        repo_global_args: &[OsString],
        args: &[&str],
    ) -> Option<String> {
        let output = Command::new(real_git)
            .args(repo_global_args)
            .args(args)
            .env(ACTIVE_ENV, "1")
            .output_locked()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if text.is_empty() {
            None
        } else {
            Some(text)
        }
    }

    fn record_wrapped_commit_note(
        real_git: &Path,
        repo_global_args: &[OsString],
        commit_sha: &str,
        session_id: &str,
    ) {
        let repo_root = read_git_stdout(
            real_git,
            repo_global_args,
            &["rev-parse", "--show-toplevel"],
        )
        .or_else(|| read_git_stdout(real_git, repo_global_args, &["rev-parse", "--git-dir"]))
        .map(PathBuf::from)
        .and_then(|p| std::fs::canonicalize(p).ok())
        .or_else(|| std::env::current_dir().ok());
        let Some(repo_root) = repo_root else {
            return;
        };

        let actor_kind = crate::env_compat::var_compat(
            super::super::AGENT_KIND_ENV,
            super::super::LEGACY_AGENT_KIND_ENV,
        )
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "agent".to_string());

        let created_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|d| i64::try_from(d.as_secs()).ok())
            .unwrap_or_default();

        let note = SessionEpisodeNote {
            session_id: session_id.to_string(),
            actor_kind,
            transcript_path: None,
            created_at,
            summary: None,
            attribution: Some("recorded".to_string()),
            window_ms: None,
        };
        let Ok(payload) = serde_json::to_string(&note) else {
            return;
        };

        let lock = repo_mutation_lock(&repo_root);
        let deadline = AskerDeadline::new(Instant::now(), NOTE_LOCK_WAIT);
        let Ok(_guard) = lock.lock_asked(Some(deadline)) else {
            let _ = writeln!(
                std::io::stderr(),
                "waylode: the commit is done, but its session note was not written: the repository is busy"
            );
            return;
        };

        let ref_arg = format!("--ref={SESSION_NOTES_REF}");
        let out = Command::new(real_git)
            .args(repo_global_args)
            .args(["notes", &ref_arg, "add", "-f", "-m", &payload, commit_sha])
            .env(ACTIVE_ENV, "1")
            .output_locked();

        let needs_identity_retry = match out {
            Ok(ref o) if o.status.success() => return,
            Ok(ref o) => {
                let stderr = String::from_utf8_lossy(&o.stderr);
                stderr.contains("Author identity unknown")
                    || stderr.contains("Committer identity unknown")
                    || stderr.contains("unable to auto-detect")
            }
            Err(_) => false,
        };

        if needs_identity_retry {
            let _ = Command::new(real_git)
                .args(repo_global_args)
                .args([
                    "-c",
                    "user.name=Waylode",
                    "-c",
                    "user.email=waylode@local",
                    "notes",
                    &ref_arg,
                    "add",
                    "-f",
                    "-m",
                    &payload,
                    commit_sha,
                ])
                .env(ACTIVE_ENV, "1")
                .output_locked();
        }
    }

    fn exec_git(
        program: &Path,
        args: &[OsString],
        env: Vec<(OsString, OsString)>,
    ) -> std::io::Error {
        let cstr = |bytes: &[u8]| CString::new(bytes.to_vec());
        let Ok(path) = cstr(program.as_os_str().as_bytes()) else {
            return std::io::Error::from(std::io::ErrorKind::InvalidInput);
        };
        let mut argv: Vec<CString> = Vec::with_capacity(args.len() + 1);
        for word in std::iter::once(OsStr::new("git")).chain(args.iter().map(OsString::as_os_str)) {
            match cstr(word.as_bytes()) {
                Ok(word) => argv.push(word),
                Err(_) => return std::io::Error::from(std::io::ErrorKind::InvalidInput),
            }
        }
        let mut envp: Vec<CString> = Vec::with_capacity(env.len());
        for (name, value) in env {
            let mut pair = name.into_vec();
            pair.push(b'=');
            pair.extend(value.into_vec());
            if let Ok(pair) = CString::new(pair) {
                envp.push(pair);
            }
        }
        let argv_ptrs: Vec<*const libc::c_char> = argv
            .iter()
            .map(|c| c.as_ptr())
            .chain(std::iter::once(std::ptr::null()))
            .collect();
        let env_ptrs: Vec<*const libc::c_char> = envp
            .iter()
            .map(|c| c.as_ptr())
            .chain(std::iter::once(std::ptr::null()))
            .collect();
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_DFL);
            libc::execve(path.as_ptr(), argv_ptrs.as_ptr(), env_ptrs.as_ptr());
        }
        std::io::Error::last_os_error()
    }
}

#[cfg(unix)]
pub use unix_impl::maybe_run;

#[cfg(test)]
mod tests {
    use super::*;

    fn os(words: &[&str]) -> Vec<OsString> {
        words.iter().map(OsString::from).collect()
    }

    /// A stand-in for a `waylode-hook` whose `--version` names `modes`, and
    /// that answers anything else by doing nothing and exiting 0, as one from
    /// before the wrapper does.
    #[cfg(unix)]
    fn fake_hook(path: &Path, modes: &str) {
        use std::os::unix::fs::PermissionsExt;
        let body = format!(
            "#!/bin/sh\nif [ \"$1\" = --version ]; then\n\
             printf 'waylode-hook 0.0.0-test\\nsubcommands: command-gate{modes}\\n'\nfi\nexit 0\n"
        );
        let tmp = path.with_extension("tmp-hook");
        std::fs::write(&tmp, body).unwrap();
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::rename(&tmp, path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_hook_without_wrapper_mode_is_never_linked_and_its_old_link_goes() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let link = bin_dir(&config).join("git");
        let old = temp.path().join("old-hook");
        fake_hook(&old, ", lease");
        let refused = ensure_link(&config, &old).unwrap_err();
        assert!(
            refused.contains("does not serve git-wrapper mode"),
            "{refused}"
        );
        assert!(link.symlink_metadata().is_err());

        // Another install's working wrapper keeps its link.
        let good = temp.path().join("good-hook");
        fake_hook(&good, ", lease, git-wrapper");
        ensure_link(&config, &good).unwrap();
        ensure_link(&config, &old).unwrap_err();
        assert_eq!(std::fs::read_link(&link).unwrap(), good);
        let path = |enabled| {
            launch_env(Some(&config), Some(OsStr::new("/usr/bin")), enabled)
                .into_iter()
                .any(|(name, _)| name == "PATH")
        };
        assert!(path(true));
        assert!(!path(false), "nothing is added while the setting is off");

        // A link to a hook without the mode is not used, and is taken away.
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&old, &link).unwrap();
        assert!(!path(true), "a hook that would do nothing must not be git");
        let refused = ensure_link(&config, &old).unwrap_err();
        assert!(refused.contains("removed the git link"), "{refused}");
        assert!(link.symlink_metadata().is_err());
    }

    #[test]
    fn invocation_recognizes_git_symlink_and_subcommand() {
        assert_eq!(
            invocation(&os(&["/tmp/git-bin/git", "commit", "-m", "hi"])),
            Some(os(&["commit", "-m", "hi"]))
        );
        assert_eq!(
            invocation(&os(&["waylode-hook", "git-wrapper", "--", "status"])),
            Some(os(&["status"]))
        );
        assert_eq!(invocation(&os(&["waylode-hook", "command-gate"])), None);
    }

    #[test]
    fn parse_commit_invocation_handles_global_options_and_bypasses_non_commits() {
        assert_eq!(
            parse_commit_invocation(&os(&["commit", "--no-verify", "-m", "wip"])),
            Some(vec![])
        );
        assert_eq!(
            parse_commit_invocation(&os(&[
                "-C",
                "/tmp/repo",
                "-c",
                "user.name=A",
                "commit",
                "-m",
                "ok"
            ])),
            Some(os(&["-C", "/tmp/repo"]))
        );
        assert_eq!(parse_commit_invocation(&os(&["status"])), None);
        assert_eq!(parse_commit_invocation(&os(&["commit", "--dry-run"])), None);
        assert_eq!(parse_commit_invocation(&os(&["commit", "--help"])), None);
    }
}
