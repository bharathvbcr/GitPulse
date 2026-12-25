// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Timings for one diff file (`--bench-diff FILE --runs N`).
//!
//! `scripts/diff-engine-bench.ts` runs this beside the TypeScript engine on
//! the same bytes. The engine steps are the ones that script also times. The
//! view steps are headless: there is no GPU, and gpui's test text system
//! stands in for shaping, so a real window costs more.

use std::sync::Arc;
use std::time::Instant;

use gpui::{px, size, Focusable, TestAppContext};
use serde::Serialize;

use super::outline::DiffOutline;
use super::parse::ParsedDiff;
use super::row_model::{line_tones, split_tones, SplitModel};
use super::view::{DiffInput, DiffStyle, DiffView, PageDown};
use super::word_diff::WordDiffs;
use crate::bench::{compute_spread, SpreadStats};

/// Rows word-diffed for the "one screen" step, matching the script.
const SCREEN_ROWS: usize = 60;
/// Most page-down frames measured per run; fewer when the diff ends first.
const FRAMES_PER_RUN: usize = 20;

#[derive(Debug, Serialize)]
pub struct DiffBenchReport {
    pub lines: usize,
    pub runs: usize,
    pub parse_ms: SpreadStats,
    /// Outline, split rows and both tone lists.
    pub derive_ms: SpreadStats,
    /// Word diff of the first screenful of changed rows.
    pub words_ms: SpreadStats,
    /// `set_diff` plus the first frame.
    pub view_open_ms: SpreadStats,
    /// One page-down frame.
    pub view_page_ms: SpreadStats,
}

fn ms_since(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1_000.0
}

/// Times every step `runs` times on `raw`.
pub fn run(raw: &str, runs: usize) -> Result<DiffBenchReport, String> {
    let text: Arc<str> = Arc::from(raw);
    let mut times: [Vec<f64>; 5] = Default::default();
    let mut lines = 0;
    for _ in 0..runs.max(1) {
        let start = Instant::now();
        let diff = ParsedDiff::parse(text.clone());
        times[0].push(ms_since(start));
        lines = diff.lines.len();

        let start = Instant::now();
        let split = SplitModel::build(&diff);
        let tones = line_tones(&diff);
        std::hint::black_box((DiffOutline::build(&diff), split_tones(&diff, &split)));
        times[1].push(ms_since(start));

        let first = tones.iter().position(|t| t.is_change()).unwrap_or(0);
        let start = Instant::now();
        let mut words = WordDiffs::default();
        for row in first..(first + SCREEN_ROWS).min(lines) {
            words.annotate_around(&diff, row);
        }
        std::hint::black_box(&words);
        times[2].push(ms_since(start));

        let (open, pages) = frames(text.clone())?;
        times[3].push(open);
        times[4].extend(pages);
    }
    let [parse, derive, words, open, page] = times.map(|t| compute_spread(&t));
    Ok(DiffBenchReport {
        lines,
        runs,
        parse_ms: parse,
        derive_ms: derive,
        words_ms: words,
        view_open_ms: open,
        view_page_ms: page,
    })
}

/// Opens the diff in a headless window and pages through it.
fn frames(text: Arc<str>) -> Result<(f64, Vec<f64>), String> {
    gpui::run_test_once(
        0,
        Box::new(move |dispatcher| {
            let style = DiffStyle::load().map_err(|e| e.to_string())?;
            let mut cx = TestAppContext::build(dispatcher, None);
            let (view, vcx) = cx.add_window_view(|_, cx| DiffView::new(style, cx));
            vcx.simulate_resize(size(px(1200.0), px(1200.0)));
            let input = DiffInput {
                text: text.clone(),
                ..DiffInput::default()
            };
            let start = Instant::now();
            view.update(vcx, |view, cx| view.set_diff(input, cx));
            vcx.run_until_parked();
            let open = ms_since(start);

            let focus = view.read_with(vcx, |view, cx| view.focus_handle(cx));
            let mut pages = Vec::with_capacity(FRAMES_PER_RUN);
            for _ in 0..FRAMES_PER_RUN {
                let before = view.read_with(vcx, |view, _| view.top_row());
                let start = Instant::now();
                vcx.update(|window, cx| focus.dispatch_action(&PageDown, window, cx));
                vcx.run_until_parked();
                let elapsed = ms_since(start);
                // At the end nothing moves, and a repaint is not a page.
                if view.read_with(vcx, |view, _| view.top_row()) == before {
                    break;
                }
                pages.push(elapsed);
            }
            Ok((open, pages))
        }),
    )
}
