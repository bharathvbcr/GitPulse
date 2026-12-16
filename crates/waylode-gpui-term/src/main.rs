//! CLI entrypoint for `waylode-gpui-term`:
//! - `--local-pty-bench --bench-runs <N> [--agent] [--json-out <path>] [--md-out <path>]`
//! - `--socket <ptyd-v6.sock> --session <id> [--agent]` (interactive GPUI window)

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use gpui::{AppContext, WindowOptions};
use waylode_gpui_term::bench::{
    run_bench_pty_child, run_local_pty_bench, write_reports, BenchConfig,
};
use waylode_gpui_term::ptyd::{HostFrame, PtydClient};
use waylode_gpui_term::terminal::TerminalPaneState;
use waylode_gpui_term::view::{PtyWriteCallback, TerminalPaneView};

struct CliArgs {
    local_pty_bench: bool,
    bench_pty_child: Option<(usize, usize, usize)>,
    bench_runs: usize,
    agent: bool,
    json_out: Option<PathBuf>,
    md_out: Option<PathBuf>,
    socket: Option<PathBuf>,
    session: Option<String>,
}

fn parse_args() -> Result<CliArgs, String> {
    let mut args = std::env::args().skip(1);
    let mut out = CliArgs {
        local_pty_bench: false,
        bench_pty_child: None,
        bench_runs: 7,
        agent: false,
        json_out: None,
        md_out: None,
        socket: None,
        session: None,
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--local-pty-bench" => out.local_pty_bench = true,
            "--bench-pty-child" => {
                let frames = args
                    .next()
                    .ok_or_else(|| "--bench-pty-child requires <frames> <cols> <rows>".to_owned())?
                    .parse::<usize>()
                    .map_err(|e| format!("invalid frames: {e}"))?;
                let cols = args
                    .next()
                    .ok_or_else(|| "--bench-pty-child requires <cols>".to_owned())?
                    .parse::<usize>()
                    .map_err(|e| format!("invalid cols: {e}"))?;
                let rows = args
                    .next()
                    .ok_or_else(|| "--bench-pty-child requires <rows>".to_owned())?
                    .parse::<usize>()
                    .map_err(|e| format!("invalid rows: {e}"))?;
                out.bench_pty_child = Some((frames, cols, rows));
            }
            "--agent" => out.agent = true,
            "--bench-runs" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--bench-runs requires a number".to_owned())?;
                out.bench_runs = val
                    .parse::<usize>()
                    .map_err(|e| format!("invalid --bench-runs value {val:?}: {e}"))?;
            }
            "--json-out" => {
                out.json_out = Some(PathBuf::from(
                    args.next()
                        .ok_or_else(|| "--json-out requires a path".to_owned())?,
                ));
            }
            "--md-out" => {
                out.md_out = Some(PathBuf::from(
                    args.next()
                        .ok_or_else(|| "--md-out requires a path".to_owned())?,
                ));
            }
            "--socket" => {
                out.socket = Some(PathBuf::from(
                    args.next()
                        .ok_or_else(|| "--socket requires a path".to_owned())?,
                ));
            }
            "--session" => {
                out.session = Some(
                    args.next()
                        .ok_or_else(|| "--session requires a session id".to_owned())?,
                );
            }
            "--help" | "-h" => {
                println!(
                    "waylode-gpui-term (Stage 1 standalone GPUI terminal pane)\n\
                     \n\
                     Benchmark mode:\n\
                       waylode-gpui-term --local-pty-bench --bench-runs 7 [--agent] [--json-out <path>] [--md-out <path>]\n\
                     \n\
                     Interactive mode:\n\
                       waylode-gpui-term --socket <ptyd-v6.sock> --session <id> [--agent]"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(out)
}

fn main() {
    let cli = match parse_args() {
        Ok(c) => c,
        Err(err) => {
            eprintln!("error: {err}");
            std::process::exit(2);
        }
    };

    if let Some((frames, cols, rows)) = cli.bench_pty_child {
        if let Err(err) = run_bench_pty_child(frames, cols, rows) {
            eprintln!("bench child failed: {err}");
            std::process::exit(1);
        }
        return;
    }

    if cli.local_pty_bench {
        let cfg = BenchConfig {
            runs: cli.bench_runs,
            agent_mode: cli.agent,
            ..BenchConfig::default()
        };
        match run_local_pty_bench(&cfg) {
            Ok(report) => {
                if let Err(err) =
                    write_reports(&report, cli.json_out.as_deref(), cli.md_out.as_deref())
                {
                    eprintln!("error writing benchmark reports: {err}");
                    std::process::exit(1);
                }
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).unwrap_or_default()
                );
            }
            Err(err) => {
                eprintln!("benchmark failed: {err}");
                std::process::exit(1);
            }
        }
        return;
    }

    let state = Arc::new(Mutex::new(TerminalPaneState::new(24, 80, cli.agent, None)));
    let pty_write: PtyWriteCallback = if let (Some(sock), Some(session_id)) =
        (cli.socket, cli.session)
    {
        match PtydClient::connect(&sock, "waylode-gpui-term-stage1") {
            Ok(mut client) => {
                let _ = client.attach(&session_id, 24, 80);
                let client = Arc::new(Mutex::new(client));
                let reader_client = Arc::clone(&client);
                let reader_state = Arc::clone(&state);
                let reader_session = session_id.clone();

                std::thread::spawn(move || loop {
                    let next = {
                        let mut c = reader_client.lock().unwrap_or_else(|p| p.into_inner());
                        c.read_next()
                    };
                    match next {
                        Ok(Some((HostFrame::Output { session }, payload)))
                            if session == reader_session =>
                        {
                            let replies = {
                                let mut st = reader_state.lock().unwrap_or_else(|p| p.into_inner());
                                st.feed(&payload)
                            };
                            let mut c = reader_client.lock().unwrap_or_else(|p| p.into_inner());
                            for reply in replies {
                                let _ = c.write_pty(&reader_session, &reply);
                            }
                            let _ = c.ack(&reader_session, payload.len());
                        }
                        Ok(Some(_)) => {}
                        Ok(None) | Err(_) => break,
                    }
                });

                Arc::new(move |bytes: &[u8]| {
                    let mut c = client.lock().unwrap_or_else(|p| p.into_inner());
                    let _ = c.write_pty(&session_id, bytes);
                })
            }
            Err(err) => {
                eprintln!(
                    "failed to connect to waylode-ptyd at {}: {err}",
                    sock.display()
                );
                std::process::exit(1);
            }
        }
    } else {
        Arc::new(|_bytes: &[u8]| {})
    };

    gpui_platform::application().run(move |cx| {
        let state = Arc::clone(&state);
        let pty_write = Arc::clone(&pty_write);
        drop(cx.open_window(WindowOptions::default(), |_window, cx| {
            cx.new(|cx| TerminalPaneView::new(state, pty_write, cx))
        }));
    });
}
