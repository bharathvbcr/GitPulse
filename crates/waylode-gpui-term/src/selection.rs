//! Mouse and keyboard text selection, trailing-whitespace normalization, and
//! drag-coalesced select-to-copy controller.
//!
//! Mirrors `src/lib/terminal/copyActions.ts:L14-L101`.

use serde::{Deserialize, Serialize};

/// A 0-based grid coordinate in logical history+screen row space.
/// `row = 0` is the oldest row currently retained in scrollback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct GridPoint {
    pub row: usize,
    pub col: usize,
}

/// An inclusive start-to-end selection span in grid coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectionRange {
    pub anchor: GridPoint,
    pub head: GridPoint,
}

impl SelectionRange {
    pub fn new(anchor: GridPoint, head: GridPoint) -> Self {
        Self { anchor, head }
    }

    /// Returns `(start, end)` ordered top-left to bottom-right.
    pub fn ordered(&self) -> (GridPoint, GridPoint) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }

    /// Returns whether the selection covers zero characters.
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    /// Returns whether `(row, col)` falls within the ordered half-open selection
    /// `[start, end)` (with single-row `start.col..end.col`).
    pub fn contains(&self, row: usize, col: usize) -> bool {
        if self.is_empty() {
            return false;
        }
        let (start, end) = self.ordered();
        if row < start.row || row > end.row {
            return false;
        }
        if start.row == end.row {
            return col >= start.col && col < end.col;
        }
        if row == start.row {
            col >= start.col
        } else if row == end.row {
            col < end.col
        } else {
            true
        }
    }
}

/// Strips trailing spaces and tabs before line breaks and at the end of a
/// terminal selection while preserving leading indentation and interior spacing
/// (`copyActions.ts:14-17`).
pub fn normalize_selected_text(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if let Some(nl_rel) = raw[i..].find('\n') {
            let nl = i + nl_rel;
            let (line_end, eol) = if nl > i && bytes[nl - 1] == b'\r' {
                (nl - 1, "\r\n")
            } else {
                (nl, "\n")
            };
            let trimmed = raw[i..line_end].trim_end_matches([' ', '\t']);
            out.push_str(trimmed);
            out.push_str(eol);
            i = nl + 1;
        } else {
            let trimmed = raw[i..].trim_end_matches([' ', '\t']);
            out.push_str(trimmed);
            break;
        }
    }
    out
}

/// Coalesces selection changes during a left-button drag so the clipboard is
/// written once on pointer release rather than on every dragged cell
/// (`copyActions.ts:40-101`).
#[derive(Debug, Clone)]
pub struct SelectToCopyController {
    enabled: bool,
    pointer_selecting: bool,
    pending: bool,
    last_copied: Option<String>,
}

impl Default for SelectToCopyController {
    fn default() -> Self {
        Self::new(true)
    }
}

impl SelectToCopyController {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            pointer_selecting: false,
            pending: false,
            last_copied: None,
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn on_pointer_down(&mut self, button: u8) {
        if button == 0 {
            self.pointer_selecting = true;
        }
    }

    /// Completes a pointer drag and returns the normalized text to copy, if any.
    pub fn on_pointer_up(&mut self, current_selection: Option<&str>) -> Option<String> {
        if !self.pointer_selecting {
            return None;
        }
        self.pointer_selecting = false;
        if self.pending {
            self.flush(current_selection)
        } else {
            None
        }
    }

    /// Handles a selection change; returns text to copy immediately when not
    /// mid-drag, or defers until [`Self::on_pointer_up`] during a drag.
    pub fn on_selection_change(&mut self, current_selection: Option<&str>) -> Option<String> {
        let Some(sel) = current_selection else {
            self.last_copied = None;
            self.pending = false;
            return None;
        };
        if sel.is_empty() {
            self.last_copied = None;
            self.pending = false;
            return None;
        }
        if !self.enabled {
            return None;
        }
        if self.pointer_selecting {
            self.pending = true;
            return None;
        }
        self.flush(Some(sel))
    }

    /// Resets drag and deduplication state.
    pub fn reset(&mut self) {
        self.pointer_selecting = false;
        self.pending = false;
        self.last_copied = None;
    }

    fn flush(&mut self, current_selection: Option<&str>) -> Option<String> {
        self.pending = false;
        if !self.enabled {
            return None;
        }
        let Some(raw) = current_selection else {
            self.last_copied = None;
            return None;
        };
        if raw.is_empty() {
            self.last_copied = None;
            return None;
        }
        let normalized = normalize_selected_text(raw);
        if normalized.trim().is_empty() {
            return None;
        }
        if self.last_copied.as_deref() == Some(normalized.as_str()) {
            return None;
        }
        self.last_copied = Some(normalized.clone());
        Some(normalized)
    }
}
