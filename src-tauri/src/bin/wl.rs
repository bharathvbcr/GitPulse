// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Dedicated headless `wl` CLI binary (`status`, `doctor`, `open`, `worktree`, `daemon`, `update`).
//!
//! Compiles with `--no-default-features` (no `gui`, Tauri, GTK, or WebKit2GTK)
//! so headless Linux servers, containers, and remote SSH hosts can run the full
//! Waylode CLI without desktop libraries.

use std::ffi::OsString;
use std::io::Write;
use waylode_lib::cli;

const USAGE: &str = "wl: the headless Waylode CLI.\n\
\n\
USAGE:\n\
    wl <subcommand> [options]\n\
\n\
SUBCOMMANDS:\n\
    status [--repo <path>] [--json]          Show Waylode, sandbox, harness, and repo status\n\
    doctor [--fix] [--json]                  Check binaries, stale MCP PIDs, duplicates, and sandbox\n\
    update check [--json]                    Verify signed release manifest for suite updates\n\
    update apply [--yes] [--json]            Atomically apply verified headless suite updates\n\
    open <path>                              Open a repository in the Waylode desktop app\n\
    worktree <args...>                       Delegate to the waylode-worktree engine\n\
    pr <sync|list|cluster|plan|execute>      Orchestrate PR refs, AST dedup, dry-run plans, and landing\n\
    provenance <commit|hydrate> [options]    Inspect commit verification/attribution or hydrate trailer notes\n\
    landed <commit> [--base <ref>] [--json]  Check whether a commit's work has landed on the base branch\n\
    daemon --serve-stdio [--repo <path>]     Run Waylode as a headless workspace daemon over stdio\n\
\n\
OPTIONS:\n\
    -h, --help                               Print this help message\n\
    -V, --version                            Print the Waylode CLI version\n\
\n\
COMPANION TOOLS:\n\
    wayloded, waylode-mcp, waylode-hook, waylode-ptyd\n";

fn write_text(out: &mut impl Write, text: &str) {
    let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
}

fn dispatch(args: &[OsString]) -> i32 {
    match args.first().and_then(|arg| arg.to_str()) {
        None | Some("--help" | "-h") => {
            write_text(&mut std::io::stdout().lock(), USAGE);
            return 0;
        }
        Some("--version" | "-V") => {
            let line = format!("wl {}\n", env!("CARGO_PKG_VERSION"));
            write_text(&mut std::io::stdout().lock(), &line);
            return 0;
        }
        _ => {}
    }

    match cli::parse_args(args) {
        Some(Ok(cmd)) => cli::execute(cmd),
        Some(Err(err)) => {
            let _ = writeln!(std::io::stderr().lock(), "wl: {err}");
            2
        }
        None => {
            let unknown = args
                .first()
                .map(|a| a.to_string_lossy().into_owned())
                .unwrap_or_default();
            let _ = writeln!(
                std::io::stderr().lock(),
                "wl: unknown subcommand `{unknown}` (run `wl --help` for usage)"
            );
            2
        }
    }
}

fn main() {
    waylode_lib::engine::process::run_process_with_shared_spawn_budget();
    // The same order as every other shipped binary: the panic hook captures
    // the logger at install time, so it must come after `init()`.
    waylode_lib::logging::init();
    waylode_lib::logging::install_panic_hook();
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let code = dispatch(&args);
    waylode_lib::procguard::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn help_and_version_exit_zero() {
        assert_eq!(dispatch(&os(&[])), 0);
        assert_eq!(dispatch(&os(&["--help"])), 0);
        assert_eq!(dispatch(&os(&["-h"])), 0);
        assert_eq!(dispatch(&os(&["--version"])), 0);
        assert_eq!(dispatch(&os(&["-V"])), 0);
    }

    #[test]
    fn unknown_subcommand_exits_two() {
        assert_eq!(dispatch(&os(&["not-a-subcommand"])), 2);
    }
}
