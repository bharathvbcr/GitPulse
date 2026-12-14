//! Standalone headless `waylode` CLI binary.

const USAGE: &str = "waylode: the Waylode headless CLI.\n\
\n\
SUBCOMMANDS:\n\
    status [--repo <path>] [--json]   Show Waylode, sandbox, harness, and repo status\n\
    doctor [--fix] [--json]           Check binaries, stale MCP PIDs, duplicates, and sandbox\n\
    daemon --serve-stdio [--repo <p>] Run headless workspace daemon over stdio NDJSON\n\
    open <path>                       Open a repository in a running Waylode desktop app\n\
    worktree <args...>                Delegate to the waylode-worktree engine\n\
\n\
COMPANION TOOLS:\n\
    waylode-mcp   MCP server and one-shot CLI (tools, describe, call, read, trust)\n\
    waylode-hook  Hook executable agent hosts invoke\n\
    wayloded      Background ledger / workspace daemon\n\
    waylode-ptyd  Headless PTY session host\n";

fn write_usage(out: &mut impl std::io::Write, text: &str) {
    let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
}

fn main() {
    waylode_core::engine::process::run_process_with_shared_spawn_budget();
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if args.is_empty()
        || matches!(
            args.first().and_then(|arg| arg.to_str()),
            Some("--help" | "-h")
        )
    {
        write_usage(&mut std::io::stdout().lock(), USAGE);
        std::process::exit(0);
    }
    if let Some(parsed) = waylode_cli::cli::parse_args(&args) {
        let code = match parsed {
            Ok(cmd) => waylode_cli::cli::execute(cmd),
            Err(err) => {
                use std::io::Write as _;
                let _ = writeln!(std::io::stderr().lock(), "waylode: {err}");
                2
            }
        };
        waylode_core::procguard::exit(code);
    }
    if args
        .first()
        .is_some_and(|arg| arg == "--cleaner-due")
    {
        waylode_core::logging::init_for_headless_tick();
        if let Err(reason) = waylode_core::tool_config::migrate_profile_dir(None, |_| false) {
            log::error!("Background cleanup skipped, profile migration blocked: {reason}");
            waylode_core::procguard::exit(1);
        }
        let _signals = waylode_core::procguard::install_signal_handlers();
        let limits = waylode_core::limits::raise_open_file_limit();
        if !limits.is_sufficient() {
            log::warn!("{}", limits.describe());
        }
        let outcome = waylode_core::storage::hygiene::global::run_due_headless();
        if let Err(error) = &outcome {
            log::error!("Background cleanup: {error}", error = error.message());
        }
        waylode_core::procguard::exit(if outcome.is_ok() { 0 } else { 1 });
    }
    if args
        .first()
        .is_some_and(|arg| arg == "--awake-backstop")
    {
        waylode_core::logging::init_for_headless_tick();
        let _signals = waylode_core::procguard::install_signal_handlers();
        let force = args.iter().skip(1).any(|a| a == "--force");
        let code = waylode_core::desktop::awake::backstop::run_backstop_cli(force);
        waylode_core::procguard::exit(code);
    }
    if args.first().is_some_and(|arg| arg == "--session") {
        let rest = &args[1..];
        let code = waylode_core::desktop::awake::run_session_cli(rest);
        waylode_core::procguard::exit(code);
    }
    use std::io::Write as _;
    let _ = writeln!(
        std::io::stderr().lock(),
        "waylode: unknown command (headless build has no desktop GUI; run `waylode --help` for usage)"
    );
    waylode_core::procguard::exit(2);
}
