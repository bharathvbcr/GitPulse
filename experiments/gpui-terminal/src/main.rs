//! Minimal CLI entrypoint for the isolated Stage 1 GPUI terminal workspace.
//!
//! Verifies local `waylode-vt` linkage and optionally probes a live
//! `waylode-ptyd` Unix socket (`--socket <PATH>`) using the frozen `hello`
//! handshake without introducing any GPUI or Tauri crates into `src-tauri`.

use gpui_terminal::TerminalBridge;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();

    if let Some(pos) = args.iter().position(|arg| arg == "--socket") {
        let Some(socket_path) = args.get(pos + 1) else {
            eprintln!("error: --socket requires a path to a waylode-ptyd Unix socket");
            return ExitCode::from(2);
        };
        #[cfg(unix)]
        {
            let path = std::path::Path::new(socket_path);
            match gpui_terminal::unix_client::hello_handshake(path, "gpui-terminal-stage1") {
                Ok(reply) => {
                    println!("{}", reply.header);
                    return ExitCode::SUCCESS;
                }
                Err(err) => {
                    eprintln!("error: waylode-ptyd handshake failed for {socket_path}: {err}");
                    return ExitCode::FAILURE;
                }
            }
        }
        #[cfg(not(unix))]
        {
            let _ = socket_path;
            eprintln!("error: waylode-ptyd Unix socket client is only available on Unix");
            return ExitCode::from(2);
        }
    }

    let mut bridge = TerminalBridge::new(24, 80, 100);
    bridge.feed_output(b"gpui-terminal Stage 1 workspace ready\r\n");
    println!(
        "gpui-terminal workspace ok (fed={} bytes, first_line={:?})",
        bridge.fed_bytes(),
        bridge.logical_lines().first().map(String::as_str)
    );
    ExitCode::SUCCESS
}
