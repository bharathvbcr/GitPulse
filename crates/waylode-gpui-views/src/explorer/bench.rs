// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Repeated headless timings of the explorer over 100,000 files
//! (`--bench-explorer --runs N`).
//!
//! Input goes through the same window events as a person's. The headless text
//! system does not shape or rasterise and nothing reaches a GPU, so these are
//! the costs of the model, layout and scene, not of a frame on a screen.

use std::sync::Arc;
use std::time::Instant;

use gpui::{point, px, Focusable, ScrollDelta, ScrollEvent, TestAppContext, VisualTestContext};
use serde::Serialize;
use waylode_explorer::tree::ExplorerTree;

use super::guards::GUARD_DELAY;
use super::{bind_keys, ExplorerView, InMemoryExplorerBackend};
use crate::bench::{compute_spread, current_rss_mib, peak_rss_mib, SpreadStats};

const FOLDERS: usize = 100;
const SUBFOLDERS: usize = 10;
const FILES_PER_FOLDER: usize = 100;
const SCROLL_FRAMES: usize = 60;
const FOLD_TOGGLES: usize = 20;
/// Typed one key at a time, then deleted one key at a time.
const QUERY: &str = "module";
/// The longest file whose marks follow a key at once, and a very long one.
const SHORT_LINES: usize = 2_000;
const LONG_LINES: usize = 50_000;
const EDITOR_KEYS: usize = 40;
const PAUSES: usize = 5;

