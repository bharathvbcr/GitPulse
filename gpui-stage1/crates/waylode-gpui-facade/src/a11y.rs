//! Accessibility subtree encapsulation over GPUI's `A11ySubtreeBuilder` and
//! `gpui::accesskit`.
//!
//! GPUI accessibility docs warn that roles require manual keyboard focus and
//! stable element IDs. This module gives Stage 1 terminal pane code a
//! Waylode-owned [`A11yNodeSink`] and [`TerminalA11yTree`] contract so:
//! 1. Terminal pane code never imports `gpui::A11ySubtreeBuilder` or
//!    `accesskit::Node` directly.
//! 2. Accessibility registration can be exercised both against GPUI's live
//!    [`gpui::A11ySubtreeBuilder`] and headlessly via [`RecordingA11ySink`].
//! 3. Gaps for editable text (`gpui#274`) and deferred Windows UIA / Linux
//!    AT-SPI parity (`gpui#224`, `gpui#223`) are explicitly tracked.

use std::ops::Range;

use gpui::A11ySubtreeBuilder;
use gpui::accesskit::{Action, Live, Node, Rect, Role};
use serde::{Deserialize, Serialize};

use crate::input::LogicalRect;

/// Waylode-owned semantic roles for the Stage 1 terminal pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TerminalA11yRole {
    TerminalViewport,
    TerminalLine,
    SearchRegion,
    FindInput,
    StatusLiveRegion,
    ActionButton,
}

impl TerminalA11yRole {
    /// Maps Waylode's semantic role to an AccessKit `Role`.
    pub(crate) fn to_accesskit_role(self) -> Role {
        match self {
            Self::TerminalViewport => Role::Terminal,
            Self::TerminalLine => Role::Label,
            Self::SearchRegion => Role::Search,
            Self::FindInput => Role::TextInput,
            Self::StatusLiveRegion => Role::Status,
            Self::ActionButton => Role::Button,
        }
    }
}

/// Politeness level for live-region announcements (mirrors `aria-live="polite"`
/// in `src/lib/components/TerminalSession.svelte:L3906`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LivePoliteness {
    Off,
    Polite,
    Assertive,
}

/// Declarative specification for a synthetic accessibility node pushed through
/// the facade.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct A11yNodeSpec {
    /// Stable deterministic key used to derive the AccessKit `NodeId`.
    pub stable_key: String,
    pub role: TerminalA11yRole,
    pub label: Option<String>,
    pub value: Option<String>,
    pub bounds: Option<LogicalRect>,
    pub focusable: bool,
    pub live: LivePoliteness,
    /// Optional editable text selection / caret metadata requested by the
    /// terminal find input. Tracked against `gpui#274` (editable text fields
    /// do not expose value, selection, or caret bounds to AccessKit in 0.3.0).
    pub editable_selection_utf16: Option<Range<usize>>,
    pub editable_caret_bounds: Option<LogicalRect>,
}

impl A11yNodeSpec {
    /// Starts a node specification with a stable key and role.
    pub fn new(stable_key: impl Into<String>, role: TerminalA11yRole) -> Self {
        Self {
            stable_key: stable_key.into(),
            role,
            label: None,
            value: None,
            bounds: None,
            focusable: false,
            live: LivePoliteness::Off,
            editable_selection_utf16: None,
            editable_caret_bounds: None,
        }
    }

    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn with_value(mut self, value: impl Into<String>) -> Self {
        self.value = Some(value.into());
        self
    }

    pub fn with_bounds(mut self, bounds: LogicalRect) -> Self {
        self.bounds = Some(bounds);
        self
    }

    pub fn focusable(mut self, focusable: bool) -> Self {
        self.focusable = focusable;
        self
    }

    pub fn with_live(mut self, live: LivePoliteness) -> Self {
        self.live = live;
        self
    }

    pub fn with_editable_selection(
        mut self,
        selection_utf16: Range<usize>,
        caret_bounds: LogicalRect,
    ) -> Self {
        self.editable_selection_utf16 = Some(selection_utf16);
        self.editable_caret_bounds = Some(caret_bounds);
        self
    }

    pub(crate) fn to_accesskit_node(&self) -> Node {
        let mut node = Node::new(self.role.to_accesskit_role());
        if let Some(label) = &self.label {
            node.set_label(label.clone());
        }
        if let Some(value) = &self.value {
            node.set_value(value.clone());
        }
        if let Some(bounds) = self.bounds {
            node.set_bounds(Rect::new(
                f64::from(bounds.x),
                f64::from(bounds.y),
                f64::from(bounds.x + bounds.width),
                f64::from(bounds.y + bounds.height),
            ));
        }
        if self.focusable {
            node.add_action(Action::Focus);
        }
        match self.live {
            LivePoliteness::Off => {}
            LivePoliteness::Polite => node.set_live(Live::Polite),
            LivePoliteness::Assertive => node.set_live(Live::Assertive),
        }
        node
    }
}

