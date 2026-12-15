//! Integrated fixture-driven parity test harness for `waylode-gpui-term`.
//!
//! Reads the shared JSON fixtures from `crates/waylode-gpui-term/fixtures/`
//! that are simultaneously verified against `@xterm/xterm` in
//! `src/lib/terminal/gpuiParityFixtures.test.ts`.

use serde::Deserialize;
use std::path::PathBuf;
use waylode_gpui_term::scroll_feel::{
    is_wheel_notch, should_leave_bottom, terminal_scrollback_for, WheelEventInput,
};
use waylode_gpui_term::search::{
    terminal_search_summary, SearchState, SEARCH_HIGHLIGHT_LIMIT, SEARCH_QUERY_LIMIT,
};
use waylode_gpui_term::selection::{normalize_selected_text, SelectToCopyController};
use waylode_gpui_term::state::TerminalState;

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(name)
}

fn load_fixture<T: for<'de> Deserialize<'de>>(name: &str) -> T {
    let path = fixture_path(name);
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScrollbackFixture {
    policy_cases: Vec<PolicyCase>,
    wheel_notch_cases: Vec<WheelNotchCase>,
    bottom_pin_cases: Vec<BottomPinCase>,
    streaming_anchor: StreamingAnchorCase,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PolicyCase {
    name: String,
    launcher: String,
    has_task_run_id: bool,
    shell_setting: Option<f64>,
    agent_setting: Option<f64>,
    expected: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WheelNotchCase {
    name: String,
    event: WheelEventInput,
    expected_notch: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BottomPinCase {
    name: String,
    delta_y: f64,
    alternate_screen: bool,
    mouse_tracking: bool,
    history_rows: usize,
    display_offset: usize,
    expected_leave: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StreamingAnchorCase {
    rows: usize,
    cols: usize,
    scrollback: usize,
    initial_lines: usize,
    scroll_up_rows: usize,
    streamed_lines: usize,
}

#[test]
fn scrollback_and_bottom_pin_parity() {
    let fixture: ScrollbackFixture = load_fixture("scrollback.json");

    for case in fixture.policy_cases {
        let actual = terminal_scrollback_for(
            &case.launcher,
            case.has_task_run_id,
            case.shell_setting,
            case.agent_setting,
        );
        assert_eq!(actual, case.expected, "policy case: {}", case.name);
    }

    for case in fixture.wheel_notch_cases {
        assert_eq!(
            is_wheel_notch(&case.event),
            case.expected_notch,
            "wheel notch case: {}",
            case.name
        );
    }

    for case in fixture.bottom_pin_cases {
        let actual = should_leave_bottom(
            case.delta_y,
            case.alternate_screen,
            case.mouse_tracking,
            case.history_rows,
            case.display_offset,
        );
        assert_eq!(
            actual, case.expected_leave,
            "bottom-pin case: {}",
            case.name
        );
    }

    // Streaming anchor parity: once scrolled back, incoming lines must NOT snap viewport to bottom.
    let anchor = fixture.streaming_anchor;
    let mut state = TerminalState::new(anchor.rows, anchor.cols, anchor.scrollback);
    for i in 0..anchor.initial_lines {
        state.feed(format!("line-{i:03}\r\n").as_bytes());
    }
    assert!(!state.is_scrolled_back());
    assert!(state.history_size() >= anchor.scroll_up_rows);

    state.scroll_lines(-(anchor.scroll_up_rows as isize));
    assert!(state.is_scrolled_back());
    let viewport_before = state.viewport_y();
    let base_before = state.base_y();

    for i in 0..anchor.streamed_lines {
        state.feed(format!("stream-{i:03}\r\n").as_bytes());
    }
    assert!(state.is_scrolled_back());
    assert_eq!(
        state.viewport_y(),
        viewport_before,
        "viewportY must stay anchored while streaming"
    );
    assert_eq!(state.base_y(), base_before + anchor.streamed_lines);
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SelectionFixture {
    normalization_cases: Vec<NormalizationCase>,
    drag_coalescing_steps: Vec<DragStep>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NormalizationCase {
    name: String,
    raw: String,
    expected: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DragStep {
    action: String,
    #[serde(default)]
    button: u8,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    expected_copy: Option<String>,
}

#[test]
fn selection_and_drag_coalesced_copy_parity() {
    let fixture: SelectionFixture = load_fixture("selection.json");

    for case in fixture.normalization_cases {
        assert_eq!(
            normalize_selected_text(&case.raw),
            case.expected,
            "normalization case: {}",
            case.name
        );
    }

    let mut ctrl = SelectToCopyController::new(true);
    for (idx, step) in fixture.drag_coalescing_steps.iter().enumerate() {
        let copied = match step.action.as_str() {
            "pointerDown" => {
                ctrl.on_pointer_down(step.button);
                None
            }
            "selectionChange" => ctrl.on_selection_change(step.text.as_deref()),
            "pointerUp" => ctrl.on_pointer_up(step.text.as_deref()),
            other => panic!("unexpected action {other}"),
        };
        assert_eq!(
            copied, step.expected_copy,
            "drag step {idx} ({})",
            step.action
        );
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchFixture {
    query_limit: usize,
    highlight_limit: usize,
    summary_cases: Vec<SummaryCase>,
    search_scenario: SearchScenario,
    cap_scenario: CapScenario,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SummaryCase {
    index: isize,
    count: usize,
    expected: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchScenario {
    lines: Vec<String>,
    query: String,
    expected_insensitive_count: usize,
    expected_sensitive_count: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CapScenario {
    line_count: usize,
    line_text: String,
    query: String,
    expected_summary: String,
}

#[test]
fn search_parity() {
    let fixture: SearchFixture = load_fixture("search.json");
    assert_eq!(SEARCH_QUERY_LIMIT, fixture.query_limit);
    assert_eq!(SEARCH_HIGHLIGHT_LIMIT, fixture.highlight_limit);

    // Query cap enforcement.
    let overlong = "a".repeat(SEARCH_QUERY_LIMIT + 40);
    assert_eq!(
        SearchState::clamp_query(&overlong).chars().count(),
        SEARCH_QUERY_LIMIT
    );

    for case in fixture.summary_cases {
        assert_eq!(
            terminal_search_summary(case.index, case.count),
            case.expected
        );
    }

    // Case-insensitive vs case-sensitive match count on real TerminalState grid.
    let mut state = TerminalState::new(10, 60, 100);
    for line in &fixture.search_scenario.lines {
        state.feed(format!("{line}\r\n").as_bytes());
    }
    let insensitive = state.run_search(&fixture.search_scenario.query, false, 2);
    assert_eq!(
        insensitive.matches.len(),
        fixture.search_scenario.expected_insensitive_count
    );
    assert_eq!(insensitive.summary(), "1 of 4");

    let sensitive = state.run_search(&fixture.search_scenario.query, true, 2);
    assert_eq!(
        sensitive.matches.len(),
        fixture.search_scenario.expected_sensitive_count
    );
    assert_eq!(sensitive.summary(), "1 of 1");

    // 1000-match highlight cap.
    let cap_lines: Vec<String> = (0..fixture.cap_scenario.line_count)
        .map(|_| fixture.cap_scenario.line_text.clone())
        .collect();
    let mut capped = SearchState::default();
    capped.run(&cap_lines, &fixture.cap_scenario.query, false);
    assert!(capped.capped);
    assert_eq!(capped.matches.len(), SEARCH_HIGHLIGHT_LIMIT);
    assert_eq!(capped.summary(), fixture.cap_scenario.expected_summary);
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Unicode11Fixture {
    cols: usize,
    rows: usize,
    exact_cases: Vec<UnicodeExactCase>,
    vs16_case: Vs16Case,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UnicodeExactCase {
    name: String,
    text: String,
    expected_cursor_x: usize,
    expected_widths: Vec<u8>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Vs16Case {
    name: String,
    text: String,
    expected_last_width: u8,
}

#[test]
fn unicode11_cell_width_parity() {
    let fixture: Unicode11Fixture = load_fixture("unicode11.json");

    for case in fixture.exact_cases {
        let mut state = TerminalState::new(fixture.rows, fixture.cols, 100);
        state.feed(case.text.as_bytes());
        let snap = state.cell_widths_on_row(0);
        assert_eq!(
            snap.cursor_x, case.expected_cursor_x,
            "cursorX mismatch for {}: {:?}",
            case.name, snap
        );
        assert_eq!(
            snap.widths, case.expected_widths,
            "widths mismatch for {}: {:?}",
            case.name, snap
        );
    }

    let mut vs16 = TerminalState::new(fixture.rows, fixture.cols, 100);
    vs16.feed(fixture.vs16_case.text.as_bytes());
    let snap = vs16.cell_widths_on_row(0);
    assert_eq!(
        snap.widths.last().copied(),
        Some(fixture.vs16_case.expected_last_width),
        "VS16 trailing width mismatch for {}: {:?}",
        fixture.vs16_case.name,
        snap
    );
    assert_eq!(snap.cursor_x, snap.widths.len());
}
