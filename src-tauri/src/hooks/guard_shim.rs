//! Host-agnostic `PATH` command-guard shim for Waylode-launched PTY sessions.
//!
//! # Why a wrapper on `PATH`
//!
//! Waylode's `PreToolUse` command gate and Signal Guard run natively only in
//! Claude Code (`workbench::claude_hook`), leaving non-Claude agent terminals
//! (`codex`, `agy`, `grok`) without pre-execution command protection. Reusing
//! Waylode's symlinked `PATH`-shim architecture (`lease_wrapper.rs`), this
//! module wraps high-risk binaries (`pkill`, `killall`, `git`, `rm`, `chmod`,
//! `chown`) inside a managed `<config>/guard-bin` directory prepended to
//! `PATH` exclusively for non-Claude Waylode PTYs.
//!
//! It runs as `waylode-hook guard-shim -- <program> [args]`, or as `pkill` /
//! `killall` / `git` / `rm` / `chmod` / `chown` when `<config>/guard-bin` is on
//! `PATH`. `waylode-hook`'s `main` hands control here before starting the hook
//! deadline or installing signal handlers so a clean pass can `execve` the real
//! binary directly with normal process ownership and signal semantics.
//!
//! # Invariants
//!
//! * **Fail-loud on policy errors**: a policy check that could not run (missing
//!   Manvi harness, timeout, degraded rung, or internal error) never passes
//!   silently — an explicit notice is written to stderr, matching
//!   `lease_wrapper.rs`.
//! * **No infinite recursion**: nested invocations see `WAYLODE_GUARD_HELD=1`
//!   and have `guard-bin` stripped from `PATH`, bypassing the shim on re-entry.
//! * **Standalone terminal transparency**: when invoked via symlink without any
//!   Waylode session environment variables, the shim transparently `exec`s the
//!   next binary on `PATH`.
//! * **Documented limitation**: commands invoked by absolute path (such as
//!   `/usr/bin/pkill`) bypass `PATH` shims.

use std::collections::HashMap;
use std::ffi::{CString, OsStr, OsString};
use std::io::Write;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use super::advisory_once::private_dir;
pub use super::guard_env::{
    is_guarded_launcher, should_inject_guard_bin, BIN_ENV, FAIL_CLOSED_ENV, GUARDED_LAUNCHERS,
    HELD_ENV, PROGRAMS, SUBCOMMAND,
};
use super::lease_wrapper::{exec_env, resolve_program};
use super::{run_command_gate, HookInput, HookOutput, PermissionDecision, PRE_TOOL_USE};
use crate::sysload::lease::{path_with_bin_first, HookCheck};

/// Exit status returned when `guard-shim` refuses a command without calling `exec`.
pub const EXIT_DENIED: i32 = 126;

/// Subdirectory inside the Waylode config directory holding the guarded symlinks.
const BIN_DIR_NAME: &str = "guard-bin";

/// Timeout for probing `waylode-hook --version` when validating symlinks.
const HOOK_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// How this process was dispatched into `guard-shim`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvocationMode {
    /// Invoked through a symlink in `guard-bin` (e.g. `argv[0]` ends in `pkill`).
    Symlink,
    /// Invoked explicitly as `waylode-hook guard-shim [--] <program> [args]`.
    Subcommand,
}

/// The action `guard-shim` takes after evaluating a command through Signal
/// Guard and Manvi's `command-gate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShimAction {
    /// Clean pass: `exec` the real binary with no stderr noise.
    Allow,
    /// Proceed to `exec`, but print an explicit warning/notice to stderr first
    /// so a non-check, degraded check, or non-interactive `Ask` is never silent.
    AllowWithNotice(String),
    /// Block execution: print `reason` to stderr and exit with `exit_code`
    /// without calling `exec`.
    Deny { reason: String, exit_code: i32 },
}

/// Returns `<config_dir>/guard-bin`.
#[must_use]
pub fn bin_dir(config_dir: &Path) -> PathBuf {
    config_dir.join(BIN_DIR_NAME)
}

