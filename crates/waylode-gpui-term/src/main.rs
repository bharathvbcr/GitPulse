//! Standalone launcher for `waylode-gpui-term`.
//!
//! Modes:
//! - Interactive native GPUI window attached to `waylode-ptyd` (default).
//! - `--headless-bench [--bench-runs N] [--socket PATH]`: runs repeated live
//!   agent-style streaming sessions over `waylode-ptyd` and prints JSON +
//!   Markdown spread summaries (min, median, p95, max, spread).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{prelude::*, px, size, App, Bounds, WindowBounds, WindowOptions};
use waylode_gpui_term::metrics::{measure_idle_cpu_pct, BenchTelemetry, BenchmarkReport};
use waylode_gpui_term::ptyd_client::{Place, PtyEvent, PtydClient, SpawnRequest};
use waylode_gpui_term::state::TerminalState;
use waylode_gpui_term::view::TerminalView;

struct CliArgs {
    socket: Option<PathBuf>,
    session: Option<String>,
    agent: bool,
    headless_bench: bool,
    local_pty_bench: bool,
    bench_runs: usize,
    rows: u16,
    cols: u16,
}

fn parse_args() -> Result<CliArgs, String> {
    let mut args = std::env::args().skip(1);
    let mut cli = CliArgs {
        socket: None,
        session: None,
        agent: false,
        headless_bench: false,
        local_pty_bench: false,
        bench_runs: 5,
        rows: 36,
        cols: 120,
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                println!(
                    "waylode-gpui-term — standalone GPUI Stage 1 terminal pane\n\
                     USAGE:\n  waylode-gpui-term [--socket <PATH>] [--session <ID>] [--agent]\n\
                                        [--headless-bench | --local-pty-bench] [--bench-runs <N>] [--rows <R>] [--cols <C>]"
                );
                std::process::exit(0);
            }
            "--socket" => {
                let path = args.next().ok_or("--socket requires a path")?;
                cli.socket = Some(PathBuf::from(path));
            }
            "--session" => {
                cli.session = Some(args.next().ok_or("--session requires an id")?);
            }
            "--agent" => cli.agent = true,
            "--headless-bench" => cli.headless_bench = true,
            "--local-pty-bench" => cli.local_pty_bench = true,
            "--bench-runs" => {
                let val = args.next().ok_or("--bench-runs requires a number")?;
                cli.bench_runs = val
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --bench-runs value: {val}"))?
                    .max(1);
            }
            "--rows" => {
                let val = args.next().ok_or("--rows requires a number")?;
                cli.rows = val
                    .parse::<u16>()
                    .map_err(|_| format!("invalid --rows value: {val}"))?
                    .max(1);
            }
            "--cols" => {
                let val = args.next().ok_or("--cols requires a number")?;
                cli.cols = val
                    .parse::<u16>()
                    .map_err(|_| format!("invalid --cols value: {val}"))?
                    .max(2);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(cli)
}

#[cfg(unix)]
fn run_headless_bench(cli: &CliArgs) -> Result<(), String> {
    let socket = cli
        .socket
        .as_ref()
        .ok_or("--headless-bench requires --socket <path-to-ptyd-v6.sock>")?;
    let client = PtydClient::connect(socket).map_err(|e| format!("connect failed: {e}"))?;
    let hello = client
        .hello("waylode-gpui-term-stage1")
        .map_err(|e| format!("hello failed: {e}"))?;
    eprintln!(
        "Connected to waylode-ptyd pid={} protocol={} sessions={}",
        hello.pid, hello.protocol, hello.sessions
    );

    let cwd = std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("/tmp"))
        .to_string_lossy()
        .into_owned();

    let mut run_snapshots = Vec::with_capacity(cli.bench_runs);
    for run_idx in 0..cli.bench_runs {
        let mut telemetry = BenchTelemetry::new();
        let mut state = TerminalState::for_session(
            cli.rows as usize,
            cli.cols as usize,
            if cli.agent { "claude" } else { "shell" },
            cli.agent,
            None,
            None,
        );

        let session_id = format!("term-{}-{}", std::process::id(), run_idx + 1);
        let _spawned = client
            .spawn(SpawnRequest {
                session_id: session_id.clone(),
                place: Place::Repo {
                    repo_path: cwd.clone(),
                    start_dir: None,
                },
                rows: cli.rows,
                cols: cli.cols,
                program: Some("/bin/sh".to_owned()),
                args: Some(vec![
                    "-c".to_owned(),
                    // Simulate a live agent session emitting ANSI/Unicode bursts and echoing an interactive probe.
                    "i=0; while [ $i -lt 400 ]; do printf '\\033[32m[agent %03d]\\033[0m 🚀 世界 streaming line %d\\r\\n' $i $i; i=$((i+1)); done; printf 'READY\\r\\n'; read line; printf 'ECHO:%s\\r\\n' \"$line\"".to_owned(),
                ]),
                env: Some(HashMap::new()),
                run_id: None,
                parent_session_id: None,
                child_launcher: Some(if cli.agent { "claude" } else { "shell" }.to_owned()),
                child_title: None,
                token_hash_hex: None,
            })
            .map_err(|e| format!("spawn failed: {e}"))?;

        let _ = client.attach(&session_id, cli.rows, cli.cols);

        let mut probe_sent_at: Option<Instant> = None;
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Some(ev) = client.recv_event_timeout(Duration::from_millis(50)) {
                match ev {
                    PtyEvent::Output { session, bytes, .. } if session == session_id => {
                        let frame_start = Instant::now();
                        state.feed(&bytes);
                        let _rows = state.visible_rows();
                        telemetry.add_bytes(bytes.len());
                        telemetry.record_frame(frame_start.elapsed());
                        let _ = client.ack(&session_id, bytes.len());

                        if probe_sent_at.is_none() && bytes.windows(5).any(|w| w == b"READY") {
                            let sent = Instant::now();
                            let _ = client.write(&session_id, b"ping\n");
                            probe_sent_at = Some(sent);
                        } else if let Some(sent) = probe_sent_at {
                            if bytes.windows(9).any(|w| w == b"ECHO:ping") {
                                telemetry.record_input_latency(sent.elapsed());
                                break;
                            }
                        }
                    }
                    PtyEvent::End { session } if session == session_id => break,
                    _ => {}
                }
            }
        }

        let idle_cpu = measure_idle_cpu_pct(Duration::from_millis(120));
        let _ = client.kill(&session_id);
        run_snapshots.push(telemetry.snapshot(run_idx + 1, idle_cpu));
    }

    let report = BenchmarkReport::from_runs(run_snapshots);
    println!("{}", report.to_markdown_table());
    println!(
        "{}",
        serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
    );
    Ok(())
}

