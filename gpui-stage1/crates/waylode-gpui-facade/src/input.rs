//! Terminal text input, CJK IME composition guards, and GPUI `EntityInputHandler` bridge.
//!
//! Matches Waylode's webview IME invariants:
//! - `src/lib/keyboard/imeGuard.ts` (`isComposing === true || keyCode === 229`)
//! - `src/lib/components/TerminalSession.svelte:L2852-L2863` (find-bar Escape/Enter IME guard)
//! - `src/lib/components/TerminalSession.svelte:L2941-L2962` (composition event capture)

use std::ops::Range;

use gpui::{Bounds, Context, EntityInputHandler, Pixels, Point, UTF16Selection, Window, px};
use serde::{Deserialize, Serialize};

/// Axis-aligned rectangle in logical pixels, owned by Waylode so terminal pane
/// code does not import `gpui::Bounds<Pixels>`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LogicalRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl LogicalRect {
    /// Creates a logical rectangle in pixels.
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub(crate) fn to_gpui_bounds(self) -> Bounds<Pixels> {
        Bounds {
            origin: Point {
                x: px(self.x),
                y: px(self.y),
            },
            size: gpui::Size {
                width: px(self.width),
                height: px(self.height),
            },
        }
    }

    pub(crate) fn from_gpui_bounds(bounds: Bounds<Pixels>) -> Self {
        Self {
            x: f32::from(bounds.origin.x),
            y: f32::from(bounds.origin.y),
            width: f32::from(bounds.size.width),
            height: f32::from(bounds.size.height),
        }
    }
}

/// Logical point in pixels owned by Waylode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LogicalPoint {
    pub x: f32,
    pub y: f32,
}

/// UTF-16 text selection range owned by Waylode (mirrors `gpui::UTF16Selection`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextSelectionUtf16 {
    pub range: Range<usize>,
    pub reversed: bool,
}

/// Keystroke metadata evaluated by IME and find-bar guards.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImeKeyEvent {
    pub key: String,
    pub key_code: Option<u32>,
    pub is_composing: bool,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
}

/// Legacy DOM / IME composition keyCode (`229`, `VK_PROCESSKEY`), matching
/// `src/lib/keyboard/imeGuard.ts:L9`.
pub const IME_PROCESS_KEY_CODE: u32 = 229;

/// Returns `true` when the keystroke belongs to an active IME composition
/// session rather than plain command input.
///
/// Mirrors `isImeComposition` in `src/lib/keyboard/imeGuard.ts:L8-L10`.
pub fn is_ime_composition(event: &ImeKeyEvent) -> bool {
    event.is_composing || event.key_code == Some(IME_PROCESS_KEY_CODE)
}

/// Result of guarding a find-bar keystroke against active CJK/IME composition.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FindBarAction {
    /// Key belongs to an IME composition (or active preedit); do not trigger
    /// Escape/Enter find-bar commands.
    IgnoreForIme,
    /// Close the find bar (`Escape` outside composition).
    Close,
    /// Jump to next match (`Enter` outside composition).
    FindNext,
    /// Jump to previous match (`Shift+Enter` outside composition).
    FindPrevious,
    /// Unhandled key; let the input field process it normally.
    PassThrough,
}

/// Guards terminal find-bar keys against CJK composition confirmation.
///
/// Mirrors `handleFindKey` in `src/lib/components/TerminalSession.svelte:L2852-L2863`:
/// when `is_ime_composition` is true OR a marked preedit range is active,
/// `Escape` and `Enter` must not close the find bar or advance search matches.
pub fn guard_find_bar_key(event: &ImeKeyEvent, has_marked_text: bool) -> FindBarAction {
    if is_ime_composition(event) || has_marked_text {
        return FindBarAction::IgnoreForIme;
    }
    match event.key.as_str() {
        "Escape" => FindBarAction::Close,
        "Enter" if event.shift => FindBarAction::FindPrevious,
        "Enter" => FindBarAction::FindNext,
        _ => FindBarAction::PassThrough,
    }
}