/// Parses `argv` to determine whether this process was invoked as a command-guard
/// shim — either via a symlink whose basename is in [`PROGRAMS`], or explicitly
/// as `waylode-hook guard-shim [--] <program> [args]`.
#[must_use]
pub fn parse_invocation(argv: &[OsString]) -> Option<(String, Vec<OsString>, InvocationMode)> {
    let name = Path::new(argv.first()?)
        .file_name()?
        .to_string_lossy()
        .into_owned();
    if PROGRAMS.contains(&name.as_str()) {
        return Some((name, argv[1..].to_vec(), InvocationMode::Symlink));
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
    if program.is_empty() {
        return None;
    }
    Some((program, rest[1..].to_vec(), InvocationMode::Subcommand))
}

/// `(program, args)` when this process was started as a command-guard shim.
#[must_use]
pub fn invocation(argv: &[OsString]) -> Option<(String, Vec<OsString>)> {
    parse_invocation(argv).map(|(program, args, _)| (program, args))
}

/// Reconstructs a shell command line from `(program, args)` for Signal Guard
/// and Manvi `command-gate` evaluation.
///
/// Arguments containing whitespace, shell metacharacters, or empty strings are
/// POSIX single-quoted so the downstream shell lexer reads the exact literal
/// `argv` words the OS passed to the shim.
#[must_use]
pub fn reconstruct_command(program: &str, args: &[OsString]) -> String {
    let mut out = String::new();
    push_shell_word(&mut out, program);
    for arg in args {
        out.push(' ');
        push_shell_word(&mut out, &arg.to_string_lossy());
    }
    out
}

fn is_safe_unquoted_word(word: &str) -> bool {
    !word.is_empty()
        && word.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'-' | b'_' | b'.' | b'/' | b':' | b'=' | b'+' | b'@' | b',' | b'%'
                )
        })
}

fn push_shell_word(out: &mut String, word: &str) {
    if is_safe_unquoted_word(word) {
        out.push_str(word);
        return;
    }
    out.push('\'');
    for ch in word.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
}