/// Waylode-owned sink encapsulating GPUI's `A11ySubtreeBuilder`.
pub trait A11yNodeSink {
    /// Registers a synthetic child node with a stable key. Returns `false` if
    /// a duplicate key was already registered in this frame.
    fn push_synthetic_node(&mut self, spec: A11yNodeSpec) -> bool;

    /// Sets the accessible label on the parent element node.
    fn set_parent_label(&mut self, label: &str);

    /// Marks the parent element node as a polite live region.
    fn set_parent_live_polite(&mut self);
}

/// Live adapter wrapping GPUI's [`gpui::A11ySubtreeBuilder`].
pub struct GpuiA11ySink<'a, 'b> {
    builder: &'b mut A11ySubtreeBuilder<'a>,
    editable_text_gap_hit: bool,
}

impl<'a, 'b> GpuiA11ySink<'a, 'b> {
    /// Wraps a GPUI `A11ySubtreeBuilder` during `Element::a11y_synthetic_children`.
    pub fn new(builder: &'b mut A11ySubtreeBuilder<'a>) -> Self {
        Self {
            builder,
            editable_text_gap_hit: false,
        }
    }

    /// Returns `true` if any registered editable text node requested selection
    /// or caret bounds that GPUI 0.3.0 cannot expose natively (`gpui#274`).
    pub fn editable_text_gap_hit(&self) -> bool {
        self.editable_text_gap_hit
    }
}

impl A11yNodeSink for GpuiA11ySink<'_, '_> {
    fn push_synthetic_node(&mut self, spec: A11yNodeSpec) -> bool {
        if spec.role == TerminalA11yRole::FindInput
            && (spec.editable_selection_utf16.is_some() || spec.editable_caret_bounds.is_some())
        {
            // Upstream gpui#274: editable text fields do not expose full value,
            // selection, or caret bounds to AccessKit in gpui 0.3.0.
            self.editable_text_gap_hit = true;
        }
        let id = self.builder.synthetic_node_id(&spec.stable_key);
        let node = spec.to_accesskit_node();
        self.builder.push_child(id, node)
    }

    fn set_parent_label(&mut self, label: &str) {
        self.builder.parent_node().set_label(label.to_string());
    }

    fn set_parent_live_polite(&mut self) {
        self.builder.parent_node().set_live(Live::Polite);
    }
}

/// Deterministic headless sink used by unit tests and the Stage 1 CLI probe to
/// verify accessibility tree registration without requiring a display server.
#[derive(Clone, Debug, Default)]
pub struct RecordingA11ySink {
    pub parent_label: Option<String>,
    pub parent_live_polite: bool,
    pub nodes: Vec<A11yNodeSpec>,
    seen_keys: std::collections::HashSet<String>,
}

impl RecordingA11ySink {
    /// Creates an empty recording sink.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns whether any registered editable text node carries selection or
    /// caret bounds affected by `gpui#274`.
    pub fn has_editable_text_selection_request(&self) -> bool {
        self.nodes.iter().any(|node| {
            node.role == TerminalA11yRole::FindInput
                && (node.editable_selection_utf16.is_some() || node.editable_caret_bounds.is_some())
        })
    }
}

impl A11yNodeSink for RecordingA11ySink {
    fn push_synthetic_node(&mut self, spec: A11yNodeSpec) -> bool {
        if !self.seen_keys.insert(spec.stable_key.clone()) {
            return false;
        }
        self.nodes.push(spec);
        true
    }

    fn set_parent_label(&mut self, label: &str) {
        self.parent_label = Some(label.to_string());
    }

    fn set_parent_live_polite(&mut self) {
        self.parent_live_polite = true;
    }
}

/// Waylode-owned trait implemented by Stage 1 views to publish their
/// accessibility tree strictly through the facade.
pub trait TerminalA11yTree {
    /// Registers the view's accessibility nodes into the provided sink.
    fn register_a11y_nodes(&self, sink: &mut dyn A11yNodeSink);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_sink_rejects_duplicate_stable_keys() {
        let mut sink = RecordingA11ySink::new();
        let line0 = A11yNodeSpec::new("line-0", TerminalA11yRole::TerminalLine).with_label("hello");
        assert!(sink.push_synthetic_node(line0.clone()));
        assert!(!sink.push_synthetic_node(line0));
        assert_eq!(sink.nodes.len(), 1);
    }

    #[test]
    fn node_spec_converts_to_accesskit_node() {
        let spec = A11yNodeSpec::new("status", TerminalA11yRole::StatusLiveRegion)
            .with_label("Terminal ready")
            .with_live(LivePoliteness::Polite)
            .with_bounds(LogicalRect::new(0.0, 0.0, 400.0, 20.0))
            .focusable(true);
        let ak = spec.to_accesskit_node();
        assert_eq!(ak.role(), Role::Status);
        assert_eq!(ak.label(), Some("Terminal ready"));
        assert_eq!(ak.live(), Some(Live::Polite));
        assert!(ak.supports_action(Action::Focus));
    }
}
