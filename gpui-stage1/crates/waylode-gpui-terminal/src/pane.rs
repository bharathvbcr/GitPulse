//! Stage 1 terminal pane built strictly on `waylode-gpui-facade` traits and
//! `waylode-vt::VtCore`.
//!
//! This module never imports `gpui` directly. All IME composition, find-bar
//! key guarding, focus/non-cached view policy enforcement, and accessibility
//! subtree registration go through `waylode_gpui_facade`.

use std::ops::Range;

use serde::{Deserialize, Serialize};
use waylode_gpui_facade::a11y::{
    A11yNodeSink, A11yNodeSpec, LivePoliteness, RecordingA11ySink, TerminalA11yRole,
    TerminalA11yTree,
};
use waylode_gpui_facade::focus::{TerminalFocusPolicy, ViewCachePolicy};
use waylode_gpui_facade::input::{
    CompositionPhase, CompositionTracker, FindBarAction, ImeKeyEvent, LogicalPoint, LogicalRect,
    TerminalTextInput, TextSelectionUtf16, guard_find_bar_key,
};
use waylode_gpui_facade::parity::{
    DefectProbeResult, DefectStatus, PlatformA11ySupport, UpstreamIssueId,
};
use waylode_vt::VtCore;

use crate::ptyd_client::{LoopbackPtydTransport, PtydTransport};

/// Stage 1 terminal pane state backed by `waylode_vt::VtCore` and a headless
/// `waylode-ptyd` transport.
pub struct Stage1TerminalPane<T: PtydTransport = LoopbackPtydTransport> {
    vt: VtCore,
    transport: T,
    focus_policy: TerminalFocusPolicy,
    composition: CompositionTracker,
    find_open: bool,
    find_query: String,
    find_selection_utf16: Range<usize>,
    status_announcement: String,
    viewport_bounds: LogicalRect,
}

impl<T: PtydTransport> Stage1TerminalPane<T> {
    /// Creates a Stage 1 terminal pane with an explicit uncached view policy
    /// (`gpui#200`) and a polite status live region.
    pub fn new(rows: usize, cols: usize, scrollback: usize, transport: T) -> Self {
        let mut focus_policy = TerminalFocusPolicy::uncached("stage1-terminal-pane");
        focus_policy.set_expected_focus("terminal-viewport");
        Self {
            vt: VtCore::new(rows, cols, scrollback),
            transport,
            focus_policy,
            composition: CompositionTracker::new(),
            find_open: false,
            find_query: String::new(),
            find_selection_utf16: 0..0,
            status_announcement: "Terminal ready".to_string(),
            viewport_bounds: LogicalRect::new(0.0, 0.0, 960.0, 540.0),
        }
    }

    /// Feeds raw PTY output bytes from the transport directly into `VtCore`
    /// without JSON serialization.
    pub fn pump_pty_output(&mut self) -> usize {
        let bytes = self.transport.drain_output();
        let len = bytes.len();
        if !bytes.is_empty() {
            self.vt.feed(&bytes);
        }
        len
    }

    /// Feeds raw VT bytes directly into `VtCore`.
    pub fn feed_bytes(&mut self, bytes: &[u8]) {
        self.vt.feed(bytes);
    }

    /// Extracts logical lines from `VtCore`.
    pub fn logical_lines(&self) -> Vec<String> {
        self.vt.logical_lines()
    }

    /// Opens the terminal find bar and moves logical focus to it.
    pub fn open_find(&mut self) {
        self.find_open = true;
        self.focus_policy.set_expected_focus("terminal-find-input");
    }

    /// Closes the terminal find bar and restores logical focus to the viewport.
    pub fn close_find(&mut self) {
        self.find_open = false;
        self.focus_policy.set_expected_focus("terminal-viewport");
    }

    /// Handles a find-bar key event strictly through the facade's IME guard.
    pub fn handle_find_key(&mut self, event: &ImeKeyEvent) -> FindBarAction {
        let action = guard_find_bar_key(event, self.composition.is_composing());
        if action == FindBarAction::Close {
            self.close_find();
        }
        action
    }

