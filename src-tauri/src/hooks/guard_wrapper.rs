//! Cross-vendor PATH command shim for shell gating (`guard-bin`).
//!
//! # Why a PATH wrapper alongside `PreToolUse` hooks
//!
//! Waylode's `PreToolUse` command gate and Signal Guard run natively only on
//! Claude Code. Grok CLI has no hook API, Codex has no shell `PreToolUse` gate,
//! and Antigravity IDE `<= 2.32.1` rejects non-allow `PreToolUse` responses.
//! Putting `<config>/guard-bin` (symlinks to `waylode-hook`) at the front of
//! `PATH` inside Waylode-launched non-hook-gated agent PTYs intercepts
//! high-risk shell binaries before they execute, evaluates Signal Guard and
//! Manvi's command gate, and `exec`s the real binary when permitted.
//!
//! It runs as `<config>/guard-bin/<program> [args...]` or explicitly as
//! `waylode-hook command-gate --argv [--] <program> [args...]`.
//!
//! # Isolation and scope limits
//!
//! * `<config>/guard-bin` is isolated from `<config>/lease-bin` so build leases
//!   can be toggled independently of command gating.
//! * `guard-bin` is prepended to `PATH` only inside Waylode-launched agent PTYs,
//!   never on the user's default `PATH` or plain shell tabs.
//! * Explicit scope limits: a `PATH` shim cannot intercept built-in agent
//!   file-edit tools before disk writes, cannot intercept absolute paths such
//!   as `/bin/rm`, and does not attach to external IDE sessions that Waylode
//!   did not launch.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};

use super::advisory_once::private_dir;
use super::lease_wrapper::{exec, exec_env, resolve_program};
use super::{
    run_command_gate, session_env, HookInput, HookOutput, PermissionDecision, PRE_TOOL_USE,
};
use crate::sysload::lease::{self, check_hook, path_with_bin_first, HookCheck};
use crate::workbench::claude_hook::HookInjection;

pub use super::lease_env::{
    GUARD_BIN_ENV, GUARD_HELD_ENV, LEGACY_GUARD_BIN_ENV, LEGACY_GUARD_HELD_ENV,
};

/// Subdirectory name under the Waylode config directory holding command-guard
/// symlinks. Kept separate from `lease-bin`.
pub const GUARD_BIN_DIR_NAME: &str = "guard-bin";

/// Exit status returned when Manvi or Signal Guard denies a command.
pub const EXIT_DENIED: i32 = 126;

/// High-risk shell binaries intercepted via `<config>/guard-bin` symlinks.
pub const GUARD_PROGRAMS: [&str; 7] = ["git", "rm", "pkill", "killall", "kill", "curl", "ssh"];

/// `<config>/guard-bin`: the folder of high-risk shell binary symlinks
/// prepended to `PATH` inside non-hook-gated Waylode agent PTYs.
pub fn guard_bin_dir(config_dir: &Path) -> PathBuf {
    config_dir.join(GUARD_BIN_DIR_NAME)
}

/// Whether a Waylode-launched agent PTY should have `guard-bin` prepended to
/// its `PATH`.
///
/// Covers `codex`, `agy`, `grok`, and fallback `claude` when
/// [`crate::workbench::claude_hook::for_launch`] returns
/// [`HookInjection::BinaryMissing`].
#[must_use]
pub(crate) fn should_inject_guard_bin(launcher: &str, claude_hook: &HookInjection) -> bool {
    match launcher {
        "codex" | "agy" | "grok" => true,
        "claude" => matches!(claude_hook, HookInjection::BinaryMissing(_)),
        _ => false,
    }
}

/// What one symlink in `guard-bin` reaches.
enum LinkState {
    Works,
    Broken(String),
    Unverified(String),
}

