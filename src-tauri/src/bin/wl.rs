// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Headless `wl` unified CLI binary (`status`, `doctor`, `open`, `worktree`, `daemon`).
//!
//! Built with `--no-default-features` (no `gui`, Tauri, GTK, or WebKit) so
//! headless servers and CI hosts can run the unified Waylode CLI alongside
//! `wayloded`, `waylode-mcp`, `waylode-hook`, and `waylode-ptyd`.

#[path = "../cli/mod.rs"]
mod cli;

use std::io::Write;

const USAGE: &str = "wl: the Waylode headless unified CLI.\n\
\n\
USAGE:\n\
    wl <subcommand> [options]\n\
\n\
SUBCOMMANDS:\n\
    status [--repo <path>] [--json]   Show Waylode, sandbox, harness, and repo status\n\
    doctor [--fix] [--json]           Check binaries, stale MCP PIDs, duplicates, and sandbox\n\
    open <path>                       Open a repository in the desktop app\n\
    worktree <args...>                Delegate to the waylode-worktree engine\n\
    daemon --serve-stdio              Run Waylode as a headless workspace daemon over stdio NDJSON\n\
\n\
COMPANION TOOLS:\n\
    wayloded, waylode-mcp, waylode-hook, waylode-ptyd\n";

fn write_usage(out: &mut impl Write, text: &str) {
    let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
}

fn main() {
    waylode_lib::engine::process::run_process_with_shared_spawn_budget();
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if args.is_empty()
        || matches!(
            args.first().and_then(|arg| arg.to_str()),
            Some("--help" | "-h")
        )
    {
        write_usage(&mut std::io::stdout().lock(), USAGE);
        waylode_lib::procguard::exit(0);
    }
    if matches!(
        args.first().and_then(|arg| arg.to_str()),
        Some("--version" | "-V")
    ) {
        let _ = writeln!(std::io::stdout().lock(), "wl {}", env!("CARGO_PKG_VERSION"));
        waylode_lib::procguard::exit(0);
    }
    match cli::parse_args(&args) {
        Some(Ok(cmd)) => {
            let code = cli::execute(cmd);
            waylode_lib::procguard::exit(code);
        }
        Some(Err(err)) => {
            let _ = writeln!(std::io::stderr().lock(), "wl: {err}");
            waylode_lib::procguard::exit(2);
        }
        None => {
            let arg = args
                .first()
                .map(|a| a.to_string_lossy())
                .unwrap_or_default();
            let _ = writeln!(
                std::io::stderr().lock(),
                "wl: unknown subcommand `{arg}`\n\n{USAGE}"
            );
            waylode_lib::procguard::exit(2);
        }
    }
}
