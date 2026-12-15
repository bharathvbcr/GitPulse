//! Headless `#[gpui::test]` verification suite for Stage 1 IME & AccessKit parity.
//!
//! Runs against real `gpui = "=0.3.0"` `TestAppContext` / `VisualTestContext`
//! with `simulate_accessibility_activation()` and `Window::debug_a11y_tree_json()`.

use gpui::{EntityInputHandler, Focusable, TestAppContext, VisualTestContext};
use waylode_gpui_stage1::a11y_harness::inspect_debug_a11y_json;
use waylode_gpui_stage1::ime_harness::FindKeyAction;
use waylode_gpui_stage1::terminal_view::TerminalPaneView;

#[gpui::test]
fn entity_input_handler_cjk_composition_and_find_bar_ime_guards(cx: &mut TestAppContext) {
    let window = cx.add_window(|_window, cx| TerminalPaneView::new(24, 80, 1_000, cx));
    let view = window.root(cx).expect("root view");
    let mut vcx = VisualTestContext::from_window(window.into(), cx);

    // Feed terminal output including Japanese text and open find bar.
    vcx.update(|window, cx| {
        view.update(cx, |pane, cx| {
            pane.feed_pty_bytes("echo 日本語テスト\r\n日本語テスト\r\n".as_bytes(), cx);
            pane.set_find_open(true, cx);

            // Start Japanese IME composition in find bar.
            pane.replace_and_mark_text_in_range(None, "にほんご", None, window, cx);
            assert!(pane.is_ime_composing());
            assert_eq!(pane.marked_text_range(window, cx), Some(0..4));

            // Escape and Enter MUST be suppressed while composing (imeGuard.ts parity).
            assert_eq!(
                pane.handle_find_key("Escape", false, None, cx),
                FindKeyAction::SuppressedByIme
            );
            assert!(pane.is_find_open(), "Escape during IME must not close find");
            assert_eq!(
                pane.handle_find_key("Enter", false, None, cx),
                FindKeyAction::SuppressedByIme
            );

            // Commit Japanese conversion.
            pane.replace_text_in_range(None, "日本語", window, cx);
            assert!(!pane.is_ime_composing());
            assert_eq!(pane.find_query(), "日本語");

            // Now Enter runs find and Escape closes find.
            assert_eq!(
                pane.handle_find_key("Enter", false, None, cx),
                FindKeyAction::RunFind { reverse: false }
            );
            assert_eq!(pane.find_match_count(), 2);

            assert_eq!(
                pane.handle_find_key("Escape", false, None, cx),
                FindKeyAction::CloseFind
            );
            assert!(!pane.is_find_open());

            // With find closed, committed CJK text routes to PTY writes.
            pane.replace_and_mark_text_in_range(None, "かんじ", None, window, cx);
            assert!(pane.drain_pty_writes().is_empty());
            pane.replace_text_in_range(None, "漢字", window, cx);
            assert_eq!(pane.drain_pty_writes(), vec!["漢字".as_bytes().to_vec()]);
        });
    });
}

#[gpui::test]
fn a11y_subtree_builder_emits_terminal_lines_polite_status_and_records_gpui_274(
    cx: &mut TestAppContext,
) {
    let window = cx.add_window(|window, cx| {
        let pane = TerminalPaneView::new(24, 80, 1_000, cx);
        pane.focus_handle(cx).focus(window, cx);
        pane
    });
    let view = window.root(cx).expect("root view");

    let mut vcx = VisualTestContext::from_window(window.into(), cx);
    // Activate AccessKit in GPUI's headless test platform before drawing.
    vcx.simulate_accessibility_activation();
    vcx.update(|window, cx| {
        view.update(cx, |pane, cx| {
            pane.feed_pty_bytes(b"waylode-stage1-prompt$ ls\r\nREADME.md\r\n", cx);
            pane.set_find_open(true, cx);
            pane.replace_text_in_range(None, "README", window, cx);
        });
    });

    // Force a full frame draw so AccessKit TreeUpdate is finalized and captured.
    vcx.run_until_parked();
    vcx.update(|window, _cx| {
        window.refresh();
    });

    let a11y_json = vcx
        .update(|window, _cx| window.debug_a11y_tree_json())
        .expect("debug_a11y_tree_json should be populated after activation and draw");
    let inspection = inspect_debug_a11y_json(&a11y_json).expect("valid a11y json");

    assert!(
        inspection.total_nodes >= 25,
        "expected root, terminal, 24 synthetic lines, status, and find bar; got {} nodes in {a11y_json}",
        inspection.total_nodes
    );
    assert!(
        inspection.synthetic_node_count >= 25,
        "expected A11ySubtreeBuilder synthetic nodes; got {} in {a11y_json}",
        inspection.synthetic_node_count
    );
    assert!(
        inspection.has_status_announcer,
        "expected synthetic Role::Status announcer node in {a11y_json}"
    );
    assert!(
        inspection
            .values
            .iter()
            .any(|v| v.contains("waylode-stage1-prompt$ ls")),
        "expected terminal line text exposed via A11ySubtreeBuilder in {a11y_json}"
    );
    assert!(
        inspection
            .roles
            .iter()
            .any(|r| r.eq_ignore_ascii_case("Terminal")),
        "expected Role::Terminal in {a11y_json}"
    );
    // Empirical verification of gpui#274: GPUI 0.3.0's built-in Role::TextInput
    // div does NOT expose editable value or text_selection to AccessKit.
    assert!(
        !inspection.text_input_exposes_value && !inspection.text_input_exposes_selection,
        "gpui#274 check: if upstream now exposes value/text_selection on TextInput, update Stage 1 gate report!"
    );
}
