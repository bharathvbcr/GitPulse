// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};

use super::*;

async fn open(raw: &str, cx: &mut TestAppContext) -> (Entity<DiffView>, VisualTestContext) {
    let input = DiffInput {
        text: Arc::from(raw),
        fallback_title: "worktree".into(),
        ..DiffInput::default()
    };
    cx.update(bind_keys);
    let window = cx
        .update(|cx| {
            cx.open_window(Default::default(), |_, cx| {
                cx.new(|cx| {
                    let mut view = DiffView::new(DiffStyle::load().expect("script"), cx);
                    view.set_diff(input, cx);
                    view
                })
            })
        })
        .await
        .expect("open window");
    let mut vcx = VisualTestContext::from_window(window.into(), cx);
    vcx.simulate_resize(size(px(800.0), px(400.0)));
    let view = window.root(&mut vcx).expect("root");
    let focus = view.read_with(&vcx, |v, _| v.focus_handle.clone());
    vcx.update(|window, cx| window.focus(&focus, cx));
    vcx.run_until_parked();
    (view, vcx)
}

/// `files` files, each 100 context lines, two replaced lines, 100 more.
fn tall_diff(files: usize) -> String {
    let mut raw = String::new();
    for f in 0..files {
        raw.push_str(&format!(
            "diff --git a/f{f}.rs b/f{f}.rs\n--- a/f{f}.rs\n+++ b/f{f}.rs\n@@ -1,202 +1,202 @@\n"
        ));
        raw.push_str(&" same\n".repeat(100));
        raw.push_str("-let a = old;\n-let b = old;\n+let a = new;\n+let b = new;\n");
        raw.push_str(&" same\n".repeat(100));
    }
    raw
}

/// Rows in one file of [`tall_diff`].
const FILE_ROWS: usize = 208;
/// The first changed row in each file.
const CHANGE: usize = 104;

fn cursor(view: &Entity<DiffView>, cx: &VisualTestContext) -> Option<usize> {
    view.read_with(cx, |v, _| v.cursor())
}

#[gpui::test]
async fn keys_step_between_changes_and_files(cx: &mut TestAppContext) {
    let (view, mut cx) = open(&tall_diff(3), cx).await;
    cx.simulate_keystrokes("n");
    assert_eq!(cursor(&view, &cx), Some(CHANGE));
    cx.simulate_keystrokes("n n");
    assert_eq!(cursor(&view, &cx), Some(2 * FILE_ROWS + CHANGE));
    // No wrapping past the last change.
    cx.simulate_keystrokes("n");
    assert_eq!(cursor(&view, &cx), Some(2 * FILE_ROWS + CHANGE));
    cx.simulate_keystrokes("p");
    assert_eq!(cursor(&view, &cx), Some(FILE_ROWS + CHANGE));
    cx.simulate_keystrokes("[");
    assert_eq!(cursor(&view, &cx), Some(FILE_ROWS));
    cx.simulate_keystrokes("]");
    assert_eq!(cursor(&view, &cx), Some(2 * FILE_ROWS));
}

#[gpui::test]
async fn stepping_after_scrolling_starts_from_what_is_on_screen(cx: &mut TestAppContext) {
    let (view, mut cx) = open(&tall_diff(3), cx).await;
    cx.simulate_keystrokes("n");
    cx.simulate_keystrokes("end");
    cx.simulate_keystrokes("p");
    assert_eq!(cursor(&view, &cx), Some(2 * FILE_ROWS + CHANGE));
}

#[gpui::test]
async fn paging_moves_and_stops_at_both_ends(cx: &mut TestAppContext) {
    let (view, mut cx) = open(&tall_diff(1), cx).await;
    let top = |cx: &VisualTestContext| view.read_with(cx, |v, _| v.viewport().0);
    cx.simulate_keystrokes("up");
    assert_eq!(top(&cx), 0);
    cx.simulate_keystrokes("down down");
    assert_eq!(top(&cx), 2);
    cx.simulate_keystrokes("pagedown");
    let paged = top(&cx);
    assert!(paged > 10, "{paged}");
    cx.simulate_keystrokes("end pagedown");
    let end = top(&cx);
    let height = view.read_with(&cx, |v, _| v.viewport().1);
    assert!(end + height >= FILE_ROWS - 1 && end < FILE_ROWS, "{end}");
    cx.simulate_keystrokes("home");
    assert_eq!(top(&cx), 0);
}

