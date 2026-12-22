// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What saving output costs, measured on the store itself. Ignored by default:
//! a time is only worth reading beside another one taken in the same minutes.
//!
//! ```text
//! CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true \
//! cargo test --release --manifest-path src-tauri/Cargo.toml --locked --lib \
//!   terminal::host::transcripts::write_cost_tests -- --ignored --nocapture --test-threads=1
//! ```
//!
//! Each run prints one JSON line per row, so two builds can be run in turn and
//! compared by the best of their runs. Rows:
//!
//! * `capacity`: the writer alone, fed as fast as it takes output without the
//!   queue filling, until everything is on disk.
//! * `flood`: the same output pushed at `mb_per_s` as a program prints it,
//!   whether or not the writer keeps up: `dropped` is what the queue refused,
//!   and `push_max_us` the longest the terminal's reader was held.

use super::*;
use std::time::Instant;

/// What one read of a macOS PTY returns at most.
const CHUNK: usize = 1024;

/// A build, a test run and a diff, in colour, with no secret in them.
fn log_lines(len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len + 256);
    let mut n = 0usize;
    while out.len() < len {
        let line = match n % 8 {
            0 => format!("\x1b[1m\x1b[32m   Compiling\x1b[0m crate-{n} v0.{}.1 (/work/app/crates/crate-{n})\r\n", n % 40),
            1 => format!("test engine::graph::tests::a_case_numbered_{n}_holds ... \x1b[32mok\x1b[0m\r\n"),
            2 => format!("\x1b[31m-    let value_{n} = read(path, {n})?;\x1b[0m\r\n"),
            3 => format!("\x1b[32m+    let value_{n} = read(path, {n}).map_err(Error::from)?;\x1b[0m\r\n"),
            4 => format!("2026-12-21T17:{:02}:{:02}Z INFO server: GET /api/items/{n} 200 in {}ms\r\n", n / 60 % 60, n % 60, n % 90),
            5 => "\r\n".to_owned(),
            6 => format!("-rw-r--r--  1 dev  staff  {:>8} Dec 21 17:02 src/module_{n}.rs\r\n", n * 37 % 99_999),
            _ => format!("  --> src/module_{n}.rs:{}:{}: warning: unused variable: `value`\r\n", n % 900, n % 80),
        };
        out.extend_from_slice(line.as_bytes());
        n += 1;
    }
    out.truncate(len);
    out
}

/// A screen drawn in colour with no newline in it, whose colours' brackets are
/// never closed: what made each look at it scan to its end, over and over.
fn coloured_screen(len: usize) -> Vec<u8> {
    let cell = "\x1b[38;5;120mab\x1b[0m cd \x1b[38;5;12mword";
    let mut out = cell.repeat(len / cell.len() + 1).into_bytes();
    out.truncate(len);
    out
}

/// Lines that name credentials and hold none, which take the longest to clear.
fn suspicious_lines(len: usize) -> Vec<u8> {
    let line = "    let token = parse(key)?; // \x1b[32mok\x1b[0m\r\n";
    let mut out = line.repeat(len / line.len() + 1).into_bytes();
    out.truncate(len);
    out
}

/// The writer's queue, in bytes.
fn waiting(store: &Transcripts) -> usize {
    lock(&store.inner.queue).cost
}

fn store(dir: &tempfile::TempDir) -> Transcripts {
    let root = dir.path().canonicalize().unwrap();
    Transcripts::open(root.join("transcripts"), Limits::default()).unwrap()
}

fn capacity(row: &str, output: &[u8]) {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir);
    let tap = store.arm("term-1-1", None).unwrap();
    assert!(store.flush(Duration::from_secs(30)));
    let started = Instant::now();
    for chunk in output.chunks(CHUNK) {
        if waiting(&store) > 2 * 1024 * 1024 {
            assert!(store.flush(Duration::from_secs(600)));
        }
        tap.chunk(chunk);
    }
    drop(tap);
    assert!(store.flush(Duration::from_secs(600)));
    let took = started.elapsed().as_secs_f64();
    let bytes = output.len();
    println!(
        "{}",
        serde_json::json!({"row": "capacity", "output": row, "bytes": bytes,
            "seconds": took, "mb_per_s": bytes as f64 / 1e6 / took})
    );
}

fn flood(row: &str, output: &[u8], mb_per_s: f64) {
    let dir = tempfile::tempdir().unwrap();
    let store = store(&dir);
    let tap = store.arm("term-1-1", None).unwrap();
    assert!(store.flush(Duration::from_secs(30)));
    let started = Instant::now();
    let (mut sent, mut dropped, mut push_max) = (0usize, 0usize, Duration::ZERO);
    for chunk in output.chunks(CHUNK) {
        let due = Duration::from_secs_f64(sent as f64 / 1e6 / mb_per_s);
        while started.elapsed() < due {
            std::hint::spin_loop();
        }
        let pushing = Instant::now();
        tap.chunk(chunk);
        push_max = push_max.max(pushing.elapsed());
        sent += chunk.len();
        // A chunk that fits takes the session's count of dropped bytes with it.
        if lock(&store.inner.queue).gaps.contains_key("term-1-1") {
            dropped += chunk.len();
        }
    }
    let took = started.elapsed().as_secs_f64();
    drop(tap);
    assert!(store.flush(Duration::from_secs(600)));
    println!(
        "{}",
        serde_json::json!({"row": "flood", "output": row, "bytes": sent,
            "asked_mb_per_s": mb_per_s, "mb_per_s": sent as f64 / 1e6 / took,
            "dropped": dropped, "push_max_us": push_max.as_micros() as u64})
    );
}

#[test]
#[ignore = "a measurement, not a check"]
fn write_cost() {
    let ordinary = log_lines(8_000_000);
    let stream = log_lines(100_000_000);
    let unbroken = vec![b'x'; 100_000_000];
    let coloured = coloured_screen(20_000_000);
    let suspicious = suspicious_lines(20_000_000);
    capacity("log lines, 8 MB", &ordinary);
    capacity("log lines, 100 MB", &stream);
    capacity("no newlines, 100 MB", &unbroken);
    capacity("coloured, no newlines, 20 MB", &coloured);
    capacity("names of credentials, 20 MB", &suspicious);
    for rate in [10.0, 25.0, 50.0, 100.0, 200.0] {
        flood("log lines, 100 MB", &stream, rate);
    }
    flood("no newlines, 100 MB", &unbroken, 100.0);
    flood("coloured, no newlines, 20 MB", &coloured, 25.0);
    flood("names of credentials, 20 MB", &suspicious, 25.0);
}
