// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! CLI entry point for `waylode-gpui-views` benchmark execution.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use waylode_gpui_views::bench::{format_markdown_report, run_view_benchmark};
use waylode_gpui_views::explorer::bench as explorer_bench;

const USAGE: &str = "Usage: waylode-gpui-views (--bench-view | --bench-explorer) [--runs N] [--json-out PATH] [--md-out PATH]\n       waylode-gpui-views --bench-diff FILE [--runs N]\n       waylode-gpui-views --diff FILE   (needs --features window)";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut bench_view = false;
    let mut bench_explorer = false;
    let mut bench_diff: Option<PathBuf> = None;
    let mut runs: usize = 7;
    let mut json_out: Option<PathBuf> = None;
    let mut md_out: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--bench-view" => bench_view = true,
            "--bench-explorer" => bench_explorer = true,
            "--bench-diff" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("error: --bench-diff requires a file path");
                    return ExitCode::FAILURE;
                }
                bench_diff = Some(PathBuf::from(&args[i]));
            }
            "--diff" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("error: --diff requires a file path");
                    return ExitCode::FAILURE;
                }
                return open_diff(Path::new(&args[i]));
            }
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
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("error: unknown argument {other:?}");
                return ExitCode::FAILURE;
            }
        }
        i += 1;
    }

    if let Some(path) = bench_diff {
        return run_diff_bench(&path, runs);
    }
    // One at a time: a second benchmark in the process would inherit the
    // first one's memory.
    if bench_view == bench_explorer {
        eprintln!("{USAGE}");
        return ExitCode::FAILURE;
    }

    let (json, md) = if bench_explorer {
        let report = explorer_bench::run_explorer_benchmark(runs);
        (
            serde_json::to_string_pretty(&report),
            explorer_bench::format_markdown_report(&report),
        )
    } else {
        let report = run_view_benchmark(runs);
        (
            serde_json::to_string_pretty(&report),
            format_markdown_report(&report),
        )
    };
    let json = match json {
        Ok(s) => format!("{s}\n"),
        Err(err) => {
            eprintln!("error: failed to serialize benchmark JSON: {err}");
            return ExitCode::FAILURE;
        }
    };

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

/// Times the native diff engine and view on one file, as JSON on stdout.
fn run_diff_bench(path: &Path, runs: usize) -> ExitCode {
    let report = fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))
        .and_then(|raw| waylode_gpui_views::diff::bench::run(&raw, runs))
        .and_then(|report| serde_json::to_string_pretty(&report).map_err(|e| e.to_string()));
    match report {
        Ok(json) => {
            println!("{json}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Shows a diff file in a window until it is closed.
#[cfg(feature = "window")]
fn open_diff(path: &Path) -> ExitCode {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    use gpui::{AppContext, Focusable};
    use waylode_gpui_views::diff::view::{bind_keys, DiffInput, DiffStyle, DiffView};

    let raw = match fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(error) => {
            eprintln!("error: cannot read {}: {error}", path.display());
            return ExitCode::FAILURE;
        }
    };
    let style = match DiffStyle::load() {
        Ok(style) => style,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::FAILURE;
        }
    };
    let input = DiffInput {
        text: raw.into(),
        fallback_title: path.display().to_string(),
        ..DiffInput::default()
    };
    let failed = Arc::new(AtomicBool::new(false));
    let window_failed = failed.clone();
    gpui_platform::application().run(move |cx| {
        bind_keys(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let opened = cx.open_window(gpui::WindowOptions::default(), move |window, cx| {
            let view = cx.new(|cx| {
                let mut view = DiffView::new(style, cx);
                view.set_diff(input, cx);
                view
            });
            let focus = view.focus_handle(cx);
            window.focus(&focus, cx);
            view
        });
        cx.spawn(async move |cx| {
            if let Err(error) = opened.await {
                eprintln!("error: cannot open a window: {error}");
                window_failed.store(true, Ordering::Relaxed);
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.activate(true);
    });
    if failed.load(Ordering::Relaxed) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(not(feature = "window"))]
fn open_diff(_: &Path) -> ExitCode {
    eprintln!("error: --diff needs a build with --features window");
    ExitCode::FAILURE
}
