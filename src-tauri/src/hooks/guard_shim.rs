//! `waylode-hook guard-shim`: PATH-based command-gate and Signal Guard wrapper
//! for agent hosts that cannot run native `PreToolUse` hooks (Grok CLI and
//! Antigravity IDE <= 2.32.1 / `agy` CLI 1.x).
//!
//! # Why a PATH wrapper
//!
//! Modeled directly on [`super::lease_wrapper`], Waylode places symlinks to
//! `waylode-hook` inside `<config>/guard-bin/` and prepends that directory to
//! `PATH` **exclusively** inside Waylode-spawned PTY environments for
//! non-hooked hosts. User shell rc files (`~/.zshrc`, `~/.bashrc`) are never
//! modified.
//!
//! # Deduplication (`WAYLODE_GUARD_CHECKED`)
//!
//! Hosts with active native `PreToolUse` hooks (Claude Code, Codex, Cursor,
//! and canary-verified Antigravity IDE > 2.32.1) never receive `guard-bin` on
//! `PATH`, and Waylode also sets `WAYLODE_GUARD_CHECKED=1` in their PTY
//! environment so even an inherited `guard-bin` never double-evaluates a
//! command or prints duplicate warnings. After `guard-shim` evaluates a
//! command and lets it proceed, it sets `WAYLODE_GUARD_CHECKED=1` before
//! `execve` so nested child invocations are not re-evaluated.

use std::ffi::{CString, OsStr, OsString};
use std::io::Write;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use super::advisory_once::private_dir;
use super::lease_wrapper::{exec_env, resolve_program};
use super::{HookInput, HookOutput, PermissionDecision};

/// Explicit subcommand form: `waylode-hook guard-shim -- <program> [args...]`.
pub const SUBCOMMAND: &str = "guard-shim";

/// Environment variable naming the active `<config>/guard-bin` directory.
pub const BIN_ENV: &str = "WAYLODE_GUARD_BIN";

/// Per-invocation deduplication marker: when non-empty, `guard-shim` skips
/// policy evaluation and immediately `exec`s the real binary.
pub const CHECKED_ENV: &str = "WAYLODE_GUARD_CHECKED";

/// Exit code returned when `guard-shim` refuses a command (POSIX "cannot execute").
pub const EXIT_BLOCKED: i32 = 126;

/// Programs symlinked in `<config>/guard-bin/`.
///
/// Kept strictly disjoint from [`super::lease_wrapper::PROGRAMS`] so `argv[0]`
/// dispatch in `waylode-hook` is unambiguous.
pub const PROGRAMS: [&str; 8] = ["git", "pkill", "killall", "kill", "rm", "bash", "sh", "zsh"];

/// `<config>/guard-bin`: the directory of shimmed command symlinks.
pub fn bin_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("guard-bin")
}

/// Whether a Waylode-spawned PTY for `provider` should have `guard-bin`
/// prepended to its `PATH`.
///
/// Active automatically for `grok` and for `agy` sessions whose
/// `AgyPreToolUseCanary.enabled` is `false`. Never active for hook-capable
/// hosts (`claude`, `codex`, `cursor`, or canary-verified `agy`).
#[must_use]
pub fn should_inject_guard_bin(provider: &str, agy_canary_enabled: bool) -> bool {
    match provider {
        "grok" => true,
        "agy" => !agy_canary_enabled,
        _ => false,
    }
}

/// Whether `provider` runs native `PreToolUse` hooks when launched by Waylode.
#[must_use]
pub fn host_uses_native_hooks(provider: &str, agy_canary_enabled: bool) -> bool {
    match provider {
        "claude" | "codex" | "cursor" => true,
        "agy" => agy_canary_enabled,
        _ => false,
    }
}

/// Prepends `bin` to `existing`, deduplicating any earlier occurrence of `bin`.
pub fn path_with_bin_first(bin: &Path, existing: Option<&OsStr>) -> OsString {
    let mut entries: Vec<PathBuf> = vec![bin.to_path_buf()];
    if let Some(existing) = existing {
        entries.extend(std::env::split_paths(existing).filter(|entry| entry != bin));
    }
    std::env::join_paths(&entries).unwrap_or_else(|_| bin.as_os_str().to_os_string())
}