fn link_state(link: &Path, want: Option<&Path>) -> LinkState {
    if link.symlink_metadata().is_err() {
        return LinkState::Broken(format!("{} does not exist", link.display()));
    }
    let Ok(target) = std::fs::canonicalize(link) else {
        return LinkState::Broken(format!(
            "{} points at something that does not exist",
            link.display()
        ));
    };
    if !target.is_file() {
        return LinkState::Broken(format!("{} does not point at a file", link.display()));
    }
    if want.is_some_and(|want| want != target) {
        return LinkState::Broken(format!(
            "{} points at {}, not at this Waylode's waylode-hook",
            link.display(),
            target.display()
        ));
    }
    match check_hook(&target) {
        HookCheck::Serves => LinkState::Works,
        HookCheck::NotAWrapper(why) => LinkState::Broken(format!(
            "{} points at {}, which is not a valid waylode-hook binary: {why}",
            link.display(),
            target.display()
        )),
        HookCheck::Unverified(why) => LinkState::Unverified(format!(
            "{} points at {}, which could not be verified as waylode-hook: {why}",
            link.display(),
            target.display()
        )),
    }
}

fn link_problem(link: &Path, want: Option<&Path>) -> Option<String> {
    match link_state(link, want) {
        LinkState::Works => None,
        LinkState::Broken(why) | LinkState::Unverified(why) => Some(why),
    }
}

/// Why the symlinks in `bin` do not work, or `None` when every entry in
/// [`GUARD_PROGRAMS`] resolves to a verified `waylode-hook` binary (and to
/// `hook` when specified).
pub fn guard_links_problem(bin: &Path, hook: Option<&Path>) -> Option<String> {
    let want = hook.map(|h| std::fs::canonicalize(h).unwrap_or_else(|_| h.to_path_buf()));
    GUARD_PROGRAMS
        .iter()
        .find_map(|name| link_problem(&bin.join(name), want.as_deref()))
}