    /// Updates the polite status announcement (equivalent to
    /// `<span role="status" aria-live="polite">` in `TerminalSession.svelte:L3906`).
    pub fn set_status_announcement(&mut self, message: impl Into<String>) {
        self.status_announcement = message.into();
    }

    /// Borrows the underlying transport.
    pub fn transport(&self) -> &T {
        &self.transport
    }

    /// Mutably borrows the underlying transport.
    pub fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }

    /// Borrows the focus policy.
    pub fn focus_policy(&self) -> &TerminalFocusPolicy {
        &self.focus_policy
    }

    /// Mutably borrows the focus policy.
    pub fn focus_policy_mut(&mut self) -> &mut TerminalFocusPolicy {
        &mut self.focus_policy
    }

    /// Borrows the IME composition tracker.
    pub fn composition(&self) -> &CompositionTracker {
        &self.composition
    }

    /// Returns the current find-bar query text.
    pub fn find_query(&self) -> &str {
        &self.find_query
    }

    /// Returns whether the find bar is open.
    pub fn is_find_open(&self) -> bool {
        self.find_open
    }

    /// Returns total bytes fed into `VtCore`.
    pub fn bytes_fed(&self) -> u64 {
        self.vt.fed()
    }
}

impl<T: PtydTransport> TerminalTextInput for Stage1TerminalPane<T> {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
    ) -> Option<String> {
        let source = if self.find_open {
            self.find_query.as_str()
        } else {
            self.composition.marked_text().unwrap_or("")
        };
        let utf16: Vec<u16> = source.encode_utf16().collect();
        let start = range_utf16.start.min(utf16.len());
        let end = range_utf16.end.min(utf16.len()).max(start);
        *adjusted_range = Some(start..end);
        String::from_utf16(&utf16[start..end]).ok()
    }

    fn selected_utf16_range(&mut self, _ignore_disabled_input: bool) -> Option<TextSelectionUtf16> {
        if self.find_open {
            Some(TextSelectionUtf16 {
                range: self.find_selection_utf16.clone(),
                reversed: false,
            })
        } else if let Some(marked) = self.composition.marked_range_utf16() {
            Some(TextSelectionUtf16 {
                range: marked,
                reversed: false,
            })
        } else {
            Some(TextSelectionUtf16 {
                range: 0..0,
                reversed: false,
            })
        }
    }

    fn marked_utf16_range(&self) -> Option<Range<usize>> {
        self.composition.marked_range_utf16()
    }

    fn unmark_text(&mut self) {
        self.composition.clear_marked();
    }

    fn replace_text_in_range(&mut self, _range_utf16: Option<Range<usize>>, text: &str) {
        self.composition.clear_marked();
        self.composition.record_phase(CompositionPhase::Input);
        if self.find_open {
            self.find_query.push_str(text);
            let len = self.find_query.encode_utf16().count();
            self.find_selection_utf16 = len..len;
        } else if !text.is_empty() {
            self.transport.write_input(text.as_bytes());
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
    ) {
        let utf16_len = new_text.encode_utf16().count();
        let range = new_selected_range.unwrap_or(0..utf16_len);
        self.composition.set_marked(new_text, range);
    }

    fn bounds_for_utf16_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: LogicalRect,
    ) -> Option<LogicalRect> {
        let cell_w = 8.0_f32;
        let cell_h = 18.0_f32;
        Some(LogicalRect::new(
            element_bounds.x + (range_utf16.start as f32) * cell_w,
            element_bounds.y,
            ((range_utf16.len().max(1)) as f32) * cell_w,
            cell_h,
        ))
    }

    fn character_index_for_point(&mut self, point: LogicalPoint) -> Option<usize> {
        if point.x < self.viewport_bounds.x {
            return Some(0);
        }
        Some(((point.x - self.viewport_bounds.x) / 8.0).floor() as usize)
    }
}

