//! Focus management and explicit non-cached view policy encapsulating GPUI's
//! `FocusHandle` and `Focusable`.
//!
//! # Tracked upstream defects
//! - `gpui#200`: Cached views (`.cached(...)`) drop accessibility nodes and
//!   reset focus to the window. Stage 1 enforces [`ViewCachePolicy::UncachedRequired`].
//! - `gpui#201`: `gpui_macos` reports `AXWindow` as the focused accessibility
//!   element instead of the focused control. [`TerminalFocusPolicy`] records
//!   expected vs. reported focus target IDs so the Stage 1 probe flags drift.

use gpui::{App, FocusHandle, Window};
use serde::{Deserialize, Serialize};

/// Explicit view caching policy for Stage 1 views.
///
/// GPUI's `.cached(style)` wrapper drops AccessKit nodes and resets focus to
/// the window (`gpui#200`). Terminal panes and their overlays must remain
/// uncached until upstream fixes `gpui#200`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ViewCachePolicy {
    /// View must never be wrapped in GPUI `.cached(...)`.
    UncachedRequired,
    /// Caching requested — rejected by Stage 1 policy guard (`gpui#200`).
    CachedForbidden,
}

/// Error returned when a Stage 1 view attempts to opt into GPUI view caching.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewCachePolicyViolation {
    pub view_id: String,
    pub blocking_issue: &'static str,
}

impl std::fmt::Display for ViewCachePolicyViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "view '{}' attempted cached rendering, forbidden by Stage 1 policy ({})",
            self.view_id, self.blocking_issue
        )
    }
}

impl std::error::Error for ViewCachePolicyViolation {}

/// Enforces non-cached view rendering and tracks logical focus targets against
/// platform-reported accessibility focus (`gpui#200`, `gpui#201`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalFocusPolicy {
    view_id: String,
    cache_policy: ViewCachePolicy,
    expected_focused_control: Option<String>,
    reported_platform_focus: Option<String>,
}

impl TerminalFocusPolicy {
    /// Creates a Stage 1 focus policy for a terminal view with caching
    /// explicitly disabled to avoid `gpui#200`.
    pub fn uncached(view_id: impl Into<String>) -> Self {
        Self {
            view_id: view_id.into(),
            cache_policy: ViewCachePolicy::UncachedRequired,
            expected_focused_control: None,
            reported_platform_focus: None,
        }
    }

    /// Validates that a requested cache policy complies with Stage 1 rules.
    pub fn verify_cache_policy(
        &self,
        requested: ViewCachePolicy,
    ) -> Result<(), ViewCachePolicyViolation> {
        match requested {
            ViewCachePolicy::UncachedRequired => Ok(()),
            ViewCachePolicy::CachedForbidden => Err(ViewCachePolicyViolation {
                view_id: self.view_id.clone(),
                blocking_issue: "https://github.com/zed-industries/gpui/issues/200",
            }),
        }
    }

    /// Returns the active view cache policy.
    pub fn cache_policy(&self) -> ViewCachePolicy {
        self.cache_policy
    }

    /// Records that Waylode focused a specific control (e.g. `terminal-viewport`
    /// or `terminal-find-input`).
    pub fn set_expected_focus(&mut self, control_id: impl Into<String>) {
        self.expected_focused_control = Some(control_id.into());
    }

    /// Records the focus element reported by the platform accessibility adapter
    /// (e.g. `AXWindow` on macOS under `gpui#201`).
    pub fn record_platform_focus(&mut self, reported_element: impl Into<String>) {
        self.reported_platform_focus = Some(reported_element.into());
    }

    /// Returns `true` when the platform reported a window-level fallback
    /// (`AXWindow`) despite a specific control holding logical focus (`gpui#201`).
    pub fn has_macos_window_focus_mismatch(&self) -> bool {
        match (
            self.expected_focused_control.as_deref(),
            self.reported_platform_focus.as_deref(),
        ) {
            (Some(expected), Some(reported)) => expected != reported && reported == "AXWindow",
            _ => false,
        }
    }

    /// Returns the view identifier governed by this policy.
    pub fn view_id(&self) -> &str {
        &self.view_id
    }

    /// Returns the logically focused control identifier, if any.
    pub fn expected_focused_control(&self) -> Option<&str> {
        self.expected_focused_control.as_deref()
    }
}

/// Thin wrapper around `gpui::FocusHandle` so Stage 1 terminal pane code never
/// imports `gpui::FocusHandle` directly.
#[derive(Clone, Debug)]
pub struct FocusBridge {
    handle: FocusHandle,
}

impl FocusBridge {
    /// Creates a new focus handle inside the GPUI app context with explicit
    /// tab-stop configuration (per GPUI accessibility docs: roles require
    /// manual keyboard focus).
    pub fn new(cx: &mut App, tab_index: isize, tab_stop: bool) -> Self {
        let handle = cx.focus_handle().tab_index(tab_index).tab_stop(tab_stop);
        Self { handle }
    }

    /// Moves keyboard focus to this handle.
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.handle.focus(window, cx);
    }

    /// Returns whether this handle is currently focused.
    pub fn is_focused(&self, window: &Window) -> bool {
        self.handle.is_focused(window)
    }

    /// Returns whether this handle or one of its descendants is focused.
    pub fn contains_focused(&self, window: &Window, cx: &App) -> bool {
        self.handle.contains_focused(window, cx)
    }

    /// Exposes the underlying GPUI `FocusHandle` strictly inside the facade.
    pub(crate) fn as_gpui_handle(&self) -> &FocusHandle {
        &self.handle
    }
}

/// Waylode-owned trait encapsulating `gpui::Focusable` for Stage 1 views.
pub trait TerminalFocusable {
    /// Returns the facade focus bridge for this view.
    fn terminal_focus_bridge(&self) -> &FocusBridge;

    /// Returns the focus policy enforcing uncached rendering (`gpui#200`).
    fn focus_policy(&self) -> &TerminalFocusPolicy;

    /// Helper used internally by facade-level GPUI integration.
    fn gpui_focus_handle(&self) -> FocusHandle {
        self.terminal_focus_bridge().as_gpui_handle().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uncached_policy_rejects_cached_views() {
        let policy = TerminalFocusPolicy::uncached("stage1-terminal-pane");
        assert!(
            policy
                .verify_cache_policy(ViewCachePolicy::UncachedRequired)
                .is_ok()
        );
        let err = policy
            .verify_cache_policy(ViewCachePolicy::CachedForbidden)
            .expect_err("cached views must be rejected to avoid gpui#200");
        assert!(err.blocking_issue.contains("200"));
    }

    #[test]
    fn detects_macos_axwindow_focus_mismatch() {
        let mut policy = TerminalFocusPolicy::uncached("stage1-terminal-pane");
        policy.set_expected_focus("terminal-viewport");
        policy.record_platform_focus("AXWindow");
        assert!(policy.has_macos_window_focus_mismatch());

        policy.record_platform_focus("terminal-viewport");
        assert!(!policy.has_macos_window_focus_mismatch());
    }
}
