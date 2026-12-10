//! `guard-bin` PATH command shim fallback for vendors without native
//! `PreToolUse` hooks (Waylode-launched Grok sessions and Antigravity IDE
//! `<= 2.32.1` / `agy` CLI `1.x` sessions).
//!
//! Modeled on [`super::lease_wrapper`]: Waylode populates `<config>/guard-bin/`
//! with symlinks to `waylode-hook` for high-risk shell utilities and prepends
//! that directory to `PATH` (setting `WAYLODE_GUARD_BIN`). When invoked through
//! a symlink (or explicitly as `waylode-hook guard -- <program> <args>`), this
//! module reconstructs the command line, evaluates built-in `ref_guard`,
//! `signal_guard`, and the shared [`crate::tool_config::GuardRulesConfig`]
//! regex table (`always_deny` > `always_ask` > `always_allow`), and either:
//! - refuses with exit code `126` and a clear `[waylode guard]` diagnostic on
//!   stderr when denied, OR
//! - strips `guard-bin` from `PATH`, sets `WAYLODE_GUARD_HELD=1` to prevent
//!   recursive interception, and `exec`s the real binary.

use std::ffi::{CString, OsStr, OsString};
use std::io::Write;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use super::advisory_once::private_dir;
use super::{signal_guard, HookInput, HostKind};
use crate::tool_config::{GuardRuleDecision, GuardRulesConfig};

/// Explicit subcommand form: `waylode-hook guard -- <program> <args...>`.
pub const SUBCOMMAND: &str = "guard";

/// Directory name under Waylode's config dir holding the PATH shim symlinks.
pub const DIR_NAME: &str = "guard-bin";

/// Environment variable naming the active `guard-bin` directory on `PATH`.
pub const BIN_ENV: &str = "WAYLODE_GUARD_BIN";

/// Environment variable set before `exec`ing the real binary to prevent
/// recursive shim interception.
pub const HELD_ENV: &str = "WAYLODE_GUARD_HELD";

/// Exit code returned when a command is refused by `guard-bin` (POSIX
/// "command invoked cannot execute").
pub const EXIT_BLOCKED: i32 = 126;

/// High-risk programs wrapped by `<config>/guard-bin/`.
pub const PROGRAMS: [&str; 17] = [
    "rm",
    "git",
    "pkill",
    "killall",
    "kill",
    "curl",
    "wget",
    "chmod",
    "chown",
    "dd",
    "sudo",
    "ssh",
    "scp",
    "rsync",
    "docker",
    "kubectl",
    "terraform",
];

/// Returns `<config_dir>/guard-bin`.
pub fn bin_dir(config_dir: &Path) -> PathBuf {
    config_dir.join(DIR_NAME)
}

/// Whether a Waylode-launched PTY session for `launcher` should receive the
/// `guard-bin` PATH shim fallback.
///
/// - `"grok"`: always uses `guard-bin` (no native `PreToolUse` hook surface).
/// - `"agy"` / `"antigravity"`: uses `guard-bin` whenever the version-gated
///   `PreToolUse` canary is locked off (`IDE <= 2.32.1` or `agy` CLI `1.x`).
/// - `"claude"`, `"codex"`, `"cursor"`: use native `PreToolUse` hooks.
pub fn should_inject_guard_bin(launcher: &str, agy_canary_enabled: bool) -> bool {
    match launcher {
        "grok" => true,
        "agy" | "antigravity" => !agy_canary_enabled,
        _ => false,
    }
}

/// Creates or refreshes `<config_dir>/guard-bin/<prog>` symlinks pointing to `hook`.
pub fn ensure_links(config_dir: &Path, hook: &Path) -> Result<(), String> {
    if !hook.is_file() {
        return Err(format!(
            "{} does not exist, so guard-bin links cannot be created",
            hook.display()
        ));
    }
    let dir = bin_dir(config_dir);
    std::fs::create_dir_all(config_dir)
        .map_err(|e| format!("cannot create {}: {e}", config_dir.display()))?;
    private_dir(&dir).map_err(|why| format!("cannot use {}: {why}", dir.display()))?;

    for name in PROGRAMS {
        let link = dir.join(name);
        if let Ok(target) = std::fs::read_link(&link) {
            if target == hook {
                continue;
            }
        }
        let tmp = dir.join(format!(".{name}.tmp.{}", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        std::os::unix::fs::symlink(hook, &tmp)
            .map_err(|e| format!("cannot symlink {}: {e}", tmp.display()))?;
        if let Err(e) = std::fs::rename(&tmp, &link) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!(
                "cannot install guard-bin link {}: {e}",
                link.display()
            ));
        }
    }
    Ok(())
}

