// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! CLI entrypoint for `waylode-gpui-term`:
//! - `--local-pty-bench --bench-runs <N> [--agent] [--json-out <path>] [--md-out <path>]`
//! - `--socket <ptyd-v6.sock> --session <id> [--cols <N>] [--rows <N>] [--agent] [--exit-on-session-end] [--font-family <name>] [--font-size <px>]`
//! - `--build-info` (prints JSON build profile & protocol metadata)

use std::path::PathBuf;
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};

use gpui::{AppContext, WindowOptions};
use waylode_gpui_term::bench::{
    run_bench_pty_child, run_local_pty_bench, write_reports, BenchConfig,
};
use waylode_gpui_term::ptyd::{decode, read_frame, HostFrame, PtydClient, PROTOCOL};
use waylode_gpui_term::terminal::TerminalPaneState;
use waylode_gpui_term::view::{
    PtyResizeCallback, PtyWriteCallback, RepaintSignal, TerminalFontConfig, TerminalPaneView,
};

/// Bounded capacity for outbound `waylode-ptyd` write operations so the GPUI UI
/// thread never blocks if the daemon socket applies backpressure.
const PTYD_WRITE_QUEUE_CAPACITY: usize = 4_096;

#[derive(Debug, PartialEq, Eq)]
enum PtydWriteOp {
    Write(Vec<u8>),
    Resize { rows: u16, cols: u16 },
    Ack(usize),
    Shutdown,
}

/// Enqueues an outbound `waylode-ptyd` write operation without blocking the
/// calling GPUI UI thread when the channel is full under daemon backpressure.
fn try_enqueue_ptyd_op(tx: &SyncSender<PtydWriteOp>, op: PtydWriteOp) -> bool {
    match tx.try_send(op) {
        Ok(()) => true,
        Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => false,
    }
}

struct CliArgs {
    build_info: bool,
    local_pty_bench: bool,
    bench_pty_child: Option<(usize, usize, usize)>,
    bench_runs: usize,
    agent: bool,
    cols: u16,
    rows: u16,
    font_family: Option<String>,
    font_size: Option<f32>,
    exit_on_session_end: bool,
    json_out: Option<PathBuf>,
    md_out: Option<PathBuf>,
    socket: Option<PathBuf>,
    session: Option<String>,
}

fn parse_args() -> Result<CliArgs, String> {
    parse_args_from(std::env::args().skip(1))
}