/// Translates a `command-gate` [`HookOutput`] into a [`ShimAction`].
///
/// * `Deny` always refuses execution with [`EXIT_DENIED`].
/// * `Ask` refuses when `fail_closed_on_ask` is `true`, otherwise emits a loud
///   warning to stderr and proceeds.
/// * Any non-empty `system_message` (harness missing, gate failed, timeout,
///   warning rung, or degraded check) is always surfaced to stderr so a failed
///   or incomplete policy check is never silent.
#[must_use]
pub fn evaluate_output(output: &HookOutput, fail_closed_on_ask: bool) -> ShimAction {
    let decision = output
        .hook_specific_output
        .as_ref()
        .and_then(|s| s.permission_decision);
    let reason = output
        .hook_specific_output
        .as_ref()
        .and_then(|s| s.permission_decision_reason.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let notice = output
        .system_message
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let combined = |fallback: &str| match (reason, notice) {
        (Some(r), Some(n)) if r != n => format!("{r}\n{n}"),
        (Some(r), _) => r.to_string(),
        (None, Some(n)) => n.to_string(),
        (None, None) => fallback.to_string(),
    };

    match decision {
        Some(PermissionDecision::Deny) => ShimAction::Deny {
            reason: combined("command refused by Waylode command-guard policy"),
            exit_code: EXIT_DENIED,
        },
        Some(PermissionDecision::Ask) => {
            let detail = combined("command requires approval under Waylode command-guard policy");
            if fail_closed_on_ask {
                ShimAction::Deny {
                    reason: format!("{detail} (fail-closed policy active)"),
                    exit_code: EXIT_DENIED,
                }
            } else {
                ShimAction::AllowWithNotice(format!(
                    "waylode guard-shim WARNING (ask verdict in non-interactive shim): {detail}"
                ))
            }
        }
        None => match notice {
            Some(msg) => ShimAction::AllowWithNotice(format!("waylode guard-shim: {msg}")),
            None => ShimAction::Allow,
        },
    }
}

/// Removes every directory in `skip` from `path` so nested child invocations
/// bypass `guard-bin` even if they clear `WAYLODE_GUARD_HELD`.
#[must_use]
pub fn strip_dirs_from_path(path: &OsStr, skip: &[PathBuf]) -> OsString {
    let entries: Vec<PathBuf> = std::env::split_paths(path)
        .filter(|dir| !skip.iter().any(|s| s == dir))
        .collect();
    std::env::join_paths(&entries).unwrap_or_else(|_| OsString::new())
}

/// Returns `true` when the process environment carries a Waylode session marker.
///
/// Used in symlink-dispatch mode so standalone developer terminals outside
/// Waylode transparently `exec` the real binary without policy interference.
#[must_use]
pub fn has_waylode_session_env() -> bool {
    let non_empty = |key: &str| std::env::var_os(key).is_some_and(|v| !v.is_empty());
    let non_empty_compat = |primary: &str, legacy: &str| {
        crate::env_compat::var_os_compat(primary, legacy).is_some_and(|v| !v.is_empty())
    };
    non_empty(BIN_ENV)
        || non_empty_compat(
            crate::terminal::TERMINAL_SESSION_ENV,
            crate::terminal::LEGACY_TERMINAL_SESSION_ENV,
        )
        || non_empty_compat(
            crate::alerts::bridge::SESSION_ENV,
            crate::alerts::bridge::LEGACY_SESSION_ENV,
        )
        || non_empty_compat(super::AGENT_KIND_ENV, super::LEGACY_AGENT_KIND_ENV)
}

fn fail_closed_enabled() -> bool {
    std::env::var(FAIL_CLOSED_ENV)
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .is_some_and(|v| matches!(v.as_str(), "1" | "true" | "yes" | "on"))
}

fn re_entry_held() -> bool {
    std::env::var_os(HELD_ENV).is_some_and(|v| !v.is_empty())
}

/* ── Symlink management (mirrors sysload::lease) ─────────────────────────── */

/// Parses `waylode-hook --version` stdout to confirm the binary serves
/// `guard-shim` mode.
pub fn identity_serves_guard_shim(output: &str) -> Result<(), String> {
    let mut lines = output.lines();
    let first = lines.next().unwrap_or_default().trim();
    if !first.starts_with("waylode-hook ") && !first.starts_with("gitpulse-hook ") {
        let shown: String = first.chars().take(80).collect();
        return Err(if shown.is_empty() {
            "it printed no identity for --version".into()
        } else {
            format!("its --version answer is not a waylode-hook identity: {shown:?}")
        });
    }
    let served = lines
        .find_map(|line| line.strip_prefix("subcommands:"))
        .map(|list| {
            list.split(',')
                .map(str::trim)
                .any(|name| name == SUBCOMMAND)
        });
    match served {
        Some(true) => Ok(()),
        Some(false) => Err(format!(
            "{first} does not serve {SUBCOMMAND} mode: it predates the PATH command-guard shim"
        )),
        None => Err(format!(
            "{first} lists no subcommands, so it predates the PATH command-guard shim"
        )),
    }
}

enum HookAnswer {
    Known(Result<(), String>),
    Unknown(String),
}

fn ask_hook(target: &Path) -> HookAnswer {
    let Some(program) = target.to_str() else {
        return HookAnswer::Known(Err(format!(
            "{} is not a UTF-8 path, so it cannot be run to ask what it is",
            target.display()
        )));
    };
    match crate::engine::process::capture_command(
        program,
        &["--version"],
        None,
        HOOK_PROBE_TIMEOUT,
        &[],
    ) {
        Err(error) => HookAnswer::Unknown(format!(
            "could not ask {} what it is: {}",
            target.display(),
            error.message()
        )),
        Ok(out) if !out.success => HookAnswer::Unknown(format!(
            "{} --version exited {}",
            target.display(),
            out.status_code
        )),
        Ok(out) => HookAnswer::Known(identity_serves_guard_shim(&out.stdout_text())),
    }
}

/// Cached probe verifying whether `target` serves `guard-shim` mode.
pub fn check_hook(target: &Path) -> HookCheck {
    type Key = (PathBuf, u64, u64, u64, i128);
    static KNOWN: OnceLock<Mutex<HashMap<Key, Result<(), String>>>> = OnceLock::new();
    let meta = match std::fs::metadata(target) {
        Ok(meta) => meta,
        Err(e) => return HookCheck::NotAWrapper(format!("cannot read {}: {e}", target.display())),
    };
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(-1, |d| d.as_nanos() as i128);
    let key: Key = (
        target.to_path_buf(),
        meta.dev(),
        meta.ino(),
        meta.len(),
        mtime,
    );
    let known = KNOWN.get_or_init(|| Mutex::new(HashMap::new()));
    let as_check = |answer: &Result<(), String>| match answer {
        Ok(()) => HookCheck::Serves,
        Err(why) => HookCheck::NotAWrapper(why.clone()),
    };
    if let Some(answer) = known
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
    {
        return as_check(answer);
    }
    match ask_hook(target) {
        HookAnswer::Known(answer) => {
            let mut known = known
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if known.len() >= 32 {
                known.clear();
            }
            let check = as_check(&answer);
            known.insert(key, answer);
            check
        }
        HookAnswer::Unknown(why) => HookCheck::Unverified(why),
    }
}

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
            "{} points at {}, which is not a command-guard shim: {why}",
            link.display(),
            target.display()
        )),
        HookCheck::Unverified(why) => LinkState::Unverified(format!(
            "{} points at {}, which could not be verified as a command-guard shim: {why}",
            link.display(),
            target.display()
        )),
    }
}