/// Creates `<config>/guard-bin/{git,rm,pkill,killall,kill,curl,ssh}` symlinks
/// to `hook`, atomically replacing missing or outdated links via rename.
///
/// Mirrors [`lease::ensure_links`]: if `hook` is missing or does not pass
/// [`check_hook`], no new links are created and any broken links in `guard-bin`
/// are removed so stale shims never linger.
pub fn ensure_guard_links(config_dir: &Path, hook: &Path) -> Result<(), String> {
    let bin = guard_bin_dir(config_dir);
    std::fs::create_dir_all(config_dir)
        .map_err(|e| format!("cannot create {}: {e}", config_dir.display()))?;
    private_dir(&bin).map_err(|why| format!("cannot use {}: {why}", bin.display()))?;
    let check = if hook.is_file() {
        check_hook(hook)
    } else {
        HookCheck::NotAWrapper(format!(
            "{} does not exist, so there is nothing for the guard-bin links to point at",
            hook.display()
        ))
    };
    let why = match check {
        HookCheck::Serves => None,
        HookCheck::NotAWrapper(why) => Some(why),
        HookCheck::Unverified(why) => Some(format!(
            "{} could not be verified as waylode-hook, so no guard-bin link was made or changed: {why}",
            hook.display()
        )),
    };
    if let Some(why) = why {
        let mut removed = Vec::new();
        let mut kept = Vec::new();
        for name in GUARD_PROGRAMS {
            let link = bin.join(name);
            if link.symlink_metadata().is_err()
                || !matches!(link_state(&link, None), LinkState::Broken(_))
            {
                continue;
            }
            match std::fs::remove_file(&link) {
                Ok(()) => removed.push(name),
                Err(error) => kept.push(format!("{}: {error}", link.display())),
            }
        }
        let mut message = why;
        if !removed.is_empty() {
            message.push_str(&format!(
                "; removed broken guard-bin link(s): {}",
                removed.join(", ")
            ));
        }
        if !kept.is_empty() {
            message.push_str(&format!("; and could NOT remove {}", kept.join(", ")));
        }
        return Err(message);
    }
    for name in GUARD_PROGRAMS {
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

/// Environment mutations for a Waylode-launched PTY regarding `guard-bin`.
///
/// When `enabled` and `<config>/guard-bin` links are valid, prepends
/// `guard-bin` to `PATH`, exports `WAYLODE_GUARD_BIN` / `GITPULSE_GUARD_BIN`,
/// and clears any inherited recursion marker (`WAYLODE_GUARD_HELD` /
/// `GITPULSE_GUARD_HELD`). Otherwise removes all guard env markers without
/// modifying `PATH`.
pub fn guard_launch_env(
    config_dir: Option<&Path>,
    existing_path: Option<&OsStr>,
    enabled: bool,
) -> Vec<(&'static str, Option<OsString>)> {
    let bin = config_dir.map(guard_bin_dir);
    let usable = enabled
        && bin
            .as_deref()
            .is_some_and(|bin| guard_links_problem(bin, None).is_none());
    match (usable, bin) {
        (true, Some(bin)) => vec![
            ("PATH", Some(path_with_bin_first(&bin, existing_path))),
            (GUARD_BIN_ENV, Some(bin.clone().into_os_string())),
            (LEGACY_GUARD_BIN_ENV, Some(bin.into_os_string())),
            (GUARD_HELD_ENV, None),
            (LEGACY_GUARD_HELD_ENV, None),
        ],
        _ => vec![
            (GUARD_BIN_ENV, None),
            (LEGACY_GUARD_BIN_ENV, None),
            (GUARD_HELD_ENV, None),
            (LEGACY_GUARD_HELD_ENV, None),
        ],
    }
}

/// Whether `argv` is an explicit `waylode-hook command-gate --argv ...` call.
pub fn is_explicit_argv_mode(argv: &[OsString]) -> bool {
    argv.get(1).map(OsString::as_os_str) == Some(OsStr::new("command-gate"))
        && argv.get(2).map(OsString::as_os_str) == Some(OsStr::new("--argv"))
}

/// `(program, args)` when this process was started as a command-guard shim:
/// either via a symlink in `guard-bin` (`argv[0]` basename in
/// [`GUARD_PROGRAMS`]), or explicitly as
/// `waylode-hook command-gate --argv [--] <program> [args...]`.
pub fn invocation(argv: &[OsString]) -> Option<(String, Vec<OsString>)> {
    let name = Path::new(argv.first()?)
        .file_name()?
        .to_string_lossy()
        .into_owned();
    if GUARD_PROGRAMS.contains(&name.as_str()) {
        return Some((name, argv[1..].to_vec()));
    }
    if !is_explicit_argv_mode(argv) {
        return None;
    }
    let rest = &argv[3..];
    let rest = match rest.first() {
        Some(first) if first == "--" => &rest[1..],
        _ => rest,
    };
    let program = rest.first()?.to_string_lossy().into_owned();
    let program = Path::new(&program)
        .file_name()?
        .to_string_lossy()
        .into_owned();
    if program.is_empty() {
        return None;
    }
    Some((program, rest[1..].to_vec()))
}

/// Returns `true` when `word` is non-empty and contains only characters that
/// require no POSIX shell quoting.
fn is_shell_safe(word: &str) -> bool {
    !word.is_empty()
        && word.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'_' | b'.' | b'/' | b':' | b'@' | b'%' | b'+' | b'=' | b',' | b'-'
                )
        })
}