fn parse_args_from<I>(mut args: I) -> Result<CliArgs, String>
where
    I: Iterator<Item = String>,
{
    let mut out = CliArgs {
        build_info: false,
        local_pty_bench: false,
        bench_pty_child: None,
        bench_runs: 7,
        agent: false,
        cols: 80,
        rows: 24,
        font_family: None,
        font_size: None,
        exit_on_session_end: false,
        json_out: None,
        md_out: None,
        socket: None,
        session: None,
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--build-info" => out.build_info = true,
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
            "--exit-on-session-end" => out.exit_on_session_end = true,
            "--cols" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--cols requires a positive integer".to_owned())?;
                out.cols = val
                    .parse::<u16>()
                    .ok()
                    .filter(|&v| v > 0)
                    .ok_or_else(|| format!("invalid --cols value {val:?}"))?;
            }
            "--rows" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--rows requires a positive integer".to_owned())?;
                out.rows = val
                    .parse::<u16>()
                    .ok()
                    .filter(|&v| v > 0)
                    .ok_or_else(|| format!("invalid --rows value {val:?}"))?;
            }
            "--font-family" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--font-family requires a font family name".to_owned())?;
                if val.trim().is_empty() {
                    return Err("--font-family cannot be empty".to_owned());
                }
                out.font_family = Some(val);
            }
            "--font-size" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--font-size requires a positive number".to_owned())?;
                let parsed = val
                    .parse::<f32>()
                    .ok()
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .ok_or_else(|| format!("invalid --font-size value {val:?}"))?;
                out.font_size = Some(parsed);
            }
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
                     Build metadata:\n\
                       waylode-gpui-term --build-info\n\
                     \n\
                     Benchmark mode:\n\
                       waylode-gpui-term --local-pty-bench --bench-runs 7 [--agent] [--json-out <path>] [--md-out <path>]\n\
                     \n\
                     Interactive mode:\n\
                       waylode-gpui-term --socket <ptyd-v6.sock> --session <id> [--cols 80] [--rows 24] [--agent] [--exit-on-session-end] [--font-family <name>] [--font-size <px>]"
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

    if cli.build_info {
        let build_profile = if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        };
        let info = serde_json::json!({
            "build_profile": build_profile,
            "platform": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "gpui_version": "0.3.0",
            "ptyd_protocol": PROTOCOL,
        });
        println!("{info}");
        return;
    }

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

    let rows = cli.rows;
    let cols = cli.cols;
    let exit_on_session_end = cli.exit_on_session_end;
    let state = Arc::new(Mutex::new(TerminalPaneState::new(
        rows as usize,
        cols as usize,
        cli.agent,
        None,
    )));
    let repaint_signal = RepaintSignal::new();
    let (pty_write, pty_resize): (PtyWriteCallback, PtyResizeCallback) =
        if let (Some(sock), Some(session_id)) = (cli.socket, cli.session) {
            match PtydClient::connect(&sock, "waylode-gpui-term-stage1") {
                Ok(mut client) => {
                    let mut replay_ack_bytes = 0usize;
                    if let Err(err) = client.attach_and_wait(
                        &session_id,
                        rows,
                        cols,
                        |frame, payload| match frame {
                            HostFrame::Output { session } if session == session_id => {
                                let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
                                st.feed_replay(&payload);
                                replay_ack_bytes += payload.len();
                            }
                            HostFrame::Loss { loss } if loss.id == session_id => {
                                let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
                                st.stop_sync();
                                st.session_status = Some(format!("Output loss: {}", loss.message));
                            }
                            _ => {}
                        },
                    ) {
                        eprintln!("failed to attach to waylode-ptyd session: {err}");
                        let _ = client.shutdown();
                        std::process::exit(1);
                    }
                    if replay_ack_bytes > 0 {
                        let _ = client.ack(&session_id, replay_ack_bytes);
                        repaint_signal.notify();
                    }

                    let mut reader_stream = match client.try_clone_stream() {
                        Ok(stream) => stream,
                        Err(err) => {
                            eprintln!("failed to clone waylode-ptyd socket stream: {err}");
                            let _ = client.shutdown();
                            std::process::exit(1);
                        }
                    };

                    let (writer_tx, writer_rx) =
                        mpsc::sync_channel::<PtydWriteOp>(PTYD_WRITE_QUEUE_CAPACITY);
                    let writer_session = session_id.clone();

                    // Dedicated writer thread owns `PtydClient` exclusively so GPUI UI-thread
                    // callbacks (keyboard/IME input, resize, and post-paint DSR replies) never
                    // block on Unix socket writes when `waylode-ptyd` applies backpressure.
                    std::thread::spawn(move || {
                        while let Ok(op) = writer_rx.recv() {
                            match op {
                                PtydWriteOp::Write(bytes) => {
                                    let _ = client.write_pty(&writer_session, &bytes);
                                }
                                PtydWriteOp::Resize { rows, cols } => {
                                    let _ = client.resize(&writer_session, rows, cols);
                                }
                                PtydWriteOp::Ack(bytes) => {
                                    let _ = client.ack(&writer_session, bytes);
                                }
                                PtydWriteOp::Shutdown => {
                                    let _ = client.shutdown();
                                    break;
                                }
                            }
                        }
                    });

                    let reader_writer_tx = writer_tx.clone();
                    let reader_state = Arc::clone(&state);
                    let reader_repaint = Arc::clone(&repaint_signal);
                    let reader_session = session_id.clone();

                    // Dedicated reader thread owns its cloned UnixStream so blocking reads
                    // never contend with outbound PTY writes. VT query replies (including DSR)
                    // are queued onto `TerminalPaneState` and flushed by `TerminalGridElement`
                    // after the GPUI UI thread paints the frame, keeping DSR latency aligned
                    // with the UI/paint loop.
                    std::thread::spawn(move || {
                        loop {
                            let next = match read_frame(&mut reader_stream) {
                                Ok(Some((hdr, payload))) => {
                                    decode::<HostFrame>(&hdr).map(|f| Some((f, payload)))
                                }
                                Ok(None) => Ok(None),
                                Err(err) => Err(err),
                            };
                            match next {
                                Ok(Some((HostFrame::Output { session }, payload)))
                                    if session == reader_session =>
                                {
                                    {
                                        let mut st =
                                            reader_state.lock().unwrap_or_else(|p| p.into_inner());
                                        let replies = st.feed(&payload);
                                        if !replies.is_empty() {
                                            st.enqueue_post_paint_replies(replies);
                                        }
                                    }
                                    reader_repaint.notify();
                                    let _ = reader_writer_tx.send(PtydWriteOp::Ack(payload.len()));
                                }
                                Ok(Some((HostFrame::Loss { loss }, _)))
                                    if loss.id == reader_session =>
                                {
                                    {
                                        let mut st =
                                            reader_state.lock().unwrap_or_else(|p| p.into_inner());
                                        st.stop_sync();
                                        st.session_status =
                                            Some(format!("Output loss: {}", loss.message));
                                    }
                                    reader_repaint.notify();
                                }
                                Ok(Some((HostFrame::End { session }, _)))
                                    if session == reader_session =>
                                {
                                    {
                                        let mut st =
                                            reader_state.lock().unwrap_or_else(|p| p.into_inner());
                                        st.stop_sync();
                                        st.session_ended = true;
                                        st.session_status = Some("Session ended".to_owned());
                                    }
                                    reader_repaint.notify();
                                    if exit_on_session_end {
                                        break;
                                    }
                                }
                                Ok(Some((HostFrame::Exit { ended }, _)))
                                    if ended.payload.id == reader_session =>
                                {
                                    {
                                        let mut st =
                                            reader_state.lock().unwrap_or_else(|p| p.into_inner());
                                        st.stop_sync();
                                        st.session_ended = true;
                                        let detail = match ended.payload.exit_code {
                                            Some(code) => format!("Session exited (code {code})"),
                                            None if !ended.payload.signal.is_empty() => {
                                                format!(
                                                    "Session exited (signal {})",
                                                    ended.payload.signal
                                                )
                                            }
                                            None => "Session exited".to_owned(),
                                        };
                                        st.session_status = Some(detail);
                                    }
                                    reader_repaint.notify();
                                    if exit_on_session_end {
                                        break;
                                    }
                                }
                                Ok(Some(_)) => {}
                                Ok(None) | Err(_) => {
                                    {
                                        let mut st =
                                            reader_state.lock().unwrap_or_else(|p| p.into_inner());
                                        st.stop_sync();
                                        st.session_ended = true;
                                        if st.session_status.is_none() {
                                            st.session_status =
                                                Some("Disconnected from waylode-ptyd".to_owned());
                                        }
                                    }
                                    reader_repaint.notify();
                                    let _ = try_enqueue_ptyd_op(
                                        &reader_writer_tx,
                                        PtydWriteOp::Shutdown,
                                    );
                                    break;
                                }
                            }
                        }
                        reader_repaint.close();
                    });

                    let write_tx = writer_tx.clone();
                    let write_state = Arc::clone(&state);
                    let write_cb: PtyWriteCallback = Arc::new(move |bytes: &[u8]| {
                        if write_state
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .session_ended
                        {
                            return;
                        }
                        let _ = try_enqueue_ptyd_op(&write_tx, PtydWriteOp::Write(bytes.to_vec()));
                    });

                    let resize_tx = writer_tx;
                    let resize_state = Arc::clone(&state);
                    let resize_cb: PtyResizeCallback = Arc::new(move |rows: u16, cols: u16| {
                        if resize_state
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .session_ended
                        {
                            return;
                        }
                        let _ = try_enqueue_ptyd_op(&resize_tx, PtydWriteOp::Resize { rows, cols });
                    });

                    (write_cb, resize_cb)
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
            (
                Arc::new(|_bytes: &[u8]| {}),
                Arc::new(|_rows: u16, _cols: u16| {}),
            )
        };

    let default_font = TerminalFontConfig::default();
    let font_config = TerminalFontConfig::new(
        cli.font_family
            .map(gpui::SharedString::from)
            .unwrap_or(default_font.family),
        cli.font_size.unwrap_or(default_font.font_size_px),
    );

    gpui_platform::application().run(move |cx| {
        let state = Arc::clone(&state);
        let font_config = font_config.clone();
        let pty_write = Arc::clone(&pty_write);
        let pty_resize = Arc::clone(&pty_resize);
        let repaint_signal = Arc::clone(&repaint_signal);
        let font_config = font_config.clone();
        let open_task = cx.open_window(WindowOptions::default(), move |_window, cx| {
            cx.new(|cx| {
                TerminalPaneView::with_font_config(
                    state,
                    font_config,
                    pty_write,
                    pty_resize,
                    Some(repaint_signal),
                    false,
                    cx,
                )
            })
        });
        cx.spawn(async move |_cx| {
            if let Err(err) = open_task.await {
                eprintln!("waylode-gpui-term: open_window failed: {err:#}");
            }
        })
        .detach();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_args_supports_optional_font_overrides_and_rejects_invalid_sizes() {
        let parsed = parse_args_from(
            ["--font-family", "JetBrains Mono", "--font-size", "14.5"]
                .into_iter()
                .map(str::to_owned),
        )
        .expect("valid font CLI overrides");
        assert_eq!(parsed.font_family.as_deref(), Some("JetBrains Mono"));
        assert_eq!(parsed.font_size, Some(14.5));

        assert!(parse_args_from(["--font-size", "0"].into_iter().map(str::to_owned)).is_err());
        assert!(parse_args_from(["--font-size", "-12"].into_iter().map(str::to_owned)).is_err());
        assert!(parse_args_from(["--font-size", "abc"].into_iter().map(str::to_owned)).is_err());
        assert!(parse_args_from(["--font-family", "   "].into_iter().map(str::to_owned)).is_err());
    }

    #[test]
    fn try_enqueue_ptyd_op_never_blocks_when_writer_queue_is_full() {
        let (tx, rx) = mpsc::sync_channel::<PtydWriteOp>(2);
        assert!(try_enqueue_ptyd_op(&tx, PtydWriteOp::Write(b"a".to_vec())));
        assert!(try_enqueue_ptyd_op(
            &tx,
            PtydWriteOp::Resize { rows: 24, cols: 80 }
        ));
        // Third enqueue returns false immediately instead of blocking the UI thread.
        assert!(!try_enqueue_ptyd_op(&tx, PtydWriteOp::Write(b"b".to_vec())));

        assert_eq!(rx.recv().unwrap(), PtydWriteOp::Write(b"a".to_vec()));
        assert_eq!(
            rx.recv().unwrap(),
            PtydWriteOp::Resize { rows: 24, cols: 80 }
        );
        assert!(try_enqueue_ptyd_op(&tx, PtydWriteOp::Shutdown));
        assert_eq!(rx.recv().unwrap(), PtydWriteOp::Shutdown);
    }
}
