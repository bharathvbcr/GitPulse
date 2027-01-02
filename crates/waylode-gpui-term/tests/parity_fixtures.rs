// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Runs the shared Stage 1 cross-engine parity fixture corpus against
//! `crates/waylode-gpui-term` (`TerminalPaneState`), asserting zero divergences
//! against the exact same JSON fixtures executed in `@xterm/xterm`.

use serde::Deserialize;
use waylode_gpui_term::terminal::{
    normalize_selected_text, scrollback_for_session, SelectToCopyController, TerminalPaneState,
    SEARCH_QUERY_LIMIT,
};

#[derive(Deserialize)]
struct FixtureCorpus {
    scrollback_policy: Vec<ScrollbackPolicyCase>,
    scrollback_bottom_pin: BottomPinCase,
    scrollback_bottom_pin_saturated: BottomPinCase,
    selection_normalization: Vec<SelectionNormCase>,
    drag_coalesced_copy: DragCoalescedCase,
    search: Vec<SearchCase>,
    unicode11: Vec<Unicode11Case>,
    graphemes_mode_2027: Vec<GraphemeMode2027Case>,
}

#[derive(Deserialize)]
struct ScrollbackPolicyCase {
    name: String,
    is_agent: bool,
    configured: Option<usize>,
    expected: usize,
}

#[derive(Deserialize)]
struct BottomPinCase {
    cols: usize,
    rows: usize,
    scrollback: usize,
    initial_lines: usize,
    scroll_up_rows: isize,
    streaming_lines: usize,
}

#[derive(Deserialize)]
struct SelectionNormCase {
    name: String,
    raw: String,
    expected: String,
}

#[derive(Deserialize)]
struct DragCoalescedCase {
    drag_steps: Vec<String>,
    expected_after_drag: Vec<String>,
    immediate_select: String,
    expected_after_immediate: Vec<String>,
    whitespace_only: String,
    expected_after_whitespace: Vec<String>,
}

#[derive(Deserialize)]
struct SearchCase {
    name: String,
    cols: usize,
    rows: usize,
    scrollback: usize,
    stream: Option<String>,
    repeat_line: Option<String>,
    repeat_line_count: Option<usize>,
    query: Option<String>,
    query_repeat_char: Option<String>,
    query_repeat_count: Option<usize>,
    expected_effective_query_len: Option<usize>,
    case_sensitive: bool,
    expected_count: usize,
    expected_truncated: bool,
}

#[derive(Deserialize)]
struct Unicode11Case {
    name: String,
    stream: String,
    expected_cursor_x: Option<usize>,
    expected_widths: Option<Vec<u8>>,
    expected_last_width: Option<u8>,
    check_cursor_equals_widths_len: Option<bool>,
}

#[derive(Deserialize)]
struct GraphemeMode2027Case {
    name: String,
    stream: String,
    expected_cursor_x: Option<usize>,
    expected_widths: Option<Vec<u8>>,
    expected_replies: Option<Vec<String>>,
}

fn load_corpus() -> FixtureCorpus {
    let raw = include_str!("../fixtures/stage1-parity-fixtures.json");
    serde_json::from_str(raw).expect("valid stage1-parity-fixtures.json")
}

#[test]
fn parity_scrollback_policy_and_bottom_pin() {
    let corpus = load_corpus();
    for case in &corpus.scrollback_policy {
        let actual = scrollback_for_session(case.is_agent, case.configured);
        assert_eq!(actual, case.expected, "scrollback_policy: {}", case.name);
    }

    let bp = &corpus.scrollback_bottom_pin;
    let mut pane = TerminalPaneState::new(bp.rows, bp.cols, false, Some(bp.scrollback));
    for i in 0..bp.initial_lines {
        pane.feed(format!("row-{i:03}\r\n").as_bytes());
    }
    assert!(!pane.is_scrolled_back());

    pane.scroll_lines(bp.scroll_up_rows);
    assert!(pane.is_scrolled_back());
    let anchored_top = pane.visible_lines()[0].clone();

    for i in bp.initial_lines..(bp.initial_lines + bp.streaming_lines) {
        pane.feed(format!("row-{i:03}\r\n").as_bytes());
    }
    assert!(pane.is_scrolled_back());
    assert_eq!(pane.visible_lines()[0], anchored_top);

    pane.scroll_to_bottom();
    assert!(!pane.is_scrolled_back());
}

#[test]
fn parity_scrollback_bottom_pin_saturated() {
    let corpus = load_corpus();
    let bp = &corpus.scrollback_bottom_pin_saturated;

    for use_replay in [false, true] {
        let mut pane = TerminalPaneState::new(bp.rows, bp.cols, false, Some(bp.scrollback));
        for i in 0..bp.initial_lines {
            let line = format!("row-{i:03}\r\n");
            if use_replay {
                pane.feed_replay(line.as_bytes());
            } else {
                pane.feed(line.as_bytes());
            }
        }
        assert_eq!(pane.history_size(), bp.scrollback);
        assert!(!pane.is_scrolled_back());

        pane.scroll_lines(bp.scroll_up_rows);
        assert!(pane.is_scrolled_back());
        let anchored_top = pane.visible_lines()[0].clone();

        for i in bp.initial_lines..(bp.initial_lines + bp.streaming_lines) {
            let line = format!("row-{i:03}\r\n");
            if use_replay {
                pane.feed_replay(line.as_bytes());
            } else {
                pane.feed(line.as_bytes());
            }
        }
        assert!(pane.is_scrolled_back());
        assert_eq!(
            pane.visible_lines()[0],
            anchored_top,
            "saturated bottom-pin drifted (use_replay={use_replay})"
        );

        pane.scroll_to_bottom();
        assert!(!pane.is_scrolled_back());
    }
}

