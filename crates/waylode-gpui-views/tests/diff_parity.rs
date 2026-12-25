// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Runs the corpus `src/lib/diff/diffParityFixtures.test.ts` writes, so the
//! native diff engine and the TypeScript one give the same answers.

/// The test home, set up before `main`: the crate can link the app library,
/// whose stores would otherwise be the real profile.
#[path = "../../../src-tauri/src/test_support/env.rs"]
mod hermetic_env;

use std::sync::Arc;

use serde_json::{json, Value};
use waylode_gpui_views::diff::minimap::build_ticks;
use waylode_gpui_views::diff::outline::DiffOutline;
use waylode_gpui_views::diff::parse::{LineKind, ParsedDiff};
use waylode_gpui_views::diff::presentation::Presentation;
use waylode_gpui_views::diff::row_model::{
    line_tones, next_change_row, split_tones, SplitModel, SplitRow, Step, Tone,
};
use waylode_gpui_views::diff::word_diff::{SegmentKind, WordDiffs};

fn kind_name(kind: LineKind) -> &'static str {
    match kind {
        LineKind::Add => "add",
        LineKind::Del => "del",
        LineKind::Context => "ctx",
        LineKind::Header => "hdr",
        LineKind::Meta => "meta",
        LineKind::Binary => "binary",
    }
}

fn lines(diff: &ParsedDiff) -> Value {
    // Bottom up, so each block is first entered from its additions, as it is
    // after a jump to the end.
    let mut words = WordDiffs::default();
    for i in (0..diff.lines.len()).rev() {
        words.annotate_around(diff, i);
    }
    let rows = diff.lines.iter().enumerate().map(|(i, line)| {
        let segments = words.get(i).map(|segments| {
            let body = diff.body(i);
            segments
                .iter()
                .filter(|s| !s.range.is_empty())
                .map(|s| json!([s.kind == SegmentKind::Equal, &body[s.range.clone()]]))
                .collect::<Vec<_>>()
        });
        json!([
            kind_name(line.kind),
            diff.content(i),
            line.old_no,
            line.new_no,
            line.no_newline,
            segments
        ])
    });
    rows.collect()
}

fn walk(tones: &[Tone], step: Step) -> Vec<usize> {
    let start = match step {
        Step::Forward => None,
        Step::Back => Some(tones.len()),
    };
    std::iter::successors(next_change_row(tones, start, step), |at| {
        next_change_row(tones, Some(*at), step)
    })
    .collect()
}

fn outline_json(outline: &DiffOutline) -> Value {
    let files: Vec<Value> = outline
        .files
        .iter()
        .map(|f| {
            let hunks: Vec<Value> = f
                .hunks
                .iter()
                .map(|h| {
                    json!({
                        "index": h.index, "header": h.header, "heading": h.heading,
                        "additions": h.additions, "deletions": h.deletions,
                    })
                })
                .collect();
            json!({
                "index": f.index, "end": f.end, "path": f.path, "oldPath": f.old_path,
                "additions": f.additions, "deletions": f.deletions, "binary": f.binary,
                "created": f.created, "deleted": f.deleted, "hunks": hunks,
            })
        })
        .collect();
    json!({
        "files": files, "additions": outline.additions, "deletions": outline.deletions,
        "headerless": outline.headerless,
    })
}

/// An equal pair of empty lines is `[["Equal", ""]]` in TypeScript and one
/// empty range here; neither draws anything, so both compare as no segments.
fn without_empty_segments(mut lines: Value) -> Value {
    for line in lines.as_array_mut().into_iter().flatten() {
        if let Some(segments) = line[5].as_array_mut() {
            segments.retain(|s| s[1] != "");
        }
    }
    lines
}

#[test]
fn the_native_engine_answers_like_the_typescript() {
    let corpus: Value =
        serde_json::from_str(include_str!("../fixtures/diff-parity-fixtures.json")).expect("json");
    let script = Presentation::load().expect("script");
    let tick_counts = corpus["ticks"].as_array().expect("ticks");
    let fallback = corpus["fallback"].as_str().expect("fallback");

    for (key, is_merge) in [("commit", false), ("merge", true)] {
        let copy = script.empty_copy(is_merge).expect("copy");
        let copy = json!({ "title": copy.title, "hint": copy.hint });
        assert_eq!(copy, corpus["emptyCopy"][key]);
    }

    let cases = corpus["cases"].as_array().expect("cases");
    assert!(cases.len() > 100);
    for case in cases {
        let name = &case["name"];
        let expected = &case["expected"];
        let input = case["input"].as_str().expect("input");
        let diff = ParsedDiff::parse(Arc::from(input));
        let split = SplitModel::build(&diff);
        let outline = DiffOutline::build(&diff);
        let tones = line_tones(&diff);
        let split_tones = split_tones(&diff, &split);
        let codes = |tones: &[Tone]| -> Value { tones.iter().map(|t| *t as u8).collect() };
        let index = |side: Option<usize>| side.map_or(-1, |i| i as i64);

        let rows: Value = split
            .rows
            .iter()
            .map(|row| match *row {
                SplitRow::Span(i) => json!([i]),
                SplitRow::Code { left, right } => json!([index(left), index(right)]),
            })
            .collect();
        let row_to_line: Value = (0..split.rows.len())
            .map(|r| split.line_for_row(r))
            .collect();
        let sections: Vec<Option<usize>> = (0..diff.lines.len())
            .map(|i| outline.section_at(i))
            .collect();
        let statuses: Vec<String> = outline
            .files
            .iter()
            .map(|f| script.section_status(f).expect("status"))
            .collect();

        let check = |what: &str, actual: Value| {
            assert_eq!(actual, expected[what], "{what} of case {name}: {input:?}");
        };
        assert_eq!(
            lines(&diff),
            without_empty_segments(expected["lines"].clone()),
            "lines of case {name}: {input:?}"
        );
        check("split", rows);
        check("lineToRow", json!(split.line_to_row));
        check("rowToLine", row_to_line);
        check("tones", codes(&tones));
        check("splitTones", codes(&split_tones));
        check("changesForward", json!(walk(&tones, Step::Forward)));
        check("changesBack", json!(walk(&tones, Step::Back)));
        check("outline", outline_json(&outline));
        check("sectionOfLine", json!(sections));
        check("statuses", json!(statuses));
        let title = script.title(&outline, fallback).expect("title");
        check("title", json!(title));
        let churn = script
            .churn(outline.additions, outline.deletions)
            .expect("churn");
        check("churn", json!(churn));

        for (max, expected) in tick_counts
            .iter()
            .zip(expected["ticks"].as_array().expect("ticks"))
        {
            let ticks = build_ticks(&split_tones, max.as_u64().expect("count") as usize);
            let expected = expected.as_array().expect("ticks");
            assert_eq!(ticks.len(), expected.len(), "ticks of {name}");
            for (tick, expected) in ticks.iter().zip(expected) {
                let near = |a: f64, b: &Value| (a - b.as_f64().expect("number")).abs() < 1e-9;
                assert!(near(tick.top_pct, &expected[0]), "tick top of {name}");
                assert!(near(tick.height_pct, &expected[1]), "tick height of {name}");
                assert_eq!(json!(tick.tone as u8), expected[2], "tick tone of {name}");
            }
        }
    }
}
