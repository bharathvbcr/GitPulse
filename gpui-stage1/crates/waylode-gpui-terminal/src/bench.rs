//! Stage 1 microbenchmark comparing direct `waylode-vt` ingestion + facade
//! accessibility registration against JSON IPC chunk framing (representing the
//! `waylode-ptyd` -> JSON IPC -> xterm.js boundary).

use std::time::Instant;

use serde::{Deserialize, Serialize};
use waylode_gpui_facade::a11y::{RecordingA11ySink, TerminalA11yTree};

use crate::pane::Stage1TerminalPane;
use crate::ptyd_client::LoopbackPtydTransport;

#[derive(Serialize)]
struct SimulatedIpcChunk<'a> {
    session_id: &'a str,
    seq: u64,
    data: &'a str,
}

#[derive(Deserialize)]
struct SimulatedIpcChunkOwned {
    #[allow(dead_code)]
    session_id: String,
    #[allow(dead_code)]
    seq: u64,
    data: String,
}

/// Measured Stage 1 benchmark summary.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Stage1BenchSummary {
    pub chunks: usize,
    pub bytes_per_chunk: usize,
    pub total_bytes: usize,
    pub direct_vt_feed_ms: f64,
    pub direct_vt_throughput_mib_s: f64,
    pub json_ipc_roundtrip_ms: f64,
    pub json_ipc_overhead_ms: f64,
    pub a11y_tree_builds: usize,
    pub a11y_tree_build_avg_us: f64,
}

/// Runs a reproducible local Stage 1 microbenchmark.
pub fn run_stage1_benchmark(chunks: usize, a11y_builds: usize) -> Stage1BenchSummary {
    let sample_line = "\x1b[32mINFO\x1b[0m [waylode-ptyd] frame=00001 status=ok payload=0123456789abcdef0123456789abcdef\r\n";
    let chunk_bytes: Vec<u8> = sample_line.repeat(16).into_bytes();
    let chunk_str = std::str::from_utf8(&chunk_bytes).expect("valid utf-8 sample");
    let total_bytes = chunks * chunk_bytes.len();

    // 1. Direct Rust path: raw bytes -> waylode-vt VtCore (zero JSON IPC hop).
    let mut pane = Stage1TerminalPane::new(40, 120, 4000, LoopbackPtydTransport::new());
    let start_direct = Instant::now();
    for _ in 0..chunks {
        pane.feed_bytes(&chunk_bytes);
    }
    let direct_elapsed = start_direct.elapsed();

    // 2. Simulated JSON IPC hop (serialize + deserialize UTF-8 payload per chunk)
    //    before feeding VtCore.
    let mut pane_ipc = Stage1TerminalPane::new(40, 120, 4000, LoopbackPtydTransport::new());
    let start_ipc = Instant::now();
    for seq in 0..chunks as u64 {
        let frame = SimulatedIpcChunk {
            session_id: "stage1-bench-session",
            seq,
            data: chunk_str,
        };
        let encoded = serde_json::to_vec(&frame).expect("serialize ipc chunk");
        let decoded: SimulatedIpcChunkOwned =
            serde_json::from_slice(&encoded).expect("deserialize ipc chunk");
        pane_ipc.feed_bytes(decoded.data.as_bytes());
    }
    let ipc_elapsed = start_ipc.elapsed();

    // 3. Facade accessibility tree registration cost per frame.
    pane.open_find();
    let start_a11y = Instant::now();
    let mut total_nodes = 0usize;
    for _ in 0..a11y_builds {
        let mut sink = RecordingA11ySink::new();
        pane.register_a11y_nodes(&mut sink);
        total_nodes += sink.nodes.len();
    }
    std::hint::black_box(total_nodes);
    let a11y_elapsed = start_a11y.elapsed();

    let direct_ms = direct_elapsed.as_secs_f64() * 1000.0;
    let ipc_ms = ipc_elapsed.as_secs_f64() * 1000.0;
    let throughput_mib_s = (total_bytes as f64 / (1024.0 * 1024.0)) / direct_elapsed.as_secs_f64();
    let a11y_avg_us = (a11y_elapsed.as_secs_f64() * 1_000_000.0) / (a11y_builds.max(1) as f64);

    Stage1BenchSummary {
        chunks,
        bytes_per_chunk: chunk_bytes.len(),
        total_bytes,
        direct_vt_feed_ms: direct_ms,
        direct_vt_throughput_mib_s: throughput_mib_s,
        json_ipc_roundtrip_ms: ipc_ms,
        json_ipc_overhead_ms: (ipc_ms - direct_ms).max(0.0),
        a11y_tree_builds: a11y_builds,
        a11y_tree_build_avg_us: a11y_avg_us,
    }
}