#[cfg(unix)]
fn run_local_pty_bench(cli: &CliArgs) -> Result<(), String> {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;
    use std::process::{Command, Stdio};
    use std::sync::Mutex;
    use waylode_gpui_term::ptyd_client::{
        read_frame, write_frame, Envelope, HelloReply, HostFrame, Request, PROTOCOL,
    };

    let sock_path = std::env::temp_dir().join(format!(
        "waylode-gpui-local-bench-{}.sock",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&sock_path);
    let listener = UnixListener::bind(&sock_path).map_err(|e| format!("bind failed: {e}"))?;

    let server_sock = sock_path.clone();
    let server = std::thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        let mut reader = stream.try_clone().expect("clone stream");
        let writer = Arc::new(Mutex::new(stream));
        let mut active_stdin: Option<std::process::ChildStdin> = None;

        while let Ok(Some((header, payload))) = read_frame(&mut reader) {
            let Ok(env) = serde_json::from_slice::<Envelope>(&header) else {
                break;
            };
            match env.request {
                Request::Hello { .. } => {
                    let reply = HostFrame::Reply {
                        id: env.id,
                        ok: Some(
                            serde_json::to_value(HelloReply {
                                protocol: PROTOCOL,
                                build: "local-pty-bench".into(),
                                pid: std::process::id(),
                                sessions: 0,
                            })
                            .unwrap(),
                        ),
                        error: None,
                    };
                    let mut w = writer.lock().unwrap();
                    let _ = write_frame(&mut *w, &reply, &[]);
                }
                Request::Spawn { request } => {
                    let program = request.program.unwrap_or_else(|| "/bin/sh".into());
                    let args = request.args.unwrap_or_default();
                    let mut child = Command::new(program)
                        .args(args)
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null())
                        .spawn()
                        .expect("spawn child");
                    active_stdin = child.stdin.take();
                    let mut stdout = child.stdout.take().expect("stdout");
                    let out_writer = Arc::clone(&writer);
                    let session_id = request.session_id.clone();
                    std::thread::spawn(move || {
                        let mut buf = [0u8; 4096];
                        while let Ok(n) = stdout.read(&mut buf) {
                            if n == 0 {
                                break;
                            }
                            let frame = HostFrame::Output {
                                session: session_id.clone(),
                            };
                            let mut w = out_writer.lock().unwrap();
                            if write_frame(&mut *w, &frame, &buf[..n]).is_err() {
                                break;
                            }
                        }
                        let _ = child.wait();
                    });
                    let reply = HostFrame::Reply {
                        id: env.id,
                        ok: Some(serde_json::json!({ "id": request.session_id })),
                        error: None,
                    };
                    let mut w = writer.lock().unwrap();
                    let _ = write_frame(&mut *w, &reply, &[]);
                }
                Request::Write { .. } => {
                    if let Some(stdin) = active_stdin.as_mut() {
                        let _ = stdin.write_all(&payload);
                        let _ = stdin.flush();
                    }
                    let reply = HostFrame::Reply {
                        id: env.id,
                        ok: Some(serde_json::Value::Null),
                        error: None,
                    };
                    let mut w = writer.lock().unwrap();
                    let _ = write_frame(&mut *w, &reply, &[]);
                }
                Request::Attach { .. }
                | Request::Resize { .. }
                | Request::Ack { .. }
                | Request::Kill { .. }
                | Request::Detach { .. } => {
                    let reply = HostFrame::Reply {
                        id: env.id,
                        ok: Some(serde_json::Value::Null),
                        error: None,
                    };
                    let mut w = writer.lock().unwrap();
                    let _ = write_frame(&mut *w, &reply, &[]);
                }
                _ => {}
            }
        }
        let _ = std::fs::remove_file(&server_sock);
    });

    let mut local_cli = CliArgs {
        socket: Some(sock_path.clone()),
        session: cli.session.clone(),
        agent: cli.agent,
        headless_bench: true,
        local_pty_bench: false,
        bench_runs: cli.bench_runs,
        rows: cli.rows,
        cols: cli.cols,
    };
    let result = run_headless_bench(&local_cli);
    local_cli.socket = None;
    drop(server);
    let _ = std::fs::remove_file(&sock_path);
    result
}