/// Single-quotes `word` for POSIX shell parsing when it is empty or contains
/// whitespace / shell metacharacters.
fn quote_word(word: &str) -> String {
    if is_shell_safe(word) {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// Reconstructs a shell command line from `program` and `args` so
/// `signal_guard::run` and Manvi's command gate observe the exact argv tokens.
pub fn reconstruct_command_line(program: &str, args: &[OsString]) -> String {
    let mut parts = Vec::with_capacity(args.len() + 1);
    parts.push(quote_word(program));
    for arg in args {
        parts.push(quote_word(&arg.to_string_lossy()));
    }
    parts.join(" ")
}

/// Returns `path` with every directory matching `skip` removed.
pub fn strip_guard_bin_from_path(path: &OsStr, skip: &[PathBuf]) -> OsString {
    let kept: Vec<PathBuf> = std::env::split_paths(path)
        .filter(|dir| !dir.as_os_str().is_empty() && !skip.iter().any(|s| s == dir))
        .collect();
    std::env::join_paths(&kept).unwrap_or_default()
}

/// Outcome of evaluating a command through Manvi's command gate and Signal
/// Guard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardOutcome {
    /// Permitted to execute the underlying binary, with an optional
    /// non-blocking diagnostic warning (e.g. policy engine unreachable).
    Allow { warning: Option<String> },
    /// Denied by Manvi or Signal Guard; must exit `126` and never `exec`.
    Deny(String),
}

/// Translates a [`HookOutput`] from [`run_command_gate`] into a
/// [`GuardOutcome`].
pub fn classify_gate_output(output: HookOutput) -> GuardOutcome {
    let system_msg = output
        .system_message
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    if let Some(specific) = &output.hook_specific_output {
        match specific.permission_decision {
            Some(PermissionDecision::Deny) => {
                let reason = specific
                    .permission_decision_reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or(system_msg)
                    .unwrap_or_else(|| "command denied by Waylode policy".to_owned());
                return GuardOutcome::Deny(reason);
            }
            Some(PermissionDecision::Ask) => {
                let reason = specific
                    .permission_decision_reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let warning = match (reason, system_msg.as_deref()) {
                    (Some(r), Some(m)) if r != m => format!("{r} ({m})"),
                    (Some(r), _) => r.to_owned(),
                    (None, Some(m)) => m.to_owned(),
                    (None, None) => {
                        "command gate could not verify this command; running ungated".to_owned()
                    }
                };
                return GuardOutcome::Allow {
                    warning: Some(warning),
                };
            }
            _ => {}
        }
    }

    GuardOutcome::Allow {
        warning: system_msg,
    }
}

/// Builds a [`HookInput`] from `argv` and evaluates it through
/// [`run_command_gate`] (Signal Guard + Manvi command policy).
pub fn evaluate_argv(
    program: &str,
    args: &[OsString],
    cwd: &str,
    session_id: &str,
) -> GuardOutcome {
    let command = reconstruct_command_line(program, args);
    let input = HookInput {
        hook_event_name: PRE_TOOL_USE.to_string(),
        session_id: session_id.to_string(),
        cwd: cwd.to_string(),
        tool_name: "Bash".to_string(),
        command,
        ..Default::default()
    };
    classify_gate_output(run_command_gate(&input))
}

fn say_stderr(line: &str) {
    let _ = writeln!(std::io::stderr(), "{line}");
}

/// Runs the command-guard shim if this process was invoked via `guard-bin` or
/// `waylode-hook command-gate --argv`.
///
/// Returns `None` when this process is a normal hook invocation. Returns
/// `Some(code)` on denial (`126`), missing target (`127`), or exec failure; on
/// a permitted command `execve` replaces this process and never returns.
pub fn maybe_run() -> Option<i32> {
    let argv: Vec<OsString> = std::env::args_os().collect();
    if let Some((program, args)) = invocation(&argv) {
        return Some(run(&program, &args));
    }
    if is_explicit_argv_mode(&argv) {
        say_stderr(
            "waylode-hook command-gate --argv: missing <program>; usage: waylode-hook command-gate --argv [--] <program> [args...]",
        );
        return Some(EXIT_DENIED);
    }
    None
}

fn guard_skip_dirs(config: Option<&Path>) -> Vec<PathBuf> {
    let mut skip = Vec::new();
    if let Some(config) = config {
        skip.push(guard_bin_dir(config));
    }
    if let Some(bin) = crate::env_compat::var_os_compat(GUARD_BIN_ENV, LEGACY_GUARD_BIN_ENV) {
        let p = PathBuf::from(bin);
        if !skip.contains(&p) {
            skip.push(p);
        }
    }
    skip
}

fn is_recursion_held() -> bool {
    crate::env_compat::var_os_compat(GUARD_HELD_ENV, LEGACY_GUARD_HELD_ENV)
        .is_some_and(|v| !v.is_empty())
}

fn run(program: &str, args: &[OsString]) -> i32 {
    let config = crate::tool_config::default_config_dir();
    let own_exe = std::env::current_exe().unwrap_or_default();
    let skip = guard_skip_dirs(config.as_deref());
    let raw_path = std::env::var_os("PATH").unwrap_or_default();
    let stripped_path = strip_guard_bin_from_path(&raw_path, &skip);

    let Some(real) = resolve_program(program, &stripped_path, &skip, &own_exe) else {
        say_stderr(&format!(
            "waylode command-gate: no {program} found on PATH (past Waylode's guard-bin shim); nothing was run"
        ));
        return 127;
    };

    let build_exec_env = || {
        let base: Vec<(OsString, OsString)> = std::env::vars_os().collect();
        let set = [
            ("PATH", stripped_path.to_string_lossy().into_owned()),
            (GUARD_HELD_ENV, "1".to_owned()),
            (LEGACY_GUARD_HELD_ENV, "1".to_owned()),
        ];
        exec_env(base, &set, &[])
    };

    // Recursion guard: if already inside an active command-gate evaluation or
    // exec'd command, pass straight through to the real binary.
    if is_recursion_held() {
        return finish(exec(&real, program, args, build_exec_env()), &real);
    }

    // Set recursion markers and stripped PATH in this process before policy
    // evaluation so internal `git` or harness subprocesses never re-enter
    // `guard-bin`. `maybe_run` runs in `main` before any threads are spawned.
    std::env::set_var(GUARD_HELD_ENV, "1");
    std::env::set_var(LEGACY_GUARD_HELD_ENV, "1");
    std::env::set_var("PATH", &stripped_path);

    let cwd = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let session_id = session_env().unwrap_or_default();
    let outcome = evaluate_argv(program, args, &cwd, &session_id);

    // Tear down any harness sidecar started during evaluation before exiting
    // or replacing this process with the real binary.
    crate::harness::sidecar::shutdown_for_hook_exit();

    match outcome {
        GuardOutcome::Deny(reason) => {
            say_stderr(&format!("waylode command-gate denied: {reason}"));
            EXIT_DENIED
        }
        GuardOutcome::Allow { warning } => {
            if let Some(warning) = warning {
                say_stderr(&format!("waylode command-gate warning: {warning}"));
            }
            finish(exec(&real, program, args, build_exec_env()), &real)
        }
    }
}

fn finish(error: std::io::Error, real: &Path) -> i32 {
    say_stderr(&format!(
        "waylode command-gate: could not run {}: {error}",
        real.display()
    ));
    if error.kind() == std::io::ErrorKind::NotFound {
        127
    } else {
        EXIT_DENIED
    }
}

// Keep `lease` import used for doc links / symmetry without warnings.
const _: fn(&Path) -> PathBuf = lease::bin_dir;

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn os(words: &[&str]) -> Vec<OsString> {
        words.iter().map(OsString::from).collect()
    }

    fn write_fake_hook(dir: &Path) -> PathBuf {
        let hook = dir.join("waylode-hook");
        std::fs::write(
            &hook,
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  printf 'waylode-hook 0.2.0\\nsubcommands: command-gate, lease\\n'\n  exit 0\nfi\nexit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        hook
    }

    #[test]
    fn invocation_matches_all_guard_programs_and_explicit_argv_mode() {
        for prog in GUARD_PROGRAMS {
            assert_eq!(
                invocation(&os(&[prog, "--version"])),
                Some((prog.to_string(), os(&["--version"])))
            );
            let full = format!("/tmp/config/guard-bin/{prog}");
            assert_eq!(
                invocation(&os(&[&full, "-f", "sleep 60"])),
                Some((prog.to_string(), os(&["-f", "sleep 60"])))
            );
        }
        assert_eq!(
            invocation(&os(&[
                "waylode-hook",
                "command-gate",
                "--argv",
                "git",
                "push",
                "--force"
            ])),
            Some(("git".into(), os(&["push", "--force"])))
        );
        assert_eq!(
            invocation(&os(&[
                "waylode-hook",
                "command-gate",
                "--argv",
                "--",
                "/usr/bin/pkill",
                "-f",
                "sleep 60"
            ])),
            Some(("pkill".into(), os(&["-f", "sleep 60"])))
        );
        for non_guard in [
            os(&["waylode-hook"]),
            os(&["waylode-hook", "command-gate"]),
            os(&["waylode-hook", "command-gate", "--argv"]),
            os(&["waylode-hook", "command-gate", "--argv", "--"]),
            os(&["waylode-hook", "lease", "--", "cargo", "build"]),
            os(&["cargo", "test"]),
            os(&["waylode-hook", "--version"]),
            os(&[]),
        ] {
            assert_eq!(invocation(&non_guard), None, "{non_guard:?}");
        }
        assert!(is_explicit_argv_mode(&os(&[
            "waylode-hook",
            "command-gate",
            "--argv"
        ])));
        assert!(!is_explicit_argv_mode(&os(&[
            "waylode-hook",
            "command-gate"
        ])));
    }

    #[test]
    fn reconstruct_command_line_preserves_arguments_and_quotes_metacharacters() {
        assert_eq!(
            reconstruct_command_line("git", &os(&["status", "--short"])),
            "git status --short"
        );
        assert_eq!(
            reconstruct_command_line("pkill", &os(&["-f", "sleep 60", "-u", "alice"])),
            "pkill -f 'sleep 60' -u alice"
        );
        assert_eq!(
            reconstruct_command_line("rm", &os(&["-rf", "it's a dir", ""])),
            "rm -rf 'it'\\''s a dir' ''"
        );
        assert_eq!(
            reconstruct_command_line("kill", &os(&["12345"])),
            "kill 12345"
        );
    }

    #[test]
    fn ensure_guard_links_creates_symlinks_and_resolves_real_binary_past_guard_bin() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let config = root.join("config");
        let bin_src = root.join("app-bin");
        let real_bin = root.join("real-bin");
        std::fs::create_dir_all(&bin_src).unwrap();
        std::fs::create_dir_all(&real_bin).unwrap();

        let hook = write_fake_hook(&bin_src);
        ensure_guard_links(&config, &hook).unwrap();

        let gbin = guard_bin_dir(&config);
        assert_eq!(
            guard_links_problem(&gbin, Some(&hook)),
            None,
            "all guard-bin symlinks should verify cleanly"
        );
        for prog in GUARD_PROGRAMS {
            let link = gbin.join(prog);
            assert_eq!(std::fs::read_link(&link).unwrap(), hook);
        }

        // Create a real `git` binary in `real_bin` and verify resolution skips `guard-bin`.
        let real_git = real_bin.join("git");
        std::fs::write(&real_git, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&real_git, std::fs::Permissions::from_mode(0o755)).unwrap();

        let full_path = std::env::join_paths([&gbin, &real_bin]).unwrap();
        let stripped = strip_guard_bin_from_path(&full_path, std::slice::from_ref(&gbin));
        assert_eq!(
            std::env::split_paths(&stripped).collect::<Vec<_>>(),
            vec![real_bin.clone()]
        );
        assert_eq!(
            resolve_program("git", &stripped, std::slice::from_ref(&gbin), &hook),
            Some(real_git)
        );
    }

    #[test]
    fn guard_launch_env_prepends_guard_bin_and_scrubs_recursion_marker() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let config = root.join("config");
        let bin_src = root.join("app-bin");
        std::fs::create_dir_all(&bin_src).unwrap();
        let hook = write_fake_hook(&bin_src);
        ensure_guard_links(&config, &hook).unwrap();

        let gbin = guard_bin_dir(&config);
        let env = guard_launch_env(Some(&config), Some(OsStr::new("/usr/bin:/bin")), true);
        let path = env
            .iter()
            .find(|(k, _)| *k == "PATH")
            .and_then(|(_, v)| v.as_ref())
            .unwrap();
        let entries: Vec<PathBuf> = std::env::split_paths(path).collect();
        assert_eq!(entries[0], gbin);
        assert_eq!(entries[1], PathBuf::from("/usr/bin"));
        assert!(env
            .iter()
            .any(|(k, v)| *k == GUARD_BIN_ENV && v.as_deref() == Some(gbin.as_os_str())));
        assert!(env.iter().any(|(k, v)| *k == GUARD_HELD_ENV && v.is_none()));

        let disabled = guard_launch_env(Some(&config), Some(OsStr::new("/usr/bin:/bin")), false);
        assert!(!disabled.iter().any(|(k, _)| *k == "PATH"));
        assert!(disabled
            .iter()
            .any(|(k, v)| *k == GUARD_BIN_ENV && v.is_none()));
        assert!(disabled
            .iter()
            .any(|(k, v)| *k == GUARD_HELD_ENV && v.is_none()));
    }

    #[test]
    fn should_inject_guard_bin_covers_non_hook_vendors_and_claude_fallback() {
        let na = HookInjection::NotApplicable;
        let injected = HookInjection::Inject(PathBuf::from("/app/waylode-hook"));
        let missing = HookInjection::BinaryMissing("missing".into());

        assert!(should_inject_guard_bin("codex", &na));
        assert!(should_inject_guard_bin("agy", &na));
        assert!(should_inject_guard_bin("grok", &na));
        assert!(should_inject_guard_bin("claude", &missing));
        assert!(!should_inject_guard_bin("claude", &injected));
        assert!(!should_inject_guard_bin("zsh", &na));
    }

    #[test]
    fn classify_gate_output_maps_deny_warning_and_clean_allow() {
        let denied = HookOutput {
            hook_specific_output: Some(super::super::decision(
                PRE_TOOL_USE,
                PermissionDecision::Deny,
                "blocked by policy".into(),
            )),
            system_message: None,
        };
        assert_eq!(
            classify_gate_output(denied),
            GuardOutcome::Deny("blocked by policy".into())
        );

        let warned = HookOutput::notice("No MANVI harness is installed. It ran UNGATED.");
        assert_eq!(
            classify_gate_output(warned),
            GuardOutcome::Allow {
                warning: Some("No MANVI harness is installed. It ran UNGATED.".into()),
            }
        );

        assert_eq!(
            classify_gate_output(HookOutput::silent()),
            GuardOutcome::Allow { warning: None }
        );
    }

    #[test]
    fn signal_guard_denies_broad_pkill_and_allows_single_pid_kill() {
        use crate::hooks::signal_guard::{self, Facts};
        use crate::sysload::procscan::{AgentKind, TableRow};

        let pkill_cmd = reconstruct_command_line("pkill", &os(&["-f", "sleep 60", "-u", "alice"]));
        let plan = signal_guard::plan(&pkill_cmd);
        let mut users = std::collections::HashMap::new();
        users.insert("alice".into(), 501);
        let facts = Facts {
            rows: vec![
                TableRow {
                    pid: 100,
                    ppid: 1,
                    uid: 501,
                    ruid: Some(501),
                    suid: Some(501),
                    start_us: 100_000,
                    name: "waylode-hook".into(),
                    exec: Some("/usr/local/bin/waylode-hook".into()),
                    real_exe: None,
                    exe_unknown: false,
                    argv: Some(vec!["waylode-hook".into(), "command-gate".into()]),
                    agent: None,
                    hosted: false,
                },
                TableRow {
                    pid: 200,
                    ppid: 1,
                    uid: 501,
                    ruid: Some(501),
                    suid: Some(501),
                    start_us: 200_000,
                    name: "claude".into(),
                    exec: Some("/Users/alice/.local/bin/claude".into()),
                    real_exe: None,
                    exe_unknown: false,
                    argv: Some(vec!["/Users/alice/.local/bin/claude".into()]),
                    agent: Some(AgentKind::Claude),
                    hosted: true,
                },
                TableRow {
                    pid: 201,
                    ppid: 1,
                    uid: 501,
                    ruid: Some(501),
                    suid: Some(501),
                    start_us: 201_000,
                    name: "sleep".into(),
                    exec: Some("/bin/sleep".into()),
                    real_exe: None,
                    exe_unknown: false,
                    argv: Some(vec!["sleep".into(), "60".into()]),
                    agent: None,
                    hosted: false,
                },
            ],
            me_uid: 501,
            me_euid: None,
            self_pid: 100,
            users,
            ..Default::default()
        };
        let out = signal_guard::decide(&plan, &facts);
        match classify_gate_output(out) {
            GuardOutcome::Deny(reason) => {
                assert!(
                    reason.contains("agent") || reason.contains("pkill"),
                    "expected model-readable denial reason, got: {reason}"
                );
            }
            other => panic!("expected Deny for broad pkill, got {other:?}"),
        }

        let kill_cmd = reconstruct_command_line("kill", &os(&["12345"]));
        let kill_plan = signal_guard::plan(&kill_cmd);
        let kill_out = signal_guard::decide(&kill_plan, &facts);
        assert_eq!(
            classify_gate_output(kill_out),
            GuardOutcome::Allow { warning: None }
        );
    }

    #[test]
    fn manvi_policy_verdict_through_argv_maps_blocked_and_unreachable() {
        use crate::harness::{PolicyStatus, PolicyVerdict, ScopedVerdict};
        use crate::hooks::command_gate_decision;

        let blocked = ScopedVerdict {
            bound: false,
            unscoped: None,
            verdict: PolicyVerdict {
                status: PolicyStatus::Blocked,
                checked: true,
                target: reconstruct_command_line("git", &os(&["push", "--force"])),
                rule: "git.force_push".into(),
                severity: "hard".into(),
                reason: "force push is blocked by policy".into(),
                demoted: String::new(),
                grant_id: String::new(),
                granted_by: String::new(),
                widened: String::new(),
                degraded: Vec::new(),
                task_id: String::new(),
                detail: String::new(),
                detail_code: String::new(),
            },
        };
        match classify_gate_output(command_gate_decision(&blocked)) {
            GuardOutcome::Deny(reason) => {
                assert!(
                    reason.contains("git.force_push") || reason.contains("force push"),
                    "unexpected denial reason: {reason}"
                );
            }
            other => panic!("expected Deny for blocked git verdict, got {other:?}"),
        }

        let unreachable = ScopedVerdict {
            bound: false,
            unscoped: None,
            verdict: PolicyVerdict {
                status: PolicyStatus::Unchecked,
                checked: false,
                target: reconstruct_command_line("git", &os(&["status"])),
                rule: String::new(),
                severity: String::new(),
                reason: "sidecar unreachable".into(),
                demoted: String::new(),
                grant_id: String::new(),
                granted_by: String::new(),
                widened: String::new(),
                degraded: Vec::new(),
                task_id: String::new(),
                detail: String::new(),
                detail_code: "sidecar_unreachable".into(),
            },
        };
        match classify_gate_output(command_gate_decision(&unreachable)) {
            GuardOutcome::Allow { warning: Some(msg) } => {
                assert!(
                    msg.contains("UNGATED") || msg.contains("unreachable"),
                    "expected non-blocking warning, got: {msg}"
                );
            }
            other => {
                panic!("expected Allow with warning for unreachable policy engine, got {other:?}")
            }
        }
    }
}