/// Composition event phases corresponding to `ERASE_CAPTURE_EVENTS` in
/// `src/lib/components/TerminalSession.svelte:L2941-L2962`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompositionPhase {
    KeyDown,
    KeyUp,
    BeforeInput,
    Input,
    CompositionStart,
    CompositionUpdate,
    CompositionEnd,
}

/// Tracks active IME preedit / marked text state inside the facade so terminal
/// views can guard command chords and log composition transitions cleanly.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompositionTracker {
    marked_text: Option<String>,
    marked_range_utf16: Option<Range<usize>>,
    phase_log: Vec<CompositionPhase>,
}

impl CompositionTracker {
    /// Creates an idle composition tracker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a composition lifecycle phase.
    pub fn record_phase(&mut self, phase: CompositionPhase) {
        self.phase_log.push(phase);
    }

    /// Updates active preedit text (e.g. from `replace_and_mark_text_in_range`).
    pub fn set_marked(&mut self, text: impl Into<String>, range_utf16: Range<usize>) {
        let text = text.into();
        if text.is_empty() {
            self.clear_marked();
        } else {
            self.marked_text = Some(text);
            self.marked_range_utf16 = Some(range_utf16);
            self.record_phase(CompositionPhase::CompositionUpdate);
        }
    }

    /// Clears active preedit state (e.g. from `unmark_text` or commit).
    pub fn clear_marked(&mut self) {
        self.marked_text = None;
        self.marked_range_utf16 = None;
        self.record_phase(CompositionPhase::CompositionEnd);
    }

    /// Returns whether an IME composition is currently active.
    pub fn is_composing(&self) -> bool {
        self.marked_range_utf16.is_some()
    }

    /// Current marked preedit text, if any.
    pub fn marked_text(&self) -> Option<&str> {
        self.marked_text.as_deref()
    }

    /// Current marked UTF-16 range, if any.
    pub fn marked_range_utf16(&self) -> Option<Range<usize>> {
        self.marked_range_utf16.clone()
    }

    /// Recorded lifecycle phases for diagnostics and tests.
    pub fn phases(&self) -> &[CompositionPhase] {
        &self.phase_log
    }
}

/// Waylode-owned trait encapsulating GPUI's `EntityInputHandler`.
///
/// Stage 1 terminal pane views implement this trait instead of implementing
/// `gpui::EntityInputHandler` directly, isolating them from pre-1.0 GPUI
/// signature changes.
pub trait TerminalTextInput {
    /// Returns text in the requested UTF-16 range, optionally adjusting it.
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
    ) -> Option<String>;

    /// Returns the currently selected UTF-16 range.
    fn selected_utf16_range(&mut self, ignore_disabled_input: bool) -> Option<TextSelectionUtf16>;

    /// Returns the currently marked (IME preedit) UTF-16 range, if any.
    fn marked_utf16_range(&self) -> Option<Range<usize>>;

    /// Clears any active IME marked text without inserting new text.
    fn unmark_text(&mut self);

    /// Commits text into the terminal or active find input.
    fn replace_text_in_range(&mut self, range_utf16: Option<Range<usize>>, text: &str);

    /// Updates IME preedit (marked) text and optional selection range.
    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
    );

    /// Returns screen-relative pixel bounds for a UTF-16 range so the OS can
    /// position the IME candidate window.
    fn bounds_for_utf16_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: LogicalRect,
    ) -> Option<LogicalRect>;

    /// Maps a point to a UTF-16 character index.
    fn character_index_for_point(&mut self, point: LogicalPoint) -> Option<usize>;

    /// Whether this target currently accepts text input.
    fn accepts_text_input(&self) -> bool {
        true
    }
}

/// Adapter bridging a Waylode [`TerminalTextInput`] implementation to GPUI's
/// [`gpui::EntityInputHandler`].
///
/// When `gpui` changes `EntityInputHandler` across pre-1.0 releases, only this
/// bridge needs updating; `Stage1TerminalPane` stays untouched.
pub struct GpuiInputBridge<T: TerminalTextInput + 'static> {
    inner: T,
}

