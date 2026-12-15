//! CLI entry point for the isolated Stage 1 GPUI parity gate harness.
//!
//! Usage:
//! - `waylode-gpui-stage1 --check-parity [--json]`
//! - `waylode-gpui-stage1 --connect-ptyd <unix-socket-path>`

use std::path::PathBuf;
use std::process::ExitCode;

use waylode_gpui_stage1::parity_report::{generate_stage1_report, render_markdown};
use waylode_gpui_stage1::ptyd_client::PtydClient;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "waylode-gpui-stage1 — Isolated Stage 1 GPUI parity gate harness\n\n\
             USAGE:\n\
               waylode-gpui-stage1 --check-parity [--json]\n\
               waylode-gpui-stage1 --connect-ptyd <SOCKET_PATH>"
        );
        return ExitCode::SUCCESS;
    }

    if args.iter().any(|a| a == "--check-parity") {
        let report = generate_stage1_report();
        if args.iter().any(|a| a == "--json") {
            match serde_json::to_string_pretty(&report) {
                Ok(json) => println!("{json}"),
                Err(err) => {
                    eprintln!("failed to serialize parity report: {err}");
                    return ExitCode::FAILURE;
                }
            }
        } else {
            print!("{}", render_markdown(&report));
        }
        return ExitCode::SUCCESS;
    }

    if let Some(pos) = args.iter().position(|a| a == "--connect-ptyd") {
        let Some(path) = args.get(pos + 1) else {
            eprintln!("--connect-ptyd requires a socket path");
            return ExitCode::from(2);
        };
        let socket_path = PathBuf::from(path);
        match PtydClient::connect(&socket_path) {
            Ok(mut client) => {
                #[cfg(unix)]
                match client.hello("waylode-gpui-stage1") {
                    Ok(reply) => {
                        println!(
                            "Connected to waylode-ptyd pid={} protocol={} build={} sessions={}",
                            reply.pid, reply.protocol, reply.build, reply.sessions
                        );
                        return ExitCode::SUCCESS;
                    }
                    Err(err) => {
                        eprintln!("waylode-ptyd hello failed: {err}");
                        return ExitCode::FAILURE;
                    }
                }
                #[cfg(not(unix))]
                {
                    let _ = client;
                    return ExitCode::FAILURE;
                }
            }
            Err(err) => {
                eprintln!(
                    "failed to connect to waylode-ptyd at {}: {err}",
                    socket_path.display()
                );
                return ExitCode::FAILURE;
            }
        }
    }

    eprintln!("unknown arguments: {args:?} (run with --help)");
    ExitCode::from(2)
}
