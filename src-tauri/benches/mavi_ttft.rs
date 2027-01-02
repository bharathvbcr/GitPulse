// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Mavi host time-to-first-token (TTFT) and burst-coalescing benchmark.
//!
//! Drives the real `Session::process` loop in-process via
//! `waylode_lib::mavi::session::bench_support::BenchSession` and measures:
//!
//! * `first_token_flush_latency`: wall-clock delay from sending the first
//!   `Msg::Line` streamed content delta in a turn until the host emits the
//!   `mavi-event` batch containing it.
//! * `burst_coalescing_32_deltas`: sends a first token followed by 31 rapid
//!   subsequent deltas in the same turn and verifies all 32 entries arrive
//!   while reporting the coalesced batch count as a metric.
//!
//! Run with:
//! `cargo bench --manifest-path src-tauri/Cargo.toml --bench mavi_ttft`

mod common;

use common::{interleave, Case, Report, Sample};
use serde_json::json;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use waylode_lib::mavi::session::bench_support::BenchSession;

const ROUNDS: usize = 7;
const WARMUP: usize = 1;
const BURST_DELTAS: usize = 32;

fn user_note(turn: u32) -> String {
    json!({
        "type": "mavi_user",
        "text": format!("bench turn {turn}"),
        "turn": turn,
    })
    .to_string()
}

fn delta_line(text: &str) -> String {
    json!({
        "type": "stream_event",
        "event": {
            "type": "content_block_delta",
            "index": 0,
            "delta": { "type": "text_delta", "text": text }
        }
    })
    .to_string()
}

fn turn_end_line(turn: u32) -> String {
    json!({
        "type": "result",
        "subtype": "success",
        "duration_ms": 10,
        "total_cost_usd": f64::from(turn) * 0.001
    })
    .to_string()
}

fn measure_first_token_flush() -> Sample {
    let (emit_tx, emit_rx) = mpsc::channel::<(usize, Instant)>();
    let emit_tx = Arc::new(Mutex::new(emit_tx));
    let session = BenchSession::new(move |entries, at| {
        if let Ok(tx) = emit_tx.lock() {
            let _ = tx.send((entries.len(), at));
        }
    })
    .expect("create bench session");

    // Start a turn with a user note and consume its immediate note emission.
    session.send_note(user_note(1));
    let _ = emit_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("user note emitted");

    let sent_at = Instant::now();
    session.send_line(delta_line("Hello"));
    let (count, emitted_at) = emit_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("first token emitted");
    let latency = emitted_at.saturating_duration_since(sent_at);

    session.send_line(turn_end_line(1));
    session.drain();
    drop(session);

    Sample::default()
        .elapsed(latency)
        .counter("tokens", count as u64)
        .counter("turns", 1)
}

fn measure_burst_coalescing() -> Sample {
    let (emit_tx, emit_rx) = mpsc::channel::<(usize, Instant)>();
    let emit_tx = Arc::new(Mutex::new(emit_tx));
    let session = BenchSession::new(move |entries, at| {
        if let Ok(tx) = emit_tx.lock() {
            let _ = tx.send((entries.len(), at));
        }
    })
    .expect("create bench session");

    session.send_note(user_note(1));
    let _ = emit_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("user note emitted");

    let sent_at = Instant::now();
    for i in 0..BURST_DELTAS {
        session.send_line(delta_line(&format!("tok-{i} ")));
    }

    let mut received = 0usize;
    let mut batches = 0usize;
    let mut first_batch_at: Option<Instant> = None;
    let deadline = Instant::now() + Duration::from_secs(2);
    while received < BURST_DELTAS {
        let left = deadline.saturating_duration_since(Instant::now());
        let (count, at) = emit_rx
            .recv_timeout(left)
            .expect("burst deltas emitted before timeout");
        if first_batch_at.is_none() {
            first_batch_at = Some(at);
        }
        received += count;
        batches += 1;
    }
    let total_elapsed = sent_at.elapsed();
    let first_latency_ms = first_batch_at
        .map(|at| at.saturating_duration_since(sent_at).as_secs_f64() * 1000.0)
        .unwrap_or(0.0);

    session.send_line(turn_end_line(1));
    session.drain();
    drop(session);

    Sample::default()
        .elapsed(total_elapsed)
        .counter("tokens", BURST_DELTAS as u64)
        .metric("batches", batches as f64)
        .metric("first_batch_ms", first_latency_ms)
}

fn main() {
    let mut report = Report::new("mavi_ttft");
    let rounds = report.opts.samples(ROUNDS);
    let warmup = report.opts.warmup(WARMUP);

    let cases = vec![
        Case::new("first_token_flush_latency", measure_first_token_flush),
        Case::new("burst_coalescing_32_deltas", measure_burst_coalescing).ungated(),
    ];

    let rows = interleave(cases, rounds, warmup);
    report.extend(rows);
    report.finish();
}