impl<T: TerminalTextInput + 'static> GpuiInputBridge<T> {
    /// Wraps a Waylode input target for GPUI registration.
    pub fn new(inner: T) -> Self {
        Self { inner }
    }

    /// Borrows the wrapped Waylode input target.
    pub fn inner(&self) -> &T {
        &self.inner
    }

    /// Mutably borrows the wrapped Waylode input target.
    pub fn inner_mut(&mut self) -> &mut T {
        &mut self.inner
    }

    /// Unwraps the bridge back into the inner target.
    pub fn into_inner(self) -> T {
        self.inner
    }
}

impl<T: TerminalTextInput + 'static> EntityInputHandler for GpuiInputBridge<T> {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        self.inner.text_for_range(range, adjusted_range)
    }

    fn selected_text_range(
        &mut self,
        ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        self.inner
            .selected_utf16_range(ignore_disabled_input)
            .map(|sel| UTF16Selection {
                range: sel.range,
                reversed: sel.reversed,
            })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.inner.marked_utf16_range()
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.inner.unmark_text();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.inner.replace_text_in_range(range, text);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.inner
            .replace_and_mark_text_in_range(range, new_text, new_selected_range);
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        self.inner
            .bounds_for_utf16_range(range_utf16, LogicalRect::from_gpui_bounds(element_bounds))
            .map(LogicalRect::to_gpui_bounds)
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        self.inner.character_index_for_point(LogicalPoint {
            x: f32::from(point.x),
            y: f32::from(point.y),
        })
    }

    fn accepts_text_input(&self, _window: &mut Window, _cx: &mut Context<Self>) -> bool {
        self.inner.accepts_text_input()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ime_guard_matches_ime_guard_ts() {
        assert!(is_ime_composition(&ImeKeyEvent {
            key: "Enter".into(),
            is_composing: true,
            ..Default::default()
        }));
        assert!(is_ime_composition(&ImeKeyEvent {
            key: "Process".into(),
            key_code: Some(229),
            ..Default::default()
        }));
        assert!(!is_ime_composition(&ImeKeyEvent {
            key: "Enter".into(),
            key_code: Some(13),
            is_composing: false,
            ..Default::default()
        }));
    }

    #[test]
    fn find_bar_guard_blocks_escape_and_enter_during_composition() {
        let enter_composing = ImeKeyEvent {
            key: "Enter".into(),
            is_composing: true,
            ..Default::default()
        };
        assert_eq!(
            guard_find_bar_key(&enter_composing, false),
            FindBarAction::IgnoreForIme
        );

        let escape_with_marked = ImeKeyEvent {
            key: "Escape".into(),
            is_composing: false,
            ..Default::default()
        };
        assert_eq!(
            guard_find_bar_key(&escape_with_marked, true),
            FindBarAction::IgnoreForIme
        );

        let escape_plain = ImeKeyEvent {
            key: "Escape".into(),
            ..Default::default()
        };
        assert_eq!(
            guard_find_bar_key(&escape_plain, false),
            FindBarAction::Close
        );

        let shift_enter = ImeKeyEvent {
            key: "Enter".into(),
            shift: true,
            ..Default::default()
        };
        assert_eq!(
            guard_find_bar_key(&shift_enter, false),
            FindBarAction::FindPrevious
        );

        let enter_plain = ImeKeyEvent {
            key: "Enter".into(),
            ..Default::default()
        };
        assert_eq!(
            guard_find_bar_key(&enter_plain, false),
            FindBarAction::FindNext
        );
    }

    #[test]
    fn composition_tracker_lifecycle() {
        let mut tracker = CompositionTracker::new();
        assert!(!tracker.is_composing());
        tracker.record_phase(CompositionPhase::CompositionStart);
        tracker.set_marked("にほん", 0..3);
        assert!(tracker.is_composing());
        assert_eq!(tracker.marked_text(), Some("にほん"));
        assert_eq!(tracker.marked_range_utf16(), Some(0..3));
        tracker.clear_marked();
        assert!(!tracker.is_composing());
        assert_eq!(
            tracker.phases(),
            &[
                CompositionPhase::CompositionStart,
                CompositionPhase::CompositionUpdate,
                CompositionPhase::CompositionEnd,
            ]
        );
    }
}
