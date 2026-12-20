// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! CLI entry point for `waylode-gpui-views` benchmark execution.

use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use waylode_gpui_views::bench::{format_markdown_report, run_view_benchmark};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut bench_view = false;
    let mut runs: usize = 7;
    let mut json_out: Option<PathBuf> = None;
    let mut md_out: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--bench-view" => bench_view = true,
            "--runs" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("error: --runs requires a positive integer");
                    return ExitCode::FAILURE;
                }
                match args[i].parse::<usize>() {
                    Ok(n) if n > 0 => runs = n,
                    _ => {
                        eprintln!("error: invalid --runs value {:?}", args[i]);
                        return ExitCode::FAILURE;
                    }
                }
            }
            "--json-out" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("error: --json-out requires a file path");
                    return ExitCode::FAILURE;
                }
                json_out = Some(PathBuf::from(&args[i]));
            }
            "--md-out" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("error: --md-out requires a file path");
                    return ExitCode::FAILURE;
                }
                md_out = Some(PathBuf::from(&args[i]));
            }
            "--help" | "-h" => {
                println!(
                    "Usage: waylode-gpui-views --bench-view [--runs N] [--json-out PATH] [--md-out PATH]"
                );
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("error: unknown argument {other:?}");
                return ExitCode::FAILURE;
            }
        }
        i += 1;
    }

    if !bench_view {
        eprintln!(
            "Usage: waylode-gpui-views --bench-view [--runs N] [--json-out PATH] [--md-out PATH]"
        );
        return ExitCode::FAILURE;
    }

    let report = run_view_benchmark(runs);
    let json = match serde_json::to_string_pretty(&report) {
        Ok(s) => format!("{s}\n"),
        Err(err) => {
            eprintln!("error: failed to serialize benchmark JSON: {err}");
            return ExitCode::FAILURE;
        }
    };
    let md = format_markdown_report(&report);

    if let Some(path) = json_out {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Err(err) = fs::write(&path, &json) {
            eprintln!("error: failed to write {}: {err}", path.display());
            return ExitCode::FAILURE;
        }
    }

    if let Some(path) = md_out {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Err(err) = fs::write(&path, &md) {
            eprintln!("error: failed to write {}: {err}", path.display());
            return ExitCode::FAILURE;
        }
    }

    print!("{json}");
    ExitCode::SUCCESS
}