#[gpui::test]
async fn switching_layout_keeps_the_place(cx: &mut TestAppContext) {
    let (view, mut cx) = open(&tall_diff(3), cx).await;
    cx.simulate_keystrokes("n n s");
    view.read_with(&cx, |v, _| {
        assert_eq!(v.layout(), Layout::Split);
        // Two replaced lines share two split rows, so one file is two shorter.
        assert_eq!(v.row_count(), 3 * (FILE_ROWS - 2));
        assert_eq!(v.cursor(), Some(FILE_ROWS - 2 + CHANGE));
    });
    cx.simulate_keystrokes("s");
    assert_eq!(cursor(&view, &cx), Some(FILE_ROWS + CHANGE));
}

#[gpui::test]
async fn rows_fill_the_list_and_split_halves_are_equal(cx: &mut TestAppContext) {
    // The first line is far shorter than half the window, the second longer.
    let long = "x".repeat(400);
    let raw = format!("@@ -1,2 +1,2 @@\n-a\n+b\n-{long}\n+{long}y\n");
    let (_, mut cx) = open(&raw, cx).await;
    let list = 800.0 - 12.0;
    let row = cx.debug_bounds("diff-row-1").expect("unified row");
    assert!(f32::from(row.size.width) >= list, "{row:?}");
    let cell = cx.debug_bounds("diff-row-1-left").expect("unified cell");
    assert!(f32::from(cell.size.width) >= list - 2.0, "{cell:?}");

    cx.simulate_keystrokes("s");
    for (left, right) in [
        ("diff-row-1-left", "diff-row-1-right"),
        ("diff-row-2-left", "diff-row-2-right"),
    ] {
        let left = cx.debug_bounds(left).expect("left half");
        let right = cx.debug_bounds(right).expect("right half");
        assert!((f32::from(left.size.width - right.size.width)).abs() < 1.0);
        assert!(
            (f32::from(right.origin.x) - list / 2.0).abs() < 3.0,
            "{right:?}"
        );
    }
}

/// How far the unified list can scroll sideways, and the widest cell's reach.
fn sideways(view: &Entity<DiffView>, cx: &VisualTestContext) -> f32 {
    view.read_with(cx, |v, _| {
        f32::from(v.scroll.0.borrow().base_handle.max_offset().x)
    })
}

#[gpui::test]
async fn sideways_scrolling_is_measured_on_the_widest_drawn_row(cx: &mut TestAppContext) {
    let code = "x".repeat(200);
    let alone = {
        let (view, cx) = open(&format!("@@ -1 +1 @@\n+{code}\n"), cx).await;
        sideways(&view, &cx)
    };
    assert!(alone > 0.0);
    // Each of these has more bytes than the code line but draws narrower.
    let path = "d/".repeat(60);
    let accents = "é".repeat(150);
    for raw in [
        format!("diff --git a/{path}f b/{path}f\n@@ -1 +1 @@\n+{code}\n"),
        format!("@@ -1 +1,2 @@\n+{accents}\n+{code}\n"),
    ] {
        let (view, cx) = open(&raw, cx).await;
        assert_eq!(sideways(&view, &cx), alone);
    }
    assert_eq!(columns("\t\tab"), 10);
    assert_eq!(columns("日本"), 4);
}

#[gpui::test]
async fn next_change_stops_at_a_change_on_the_last_row(cx: &mut TestAppContext) {
    let raw = format!(
        "@@ -1,60 +1,60 @@\n{}-mid\n+mid2\n{}-end\n\\ No newline at end of file\n+end\n",
        " same\n".repeat(50),
        " same\n".repeat(8)
    );
    let (view, mut cx) = open(&raw, cx).await;
    let last = view.read_with(&cx, |v, _| v.row_count() - 1);
    for _ in 0..6 {
        cx.simulate_keystrokes("n");
    }
    assert_eq!(cursor(&view, &cx), Some(last));
    cx.simulate_keystrokes("p");
    assert_eq!(cursor(&view, &cx), Some(last - 2));
}

#[gpui::test]
async fn a_minimap_click_goes_to_that_part_of_the_diff(cx: &mut TestAppContext) {
    let (view, mut cx) = open(&tall_diff(3), cx).await;
    let strip = cx.debug_bounds("diff-minimap").expect("minimap");
    let at = point(strip.center().x, strip.origin.y + strip.size.height * 0.5);
    cx.simulate_click(at, Modifiers::default());
    let row = cursor(&view, &cx).expect("cursor");
    assert!(row.abs_diff(3 * FILE_ROWS / 2) <= 2, "{row}");
}

