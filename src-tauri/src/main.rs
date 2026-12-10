#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod cli;

/// Usage text for `--help` / `-h`. Without this the flag falls through to
/// `waylode_lib::run()`, whose single-instance handoff raises the running
/// app's window. `--cleaner-due` is deliberately omitted: it is launchd
/// plumbing, not something a person types.
const USAGE: &str = "waylode: the Waylode desktop app and unified CLI.\n\
\n\
Run it with no arguments (or a repository path) to open the desktop app.\n\
\n\
OPTIONS:\n\
    --safe-mode                       Start with mods disabled and Linux software rendering\n\
    --software-rendering              Force Linux WebKitGTK SHM/CPU software rendering\n\
\n\
SUBCOMMANDS:\n\
    status [--repo <path>] [--json]   Show Waylode, sandbox, harness, and repo status\n\
    doctor [--fix] [--json]           Check binaries, stale MCP PIDs, duplicates, and sandbox\n\
    open <path>                       Open a repository in the desktop app\n\
    worktree <args...>                Delegate to the waylode-worktree engine\n\
\n\
COMPANION TOOLS:\n\
The MCP and hook tools also exist as standalone binaries: `waylode-mcp` (tools,\n\
describe, call, read) queries and drives Waylode from a shell, and `waylode-hook`\n\
is the hook executable agent hosts invoke.\n";

/// Validated WebKitGTK SHM + CPU software-rendering profile for Linux recovery
/// launches (`--safe-mode`, `--no-mods`, `--software-rendering`, or the matching
/// `WAYLODE_*` env flags). Pairing `WEBKIT_DISABLE_DMABUF_RENDERER=0` with
/// `FORCE_SHM=1`, Skia CPU rendering, and software Mesa GL avoids both
/// WebKitGTK's `AcceleratedBackingStore` SIGSEGV (`=1`) and headless/broken-DRM
/// GBM/Skia stalls (`=0` without SHM/CPU).
#[cfg(any(target_os = "linux", test))]
const LINUX_SOFTWARE_RENDERING_ENV: [(&str, &str); 4] = [
    ("WEBKIT_DISABLE_DMABUF_RENDERER", "0"),
    ("WEBKIT_DMABUF_RENDERER_FORCE_SHM", "1"),
    ("WEBKIT_SKIA_ENABLE_CPU_RENDERING", "1"),
    ("LIBGL_ALWAYS_SOFTWARE", "1"),
];