/// Whether `<config>/guard-bin` has all required symlinks pointing to an
/// existing file.
pub fn links_ready(bin: &Path) -> bool {
    PROGRAMS.iter().all(|name| {
        let link = bin.join(name);
        std::fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink()) && link.is_file()
    })
}

/// Creates or refreshes `<config>/guard-bin/<prog>` symlinks pointing to `hook`
/// via atomic rename. Never touches user shell rc files.
pub fn ensure_links(config_dir: &Path, hook: &Path) -> Result<(), String> {
    if !hook.is_file() {
        return Err(format!(
            "{} does not exist, so guard-bin links cannot be created",
            hook.display()
        ));
    }
    let bin = bin_dir(config_dir);
    std::fs::create_dir_all(config_dir)
        .map_err(|e| format!("cannot create {}: {e}", config_dir.display()))?;
    private_dir(&bin).map_err(|why| format!("cannot use {}: {why}", bin.display()))?;

    for name in PROGRAMS {
        let link = bin.join(name);
        if let Ok(target) = std::fs::read_link(&link) {
            if target == hook {
                continue;
            }
        }
        let tmp = bin.join(format!(".{name}.waylode-tmp-{}", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        std::os::unix::fs::symlink(hook, &tmp)
            .map_err(|e| format!("cannot create symlink {}: {e}", tmp.display()))?;
        if let Err(e) = std::fs::rename(&tmp, &link) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("cannot install symlink {}: {e}", link.display()));
        }
    }
    Ok(())
}

/// Environment mutations for a Waylode-spawned agent PTY.
///
/// - When `inject_guard_bin` is true and `<config>/guard-bin` links are ready:
///   prepends `guard-bin` to `PATH`, sets `WAYLODE_GUARD_BIN`, and clears any
///   stale `WAYLODE_GUARD_CHECKED`.
/// - When `host_has_hooks` is true: removes `WAYLODE_GUARD_BIN` and sets
///   `WAYLODE_GUARD_CHECKED=1` so hooked hosts never double-evaluate through an
///   inherited `guard-bin`.
/// - Otherwise: removes `WAYLODE_GUARD_BIN` and leaves `PATH` untouched.
pub fn launch_env(
    config_dir: Option<&Path>,
    existing_path: Option<&OsStr>,
    inject_guard_bin: bool,
    host_has_hooks: bool,
) -> Vec<(&'static str, Option<OsString>)> {
    if host_has_hooks {
        return vec![(BIN_ENV, None), (CHECKED_ENV, Some(OsString::from("1")))];
    }
    let bin = config_dir.map(bin_dir);
    let usable = inject_guard_bin && bin.as_deref().is_some_and(links_ready);
    match (usable, bin) {
        (true, Some(bin)) => vec![
            ("PATH", Some(path_with_bin_first(&bin, existing_path))),
            (BIN_ENV, Some(bin.into_os_string())),
            (CHECKED_ENV, None),
        ],
        _ => vec![(BIN_ENV, None)],
    }
}

/// Parses `(program, args)` when this process was invoked as a `guard-shim`
/// symlink (e.g. `<config>/guard-bin/git`) or explicitly as
/// `waylode-hook guard-shim [--] <program> [args...]`.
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

/// Formats `(program, args)` as a POSIX shell command line for `command-gate`
/// and `signal_guard`.
pub fn format_command_line(program: &str, args: &[OsString]) -> String {
    let mut parts = Vec::with_capacity(args.len() + 1);
    parts.push(shell_quote_word(program));
    for arg in args {
        parts.push(shell_quote_word(&arg.to_string_lossy()));
    }
    parts.join(" ")
}