#[test]
fn parity_selection_normalization_and_drag_coalesced_copy() {
    let corpus = load_corpus();
    for case in &corpus.selection_normalization {
        assert_eq!(
            normalize_selected_text(&case.raw),
            case.expected,
            "selection_normalization: {}",
            case.name
        );
    }

    let dc = &corpus.drag_coalesced_copy;
    let mut ctrl = SelectToCopyController::new(true);
    ctrl.on_pointer_down(0);
    for step in &dc.drag_steps {
        assert!(ctrl.on_selection_change(Some(step)).is_none());
    }
    let last = dc.drag_steps.last().map(String::as_str);
    let _ = ctrl.on_pointer_up(last);
    assert_eq!(ctrl.copied_history(), dc.expected_after_drag.as_slice());

    let _ = ctrl.on_selection_change(Some(&dc.immediate_select));
    assert_eq!(
        ctrl.copied_history(),
        dc.expected_after_immediate.as_slice()
    );

    let _ = ctrl.on_selection_change(Some(&dc.whitespace_only));
    assert_eq!(
        ctrl.copied_history(),
        dc.expected_after_whitespace.as_slice()
    );
}

#[test]
fn parity_search_soft_wrap_case_and_caps() {
    let corpus = load_corpus();
    for case in &corpus.search {
        let mut pane = TerminalPaneState::new(case.rows, case.cols, false, Some(case.scrollback));
        if let Some(stream) = &case.stream {
            pane.feed(stream.as_bytes());
        }
        if let (Some(line), Some(count)) = (&case.repeat_line, case.repeat_line_count) {
            for _ in 0..count {
                pane.feed(line.as_bytes());
            }
        }

        let query = if let Some(q) = &case.query {
            q.clone()
        } else {
            case.query_repeat_char
                .as_deref()
                .unwrap_or("x")
                .repeat(case.query_repeat_count.unwrap_or(0))
        };

        pane.find_bar.open();
        pane.find_bar.set_query(&query);
        if let Some(expected_len) = case.expected_effective_query_len {
            assert_eq!(
                pane.find_bar.query.chars().count(),
                expected_len,
                "query cap: {}",
                case.name
            );
            assert!(pane.find_bar.query.chars().count() <= SEARCH_QUERY_LIMIT);
        }
        pane.find_bar.set_case_sensitive(case.case_sensitive);
        let found = pane.run_search();
        assert_eq!(found, case.expected_count, "search count: {}", case.name);
        assert_eq!(
            pane.find_bar.truncated, case.expected_truncated,
            "search truncated: {}",
            case.name
        );

        if found > 0 {
            let first = pane.find_bar.active_index;
            assert_eq!(first, Some(0));
            let _ = pane.find_bar.find_next();
            let _ = pane.find_bar.find_previous();
            assert_eq!(pane.find_bar.active_index, Some(0));
        }
    }
}

#[test]
fn parity_unicode11_wide_and_combining() {
    let corpus = load_corpus();
    for case in &corpus.unicode11 {
        let mut pane = TerminalPaneState::new(4, 40, false, Some(200));
        pane.feed(case.stream.as_bytes());
        let (cursor_x, widths) = pane.row_widths_up_to_cursor(0);
        if let Some(expected_x) = case.expected_cursor_x {
            assert_eq!(cursor_x, expected_x, "unicode11 cursor_x: {}", case.name);
        }
        if let Some(expected_w) = &case.expected_widths {
            assert_eq!(&widths, expected_w, "unicode11 widths: {}", case.name);
        }
        if let Some(last_w) = case.expected_last_width {
            assert_eq!(
                widths.last().copied(),
                Some(last_w),
                "unicode11 last_width: {}",
                case.name
            );
        }
        if case.check_cursor_equals_widths_len.unwrap_or(false) {
            assert_eq!(
                cursor_x,
                widths.len(),
                "unicode11 cursor==len: {}",
                case.name
            );
        }
    }
}

#[test]
fn parity_graphemes_and_mode_2027() {
    let corpus = load_corpus();
    for case in &corpus.graphemes_mode_2027 {
        let mut pane = TerminalPaneState::new(4, 40, false, Some(200));
        let replies = pane.feed(case.stream.as_bytes());
        let (cursor_x, widths) = pane.row_widths_up_to_cursor(0);
        if let Some(expected_x) = case.expected_cursor_x {
            assert_eq!(
                cursor_x, expected_x,
                "graphemes_mode_2027 cursor_x: {}",
                case.name
            );
        }
        if let Some(expected_w) = &case.expected_widths {
            assert_eq!(
                &widths, expected_w,
                "graphemes_mode_2027 widths: {}",
                case.name
            );
        }
        if let Some(expected_replies) = &case.expected_replies {
            let actual_replies: Vec<String> = replies
                .into_iter()
                .map(|r| String::from_utf8(r).expect("valid UTF-8 reply"))
                .collect();
            assert_eq!(
                &actual_replies, expected_replies,
                "graphemes_mode_2027 replies: {}",
                case.name
            );
        }
    }
}