impl<T: PtydTransport> TerminalA11yTree for Stage1TerminalPane<T> {
    fn register_a11y_nodes(&self, sink: &mut dyn A11yNodeSink) {
        sink.set_parent_label("Waylode Stage 1 Terminal");
        sink.set_parent_live_polite();

        let _ = sink.push_synthetic_node(
            A11yNodeSpec::new(
                "terminal-status-announcer",
                TerminalA11yRole::StatusLiveRegion,
            )
            .with_label(self.status_announcement.clone())
            .with_live(LivePoliteness::Polite),
        );

        let _ = sink.push_synthetic_node(
            A11yNodeSpec::new("terminal-viewport", TerminalA11yRole::TerminalViewport)
                .with_label("Terminal output")
                .with_bounds(self.viewport_bounds)
                .focusable(true),
        );

        for (idx, line) in self.logical_lines().into_iter().enumerate() {
            if line.is_empty() {
                continue;
            }
            let _ = sink.push_synthetic_node(
                A11yNodeSpec::new(
                    format!("terminal-line-{idx}"),
                    TerminalA11yRole::TerminalLine,
                )
                .with_label(line)
                .with_bounds(LogicalRect::new(
                    self.viewport_bounds.x,
                    self.viewport_bounds.y + (idx as f32) * 18.0,
                    self.viewport_bounds.width,
                    18.0,
                )),
            );
        }

        if self.find_open {
            let _ = sink.push_synthetic_node(
                A11yNodeSpec::new("terminal-find-region", TerminalA11yRole::SearchRegion)
                    .with_label("Find in terminal"),
            );
            let _ = sink.push_synthetic_node(
                A11yNodeSpec::new("terminal-find-input", TerminalA11yRole::FindInput)
                    .with_label("Find in terminal output")
                    .with_value(self.find_query.clone())
                    .focusable(true)
                    .with_editable_selection(
                        self.find_selection_utf16.clone(),
                        LogicalRect::new(12.0, 8.0, 2.0, 16.0),
                    ),
            );
        }
    }
}

/// Aggregated Stage 1 probe report produced by [`run_stage1_defect_probe`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Stage1ProbeReport {
    pub gpui_version: String,
    pub platform_a11y_support: PlatformA11ySupport,
    pub registered_a11y_nodes: usize,
    pub ime_find_guard_verified: bool,
    pub uncached_view_policy_verified: bool,
    pub results: Vec<DefectProbeResult>,
}