/// Returns `true` when `<config_dir>/guard-bin` exists and contains valid
/// symlinks for all [`PROGRAMS`].
pub fn links_ready(config_dir: &Path) -> bool {
    let dir = bin_dir(config_dir);
    if !dir.is_dir() {
        return false;
    }
    PROGRAMS.iter().all(|name| {
        let link = dir.join(name);
        link.symlink_metadata()
            .is_ok_and(|m| m.file_type().is_symlink())
            && std::fs::read_link(&link).is_ok_and(|target| target.is_file())
    })
}

/// Prepends `dir` to `existing_path` (deduplicating any earlier occurrence).
pub fn path_with_bin_first(dir: &Path, existing_path: Option<&OsStr>) -> OsString {
    let mut parts: Vec<PathBuf> = vec![dir.to_path_buf()];
    if let Some(path) = existing_path {
        for entry in std::env::split_paths(path) {
            if entry != dir && !entry.as_os_str().is_empty() {
                parts.push(entry);
            }
        }
    }
    std::env::join_paths(parts).unwrap_or_else(|_| dir.as_os_str().to_os_string())
}

/// Environment mutations for a PTY session's `guard-bin` PATH shim.
pub fn launch_env(
    config_dir: Option<&Path>,
    existing_path: Option<&OsStr>,
    enabled: bool,
) -> Vec<(&'static str, Option<OsString>)> {
    let Some(cfg) = config_dir else {
        return vec![(BIN_ENV, None)];
    };
    if !enabled || !links_ready(cfg) {
        return vec![(BIN_ENV, None)];
    }
    let dir = bin_dir(cfg);
    vec![
        ("PATH", Some(path_with_bin_first(&dir, existing_path))),
        (BIN_ENV, Some(dir.into_os_string())),
    ]
}

/// Decision reached by `guard-bin` for one wrapped command invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardVerdict {
    /// Proceed to `exec` the real binary.
    Allow,
    /// Proceed to `exec` with a stderr advisory notice.
    Warn(String),
    /// Block execution and exit [`EXIT_BLOCKED`].
    Deny(String),
}

/// Formats `program` and `args` into a shell-like command line for regex and
/// `ref_guard` / `signal_guard` evaluation.
pub fn format_command_line(program: &str, args: &[String]) -> String {
    let mut parts = Vec::with_capacity(args.len() + 1);
    parts.push(program.to_owned());
    for arg in args {
        if arg.is_empty()
            || arg
                .chars()
                .any(|c| c.is_whitespace() || matches!(c, '\'' | '"'))
        {
            parts.push(format!("'{}'", arg.replace('\'', r"'\''")));
        } else {
            parts.push(arg.clone());
        }
    }
    parts.join(" ")
}