/// Returns `None` when every symlink in `bin` exists and points to a valid
/// `waylode-hook` binary serving `guard-shim`; otherwise explains the first
/// problem found.
pub fn links_problem(bin: &Path, hook: Option<&Path>) -> Option<String> {
    let want = hook.map(|h| std::fs::canonicalize(h).unwrap_or_else(|_| h.to_path_buf()));
    PROGRAMS
        .iter()
        .find_map(|name| match link_state(&bin.join(name), want.as_deref()) {
            LinkState::Works => None,
            LinkState::Broken(why) | LinkState::Unverified(why) => Some(why),
        })
}

/// Creates or atomically replaces `<config_dir>/guard-bin/{pkill,killall,git,rm,chmod,chown}`
/// symlinks pointing to `hook`.
///
/// Mirrors `sysload::lease::ensure_links`: validates `hook` serves `guard-shim`
/// before creating symlinks, and cleans up any broken symlinks if validation fails.
pub fn ensure_links(config_dir: &Path, hook: &Path) -> Result<(), String> {
    let bin = bin_dir(config_dir);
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
            "{} could not be verified as a command-guard shim, so no link was made or changed: {why}",
            hook.display()
        )),
    };
    if let Some(why) = why {
        let mut removed = Vec::new();
        let mut kept = Vec::new();
        for name in PROGRAMS {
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
                "; removed broken guard-bin link(s) ({})",
                removed.join(", ")
            ));
        }
        if !kept.is_empty() {
            message.push_str(&format!("; could NOT remove {}", kept.join(", ")));
        }
        return Err(message);
    }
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

/// Best-effort lazy installation of `guard-bin` symlinks before spawning a
/// guarded PTY (e.g. if the startup background task has not finished yet or
/// when running headless in `waylode-ptyd`).
pub fn ensure_links_best_effort(config_dir: &Path) {
    let bin = bin_dir(config_dir);
    if links_problem(&bin, None).is_none() {
        return;
    }
    let explicit = crate::env_compat::var_os_compat("WAYLODE_HOOK_PATH", "GITPULSE_HOOK_PATH")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from);
    let exe = std::env::current_exe().ok();
    let Ok(hook) =
        crate::workbench::claude_hook::resolve_binary(explicit.as_deref(), exe.as_deref())
    else {
        return;
    };
    if let Err(error) = ensure_links(config_dir, &hook) {
        log::warn!(target: "hooks", "command-guard shim links not installed: {error}");
    }
}

