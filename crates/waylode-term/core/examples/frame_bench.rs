// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Time of `View::tick` + `FrameBuilder::build` at 200x60, without any drawing. The grid is
//! a table of ready rows, so a built row includes its conversion and nothing of a parser.
//!
//! Native, from this directory:
//!
//! ```text
//! cargo run --release --example frame_bench
//! ```
//!
//! As WebAssembly, under JavaScriptCore (bun, the engine of WKWebView) and V8 (node):
//!
//! ```text
//! RUSTFLAGS="-C target-feature=+simd128" \
//!   cargo build --release --example frame_bench --target wasm32-unknown-unknown
//! bun  examples/frame_bench.mjs <target dir>/wasm32-unknown-unknown/release/examples/frame_bench.wasm
//! node examples/frame_bench.mjs <the same file>
//! ```
//!
//! Every round times one batch of each arm in turn; the table gives the fastest and the
//! median batch, and the last line is the same as JSON.

#[path = "../tests/support/mod.rs"]
mod support;

use support::{Case, Content, CountingAllocator, Scenario, CASES};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// Frames in a batch, enough for a batch to dwarf the clock's resolution.
fn batch(case: Case) -> u32 {
    match case {
        Case::Idle => 20_000,
        Case::OneDirtyRow | Case::ScrollRow => 2_000,
        Case::FullRepaint => 60,
        Case::ScrollPixel => 6_800,
    }
}

fn arms() -> impl Iterator<Item = (Case, Content)> {
    [Content::Log, Content::Dense]
        .into_iter()
        .flat_map(|content| CASES.map(|case| (case, content)))
}

#[cfg(target_arch = "wasm32")]
mod exports {
    use std::cell::RefCell;

    use super::{arms, batch, Scenario, CASES};

    thread_local! {
        static SCENARIOS: RefCell<Vec<Scenario>> = const { RefCell::new(Vec::new()) };
    }

    /// Prepares every arm and returns how many there are.
    #[no_mangle]
    pub extern "C" fn bench_setup() -> u32 {
        SCENARIOS.with_borrow_mut(|scenarios| {
            *scenarios = arms().map(|(c, k)| Scenario::new(c, k)).collect();
            scenarios.len() as u32
        })
    }

    #[no_mangle]
    pub extern "C" fn bench_frames(arm: u32) -> u32 {
        batch(CASES[arm as usize % CASES.len()])
    }

    /// Draws one batch and returns the rows it built.
    #[no_mangle]
    pub extern "C" fn bench_run(arm: u32) -> u32 {
        let frames = bench_frames(arm);
        SCENARIOS.with_borrow_mut(|s| s[arm as usize].run(frames) as u32)
    }

    #[no_mangle]
    pub extern "C" fn bench_allocations() -> u32 {
        super::support::allocations() as u32
    }
}

/// The host drives the exports: this target has no clock.
#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    use std::time::Instant;

    const ROUNDS: usize = 41;
    let arms: Vec<_> = arms().collect();
    let mut scenarios: Vec<_> = arms.iter().map(|(c, k)| Scenario::new(*c, *k)).collect();
    let mut samples: Vec<_> = arms.iter().map(|_| Vec::with_capacity(ROUNDS)).collect();
    let mut built = vec![0; arms.len()];
    let before = support::allocations();
    for _ in 0..ROUNDS {
        for (i, (case, _)) in arms.iter().enumerate() {
            let start = Instant::now();
            built[i] = scenarios[i].run(batch(*case));
            let ns = start.elapsed().as_nanos() as f64;
            samples[i].push(ns / f64::from(batch(*case)));
        }
    }
    let allocated = support::allocations() - before;

    println!("native, {ROUNDS} interleaved rounds, {allocated} allocations");
    println!(
        "{:<8} {:<12} {:>12} {:>12} {:>12}",
        "content", "case", "min ns", "median ns", "rows/frame"
    );
    let mut json = Vec::new();
    for (i, (case, content)) in arms.iter().enumerate() {
        samples[i].sort_by(f64::total_cmp);
        let (min, median) = (samples[i][0], samples[i][ROUNDS / 2]);
        let rows = built[i] as f64 / f64::from(batch(*case));
        let (case, content) = (format!("{case:?}"), format!("{content:?}"));
        println!("{content:<8} {case:<12} {min:>12.0} {median:>12.0} {rows:>12.2}");
        json.push(format!(
            r#"{{"content":"{content}","case":"{case}","min_ns":{min:.1},"median_ns":{median:.1},"rows_per_frame":{rows:.2}}}"#
        ));
    }
    println!(
        r#"{{"runtime":"native","rounds":{ROUNDS},"allocations":{allocated},"arms":[{}]}}"#,
        json.join(",")
    );
}