/// Pure policy evaluation for `guard-bin`.
///
/// Order (matching `command-gate` invariants):
/// 1. Built-in `ref_guard` (cannot be bypassed by `always_allow`).
/// 2. Built-in `signal_guard` (cannot be bypassed by `always_allow`).
/// 3. Shared `GuardRulesConfig` (`always_deny` > `always_ask` > `always_allow`).
pub fn evaluate_invocation(
    program: &str,
    args: &[String],
    rules: &GuardRulesConfig,
) -> GuardVerdict {
    let cmd_line = format_command_line(program, args);

    if let Some(reason) = crate::hooks::ref_guard_check(&cmd_line) {
        return GuardVerdict::Deny(reason);
    }

    let hook_input = HookInput {
        host: HostKind::Claude,
        command: cmd_line.clone(),
        tool_name: "Bash".to_owned(),
        ..HookInput::default()
    };
    let sig = signal_guard::run(&hook_input);
    if signal_guard::refuses(&sig) {
        let reason = sig
            .hook_specific_output
            .and_then(|s| s.permission_decision_reason)
            .unwrap_or_else(|| "Blocked by Waylode Signal Guard.".to_owned());
        return GuardVerdict::Deny(reason);
    }

    match rules.evaluate_command(&cmd_line) {
        Some(GuardRuleDecision::Deny { pattern, note }) => {
            let suffix = note
                .as_deref()
                .map(|n| format!(" ({n})"))
                .unwrap_or_default();
            GuardVerdict::Deny(format!(
                "Blocked by Waylode Always Deny command rule `{pattern}`{suffix}."
            ))
        }
        Some(GuardRuleDecision::Ask { pattern, note }) => {
            let suffix = note
                .as_deref()
                .map(|n| format!(" ({n})"))
                .unwrap_or_default();
            GuardVerdict::Warn(format!(
                "Notice: matched Waylode Always Ask command rule `{pattern}`{suffix} (non-interactive PATH shim)."
            ))
        }
        Some(GuardRuleDecision::Allow { .. }) | None => GuardVerdict::Allow,
    }
}

/// Parses an invocation if this process was started as `waylode-hook guard -- <prog> <args>`
/// or via a `guard-bin` symlink.
fn parse_invocation(
    argv: &[OsString],
    guard_bin_env: Option<&OsStr>,
) -> Option<(String, Vec<OsString>)> {
    let first = argv.first()?;
    let basename = Path::new(first).file_name()?.to_str()?;

    // Explicit form: `waylode-hook guard -- <program> <args...>`
    if let Some(sub) = argv.get(1).and_then(|s| s.to_str()) {
        if sub == SUBCOMMAND && argv.get(2).and_then(|s| s.to_str()) == Some("--") {
            let program = argv.get(3)?.to_str()?.to_owned();
            let args = argv.get(4..).unwrap_or(&[]).to_vec();
            return Some((program, args));
        }
    }

    // Symlink form: argv[0] is one of PROGRAMS and either argv[0] lives in
    // `WAYLODE_GUARD_BIN` or `WAYLODE_GUARD_BIN` is set.
    if PROGRAMS.contains(&basename) && guard_bin_env.is_some() {
        return Some((basename.to_owned(), argv[1..].to_vec()));
    }
    None
}

fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
}

fn strip_dir_from_path(path: Option<&OsStr>, strip: Option<&Path>) -> OsString {
    let Some(path) = path else {
        return OsString::new();
    };
    let kept: Vec<PathBuf> = std::env::split_paths(path)
        .filter(|entry| strip.is_none_or(|s| entry != s))
        .collect();
    std::env::join_paths(kept).unwrap_or_else(|_| path.to_os_string())
}