/// Executes the Stage 1 terminal pane probe through facade traits and logs
/// pass/fail status for all 8 tracked upstream GPUI issues.
pub fn run_stage1_defect_probe() -> Stage1ProbeReport {
    let mut pane = Stage1TerminalPane::new(24, 80, 1000, LoopbackPtydTransport::new());
    pane.transport_mut()
        .push_pty_output(b"waylode@stage1:~$ echo hello\r\nhello\r\n");
    let _ = pane.pump_pty_output();

    // Exercise CJK IME composition + find-bar guard through facade traits.
    pane.open_find();
    pane.replace_and_mark_text_in_range(None, "にほん", Some(0..3));
    let blocked_enter = pane.handle_find_key(&ImeKeyEvent {
        key: "Enter".into(),
        is_composing: true,
        ..Default::default()
    });
    let blocked_escape = pane.handle_find_key(&ImeKeyEvent {
        key: "Escape".into(),
        key_code: Some(229),
        ..Default::default()
    });
    pane.replace_text_in_range(None, "日本");
    let plain_next = pane.handle_find_key(&ImeKeyEvent {
        key: "Enter".into(),
        ..Default::default()
    });
    let ime_find_guard_verified = blocked_enter == FindBarAction::IgnoreForIme
        && blocked_escape == FindBarAction::IgnoreForIme
        && plain_next == FindBarAction::FindNext
        && pane.find_query() == "日本";

    // Exercise non-cached view policy (`gpui#200`).
    let uncached_ok = pane
        .focus_policy()
        .verify_cache_policy(ViewCachePolicy::UncachedRequired)
        .is_ok();
    let cached_rejected = pane
        .focus_policy()
        .verify_cache_policy(ViewCachePolicy::CachedForbidden)
        .is_err();
    let uncached_view_policy_verified = uncached_ok && cached_rejected;

    // Exercise macOS focus reporting check (`gpui#201`).
    pane.focus_policy_mut().record_platform_focus("AXWindow");
    let macos_axwindow_bug_active = pane.focus_policy().has_macos_window_focus_mismatch();

    // Exercise accessibility node registration through facade sink.
    let mut sink = RecordingA11ySink::new();
    pane.register_a11y_nodes(&mut sink);
    let editable_text_gap = sink.has_editable_text_selection_request();

    let support = waylode_gpui_facade::platform_a11y_support();

    let results = vec![
        DefectProbeResult::new(
            UpstreamIssueId::Gpui274,
            DefectStatus::Fail,
            if support.windows_uia_parity_enabled {
                "windows-uia-parity=on (blocked)"
            } else {
                "windows-uia-parity=off (deferred)"
            },
            format!(
                "FindInput registered editable selection/caret metadata (requested={editable_text_gap}), \
                 but gpui =0.3.0 does not expose editable value/selection/caret bounds to AccessKit."
            ),
        ),
        DefectProbeResult::new(
            UpstreamIssueId::Gpui200,
            if uncached_view_policy_verified {
                DefectStatus::Pass
            } else {
                DefectStatus::Fail
            },
            "facade:ViewCachePolicy::UncachedRequired",
            "Stage 1 facade enforces non-cached views and rejects .cached(...) to avoid dropped a11y nodes and focus resets.",
        ),
        DefectProbeResult::new(
            UpstreamIssueId::Gpui201,
            if macos_axwindow_bug_active {
                DefectStatus::Fail
            } else {
                DefectStatus::Pass
            },
            "macos-baseline",
            "gpui_macos 0.3.0 reports AXWindow as the focused accessibility element instead of the focused terminal control.",
        ),
        DefectProbeResult::new(
            UpstreamIssueId::Gpui224,
            DefectStatus::Fail,
            if support.linux_atspi_parity_enabled {
                "linux-atspi-parity=on (blocked)"
            } else {
                "linux-atspi-parity=off (deferred)"
            },
            "gpui_linux 0.3.0 static text exposes no AT-SPI Text interface; Linux screen-reader parity is feature-gated and deferred.",
        ),
        DefectProbeResult::new(
            UpstreamIssueId::Gpui223,
            DefectStatus::Fail,
            if support.linux_atspi_parity_enabled {
                "linux-atspi-parity=on (blocked)"
            } else {
                "linux-atspi-parity=off (deferred)"
            },
            "gpui_linux 0.3.0 accessible window frame lacks bounds and X11 screen coordinates ignore window position; deferred behind linux-atspi-parity.",
        ),
        DefectProbeResult::new(
            UpstreamIssueId::Gpui109,
            DefectStatus::Fail,
            "macos-baseline (facade IME guard active)",
            format!(
                "Facade find-bar CJK IME guard verified={ime_find_guard_verified}, \
                 but upstream gpui_macos 0.3.0 menu bar flicker under Japanese/CJK IME remains open."
            ),
        ),
        DefectProbeResult::new(
            UpstreamIssueId::Gpui73,
            DefectStatus::Fail,
            "macos-baseline",
            "Upstream gpui_macos 0.3.0 does not display the macOS keyboard input source HUD outside text inputs.",
        ),
        DefectProbeResult::new(
            UpstreamIssueId::Gpui67,
            DefectStatus::Fail,
            "linux-ime (tracked)",
            "Upstream gpui_linux X11 dead-key sequences in 0.3.0 produce wrong characters (e.g. ć instead of ç).",
        ),
    ];

    for result in &results {
        log::info!(
            target: "stage1::probe",
            "[{}] gpui#{} ({}) [{}] — {}",
            result.status,
            result.issue_number,
            result.platform,
            result.feature_gate,
            result.detail
        );
    }

    Stage1ProbeReport {
        gpui_version: waylode_gpui_facade::GPUI_PINNED_VERSION.to_string(),
        platform_a11y_support: support,
        registered_a11y_nodes: sink.nodes.len(),
        ime_find_guard_verified,
        uncached_view_policy_verified,
        results,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::*;

    #[test]
    fn probe_logs_all_eight_upstream_issues() {
        let report = run_stage1_defect_probe();
        assert_eq!(report.gpui_version, "0.3.0");
        assert!(report.ime_find_guard_verified);
        assert!(report.uncached_view_policy_verified);
        assert!(report.registered_a11y_nodes >= 5);
        assert_eq!(report.results.len(), 8);

        let issue_numbers: Vec<u32> = report.results.iter().map(|r| r.issue_number).collect();
        for expected in [274, 200, 201, 224, 223, 109, 73, 67] {
            assert!(
                issue_numbers.contains(&expected),
                "missing probe entry for gpui#{expected}"
            );
        }
    }

    #[test]
    fn terminal_pane_sends_committed_text_to_ptyd_transport() {
        let mut pane = Stage1TerminalPane::new(24, 80, 100, LoopbackPtydTransport::new());
        pane.replace_and_mark_text_in_range(None, "かん", Some(0..2));
        assert!(pane.composition().is_composing());
        assert!(pane.transport().written_input().is_empty());

        pane.replace_text_in_range(None, "漢字");
        assert!(!pane.composition().is_composing());
        assert_eq!(
            pane.transport().written_input(),
            &["漢字".as_bytes().to_vec()]
        );
    }

    #[test]
    fn contract_terminal_crate_never_imports_gpui_directly() {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let cargo_toml =
            fs::read_to_string(manifest_dir.join("Cargo.toml")).expect("read Cargo.toml");
        assert!(
            !cargo_toml.contains("\ngpui ") && !cargo_toml.contains("\ngpui="),
            "waylode-gpui-terminal must not depend on gpui directly"
        );

        for entry in fs::read_dir(manifest_dir.join("src")).expect("read src dir") {
            let path = entry.expect("dir entry").path();
            if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                let text = fs::read_to_string(&path).expect("read rs file");
                for line in text.lines() {
                    let trimmed = line.trim_start();
                    assert!(
                        !trimmed.starts_with("use gpui::")
                            && !trimmed.starts_with("use gpui;")
                            && !trimmed.starts_with("extern crate gpui"),
                        "{} must not import gpui directly (found `{trimmed}`)",
                        path.display()
                    );
                }
            }
        }
    }

    #[test]
    fn contract_stage1_patches_and_deny_policy_are_valid() {
        let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("gpui-stage1 root");

        let patches_raw =
            fs::read_to_string(workspace_root.join("PATCHES.json")).expect("read PATCHES.json");
        let patches: serde_json::Value =
            serde_json::from_str(&patches_raw).expect("valid PATCHES.json");
        assert_eq!(patches["baseline"]["version"], "=0.3.0");
        assert_eq!(patches["baseline"]["edition"], "2024");
        assert_eq!(
            patches["tracked_upstream_issues"]
                .as_array()
                .expect("tracked issues array")
                .len(),
            8
        );
        assert_eq!(
            patches["patch_admission_requirements"]["allow_in_shipping_src_tauri"],
            false
        );

        let deny_raw =
            fs::read_to_string(workspace_root.join("deny.toml")).expect("read deny.toml");
        for required in [
            "aarch64-apple-darwin",
            "x86_64-apple-darwin",
            "x86_64-unknown-linux-gnu",
            "aarch64-unknown-linux-gnu",
            "x86_64-pc-windows-msvc",
            "aarch64-pc-windows-msvc",
            "unmaintained = \"all\"",
            "yanked = \"deny\"",
            "unknown-git = \"deny\"",
            "\"Apache-2.0\"",
        ] {
            assert!(
                deny_raw.contains(required),
                "gpui-stage1/deny.toml missing required policy line: {required}"
            );
        }
    }
}
