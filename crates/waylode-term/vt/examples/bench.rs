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

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let rounds: usize = args
        .next()
        .ok_or("usage: bench <rounds> <file>...")?
        .parse()?;
    let corpora = args
        .map(|path| Ok((std::fs::read(&path)?, path)))
        .collect::<Result<Vec<_>, std::io::Error>>()?;
    let mut speeds = vec![Vec::new(); corpora.len()];
    let mut row_bytes = vec![0; corpora.len()];
    for _ in 0..rounds {
        for (at, (bytes, _)) in corpora.iter().enumerate() {
            let mut term = Terminal::new(120, 40, 5000);
            let start = Instant::now();
            for piece in bytes.chunks(PIECE) {
                term.feed(piece);
                term.drain_events(|_| ());
            }
            speeds[at]
                .push(bytes.len() as f64 / f64::from(1 << 20) / start.elapsed().as_secs_f64());
            row_bytes[at] = term
                .history_bytes()
                .checked_div(term.history_rows())
                .unwrap_or(0);
        }
    }
    for ((path, speeds), row_bytes) in corpora
        .iter()
        .map(|(_, path)| path)
        .zip(&mut speeds)
        .zip(row_bytes)
    {
        speeds.sort_by(f64::total_cmp);
        let (most, median) = (speeds[speeds.len() - 1], speeds[speeds.len() / 2]);
        println!(
            "{path}: {most:.0} MiB/s at best, {median:.0} median, {row_bytes} bytes a history row"
        );
    }
    Ok(())
}