fn find_real_binary(program: &str, clean_path: &OsStr) -> Option<PathBuf> {
    if program.contains('/') {
        let p = PathBuf::from(program);
        return is_executable(&p).then_some(p);
    }
    for dir in std::env::split_paths(clean_path) {
        let candidate = dir.join(program);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn exec_real(real: &Path, program: &str, args: &[OsString], clean_path: &OsStr) -> i32 {
    std::env::set_var("PATH", clean_path);
    std::env::set_var(HELD_ENV, "1");

    let Ok(c_path) = CString::new(real.as_os_str().as_bytes()) else {
        return 127;
    };
    let mut c_args: Vec<CString> = Vec::with_capacity(args.len() + 1);
    let Ok(c_prog) = CString::new(program.as_bytes()) else {
        return 127;
    };
    c_args.push(c_prog);
    for a in args {
        let Ok(ca) = CString::new(a.as_bytes()) else {
            return 127;
        };
        c_args.push(ca);
    }
    let mut ptrs: Vec<*const libc::c_char> = c_args.iter().map(|s| s.as_ptr()).collect();
    ptrs.push(std::ptr::null());

    // SAFETY: `c_path` and `ptrs` are valid NUL-terminated C strings with a
    // trailing null pointer; `execv` replaces the process image on success.
    unsafe {
        libc::execv(c_path.as_ptr(), ptrs.as_ptr());
    }
    let err = std::io::Error::last_os_error();
    let _ = writeln!(
        std::io::stderr(),
        "[waylode guard] failed to exec {}: {err}",
        real.display()
    );
    127
}

/// Entrypoint called from `waylode-hook`'s `main()` before `start_deadline()`.
/// Returns `Some(exit_code)` when this process was invoked as a `guard-bin` shim
/// (or never returns on successful `execv`), or `None` for normal hook runs.
pub fn maybe_run() -> Option<i32> {
    let argv: Vec<OsString> = std::env::args_os().collect();
    let guard_bin = std::env::var_os(BIN_ENV);
    let (program, raw_args) = parse_invocation(&argv, guard_bin.as_deref())?;

    let strip_dir = guard_bin.as_deref().map(Path::new);
    let clean_path = strip_dir_from_path(std::env::var_os("PATH").as_deref(), strip_dir);

    // Prevent recursive interception when an already-checked command spawns a helper.
    if std::env::var_os(HELD_ENV).is_none() {
        let string_args: Vec<String> = raw_args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let rules = crate::tool_config::guard_rules();
        match evaluate_invocation(&program, &string_args, &rules) {
            GuardVerdict::Deny(reason) => {
                let _ = writeln!(std::io::stderr(), "[waylode guard] {reason}");
                return Some(EXIT_BLOCKED);
            }
            GuardVerdict::Warn(notice) => {
                let _ = writeln!(std::io::stderr(), "[waylode guard] {notice}");
            }
            GuardVerdict::Allow => {}
        }
    }

    let Some(real) = find_real_binary(&program, &clean_path) else {
        let _ = writeln!(
            std::io::stderr(),
            "[waylode guard] command not found on PATH: {program}"
        );
        return Some(127);
    };
    Some(exec_real(&real, &program, &raw_args, &clean_path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool_config::{GuardRule, GuardRuleScope};

    #[test]
    fn injects_guard_bin_for_grok_and_locked_antigravity_only() {
        assert!(should_inject_guard_bin("grok", false));
        assert!(should_inject_guard_bin("grok", true));
        assert!(should_inject_guard_bin("agy", false));
        assert!(should_inject_guard_bin("antigravity", false));
        assert!(!should_inject_guard_bin("agy", true));
        assert!(!should_inject_guard_bin("claude", false));
        assert!(!should_inject_guard_bin("codex", false));
        assert!(!should_inject_guard_bin("cursor", false));
    }

    #[test]
    fn always_deny_overrides_always_allow_in_guard_bin() {
        let rules = GuardRulesConfig {
            always_deny: vec![GuardRule {
                pattern: r"deploy\s+--prod".into(),
                scope: GuardRuleScope::Command,
                note: Some("no prod deploys".into()),
            }],
            always_ask: vec![],
            always_allow: vec![GuardRule {
                pattern: r".*".into(),
                scope: GuardRuleScope::Command,
                note: None,
            }],
        };
        let verdict = evaluate_invocation("kubectl", &["deploy".into(), "--prod".into()], &rules);
        assert!(matches!(verdict, GuardVerdict::Deny(msg) if msg.contains("no prod deploys")));
    }

    #[test]
    fn ensure_links_creates_symlinks_and_launch_env_prepends_guard_bin() {
        let tmp = tempfile::tempdir().unwrap();
        let hook = tmp.path().join("waylode-hook");
        std::fs::write(&hook, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

        let cfg = tmp.path().join("config");
        ensure_links(&cfg, &hook).unwrap();
        assert!(links_ready(&cfg));

        let env = launch_env(Some(&cfg), Some(OsStr::new("/usr/bin:/bin")), true);
        let path_val = env
            .iter()
            .find(|(k, _)| *k == "PATH")
            .and_then(|(_, v)| v.as_ref())
            .unwrap();
        let first = std::env::split_paths(path_val).next().unwrap();
        assert_eq!(first, bin_dir(&cfg));
    }
}
