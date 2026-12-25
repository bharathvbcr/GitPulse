// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A shell that draws its prompt again when the width changes.
//!
//! It goes up from the cursor as many rows as its prompt and the typed text took at the *old* width, and
//! draws from there. A reflow has moved those rows meanwhile, so it would come to a stop too low and leave
//! its first copy standing above the second. How far it goes differs: zsh and fish draw all of their
//! prompt, bash its last line, and each of them all rows of a text of several lines.
//!
//! None of that has to be known here. At the resize each row of the screen gets an anchor, and until the
//! shell prints, its moves up and down count the rows there were: it arrives where that row is now.
//! Nothing is cut or held back for it, so what other programs printed is laid out like any text.
//!
//! `src/lib/terminal/promptRepaint.ts` does the same for xterm.js.

use crate::screen::Screen;

/// A shell's prompt on the normal screen.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Prompt {
    /// The shell reads a line: `OSC 133;A` or `B` came, and no `C` or `D` since.
    pub(crate) open: bool,
    /// Where the shell takes the cursor to be, as an index into [`Anchors::before`]. Not used while that
    /// is empty.
    ///
    /// [`Anchors::before`]: crate::anchors::Anchors::before
    at: usize,
}

impl Screen {
    /// A shell's `OSC 133`.
    pub(crate) fn shell_mark(&mut self, payload: &[u8]) {
        let open = match payload.split(|byte| *byte == b';').next() {
            Some(b"A" | b"B") => !self.alt,
            Some(b"C" | b"D") => false,
            _ => return,
        };
        self.prompt.open = open;
        self.repaint_begins();
    }

    /// The width is about to change. The shell answers for the rows as they are now, or for older ones if
    /// it has not answered the last change yet.
    pub(crate) fn width_changes(&mut self) {
        if self.prompt.open && !self.alt && self.anchors.before.is_empty() {
            let origin = self.origin();
            // Empty rows below the text are nobody's: a reflow may drop them or add some.
            let below = self.buf.y + 1..self.rows;
            let last = below.rev().find(|y| self.buf.rows[*y].trimmed() > 0);
            let rows = last.unwrap_or(self.buf.y) + 1;
            self.anchors.before = (origin..).take(rows).map(Some).collect();
            self.prompt.at = self.buf.y;
        }
    }

    /// Something was drawn, or the cursor placed: from here on rows are those of the new width.
    #[inline]
    pub(crate) fn repaint_begins(&mut self) {
        if !self.anchors.before.is_empty() {
            self.anchors.before = Vec::new();
        }
    }

    /// Moves the cursor by `count` rows of the old width. False if this is not a shell on its way to
    /// draw its prompt again, or it leaves the rows there were.
    pub(crate) fn move_old_rows(&mut self, count: usize, up: bool) -> bool {
        if self.anchors.before.is_empty() {
            return false;
        }
        let to = if up {
            // As the top of the screen ends any move up.
            Some(self.prompt.at.saturating_sub(count))
        } else {
            self.prompt.at.checked_add(count)
        };
        let Some(to) = to.filter(|to| *to < self.anchors.before.len()) else {
            self.repaint_begins();
            return false;
        };
        // A row that a wider screen joined to the one above has none of its own.
        let row = self.anchors.before[..=to].iter().rev().find_map(|row| *row);
        self.prompt.at = to;
        // What went into history is out of reach.
        let y = row.unwrap_or(0).saturating_sub(self.origin());
        self.buf.y = usize::try_from(y).unwrap_or(usize::MAX).min(self.rows - 1);
        true
    }
}