fn shell_quote_word(word: &str) -> String {
    if word.is_empty() {
        return "''".to_string();
    }
    if word.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(c, '-' | '_' | '.' | '/' | '=' | ':' | '@' | '+' | ',' | '~')
    }) {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// Whether `WAYLODE_GUARD_CHECKED` is set to a non-empty value in `env`.
#[must_use]
pub fn is_already_checked(env: &[(OsString, OsString)]) -> bool {
    env.iter()
        .any(|(k, v)| k == OsStr::new(CHECKED_ENV) && !v.is_empty())
}

/// Pure outcome of evaluating a shimmed command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShimVerdict {
    /// Proceed (already checked via `WAYLODE_GUARD_CHECKED`, or clean).
    Allow,
    /// Proceed with a non-silent stderr warning (`PermissionDecision::Ask` or `systemMessage`).
    Warn(String),
    /// Block execution without calling `execve` (`PermissionDecision::Deny`).
    Deny(String),
}

/// Translates a `HookOutput` from `signal_guard` / `command-gate` into a
/// [`ShimVerdict`].
pub fn verdict_from_hook_output(output: &HookOutput) -> ShimVerdict {
    if let Some(specific) = &output.hook_specific_output {
        if let Some(decision) = specific.permission_decision {
            let reason = specific
                .permission_decision_reason
                .as_deref()
                .unwrap_or("blocked by Waylode command guard");
            let full = match output.system_message.as_deref().filter(|s| !s.is_empty()) {
                Some(note) => format!("{reason} ({note})"),
                None => reason.to_string(),
            };
            return match decision {
                PermissionDecision::Deny => ShimVerdict::Deny(full),
                PermissionDecision::Ask => ShimVerdict::Warn(full),
            };
        }
    }
    if let Some(note) = output.system_message.as_deref().filter(|s| !s.is_empty()) {
        return ShimVerdict::Warn(note.to_string());
    }
    ShimVerdict::Allow
}

/// Evaluates `command` in `cwd` through Signal Guard, ref guard, and
/// `command-gate` (Manvi policy when available), returning a [`ShimVerdict`].
pub fn evaluate_command(command: &str, cwd: &str, session_id: &str) -> ShimVerdict {
    let input = HookInput {
        hook_event_name: super::PRE_TOOL_USE.to_string(),
        session_id: session_id.to_string(),
        cwd: cwd.to_string(),
        tool_name: "Bash".to_string(),
        command: command.to_string(),
        ..Default::default()
    };

    // 1. Signal Guard (blast-radius protection for pkill/killall/kill).
    let sig = super::signal_guard::run(&input);
    if super::signal_guard::refuses(&sig) {
        return verdict_from_hook_output(&sig);
    }

    // 2. Hard ref guard (git ref/branch safety rules).
    if let Some(reason) = super::ref_guard::check_bash_command(command, 0) {
        return ShimVerdict::Deny(reason);
    }

    // 3. Command gate (Manvi policy + scoped verdict).
    let judged = super::judge_command(crate::harness::Lane::Hook, cwd, command);
    let gate = super::command_gate_decision(&judged);
    let combined = super::signal_guard::combine(sig, gate);
    verdict_from_hook_output(&combined)
}

fn say_stderr(line: &str) {
    let _ = writeln!(std::io::stderr(), "{line}");
}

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
    // SAFETY: `path`, `argv`, and `envp` are NUL-terminated and live across `execve`.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        libc::execve(path.as_ptr(), argv_ptrs.as_ptr(), env_ptrs.as_ptr());
    }
    std::io::Error::last_os_error()
}

/// Entrypoint called from `waylode-hook`'s `main()` before the hook deadline.
///
/// Returns `None` if this process was not invoked as a `guard-shim`.
/// Otherwise either `exec`s the real binary (never returning) or returns an
/// exit code.
pub fn maybe_run() -> Option<i32> {
    let argv: Vec<OsString> = std::env::args_os().collect();
    let (program, args) = invocation(&argv)?;
    Some(run(&program, &args))
}