/// Environment mutations for a Waylode-launched PTY: prepends `guard-bin` to
/// `PATH` and sets `WAYLODE_GUARD_BIN` when `enabled` and the links are usable;
/// otherwise removes `WAYLODE_GUARD_BIN` so a stale inherited value never leaks.
#[must_use]
pub fn launch_env(
    config_dir: Option<&Path>,
    existing_path: Option<&OsStr>,
    enabled: bool,
) -> Vec<(&'static str, Option<OsString>)> {
    let bin = config_dir.map(bin_dir);
    let usable = enabled
        && bin
            .as_deref()
            .is_some_and(|bin| links_problem(bin, None).is_none());
    match (usable, bin) {
        (true, Some(bin)) => vec![
            ("PATH", Some(path_with_bin_first(&bin, existing_path))),
            (BIN_ENV, Some(bin.into_os_string())),
        ],
        _ => vec![(BIN_ENV, None)],
    }
}

/* ── Runtime entry point & execve ────────────────────────────────────────── */

fn say_stderr(line: &str) {
    let _ = writeln!(std::io::stderr(), "{line}");
}

/// Replaces this process with `program`, restoring default `SIGPIPE` so
/// downstream pipelines behave identically to an unshimmed invocation.
fn exec(
    program: &Path,
    argv0: &str,
    args: &[OsString],
    env: Vec<(OsString, OsString)>,
) -> std::io::Error {
    let cstr = |bytes: &[u8]| CString::new(bytes.to_vec());
    let Ok(path) = cstr(program.as_os_str().as_bytes()) else {
        return std::io::Error::from(std::io::ErrorKind::InvalidInput);
    };
    let mut argv: Vec<CString> = Vec::with_capacity(args.len() + 1);
    for word in std::iter::once(OsStr::new(argv0)).chain(args.iter().map(OsString::as_os_str)) {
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
    // SAFETY: `path`, `argv`, and `envp` contain valid NUL-terminated CStrings
    // that outlive `execve`, and both pointer arrays are null-terminated.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        libc::execve(path.as_ptr(), argv_ptrs.as_ptr(), env_ptrs.as_ptr());
    }
    std::io::Error::last_os_error()
}

fn finish_exec_error(error: std::io::Error, real: &Path) -> i32 {
    say_stderr(&format!(
        "waylode-hook guard-shim: could not run {}: {error}",
        real.display()
    ));
    if error.kind() == std::io::ErrorKind::NotFound {
        127
    } else {
        126
    }
}

/// Runs the command-guard shim if this process was invoked as one (either via a
/// `guard-bin` symlink or `waylode-hook guard-shim -- <program> [args]`).
///
/// Returns `None` for normal hook subcommands. On a clean pass, `execve`
/// replaces this process and never returns; `Some(code)` is returned only on
/// refusal (`EXIT_DENIED`), missing binary (`127`), or `execve` failure.
pub fn maybe_run() -> Option<i32> {
    let argv: Vec<OsString> = std::env::args_os().collect();
    let (program, args, mode) = parse_invocation(&argv)?;
    Some(run(&program, &args, mode))
}

