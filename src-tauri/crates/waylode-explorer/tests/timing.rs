// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Prints how long the model takes at 100,000 files and 50,000 lines.
//!
//! Ignored by default because wall-clock numbers only mean something in release
//! mode on a quiet machine. Run:
//! `cargo test -p waylode-explorer --release --test timing -- --ignored --nocapture`

use std::collections::HashMap;
use std::hint::black_box;
use std::time::Instant;

use waylode_explorer::buffer::{Motion, Position, TextBuffer};
use waylode_explorer::split_diff::SplitDiff;
use waylode_explorer::tree::{ExplorerTree, FileStatus, FilterMode};

/// Prints the median and worst of `rounds` runs.
fn time<T>(label: &str, rounds: usize, mut run: impl FnMut() -> T) {
    let mut taken: Vec<f64> = (0..rounds)
        .map(|_| {
            let start = Instant::now();
            black_box(run());
            start.elapsed().as_secs_f64() * 1_000.0
        })
        .collect();
    taken.sort_by(f64::total_cmp);
    println!(
        "{label:<44} median {:>9.4} ms   worst {:>9.4} ms",
        taken[rounds / 2],
        taken[rounds - 1]
    );
}

fn paths(count: usize) -> Vec<String> {
    (0..count)
        .map(|n| {
            format!(
                "packages/pkg{:03}/src/module{:02}/Component{:05}.{}",
                n % 200,
                n / 200 % 25,
                n,
                ["ts", "rs", "svelte", "json"][n % 4]
            )
        })
        .collect()
}

#[test]
#[ignore = "timing report, run in release mode"]
fn report() {
    let files = paths(100_000);
    time("build, collapsed", 9, || ExplorerTree::new(&files));
    let mut tree = ExplorerTree::new(&files);
    let report = tree.report();
    assert_eq!(report.files, 100_000);
    println!("{} files, {} folders", report.files, report.folders);
    time("expand all", 9, || tree.expand_all());
    assert!(tree.visible_len() > 100_000);
    time("toggle top folder, 105k rows below", 10, || {
        tree.toggle_row(0)
    });
    time("toggle one package at the top", 100, || {
        tree.toggle("packages/pkg000/src")
    });
    let middle = tree.visible_len() / 2;
    time("60 rows for a frame", 100, || {
        tree.rows(middle..middle + 60)
    });
    time("substring filter 'component0123'", 9, || {
        tree.set_filter(FilterMode::Substring, "component0123")
    });
    time("substring filter, one letter", 9, || {
        tree.set_filter(FilterMode::Substring, "c")
    });
    time("fuzzy filter 'p12m3c.rs'", 9, || {
        tree.set_filter(FilterMode::Fuzzy, "p12m3c.rs")
    });
    time("clear filter", 1, || tree.clear_filter());
    let statuses: HashMap<_, _> = files
        .iter()
        .step_by(100)
        .map(|path| (path.clone(), FileStatus::Modified))
        .collect();
    time("roll up 1,000 statuses", 9, || {
        tree.set_statuses(statuses.clone())
    });
    time("refresh the listing, all expanded", 9, || {
        tree.update_paths(&files)
    });

    let source: String = (0..50_000)
        .map(|n| format!("    let value_{n} = compute({n}, \"text\");\n"))
        .collect();
    println!("50,000 lines, {} KiB", source.len() / 1024);
    time("open buffer", 9, || TextBuffer::new(&source));
    let mut buffer = TextBuffer::new(&source);
    buffer.set_cursor(Position::new(100, 10));
    time("type a character", 1_000, || buffer.insert("x"));
    time("enter near the top", 200, || buffer.newline());
    time("backspace joining lines", 200, || {
        buffer.move_cursor(Motion::LineStart, false);
        buffer.set_cursor(Position::new(buffer.cursor().line, 0));
        buffer.delete(Motion::Left);
    });
    time("undo", 200, || buffer.undo());
    buffer.set_cursor(Position::new(49_999, 3));
    time("selection to UTF-16 and back, last line", 200, || {
        let (range, _) = buffer.selection_utf16();
        buffer.utf16_to_position(range.start)
    });
    // Same length, last line: the whole text has to be compared.
    let mut near = TextBuffer::new(&source);
    near.set_selection(Position::new(49_999, 4), Position::new(49_999, 5));
    near.insert("L");
    assert!(near.is_dirty());
    time("dirty check, worst case", 200, || near.is_dirty());
    buffer.select_all();
    time("comment every line", 4, || {
        buffer.toggle_line_comment("//");
    });

    let diff: String = std::iter::once("@@ -1,50000 +1,50000 @@\n".to_string())
        .chain((0..50_000).map(|n| format!("-    let old_{n} = compute({n});\n")))
        .chain((0..50_000).map(|n| format!("+    let new_{n} = compute({n}, 2);\n")))
        .collect();
    println!("diff replacing 50,000 lines");
    time("parse and pair", 9, || SplitDiff::parse(diff.clone()));
    let split = SplitDiff::parse(diff);
    time("word diffs for 60 rows", 100, || split.word_diffs(500..560));
}