fn run(program: &str, args: &[OsString]) -> i32 {
    let env_vars: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    let path_env = env_vars
        .iter()
        .find(|(k, _)| k == OsStr::new("PATH"))
        .map(|(_, v)| v.clone())
        .unwrap_or_default();

    let mut skip = Vec::new();
    if let Some(dir) = env_vars
        .iter()
        .find(|(k, _)| k == OsStr::new(BIN_ENV))
        .map(|(_, v)| PathBuf::from(v))
    {
        skip.push(dir);
    }
    if let Some(cfg) = crate::tool_config::default_config_dir() {
        skip.push(bin_dir(&cfg));
        skip.push(crate::sysload::lease::bin_dir(&cfg));
    }
    let own_exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("waylode-hook"));

    let Some(real_program) = resolve_program(program, &path_env, &skip, &own_exe) else {
        say_stderr(&format!(
            "waylode guard-shim: could not find real '{program}' on PATH"
        ));
        return 127;
    };

    // Deduplication: if WAYLODE_GUARD_CHECKED is already set (e.g. a hooked host
    // or a parent guard-shim already evaluated this invocation), exec directly.
    if !is_already_checked(&env_vars) {
        let cwd = std::env::current_dir()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let session_id = crate::env_compat::var_compat(
            crate::terminal::TERMINAL_SESSION_ENV,
            crate::terminal::LEGACY_TERMINAL_SESSION_ENV,
        )
        .unwrap_or_default();
        let command_line = format_command_line(program, args);
        match evaluate_command(&command_line, &cwd, &session_id) {
            ShimVerdict::Allow => {}
            ShimVerdict::Warn(msg) => {
                say_stderr(&format!("waylode guard-shim: warning: {msg}"));
            }
            ShimVerdict::Deny(reason) => {
                say_stderr(&format!("waylode guard-shim: blocked: {reason}"));
                return EXIT_BLOCKED;
            }
        }
    }

    let next_env = exec_env(env_vars, &[(CHECKED_ENV, "1".to_string())], &[]);
    let err = exec(&real_program, program, args, next_env);
    say_stderr(&format!(
        "waylode guard-shim: failed to exec {}: {err}",
        real_program.display()
    ));
    126
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn os(words: &[&str]) -> Vec<OsString> {
        words.iter().map(OsString::from).collect()
    }

    #[test]
    fn guard_shim_programs_are_disjoint_from_lease_wrapper_programs() {
        for prog in PROGRAMS {
            assert!(
                !super::super::lease_wrapper::PROGRAMS.contains(&prog),
                "{prog} must not overlap lease_wrapper::PROGRAMS"
            );
        }
    }

    #[test]
    fn should_inject_guard_bin_activates_only_for_grok_and_unhooked_agy() {
        assert!(should_inject_guard_bin("grok", false));
        assert!(should_inject_guard_bin("grok", true));
        assert!(should_inject_guard_bin("agy", false));
        assert!(!should_inject_guard_bin("agy", true));
        assert!(!should_inject_guard_bin("claude", false));
        assert!(!should_inject_guard_bin("codex", false));
        assert!(!should_inject_guard_bin("cursor", false));
        assert!(!should_inject_guard_bin("zsh", false));
    }

    #[test]
    fn host_uses_native_hooks_matches_hybrid_matrix() {
        assert!(host_uses_native_hooks("claude", false));
        assert!(host_uses_native_hooks("codex", false));
        assert!(host_uses_native_hooks("cursor", false));
        assert!(host_uses_native_hooks("agy", true));
        assert!(!host_uses_native_hooks("agy", false));
        assert!(!host_uses_native_hooks("grok", false));
    }

    #[test]
    fn invocation_parses_symlink_and_explicit_subcommand() {
        assert_eq!(
            invocation(&os(&["/cfg/guard-bin/git", "push", "--force"])),
            Some(("git".into(), os(&["push", "--force"])))
        );
        assert_eq!(
            invocation(&os(&[
                "/bin/waylode-hook",
                "guard-shim",
                "--",
                "pkill",
                "-f",
                "foo"
            ])),
            Some(("pkill".into(), os(&["-f", "foo"])))
        );
        assert_eq!(
            invocation(&os(&[
                "/bin/waylode-hook",
                "guard-shim",
                "rm",
                "-rf",
                "/tmp/x"
            ])),
            Some(("rm".into(), os(&["-rf", "/tmp/x"])))
        );
        assert_eq!(
            invocation(&os(&["/bin/waylode-hook", "command-gate"])),
            None
        );
        assert_eq!(invocation(&os(&["/cfg/lease-bin/cargo", "build"])), None);
    }

    #[test]
    fn format_command_line_quotes_arguments_with_spaces_safely() {
        assert_eq!(
            format_command_line("pkill", &os(&["-f", "sleep 60"])),
            "pkill -f 'sleep 60'"
        );
        assert_eq!(
            format_command_line("git", &os(&["commit", "-m", "it's fine"])),
            r"git commit -m 'it'\''s fine'"
        );
    }

    #[test]
    fn ensure_links_creates_all_symlinks_and_launch_env_sets_path_or_dedup_marker() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let hook = dir.path().join("waylode-hook");
        std::fs::write(&hook, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

        ensure_links(&config, &hook).unwrap();
        let gbin = bin_dir(&config);
        assert!(links_ready(&gbin));
        for prog in PROGRAMS {
            assert_eq!(std::fs::read_link(gbin.join(prog)).unwrap(), hook);
        }

        // Unhooked host (e.g. grok or agy <= 2.32.1) gets guard-bin first on PATH.
        let unhooked = launch_env(
            Some(&config),
            Some(OsStr::new("/usr/bin:/bin")),
            true,
            false,
        );
        let path_val = unhooked
            .iter()
            .find(|(k, _)| *k == "PATH")
            .and_then(|(_, v)| v.as_ref())
            .unwrap();
        let parts: Vec<PathBuf> = std::env::split_paths(path_val).collect();
        assert_eq!(parts[0], gbin);
        assert_eq!(
            unhooked.iter().find(|(k, _)| *k == BIN_ENV).unwrap().1,
            Some(gbin.clone().into_os_string())
        );
        assert_eq!(
            unhooked.iter().find(|(k, _)| *k == CHECKED_ENV).unwrap().1,
            None
        );

        // Hooked host (e.g. claude/codex/cursor) gets WAYLODE_GUARD_CHECKED=1 and no guard-bin.
        let hooked = launch_env(
            Some(&config),
            Some(OsStr::new("/usr/bin:/bin")),
            false,
            true,
        );
        assert!(hooked.iter().all(|(k, _)| *k != "PATH"));
        assert_eq!(hooked.iter().find(|(k, _)| *k == BIN_ENV).unwrap().1, None);
        assert_eq!(
            hooked.iter().find(|(k, _)| *k == CHECKED_ENV).unwrap().1,
            Some(OsString::from("1"))
        );
    }

    #[test]
    fn is_already_checked_detects_deduplication_marker() {
        assert!(!is_already_checked(&[]));
        assert!(!is_already_checked(&[(
            OsString::from(CHECKED_ENV),
            OsString::from(""),
        )]));
        assert!(is_already_checked(&[(
            OsString::from(CHECKED_ENV),
            OsString::from("1"),
        )]));
    }

    #[test]
    fn verdict_from_hook_output_maps_deny_ask_and_clean() {
        let clean = HookOutput::default();
        assert_eq!(verdict_from_hook_output(&clean), ShimVerdict::Allow);

        let denied = HookOutput {
            hook_specific_output: Some(super::super::decision(
                super::super::PRE_TOOL_USE,
                PermissionDecision::Deny,
                "blocked force push".into(),
            )),
            system_message: None,
        };
        assert_eq!(
            verdict_from_hook_output(&denied),
            ShimVerdict::Deny("blocked force push".into())
        );

        let asked = HookOutput {
            hook_specific_output: Some(super::super::decision(
                super::super::PRE_TOOL_USE,
                PermissionDecision::Ask,
                "unparseable pkill pattern".into(),
            )),
            system_message: Some("check manually".into()),
        };
        assert_eq!(
            verdict_from_hook_output(&asked),
            ShimVerdict::Warn("unparseable pkill pattern (check manually)".into())
        );
    }
}