fn run(program: &str, args: &[OsString], mode: InvocationMode) -> i32 {
    let config = crate::tool_config::default_config_dir();
    let own_exe = std::env::current_exe().unwrap_or_default();
    let mut skip: Vec<PathBuf> = Vec::new();
    if let Some(config) = &config {
        skip.push(bin_dir(config));
    }
    if let Some(bin) = std::env::var_os(BIN_ENV).filter(|v| !v.is_empty()) {
        skip.push(PathBuf::from(bin));
    }
    let current_path = std::env::var_os("PATH");
    let real = current_path
        .as_deref()
        .and_then(|path| resolve_program(program, path, &skip, &own_exe));
    let Some(real) = real else {
        say_stderr(&format!(
            "waylode-hook guard-shim: no {program} found on PATH (past Waylode's guard-bin); nothing was run"
        ));
        return 127;
    };

    let build_child_env = || {
        let mut base: Vec<(OsString, OsString)> = std::env::vars_os().collect();
        if let Some(path) = current_path.as_deref() {
            let stripped = strip_dirs_from_path(path, &skip);
            base.retain(|(k, _)| k != OsStr::new("PATH"));
            base.push((OsString::from("PATH"), stripped));
        }
        exec_env(base, &[(HELD_ENV, "1".to_string())], &[])
    };

    // Bypass on re-entry, or when invoked via symlink outside a Waylode session
    // so standalone developer terminals are never disrupted.
    if re_entry_held() || (mode == InvocationMode::Symlink && !has_waylode_session_env()) {
        let env = build_child_env();
        return finish_exec_error(exec(&real, program, args, env), &real);
    }

    // Prevent any subprocess spawned during policy evaluation (e.g. `git
    // rev-parse` inside `judge_command`) from recursing back into this shim.
    // Called while this process is still single-threaded, before `within_budget`
    // spawns any worker thread.
    std::env::set_var(HELD_ENV, "1");

    let cwd = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let session_id = crate::env_compat::var_compat(
        crate::alerts::bridge::SESSION_ENV,
        crate::alerts::bridge::LEGACY_SESSION_ENV,
    )
    .unwrap_or_default();
    let command = reconstruct_command(program, args);
    let input = HookInput {
        hook_event_name: PRE_TOOL_USE.to_string(),
        session_id,
        cwd,
        tool_name: "Bash".to_string(),
        command,
        ..Default::default()
    };

    let fail_closed = fail_closed_enabled();
    let action = match std::panic::catch_unwind(|| run_command_gate(&input)) {
        Ok(output) => evaluate_output(&output, fail_closed),
        Err(_) => {
            let msg =
                "policy evaluation failed unexpectedly (internal panic); command was NOT verified";
            if fail_closed {
                ShimAction::Deny {
                    reason: format!("waylode guard-shim: {msg} (fail-closed policy active)"),
                    exit_code: EXIT_DENIED,
                }
            } else {
                ShimAction::AllowWithNotice(format!("waylode guard-shim: {msg}"))
            }
        }
    };

    // Tear down any harness sidecar started during policy evaluation before
    // `execve` replaces this process or before exiting non-zero.
    crate::harness::sidecar::shutdown_for_hook_exit();

    match action {
        ShimAction::Deny { reason, exit_code } => {
            say_stderr(&format!(
                "waylode guard-shim: BLOCKED `{program}`: {reason}"
            ));
            exit_code
        }
        ShimAction::AllowWithNotice(notice) => {
            say_stderr(&notice);
            let env = build_child_env();
            finish_exec_error(exec(&real, program, args, env), &real)
        }
        ShimAction::Allow => {
            let env = build_child_env();
            finish_exec_error(exec(&real, program, args, env), &real)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::decision;
    use std::os::unix::fs::PermissionsExt;

    fn os(xs: &[&str]) -> Vec<OsString> {
        xs.iter().map(OsString::from).collect()
    }

    fn write_exec(path: &Path, body: &str) {
        std::fs::write(path, body).unwrap();
        let mut perms = std::fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).unwrap();
    }

    #[test]
    fn invocation_matches_all_guarded_symlinks_and_subcommand() {
        for prog in PROGRAMS {
            let argv = os(&[prog, "-f", "sleep"]);
            let (parsed, args, mode) =
                parse_invocation(&argv).expect("symlink invocation should match");
            assert_eq!(parsed, prog);
            assert_eq!(args, os(&["-f", "sleep"]));
            assert_eq!(mode, InvocationMode::Symlink);

            let full_path = format!("/tmp/guard-bin/{prog}");
            let argv_path = os(&[&full_path, "status"]);
            let (parsed2, args2, mode2) =
                parse_invocation(&argv_path).expect("path symlink should match");
            assert_eq!(parsed2, prog);
            assert_eq!(args2, os(&["status"]));
            assert_eq!(mode2, InvocationMode::Symlink);
        }

        // Explicit subcommand with and without `--`
        let (p, a, m) =
            parse_invocation(&os(&["waylode-hook", "guard-shim", "--", "git", "status"]))
                .expect("subcommand with -- should match");
        assert_eq!(p, "git");
        assert_eq!(a, os(&["status"]));
        assert_eq!(m, InvocationMode::Subcommand);

        let (p, a, m) =
            parse_invocation(&os(&["waylode-hook", "guard-shim", "pkill", "-f", "foo"]))
                .expect("subcommand without -- should match");
        assert_eq!(p, "pkill");
        assert_eq!(a, os(&["-f", "foo"]));
        assert_eq!(m, InvocationMode::Subcommand);

        // Non-matching invocations must return None so normal hooks run.
        assert!(parse_invocation(&os(&["waylode-hook", "command-gate"])).is_none());
        assert!(parse_invocation(&os(&["waylode-hook", "lease", "--", "cargo", "test"])).is_none());
        assert!(parse_invocation(&os(&["cargo", "build"])).is_none());
        assert!(parse_invocation(&os(&["waylode-hook", "guard-shim"])).is_none());
        assert!(parse_invocation(&os(&["waylode-hook", "guard-shim", "--"])).is_none());
    }

    #[test]
    fn should_inject_guard_bin_only_for_non_claude_agent_ptys() {
        assert!(should_inject_guard_bin(Some("codex")));
        assert!(should_inject_guard_bin(Some("agy")));
        assert!(should_inject_guard_bin(Some("grok")));

        assert!(!should_inject_guard_bin(Some("claude")));
        assert!(!should_inject_guard_bin(Some("manvi")));
        assert!(!should_inject_guard_bin(Some("zsh")));
        assert!(!should_inject_guard_bin(None));
    }

    #[test]
    fn reconstruct_command_quotes_spaces_empty_and_metacharacters() {
        assert_eq!(
            reconstruct_command("git", &os(&["status", "--short"])),
            "git status --short"
        );
        assert_eq!(
            reconstruct_command("pkill", &os(&["-f", "sleep 60", "-u", "alice"])),
            "pkill -f 'sleep 60' -u alice"
        );
        assert_eq!(
            reconstruct_command("rm", &os(&["", "it's a file; $HOME"])),
            "rm '' 'it'\\''s a file; $HOME'"
        );
    }

    #[test]
    fn evaluate_output_handles_deny_ask_notice_and_clean_allow() {
        // Deny blocks without exec.
        let deny = HookOutput {
            hook_specific_output: Some(decision(
                PRE_TOOL_USE,
                PermissionDecision::Deny,
                "signal guard refused pattern".into(),
            )),
            system_message: None,
        };
        assert_eq!(
            evaluate_output(&deny, false),
            ShimAction::Deny {
                reason: "signal guard refused pattern".into(),
                exit_code: EXIT_DENIED,
            }
        );

        // Ask emits loud warning when non-interactive, or denies when fail-closed.
        let ask = HookOutput {
            hook_specific_output: Some(decision(
                PRE_TOOL_USE,
                PermissionDecision::Ask,
                "unreadable regex".into(),
            )),
            system_message: Some("process table unavailable".into()),
        };
        match evaluate_output(&ask, false) {
            ShimAction::AllowWithNotice(msg) => {
                assert!(msg.contains("WARNING"), "{msg}");
                assert!(msg.contains("unreadable regex"), "{msg}");
                assert!(msg.contains("process table unavailable"), "{msg}");
            }
            other => panic!("expected AllowWithNotice, got {other:?}"),
        }
        match evaluate_output(&ask, true) {
            ShimAction::Deny { reason, exit_code } => {
                assert_eq!(exit_code, EXIT_DENIED);
                assert!(reason.contains("fail-closed"), "{reason}");
            }
            other => panic!("expected Deny under fail-closed, got {other:?}"),
        }

        // Failed policy check (system_message without Deny) never passes silently.
        let notice = HookOutput::notice("No MANVI harness is installed. It ran UNGATED.");
        match evaluate_output(&notice, false) {
            ShimAction::AllowWithNotice(msg) => {
                assert!(msg.contains("UNGATED"), "{msg}");
            }
            other => panic!("expected AllowWithNotice, got {other:?}"),
        }

        // Clean pass produces Allow.
        assert_eq!(
            evaluate_output(&HookOutput::silent(), false),
            ShimAction::Allow
        );
    }

    #[test]
    fn strip_dirs_from_path_removes_guard_bin_and_preserves_order() {
        let guard = PathBuf::from("/tmp/cfg/guard-bin");
        let lease = PathBuf::from("/tmp/cfg/lease-bin");
        let usr = PathBuf::from("/usr/bin");
        let joined = std::env::join_paths([&guard, &lease, &usr]).unwrap();
        let stripped = strip_dirs_from_path(&joined, std::slice::from_ref(&guard));
        let entries: Vec<PathBuf> = std::env::split_paths(&stripped).collect();
        assert_eq!(entries, vec![lease, usr]);
    }

    #[test]
    fn identity_serves_guard_shim_validates_version_output() {
        assert!(identity_serves_guard_shim(
            "waylode-hook 0.2.0\nsubcommands: command-gate, lease, guard-shim\n"
        )
        .is_ok());
        assert!(identity_serves_guard_shim(
            "waylode-hook 0.2.0\nsubcommands: command-gate, lease\n"
        )
        .is_err());
        assert!(identity_serves_guard_shim("not-a-hook 1.0").is_err());
        assert!(identity_serves_guard_shim("").is_err());
    }

    #[test]
    fn ensure_links_and_launch_env_manage_guard_bin_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("cfg");
        let fake_hook = dir.path().join("waylode-hook");
        write_exec(
            &fake_hook,
            "#!/bin/sh\necho 'waylode-hook 0.2.0'\necho 'subcommands: command-gate, lease, guard-shim'\n",
        );

        // Before links exist, launch_env does not prepend guard-bin.
        let before = launch_env(Some(&config), Some(OsStr::new("/usr/bin")), true);
        assert_eq!(before, vec![(BIN_ENV, None)]);

        ensure_links(&config, &fake_hook).expect("ensure_links should succeed");
        let bin = bin_dir(&config);
        assert_eq!(links_problem(&bin, Some(&fake_hook)), None);

        // Every guarded program is linked to fake_hook.
        for prog in PROGRAMS {
            assert_eq!(std::fs::read_link(bin.join(prog)).unwrap(), fake_hook);
        }

        // Enabled launch_env prepends guard-bin and exports WAYLODE_GUARD_BIN.
        let enabled = launch_env(Some(&config), Some(OsStr::new("/usr/bin")), true);
        assert_eq!(enabled.len(), 2);
        assert_eq!(enabled[0].0, "PATH");
        let path_entries: Vec<PathBuf> =
            std::env::split_paths(enabled[0].1.as_deref().unwrap()).collect();
        assert_eq!(path_entries[0], bin);
        assert_eq!(path_entries[1], PathBuf::from("/usr/bin"));
        assert_eq!(enabled[1], (BIN_ENV, Some(bin.clone().into_os_string())));

        // Disabled launch_env removes WAYLODE_GUARD_BIN.
        let disabled = launch_env(Some(&config), Some(OsStr::new("/usr/bin")), false);
        assert_eq!(disabled, vec![(BIN_ENV, None)]);

        // A stale hook without guard-shim is refused and does not overwrite valid links.
        let stale_hook = dir.path().join("stale-hook");
        write_exec(
            &stale_hook,
            "#!/bin/sh\necho 'waylode-hook 0.1.0'\necho 'subcommands: command-gate, lease'\n",
        );
        assert!(ensure_links(&config, &stale_hook).is_err());
    }

    #[test]
    fn resolve_program_skips_guard_bin_and_finds_real_binary() {
        let dir = tempfile::tempdir().unwrap();
        let guard = dir.path().join("guard-bin");
        let real_dir = dir.path().join("real-bin");
        std::fs::create_dir_all(&guard).unwrap();
        std::fs::create_dir_all(&real_dir).unwrap();

        let fake_hook = dir.path().join("waylode-hook");
        write_exec(&fake_hook, "#!/bin/sh\nexit 0\n");
        std::os::unix::fs::symlink(&fake_hook, guard.join("pkill")).unwrap();

        let real_pkill = real_dir.join("pkill");
        write_exec(&real_pkill, "#!/bin/sh\nexit 0\n");

        let path = std::env::join_paths([&guard, &real_dir]).unwrap();
        let resolved = resolve_program("pkill", &path, std::slice::from_ref(&guard), &fake_hook);
        assert_eq!(resolved, Some(real_pkill));
    }
}
