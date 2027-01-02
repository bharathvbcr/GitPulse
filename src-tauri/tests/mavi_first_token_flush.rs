// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration tests for Mavi `Session::process` first-token immediate flush and
//! subsequent burst coalescing.

use serde_json::json;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use waylode_lib::mavi::session::bench_support::BenchSession;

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

#[test]
fn first_streamed_token_flushes_immediately_without_waiting_for_coalesce() {
    let (emit_tx, emit_rx) = mpsc::channel::<(usize, Instant)>();
    let emit_tx = Arc::new(Mutex::new(emit_tx));
    let session = BenchSession::new(move |entries, at| {
        if let Ok(tx) = emit_tx.lock() {
            let _ = tx.send((entries.len(), at));
        }
    })
    .expect("create bench session");

    session.send_note(json!({"type": "mavi_user", "text": "hello", "turn": 1}).to_string());
    let _ = emit_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("user note emitted");

    let sent = Instant::now();
    session.send_line(delta_line("Hi"));
    let (count, emitted_at) = emit_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("first token emitted");
    let elapsed = emitted_at.saturating_duration_since(sent);
    assert_eq!(count, 1);
    assert!(
        elapsed < Duration::from_millis(15),
        "first streamed token waited {elapsed:?}; expected < 15ms"
    );
}

#[test]
fn subsequent_deltas_in_same_turn_coalesce_and_next_turn_flushes_first_token() {
    let (emit_tx, emit_rx) = mpsc::channel::<(usize, Instant)>();
    let emit_tx = Arc::new(Mutex::new(emit_tx));
    let session = BenchSession::new(move |entries, at| {
        if let Ok(tx) = emit_tx.lock() {
            let _ = tx.send((entries.len(), at));
        }
    })
    .expect("create bench session");

    // Turn 1: user note -> first token flushes immediately
    session.send_note(json!({"type": "mavi_user", "text": "turn 1", "turn": 1}).to_string());
    let _ = emit_rx.recv_timeout(Duration::from_secs(2)).unwrap();

    let t1_sent = Instant::now();
    session.send_line(delta_line("first"));
    let (first_count, first_at) = emit_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(first_count, 1);
    assert!(
        first_at.saturating_duration_since(t1_sent) < Duration::from_millis(15),
        "turn 1 first token took {:?}",
        first_at.saturating_duration_since(t1_sent)
    );

    // Subsequent 16 deltas in the same turn should coalesce into fewer batches
    for i in 0..16 {
        session.send_line(delta_line(&format!(" d{i}")));
    }
    let mut received = 0usize;
    let mut batches = 0usize;
    let deadline = Instant::now() + Duration::from_secs(2);
    while received < 16 {
        let left = deadline.saturating_duration_since(Instant::now());
        let (n, _) = emit_rx.recv_timeout(left).unwrap();
        received += n;
        batches += 1;
    }
    assert!(
        batches < 8,
        "expected subsequent deltas to coalesce, but got {batches} batches for 16 deltas"
    );

    // End turn 1
    session.send_line(
        json!({"type": "result", "subtype": "success", "duration_ms": 10, "total_cost_usd": 0.001})
            .to_string(),
    );
    let _ = emit_rx.recv_timeout(Duration::from_secs(2)).unwrap();

    // Turn 2: first token flushes immediately again
    session.send_note(json!({"type": "mavi_user", "text": "turn 2", "turn": 2}).to_string());
    let _ = emit_rx.recv_timeout(Duration::from_secs(2)).unwrap();

    let t2_sent = Instant::now();
    session.send_line(delta_line("turn2-first"));
    let (t2_count, t2_at) = emit_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(t2_count, 1);
    assert!(
        t2_at.saturating_duration_since(t2_sent) < Duration::from_millis(15),
        "turn 2 first token took {:?}",
        t2_at.saturating_duration_since(t2_sent)
    );
}