#[gpui::test]
async fn only_rows_near_the_screen_are_word_diffed(cx: &mut TestAppContext) {
    let raw = format!(
        "@@ -1,5000 +1,5000 @@\n{}{}",
        "-old line\n".repeat(5_000),
        "+new line\n".repeat(5_000)
    );
    let (view, cx) = open(&raw, cx).await;
    view.read_with(&cx, |v, _| {
        assert!(v.words.get(1).is_some());
        assert!(v.words.get(1_000).is_none());
    });
}

#[gpui::test]
async fn the_same_diff_again_keeps_the_place_and_a_new_one_resets(cx: &mut TestAppContext) {
    let raw = tall_diff(2);
    let (view, mut cx) = open(&raw, cx).await;
    cx.simulate_keystrokes("n");
    let mut input = view.read_with(&cx, |v, _| v.input.clone());
    input.text = Arc::from(raw.as_str());
    input.truncated = true;
    view.update(&mut cx, |v, cx| v.set_diff(input.clone(), cx));
    view.read_with(&cx, |v, _| {
        assert_eq!(v.cursor(), Some(CHANGE));
        assert!(v.notice().is_some_and(|n| n.contains("Partial")));
    });
    input.text = Arc::from(tall_diff(1));
    view.update(&mut cx, |v, cx| v.set_diff(input, cx));
    assert_eq!(cursor(&view, &cx), None);
}

#[gpui::test]
async fn a_diff_past_the_cap_says_so_even_after_a_refresh(cx: &mut TestAppContext) {
    let raw = format!("@@ -1 +1 @@\n{}", " x\n".repeat(MAX_RENDER_LINES));
    let (view, mut cx) = open(&raw, cx).await;
    let says_cut = |v: &DiffView, _: &App| {
        assert_eq!(v.row_count(), MAX_RENDER_LINES);
        assert!(v.notice().is_some_and(|n| n.contains("300,000")));
    };
    view.read_with(&cx, says_cut);
    let mut input = view.read_with(&cx, |v, _| v.input.clone());
    input.fallback_title = "renamed".into();
    view.update(&mut cx, |v, cx| v.set_diff(input, cx));
    view.read_with(&cx, says_cut);
}

#[gpui::test]
async fn the_header_names_the_diff_and_empty_input_is_quiet(cx: &mut TestAppContext) {
    let (view, mut cx) = open(&tall_diff(1), cx).await;
    view.read_with(&cx, |v, _| assert_eq!(v.title(), "f0.rs"));
    cx.simulate_keystrokes("s");
    view.update(&mut cx, |v, cx| v.set_diff(DiffInput::default(), cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("n p [ ] s end home pagedown");
    view.read_with(&cx, |v, _| {
        assert_eq!(v.row_count(), 0);
        assert_eq!(v.cursor(), None);
    });
}

#[gpui::test]
async fn rows_read_out_their_kind(cx: &mut TestAppContext) {
    let (view, mut cx) = open(&tall_diff(1), cx).await;
    let label = |v: &DiffView, row: usize| v.row_label(row, v.rows().tones[row]);
    view.read_with(&cx, |v, _| {
        assert_eq!(label(v, 0), "File: M f0.rs");
        assert_eq!(label(v, 1), "--- a/f0.rs");
        assert_eq!(label(v, CHANGE), "Removed: let a = old;");
        assert_eq!(label(v, CHANGE - 1), "same");
    });
    cx.simulate_keystrokes("s");
    view.read_with(&cx, |v, _| {
        assert_eq!(label(v, CHANGE), "Changed: let a = old; → let a = new;");
    });
}

#[test]
fn changed_words_line_up_after_tabs_are_expanded() {
    let (_, new) = super::super::word_diff::compute_word_diff("\ta é old", "\ta é new");
    let (text, changed) = display_text("\ta é new\r", Some(&new));
    assert_eq!(text, "    a é new");
    let words: Vec<&str> = changed.into_iter().map(|r| &text[r]).collect();
    assert_eq!(words, ["new"]);
}

#[test]
fn a_very_long_line_is_cut_on_a_character() {
    let (text, changed) = display_text(&"é".repeat(MAX_SHAPED_BYTES), None);
    assert!(text.len() <= MAX_SHAPED_BYTES + 4 && text.ends_with('…'));
    assert!(changed.is_empty());
}