fn main() {
    let cli = match parse_args() {
        Ok(c) => c,
        Err(err) => {
            eprintln!("waylode-gpui-term: {err}");
            std::process::exit(2);
        }
    };

    if cli.local_pty_bench {
        #[cfg(unix)]
        if let Err(err) = run_local_pty_bench(&cli) {
            eprintln!("waylode-gpui-term local bench error: {err}");
            std::process::exit(1);
        }
        #[cfg(not(unix))]
        {
            eprintln!("waylode-gpui-term: Unix-socket benchmark requires Unix");
            std::process::exit(2);
        }
        return;
    }

    if cli.headless_bench {
        #[cfg(unix)]
        if let Err(err) = run_headless_bench(&cli) {
            eprintln!("waylode-gpui-term bench error: {err}");
            std::process::exit(1);
        }
        #[cfg(not(unix))]
        {
            eprintln!("waylode-gpui-term: Unix-socket ptyd benchmark requires Unix");
            std::process::exit(2);
        }
        return;
    }

    #[cfg(unix)]
    let (ptyd_client, session_id) = if let Some(socket) = &cli.socket {
        match PtydClient::connect(socket) {
            Ok(client) => {
                let _ = client.hello("waylode-gpui-term-stage1");
                let session = cli.session.clone().unwrap_or_else(|| {
                    client
                        .list()
                        .ok()
                        .and_then(|list| list.into_iter().next().map(|s| s.id))
                        .unwrap_or_else(|| "standalone-demo".to_owned())
                });
                let _ = client.attach(&session, cli.rows, cli.cols);
                (Some(Arc::new(client)), session)
            }
            Err(err) => {
                eprintln!(
                    "warning: could not connect to waylode-ptyd at {}: {err}",
                    socket.display()
                );
                (None, "offline-preview".to_owned())
            }
        }
    } else {
        (
            None,
            cli.session
                .clone()
                .unwrap_or_else(|| "offline-preview".to_owned()),
        )
    };

    let rows = cli.rows as usize;
    let cols = cli.cols as usize;
    let is_agent = cli.agent;

    gpui_platform::application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(960.0), px(640.0)), cx);
        let session_name = session_id.clone();
        #[cfg(unix)]
        let client_handle = ptyd_client.clone();
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            move |window, cx| {
                let mut state = TerminalState::for_session(
                    rows,
                    cols,
                    if is_agent { "claude" } else { "shell" },
                    is_agent,
                    None,
                    None,
                );
                if client_handle.is_none() {
                    state.feed(b"waylode-gpui-term (GPUI 0.3.0 standalone Stage 1)\r\nPass --socket <ptyd-v6.sock> to attach to a live waylode-ptyd session.\r\n");
                }
                cx.new(|cx| {
                    TerminalView::new(
                        session_name,
                        state,
                        #[cfg(unix)]
                        client_handle,
                        window,
                        cx,
                    )
                })
            },
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