#[cfg(any(target_os = "linux", test))]
fn is_truthy_env_pair(
    primary: &str,
    legacy: &str,
    env_lookup: &impl Fn(&str) -> Option<std::ffi::OsString>,
) -> bool {
    let raw = env_lookup(primary)
        .filter(|v| !v.is_empty())
        .or_else(|| env_lookup(legacy).filter(|v| !v.is_empty()));
    let Some(value) = raw.and_then(|v| v.into_string().ok()) else {
        return false;
    };
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Returns `true` when CLI flags or environment variables request the Linux
/// WebKitGTK SHM/CPU software-rendering fallback.
#[cfg(any(target_os = "linux", test))]
fn linux_software_rendering_requested(
    args: &[std::ffi::OsString],
    env_lookup: &impl Fn(&str) -> Option<std::ffi::OsString>,
) -> bool {
    if args
        .iter()
        .any(|a| a == "--safe-mode" || a == "--no-mods" || a == "--software-rendering")
    {
        return true;
    }
    is_truthy_env_pair("WAYLODE_SAFE_MODE", "GITPULSE_SAFE_MODE", env_lookup)
        || is_truthy_env_pair(
            "WAYLODE_SOFTWARE_RENDERING",
            "GITPULSE_SOFTWARE_RENDERING",
            env_lookup,
        )
}

/// Computes which Linux WebKitGTK fallback environment variables should be set
/// before `waylode_lib::run()`, honoring any variable already set by the caller.
#[cfg(any(target_os = "linux", test))]
fn planned_linux_webkit_fallback_env(
    args: &[std::ffi::OsString],
    env_lookup: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Vec<(&'static str, &'static str)> {
    if !linux_software_rendering_requested(args, &env_lookup) {
        return Vec::new();
    }
    LINUX_SOFTWARE_RENDERING_ENV
        .iter()
        .copied()
        .filter(|(key, _)| env_lookup(key).is_none())
        .collect()
}

/// Applies the Linux WebKitGTK SHM/CPU rendering fallback before `waylode_lib::run()`
/// initializes Tokio, Rayon, or GTK. Must be called single-threaded in `main()`.
#[cfg(target_os = "linux")]
fn apply_linux_webkit_fallback_env(args: &[std::ffi::OsString]) {
    for (key, value) in planned_linux_webkit_fallback_env(args, |k| std::env::var_os(k)) {
        std::env::set_var(key, value);
    }
}

/// Arguments that are answered before the app starts: `--help` and `-h`, as
/// the first argument only. Every other invocation, including none, launchd's
/// `--cleaner-due` and LaunchServices' `-psn_*`, returns `None` and behaves
/// as it always has.
fn early_exit(args: &[std::ffi::OsString]) -> Option<(String, i32)> {
    match args.first().and_then(|arg| arg.to_str()) {
        Some("--help" | "-h") => Some((USAGE.to_owned(), 0)),
        _ => None,
    }
}

/// Writes `text` and flushes. The result is dropped on purpose: a reader that
/// has already gone away (EPIPE) must not turn `--help` into a panic, since
/// Rust ignores SIGPIPE and `print!` would abort with exit 101.
fn write_usage(out: &mut impl std::io::Write, text: &str) {
    let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
}

fn main() {
    // The app spends the per-user spawn budget its agent servers and hooks
    // share. First, ahead of the headless cleanup branch below, which spawns
    // git too and never reaches `run()`. Opting in spawns nothing, so
    // `--help` below can still answer without ever starting the app.
    waylode_lib::engine::process::run_process_with_shared_spawn_budget();
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if let Some((text, code)) = early_exit(&args) {
        write_usage(&mut std::io::stdout().lock(), &text);
        std::process::exit(code);
    }
    if let Some(parsed) = cli::parse_args(&args) {
        let code = match parsed {
            Ok(cmd) => cli::execute(cmd),
            Err(err) => {
                use std::io::Write as _;
                let _ = writeln!(std::io::stderr().lock(), "waylode: {err}");
                2
            }
        };
        waylode_lib::procguard::exit(code);
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--cleaner-due")
    {
        // launchd runs this every 60 s and it usually finds nothing due. A
        // wake that logs nothing leaves the app's log as it was; a raised
        // limit is routine, and only one that fell short is worth a line.
        waylode_lib::logging::init_for_headless_tick();
        // Carry over legacy GitPulse/ -> Waylode/ profile data before any
        // headless cleaner policy or store opens in Waylode/. No window here
        // to ask about a live GitPulse process holding a lock, so a blocked
        // migration is never retried. The identifier is `None`: on macOS the
        // bundle's own identifier decides and the argument is ignored; off
        // macOS `run()` reads it from the Tauri app's config, which this tick
        // never builds, and `None` leaves the profile alone. A migration that
        // did not finish ends this tick before the cleaner runs: cleaning an
        // empty Waylode/ profile is what aborting the migration prevents.
        // launchd runs the next tick in 60 s.
        if let Err(reason) = waylode_lib::tool_config::migrate_profile_dir(None, |_| false) {
            log::error!("Background cleanup skipped, profile migration blocked: {reason}");
            waylode_lib::procguard::exit(1);
        }
        let _signals = waylode_lib::procguard::install_signal_handlers();
        let limits = waylode_lib::limits::raise_open_file_limit();
        if !limits.is_sufficient() {
            log::warn!("{}", limits.describe());
        }
        let outcome = waylode_lib::storage::hygiene::global::run_due_headless();
        if let Err(error) = &outcome {
            log::error!("Background cleanup: {error}", error = error.message());
        }
        waylode_lib::procguard::exit(if outcome.is_ok() { 0 } else { 1 });
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--awake-backstop")
    {
        waylode_lib::logging::init_for_headless_tick();
        let _signals = waylode_lib::procguard::install_signal_handlers();
        let force = std::env::args_os().skip(2).any(|a| a == "--force");
        let code = waylode_lib::desktop::awake::backstop::run_backstop_cli(force);
        waylode_lib::procguard::exit(code);
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--session")
    {
        let rest: Vec<std::ffi::OsString> = std::env::args_os().skip(2).collect();
        let code = waylode_lib::desktop::awake::run_session_cli(&rest);
        waylode_lib::procguard::exit(code);
    }
    if let Some(reason) = waylode_lib::mods::safe_mode_requested_in_env_or_args(&args) {
        waylode_lib::mods::set_safe_mode(true, Some(reason));
    }
    #[cfg(target_os = "linux")]
    apply_linux_webkit_fallback_env(&args);
    waylode_lib::run();
    // The window closing is a normal return, but a `kill` or a logout is not:
    // exiting through `procguard` is what stops that return from overtaking a
    // shutdown sweep that is still killing this session's git subprocesses.
    waylode_lib::procguard::exit(0);
}

#[cfg(test)]
mod tests {
    use super::write_usage;

    struct BrokenPipe;

    impl std::io::Write for BrokenPipe {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
    }

    #[test]
    fn closed_reader_does_not_panic_and_open_reader_gets_the_text() {
        write_usage(&mut BrokenPipe, "usage");
        let mut sink = Vec::new();
        write_usage(&mut sink, "usage");
        assert_eq!(sink, b"usage");
    }

    use super::{
        early_exit, planned_linux_webkit_fallback_env, LINUX_SOFTWARE_RENDERING_ENV, USAGE,
    };
    use std::collections::HashMap;
    use std::ffi::OsString;

    fn args(rest: &[&str]) -> Vec<OsString> {
        rest.iter().map(OsString::from).collect()
    }

    #[test]
    fn help_flags_print_usage_and_exit_zero() {
        for flag in ["--help", "-h"] {
            let (text, code) = early_exit(&args(&[flag])).expect("help is handled early");
            assert_eq!(code, 0, "{flag}");
            assert!(text.contains("waylode-mcp"), "{flag}: {text}");
            assert!(text.contains("waylode-hook"), "{flag}: {text}");
        }
    }

    #[test]
    fn every_other_invocation_falls_through_to_the_app() {
        let cases: [&[&str]; 6] = [
            &[],
            &["--cleaner-due"],
            &["-psn_0_1"],
            &["--helpx"],
            &["help"],
            &["/tmp/some/file"],
        ];
        for case in cases {
            assert!(early_exit(&args(case)).is_none(), "{case:?}");
        }
    }

    #[test]
    fn help_is_recognised_only_as_the_first_argument() {
        assert!(early_exit(&args(&["--cleaner-due", "--help"])).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_first_argument_falls_through_without_panicking() {
        use std::os::unix::ffi::OsStringExt;
        for bytes in [
            vec![0xff],
            vec![b'-', b'-', b'h', b'e', b'l', b'p', 0xff],
            vec![0xc0, 0x80],
        ] {
            assert!(
                early_exit(&[OsString::from_vec(bytes.clone())]).is_none(),
                "{bytes:?}"
            );
        }
    }

    #[test]
    fn help_with_trailing_arguments_still_prints_usage() {
        // Pinned: only the first argument is read, so `--help extra` is help.
        for case in [
            &["--help", "extra"][..],
            &["-h", "--cleaner-due"],
            &["--help", "--help"],
        ] {
            let (_, code) = early_exit(&args(case)).expect("first argument decides");
            assert_eq!(code, 0, "{case:?}");
        }
    }

    #[test]
    fn near_miss_spellings_fall_through_to_the_app() {
        // Exact, case-sensitive match: none of these is help.
        for case in [
            &["-h="][..],
            &["--help="],
            &["--HELP"],
            &["-H"],
            &["-help"],
            &["--", "--help"],
            &[""],
            &[" --help"],
            &["--help "],
        ] {
            assert!(early_exit(&args(case)).is_none(), "{case:?}");
        }
    }

    #[test]
    fn usage_text_is_plain_ascii_lines_naming_real_tools() {
        assert!(USAGE.is_ascii());
        assert!(USAGE.ends_with('\n'));
        for name in ["waylode-mcp", "waylode-hook"] {
            assert!(USAGE.contains(name), "{name}");
        }
        // Every one-shot command the text names is in waylode-mcp's CLI_COMMANDS.
        let mcp = include_str!("bin/waylode-mcp.rs");
        assert!(mcp.contains(
            r#"const CLI_COMMANDS: [&str; 5] = ["tools", "describe", "call", "read", "trust"];"#
        ));
        for command in ["tools", "describe", "call", "read"] {
            assert!(USAGE.contains(command), "{command}");
        }
        for flag in ["--safe-mode", "--software-rendering"] {
            assert!(USAGE.contains(flag), "{flag}");
        }
        assert!(!USAGE.contains("--cleaner-due"));
    }

    fn env_from<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        let map: HashMap<&str, OsString> = pairs
            .iter()
            .map(|(k, v)| (*k, OsString::from(*v)))
            .collect();
        move |key| map.get(key).cloned()
    }

    #[test]
    fn linux_webkit_fallback_is_inactive_on_unflagged_launches() {
        let planned = planned_linux_webkit_fallback_env(&args(&[]), env_from(&[]));
        assert!(
            planned.is_empty(),
            "expected no fallback vars, got {planned:?}"
        );

        let planned_with_repo =
            planned_linux_webkit_fallback_env(&args(&["/tmp/repo"]), env_from(&[]));
        assert!(
            planned_with_repo.is_empty(),
            "expected no fallback vars, got {planned_with_repo:?}"
        );
    }

    #[test]
    fn linux_webkit_fallback_sets_all_four_vars_for_recovery_flags_and_env() {
        let expected = LINUX_SOFTWARE_RENDERING_ENV.to_vec();

        for flag in ["--safe-mode", "--no-mods", "--software-rendering"] {
            let planned = planned_linux_webkit_fallback_env(&args(&[flag]), env_from(&[]));
            assert_eq!(planned, expected, "flag {flag}");
        }

        for (key, value) in [
            ("WAYLODE_SAFE_MODE", "1"),
            ("WAYLODE_SOFTWARE_RENDERING", "1"),
            ("GITPULSE_SAFE_MODE", "true"),
            ("GITPULSE_SOFTWARE_RENDERING", "yes"),
        ] {
            let planned = planned_linux_webkit_fallback_env(&args(&[]), env_from(&[(key, value)]));
            assert_eq!(planned, expected, "env {key}={value}");
        }
    }

    #[test]
    fn linux_webkit_fallback_honors_caller_overrides() {
        let planned = planned_linux_webkit_fallback_env(
            &args(&["--safe-mode"]),
            env_from(&[
                ("WEBKIT_DISABLE_DMABUF_RENDERER", "1"),
                ("LIBGL_ALWAYS_SOFTWARE", "0"),
            ]),
        );
        assert_eq!(
            planned,
            vec![
                ("WEBKIT_DMABUF_RENDERER_FORCE_SHM", "1"),
                ("WEBKIT_SKIA_ENABLE_CPU_RENDERING", "1"),
            ]
        );
    }

    #[test]
    fn linux_webkit_fallback_ignores_falsy_primary_env_even_when_legacy_is_truthy() {
        let planned = planned_linux_webkit_fallback_env(
            &args(&[]),
            env_from(&[
                ("WAYLODE_SAFE_MODE", "0"),
                ("GITPULSE_SAFE_MODE", "1"),
                ("WAYLODE_SOFTWARE_RENDERING", "false"),
                ("GITPULSE_SOFTWARE_RENDERING", "1"),
            ]),
        );
        assert!(
            planned.is_empty(),
            "falsy primary must override legacy: {planned:?}"
        );
    }
}
