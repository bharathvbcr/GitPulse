// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Times `feed` on files of terminal output, natively: for profiling, and for comparing two builds.
//!
//!   cargo run --release --example bench -- <rounds> <file>...

use std::error::Error;
use std::time::Instant;

use waylode_term_core::grid::TermGrid;
use waylode_term_vt::Terminal;

/// What the app reads at a time.
const PIECE: usize = 64 * 1024;

fn percentile(sorted: &[u64], q: f64) -> u64 {
    let rank = ((sorted.len().saturating_sub(1)) as f64 * q).round() as usize;
    sorted[rank.min(sorted.len().saturating_sub(1))]
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

fn feed_once(bytes: &[u8]) -> (u64, usize) {
    let mut term = Terminal::new(120, 40, 5000);
    let start = Instant::now();
    for piece in bytes.chunks(PIECE) {
        term.feed(piece);
        term.drain_events(|_| ());
    }
    let elapsed_ns = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let row_bytes = term
        .history_bytes()
        .checked_div(term.history_rows())
        .unwrap_or(0);
    (elapsed_ns, row_bytes)
}

fn measure_noise_floor_ns(bytes: &[u8], rounds: usize) -> u64 {
    let calibration = &bytes[..bytes.len().min(PIECE * 2)];
    let rounds = rounds.max(1);
    let _ = feed_once(calibration);
    let mut min_a = u64::MAX;
    let mut min_b = u64::MAX;
    for r in 0..rounds {
        if r % 2 == 0 {
            min_a = min_a.min(feed_once(calibration).0);
            min_b = min_b.min(feed_once(calibration).0);
        } else {
            min_b = min_b.min(feed_once(calibration).0);
            min_a = min_a.min(feed_once(calibration).0);
        }
    }
    min_a.abs_diff(min_b)
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut emit_json = false;
    let mut positional = Vec::new();
    for arg in std::env::args().skip(1) {
        if arg == "--json" {
            emit_json = true;
        } else {
            positional.push(arg);
        }
    }
    let mut args = positional.into_iter();
    let rounds: usize = args
        .next()
        .ok_or("usage: bench [--json] <rounds> <file>...")?
        .parse()?;
    let corpora = args
        .map(|path| Ok((std::fs::read(&path)?, path)))
        .collect::<Result<Vec<_>, std::io::Error>>()?;
    if corpora.is_empty() {
        return Err("usage: bench [--json] <rounds> <file>...".into());
    }
    let mut samples_ns = vec![Vec::with_capacity(rounds); corpora.len()];
    let mut speeds = vec![Vec::with_capacity(rounds); corpora.len()];
    let mut row_bytes = vec![0usize; corpora.len()];
    for _ in 0..rounds {
        for (at, (bytes, _)) in corpora.iter().enumerate() {
            let (elapsed_ns, rb) = feed_once(bytes);
            samples_ns[at].push(elapsed_ns);
            let secs = (elapsed_ns as f64 / 1e9).max(1e-9);
            speeds[at].push(bytes.len() as f64 / f64::from(1 << 20) / secs);
            row_bytes[at] = rb;
        }
    }
    let mut json_rows = Vec::with_capacity(corpora.len());
    for (at, (bytes, path)) in corpora.iter().enumerate() {
        speeds[at].sort_by(f64::total_cmp);
        samples_ns[at].sort_unstable();
        let (most, median) = (
            speeds[at][speeds[at].len() - 1],
            speeds[at][speeds[at].len() / 2],
        );
        let rb = row_bytes[at];
        println!("{path}: {most:.0} MiB/s at best, {median:.0} median, {rb} bytes a history row");
        if emit_json {
            let sorted = &samples_ns[at];
            let min_ns = sorted[0];
            let p50_ns = percentile(sorted, 0.50);
            let p95_ns = percentile(sorted, 0.95);
            let max_ns = *sorted.last().unwrap_or(&min_ns);
            let spread_ns = p95_ns.saturating_sub(min_ns);
            let noise_floor_ns = measure_noise_floor_ns(bytes, rounds.min(5));
            json_rows.push(format!(
                r#"{{"path":"{}","bytes":{},"n":{},"min_ns":{},"p50_ns":{},"p95_ns":{},"max_ns":{},"spread_ns":{},"mib_per_s":{:.2},"history_bytes_per_row":{},"noise_floor_ns":{}}}"#,
                json_escape(path),
                bytes.len(),
                sorted.len(),
                min_ns,
                p50_ns,
                p95_ns,
                max_ns,
                spread_ns,
                most,
                rb,
                noise_floor_ns,
            ));
        }
    }
    if emit_json {
        println!(
            r#"{{"rounds":{},"corpora":[{}]}}"#,
            rounds,
            json_rows.join(",")
        );
    }
    Ok(())
}
