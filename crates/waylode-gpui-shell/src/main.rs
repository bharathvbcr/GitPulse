// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! CLI entry point for the isolated Stage 2 GPUI + `wry` shell prototype.
//!
//! Modes:
//! - `--headless-bridge`: runs the end-to-end headless verification of the
//!   Diagnostics, Health & Platform command family, typed event channels, and
//!   `wry` IPC wire handler without requiring a display server.
//! - `--live-window [--url URL]`: launches a GPUI window hosting `ShellRoot`
//!   with an attached `wry` child webview pointing at the Svelte frontend URL.
//! - `--headless-explorer [REPO]`: mounts the native file explorer over a real
//!   repository without a display and opens a file and its changes in it.
//! - `--explorer REPO [--open PATH]...`: opens the explorer in a window.
//! - `--repo-tabs REPO...`: opens the native repository strip over the explorer.
//! - `--bench-bridge [--runs N] [--iterations M] [--idle-ms MS] [--json-out PATH]`:
//!   runs repeated-round latency/RSS/idle-CPU benchmarks comparing the direct
//!   Rust bridge against a Tauri JSON IPC baseline.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;
use waylode_gpui_shell::bench::{run_bridge_benchmark, BenchConfig};
use waylode_gpui_shell::explorer::{
    launch_explorer_window, parse_explorer_args, verify_headless_explorer, ExplorerArgs,
};
use waylode_gpui_shell::repo_window::{launch_repo_window, parse_repo_tabs_args};
use waylode_gpui_shell::shell::{
    launch_live_window, parse_live_window_args, verify_headless_lappi_mount, HeadlessShell,
    ShellConfig,
};

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "--help" || a == "-h") {
        print_usage();
        return ExitCode::SUCCESS;
    }

    if args.iter().any(|a| a == "--headless-lappi") {
        match verify_headless_lappi_mount() {
            Ok(state) => {
                println!(
                    "OK: headless GPUI LappiSettingsView mount verified (ask={}, record={}, collect_forced_off={}, transport_supported={}, socket={:?}, store={})",
                    state.settings.ask_on_ambiguous_commit_type,
                    state.settings.record_caller_data,
                    state.collect_forced_off,
                    state.transport_supported,
                    state.socket,
                    state.store.is_some()
                );
                return ExitCode::SUCCESS;
            }
            Err(err) => {
                eprintln!("FAIL: headless GPUI LappiSettingsView mount failed: {err}");
                return ExitCode::FAILURE;
            }
        }
    }

    match parse_repo_tabs_args(&args) {
        None => {}
        Some(Err(err)) => {
            eprintln!("error: {err}");
            print_usage();
            return ExitCode::FAILURE;
        }
        Some(Ok(paths)) => {
            return match launch_repo_window(&paths) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("error: cannot launch --repo-tabs: {err}");
                    ExitCode::FAILURE
                }
            };
        }
    }

    match parse_explorer_args(&args) {
        None => {}
        Some(Err(err)) => {
            eprintln!("error: {err}");
            print_usage();
            return ExitCode::FAILURE;
        }
        Some(Ok(ExplorerArgs::Headless { repo })) => {
            return match verify_headless_explorer(&repo) {
                Ok(found) => {
                    println!(
                        "OK: headless GPUI ExplorerView mount verified (files={}, changed={}, opened={:?}, lines={}, read_only={})",
                        found.files, found.changed, found.opened, found.lines, found.read_only
                    );
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("FAIL: headless GPUI ExplorerView mount failed: {err}");
                    ExitCode::FAILURE
                }
            };
        }
        Some(Ok(ExplorerArgs::Window { repo, open })) => {
            return match launch_explorer_window(repo, open) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("error: cannot launch --explorer: {err}");
                    ExitCode::FAILURE
                }
            };
        }
    }

    if args.iter().any(|a| a == "--headless-bridge") {
        let shell = HeadlessShell::new(ShellConfig::default());
        match shell.verify_all() {
            Ok(summary) => {
                println!(
                    "OK: headless GPUI+wry Stage 2 bridge verified (handle={:?}, commands={}, events={}, wry_ipc_roundtrips={}, init_script_bytes={})",
                    summary.handle_kind,
                    summary.commands_verified,
                    summary.events_verified,
                    summary.wry_ipc_roundtrips,
                    summary.init_script_bytes
                );
                return ExitCode::SUCCESS;
            }
            Err(err) => {
                eprintln!("FAIL: headless GPUI+wry Stage 2 bridge verification failed: {err}");
                return ExitCode::FAILURE;
            }
        }
    }

    if args.iter().any(|a| a == "--live-window") {
        let config = match parse_live_window_args(&args) {
            Ok(cfg) => cfg,
            Err(err) => {
                eprintln!("error: {err}");
                print_usage();
                return ExitCode::FAILURE;
            }
        };
        return match launch_live_window(config) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: cannot launch --live-window: {err}");
                ExitCode::FAILURE
            }
        };
    }

    if args.iter().any(|a| a == "--bench-bridge") {
        let mut config = BenchConfig::default();
        let mut json_out: Option<PathBuf> = None;

        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "--runs" => {
                    i += 1;
                    let Some(val) = args.get(i).and_then(|s| s.parse::<usize>().ok()) else {
                        eprintln!("error: --runs expects a positive integer");
                        return ExitCode::FAILURE;
                    };
                    config.runs = val;
                }
                "--iterations" => {
                    i += 1;
                    let Some(val) = args.get(i).and_then(|s| s.parse::<usize>().ok()) else {
                        eprintln!("error: --iterations expects a positive integer");
                        return ExitCode::FAILURE;
                    };
                    config.iterations = val;
                }
                "--idle-ms" => {
                    i += 1;
                    let Some(val) = args.get(i).and_then(|s| s.parse::<u64>().ok()) else {
                        eprintln!("error: --idle-ms expects a non-negative integer");
                        return ExitCode::FAILURE;
                    };
                    config.idle_window_ms = val;
                }
                "--json-out" => {
                    i += 1;
                    let Some(path) = args.get(i) else {
                        eprintln!("error: --json-out expects a file path");
                        return ExitCode::FAILURE;
                    };
                    json_out = Some(PathBuf::from(path));
                }
                _ => {}
            }
            i += 1;
        }

        let report = run_bridge_benchmark(config);
        let serialized = match serde_json::to_string_pretty(&report) {
            Ok(text) => text,
            Err(err) => {
                eprintln!("error: failed to serialize benchmark report: {err}");
                return ExitCode::FAILURE;
            }
        };

        if let Some(path) = json_out {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    if let Err(err) = fs::create_dir_all(parent) {
                        eprintln!("error: failed to create output directory: {err}");
                        return ExitCode::FAILURE;
                    }
                }
            }
            if let Err(err) = fs::write(&path, format!("{serialized}\n")) {
                eprintln!("error: failed to write {}: {err}", path.display());
                return ExitCode::FAILURE;
            }
            println!(
                "Wrote {} ({} runs x {} iterations; cmd p50 median {:.3} us direct vs {:.3} us Tauri JSON = {:.2}x; event p50 median {:.3} us direct vs {:.3} us Tauri JSON = {:.2}x; Peak RSS median {:.2} MiB; idle CPU median {:.3}%)",
                path.display(),
                report.runs,
                report.iterations_per_run,
                report.summary.direct_cmd_p50_us.median,
                report.summary.tauri_json_cmd_p50_us.median,
                report.summary.cmd_p50_speedup_ratio,
                report.summary.direct_event_p50_us.median,
                report.summary.tauri_json_event_p50_us.median,
                report.summary.event_p50_speedup_ratio,
                report.summary.peak_rss_mib.median,
                report.summary.idle_cpu_pct.median,
            );
        } else {
            println!("{serialized}");
        }
        return ExitCode::SUCCESS;
    }

    eprintln!("error: unknown arguments: {}", args.join(" "));
    print_usage();
    ExitCode::FAILURE
}

fn print_usage() {
    println!(
        "waylode-gpui-shell {} (Stage 2 GPUI + wry prototype)\n\n\
         USAGE:\n  \
           waylode-gpui-shell --headless-bridge\n  \
           waylode-gpui-shell --headless-lappi\n  \
           waylode-gpui-shell --headless-explorer [REPO]\n  \
           waylode-gpui-shell --live-window [--url URL]\n  \
           waylode-gpui-shell --explorer REPO [--open PATH]...\n  \
           waylode-gpui-shell --repo-tabs REPO...\n  \
           waylode-gpui-shell --bench-bridge [--runs 9] [--iterations 5000] [--idle-ms 100] [--json-out PATH]",
        env!("CARGO_PKG_VERSION")
    );
}