#[derive(Debug, Clone, Default, Serialize)]
pub struct ExplorerSample {
    /// Building the tree model alone, from a sorted list.
    pub build_model_ms: f64,
    /// From opening the window to the folded tree on it, listing included.
    pub initial_render_ms: f64,
    /// One wheel event over the fully open tree, and the frame it causes.
    pub scroll_frame_ms: Vec<f64>,
    /// Folding or opening the first top-level folder, and the frame.
    pub fold_toggle_ms: Vec<f64>,
    /// One key in the filter box, and the frame.
    pub filter_keystroke_ms: Vec<f64>,
    /// A refresh that finds one new file.
    pub refresh_ms: f64,
    /// One key in a Go file of 2,000 lines, and the frame. Margin, overview
    /// and language checks are on in all the editor's figures.
    pub short_file_keystroke_ms: Vec<f64>,
    /// The same in a file of 50,000 lines.
    pub long_file_keystroke_ms: Vec<f64>,
    /// One wheel event over that file, and the frame.
    pub editor_scroll_frame_ms: Vec<f64>,
    /// All work left for when typing pauses in that file: colours, language
    /// checks and lining it up with the last commit. The view does it off the
    /// main thread; here it runs in turn, so it can be timed.
    pub after_a_pause_ms: Vec<f64>,
    pub rss_mib: Option<f64>,
    pub peak_rss_mib: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExplorerBenchReport {
    pub view: &'static str,
    pub gpui_version: &'static str,
    pub platform: String,
    pub harness: &'static str,
    pub optimized: bool,
    pub runs: usize,
    pub files: usize,
    pub build_model_ms: SpreadStats,
    pub initial_render_ms: SpreadStats,
    pub scroll_frame_ms: SpreadStats,
    pub fold_toggle_ms: SpreadStats,
    pub filter_keystroke_ms: SpreadStats,
    pub refresh_ms: SpreadStats,
    pub short_file_keystroke_ms: SpreadStats,
    pub long_file_keystroke_ms: SpreadStats,
    pub editor_scroll_frame_ms: SpreadStats,
    pub after_a_pause_ms: SpreadStats,
    pub rss_mib: Option<SpreadStats>,
    pub peak_rss_mib: Option<SpreadStats>,
    pub samples: Vec<ExplorerSample>,
}

fn paths(folders: usize) -> Vec<String> {
    let mut paths = Vec::with_capacity(folders * SUBFOLDERS * FILES_PER_FOLDER);
    for folder in 0..folders {
        for subfolder in 0..SUBFOLDERS {
            for file in 0..FILES_PER_FOLDER {
                paths.push(format!(
                    "package-{folder:03}/part-{subfolder}/module_{file:03}.rs"
                ));
            }
        }
    }
    paths
}

/// Times `runs` fresh windows over 100,000 files each.
pub fn run_explorer_benchmark(runs: usize) -> ExplorerBenchReport {
    let runs = runs.max(1);
    let samples: Vec<ExplorerSample> = (0..runs)
        .map(|run| sample(run, FOLDERS, LONG_LINES))
        .collect();
    let one =
        |f: fn(&ExplorerSample) -> f64| compute_spread(&samples.iter().map(f).collect::<Vec<_>>());
    let all = |f: fn(&ExplorerSample) -> &Vec<f64>| {
        compute_spread(&samples.iter().flat_map(f).copied().collect::<Vec<_>>())
    };
    let memory = |f: fn(&ExplorerSample) -> Option<f64>| {
        let values: Vec<f64> = samples.iter().filter_map(f).collect();
        (!values.is_empty()).then(|| compute_spread(&values))
    };
    ExplorerBenchReport {
        view: "ExplorerView",
        gpui_version: "0.3.0",
        platform: format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
        harness: "headless TestAppContext + VisualTestContext + InMemoryExplorerBackend",
        optimized: !cfg!(debug_assertions),
        runs,
        files: FOLDERS * SUBFOLDERS * FILES_PER_FOLDER,
        build_model_ms: one(|sample| sample.build_model_ms),
        initial_render_ms: one(|sample| sample.initial_render_ms),
        scroll_frame_ms: all(|sample| &sample.scroll_frame_ms),
        fold_toggle_ms: all(|sample| &sample.fold_toggle_ms),
        filter_keystroke_ms: all(|sample| &sample.filter_keystroke_ms),
        refresh_ms: one(|sample| sample.refresh_ms),
        short_file_keystroke_ms: all(|sample| &sample.short_file_keystroke_ms),
        long_file_keystroke_ms: all(|sample| &sample.long_file_keystroke_ms),
        editor_scroll_frame_ms: all(|sample| &sample.editor_scroll_frame_ms),
        after_a_pause_ms: all(|sample| &sample.after_a_pause_ms),
        rss_mib: memory(|sample| sample.rss_mib),
        peak_rss_mib: memory(|sample| sample.peak_rss_mib),
        samples,
    }
}

fn timed(f: impl FnOnce()) -> f64 {
    let start = Instant::now();
    f();
    start.elapsed().as_secs_f64() * 1_000.0
}

/// A Go file with this many lines, and the one it was made from: every tenth
/// line differs.
fn go_file(lines: usize) -> (String, String) {
    let (mut now, mut before) = ("package main\n".to_string(), "package main\n".to_string());
    for line in 1..lines {
        let text = format!("var value{line} = compute({line}, \"text\")\n");
        now.push_str(&text);
        if line % 10 == 0 {
            before.push_str("var other = 1\n");
        } else {
            before.push_str(&text);
        }
    }
    (now, before)
}

fn time_editor(
    view: &gpui::Entity<ExplorerView>,
    memory: &InMemoryExplorerBackend,
    cx: &mut VisualTestContext,
    long_lines: usize,
    sample: &mut ExplorerSample,
) {
    let files = [("short.go", SHORT_LINES), ("long.go", long_lines)];
    let texts = files.map(|(path, lines)| (path, go_file(lines)));
    for (path, (now, _)) in &texts {
        memory.write(path, now.as_str());
    }
    let committed = texts
        .iter()
        .map(|(path, (_, before))| (*path, Some(before.as_str())));
    memory.commit("0000000001", 1, &committed.collect::<Vec<_>>());

    for (path, _) in files {
        view.update_in(cx, |view, window, cx| {
            view.open_file(path, true, true, window, cx);
        });
        cx.run_until_parked();
        cx.executor().advance_clock(GUARD_DELAY);
        cx.run_until_parked();
        let changes = view.read_with(cx, |view, cx| {
            let margin = view.beside(path)?.margin.read(cx);
            Some(margin.changes()?.marks.len())
        });
        assert!(changes > Some(0), "the margin has marks");
        let keys = if path == "short.go" {
            &mut sample.short_file_keystroke_ms
        } else {
            &mut sample.long_file_keystroke_ms
        };
        cx.simulate_keystrokes("ctrl-end");
        for _ in 0..EDITOR_KEYS {
            keys.push(timed(|| cx.simulate_input("x")));
        }
        let is_dirty = view.read_with(cx, |view, cx| {
            view.document(path).is_some_and(|it| it.read(cx).is_dirty())
        });
        assert!(is_dirty, "the keys reach the text");
    }

    cx.simulate_keystrokes("ctrl-home");
    let top = |cx: &VisualTestContext| {
        view.read_with(cx, |view, cx| {
            let group = view.groups().active_group().id();
            let editor = view.shown_editor(group, "long.go", cx).expect("editor");
            editor.read(cx).top_line()
        })
    };
    let over_editor = point(px(600.), px(300.));
    for _ in 0..SCROLL_FRAMES {
        let before = top(cx);
        sample.editor_scroll_frame_ms.push(timed(|| {
            cx.simulate_event(ScrollEvent {
                position: over_editor,
                delta: ScrollDelta::Pixels(point(px(0.), px(-480.))),
                ..Default::default()
            });
        }));
        assert!(top(cx) > before, "the wheel scrolls the editor");
    }
    for _ in 0..PAUSES {
        cx.simulate_input("y");
        sample.after_a_pause_ms.push(timed(|| {
            cx.executor().advance_clock(GUARD_DELAY);
            cx.run_until_parked();
        }));
    }
}

fn sample(seed: usize, folders: usize, long_lines: usize) -> ExplorerSample {
    gpui::run_test_once(
        seed as u64,
        Box::new(move |dispatcher| {
            let mut cx = TestAppContext::build(dispatcher, None);
            cx.update(bind_keys);
            let paths = paths(folders);
            let files = paths.len();
            let mut sample = ExplorerSample {
                build_model_ms: timed(|| {
                    std::hint::black_box(ExplorerTree::new(&paths));
                }),
                ..ExplorerSample::default()
            };
            let memory = InMemoryExplorerBackend::new(paths.into_iter().map(|path| (path, "")));
            let backend = Arc::new(memory.clone());

            let start = Instant::now();
            let window = cx.add_window(|window, cx| ExplorerView::new(backend, window, cx));
            let mut cx = VisualTestContext::from_window(window.into(), &cx);
            cx.run_until_parked();
            sample.initial_render_ms = start.elapsed().as_secs_f64() * 1_000.0;
            let view = window.root(&mut cx).expect("root view");
            let shown = |cx: &VisualTestContext| {
                view.read_with(cx, |view, _| {
                    let scroll = view.tree_scroll().0.borrow().base_handle.offset().y;
                    (view.tree().visible_len(), scroll)
                })
            };
            assert_eq!(shown(&cx).0, folders, "the first frame shows the folders");

            view.update(&mut cx, |view, cx| view.set_all_folded(false, cx));
            cx.run_until_parked();
            assert!(shown(&cx).0 > files);
            // Release builds record no element bounds; the scroll check below
            // fails if this point is not over the tree.
            let over_tree = point(px(100.), px(300.));
            for _ in 0..SCROLL_FRAMES {
                let before = shown(&cx).1;
                sample.scroll_frame_ms.push(timed(|| {
                    cx.simulate_event(ScrollEvent {
                        position: over_tree,
                        delta: ScrollDelta::Pixels(point(px(0.), px(-480.))),
                        ..Default::default()
                    });
                }));
                assert!(shown(&cx).1 < before, "the wheel scrolls the tree");
            }

            for _ in 0..FOLD_TOGGLES {
                let before = shown(&cx).0;
                sample.fold_toggle_ms.push(timed(|| {
                    view.update(&mut cx, |view, cx| view.toggle_folder(0, cx));
                    cx.run_until_parked();
                }));
                assert_ne!(shown(&cx).0, before);
            }

            view.update_in(&mut cx, |view, window, cx| {
                let focus = view.filter().focus_handle(cx);
                window.focus(&focus, cx);
            });
            for key in QUERY.chars().map(String::from) {
                sample
                    .filter_keystroke_ms
                    .push(timed(|| cx.simulate_input(&key)));
            }
            let matches = view.read_with(&cx, |view, _| view.tree().filter_matches());
            assert_eq!(matches, Some(files), "every file matches the whole query");
            for _ in QUERY.chars() {
                sample
                    .filter_keystroke_ms
                    .push(timed(|| cx.simulate_keystrokes("backspace")));
            }

            memory.write("a-new-file.rs", "");
            sample.refresh_ms = timed(|| cx.simulate_keystrokes("f5"));
            let listed = view.read_with(&cx, |view, _| view.tree().report().files);
            assert_eq!(listed, files + 1);

            time_editor(&view, &memory, &mut cx, long_lines, &mut sample);

            sample.rss_mib = current_rss_mib();
            sample.peak_rss_mib = peak_rss_mib();
            sample
        }),
    )
}

/// The report as `docs/perf-data/stage3-gpui-explorer-bench.md`.
pub fn format_markdown_report(report: &ExplorerBenchReport) -> String {
    let mut out = format!(
        "# Stage 3 native GPUI explorer benchmark (`{}`)\n\n\
         - **GPUI version**: `{}`\n\
         - **Platform**: `{}`\n\
         - **Harness**: `{}`\n\
         - **Build**: {}\n\
         - **Runs**: `{}`, each with a new window over {} files in {} folders\n\
         - **Command**: `cargo run --release --manifest-path crates/waylode-gpui-views/Cargo.toml -- --bench-explorer --runs {}`\n\n",
        report.view,
        report.gpui_version,
        report.platform,
        report.harness,
        if report.optimized { "release" } else { "debug (not comparable)" },
        report.runs,
        report.files,
        FOLDERS + FOLDERS * SUBFOLDERS,
        report.runs,
    );
    out.push_str(
        "> **Scope note**: the harness runs the real view, model, layout and scene, and \
         sends input as window events. Its text system does not shape or rasterise text, \
         nothing is drawn by a GPU, and files come from memory. These figures are not frame \
         times on a display and do not include Git or disk time.\n\n",
    );
    out.push_str("| Metric | min | p25 | median | p75 | IQR | p95 | max |\n");
    out.push_str("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n");
    let rows = [
        ("Build the tree model (ms)", Some(&report.build_model_ms)),
        (
            "Open the window, first tree (ms)",
            Some(&report.initial_render_ms),
        ),
        (
            "Scroll frame, all folders open (ms)",
            Some(&report.scroll_frame_ms),
        ),
        (
            "Fold or open a folder of 1,000 files (ms)",
            Some(&report.fold_toggle_ms),
        ),
        ("Filter keystroke (ms)", Some(&report.filter_keystroke_ms)),
        ("Refresh with one new file (ms)", Some(&report.refresh_ms)),
        (
            "Keystroke in a file of 2,000 lines (ms)",
            Some(&report.short_file_keystroke_ms),
        ),
        (
            "Keystroke in a file of 50,000 lines (ms)",
            Some(&report.long_file_keystroke_ms),
        ),
        (
            "Editor scroll frame, 50,000 lines (ms)",
            Some(&report.editor_scroll_frame_ms),
        ),
        (
            "Background work after a pause, 50,000 lines (ms)",
            Some(&report.after_a_pause_ms),
        ),
        ("Resident memory (MiB)", report.rss_mib.as_ref()),
        ("Peak resident memory (MiB)", report.peak_rss_mib.as_ref()),
    ];
    for (label, spread) in rows {
        if let Some(s) = spread {
            out.push_str(&format!(
                "| {label} | {:.3} | {:.3} | {:.3} | {:.3} | {:.3} | {:.3} | {:.3} |\n",
                s.min, s.p25, s.median, s.p75, s.iqr, s.p95, s.max
            ));
        }
    }
    out.push_str(&format!(
        "\nPer run there are {SCROLL_FRAMES} scroll frames, {FOLD_TOGGLES} fold toggles, {} \
         filter keystrokes, {EDITOR_KEYS} keystrokes in each file, {SCROLL_FRAMES} editor scroll \
         frames and {PAUSES} pauses. The files are Go with every tenth line changed since the \
         last commit; the margin, the overview and the language checks are on. In the app the work \
         after a pause, except copying the text, leaves the main thread; here it is timed in one \
         piece, and no keystroke includes it. The spread is over all of them. Every sample is in the JSON file \
         beside this one. The wall-clock figures share the machine with whatever else ran.\n",
        QUERY.len() * 2
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_small_run_measures_every_step() {
        let sample = sample(1, 2, 3_000);
        assert_eq!(sample.scroll_frame_ms.len(), SCROLL_FRAMES);
        assert_eq!(sample.fold_toggle_ms.len(), FOLD_TOGGLES);
        assert_eq!(sample.filter_keystroke_ms.len(), QUERY.len() * 2);
        assert_eq!(sample.short_file_keystroke_ms.len(), EDITOR_KEYS);
        assert_eq!(sample.long_file_keystroke_ms.len(), EDITOR_KEYS);
        assert_eq!(sample.editor_scroll_frame_ms.len(), SCROLL_FRAMES);
        assert_eq!(sample.after_a_pause_ms.len(), PAUSES);
        assert!(sample.initial_render_ms > 0.0 && sample.refresh_ms > 0.0);
    }
}
