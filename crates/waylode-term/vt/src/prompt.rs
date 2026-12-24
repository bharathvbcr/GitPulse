// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The prompt of a shell that draws all of it again when the size changes.
//!
//! zsh then goes up as many rows as its prompt and the typed line took before, clears from there and
//! draws. Were those rows laid out anew meanwhile, it would come to a stop too low, and what is left
//! above it is the prompt a second time. So they stay as they are, like the line with the cursor in
//! xterm.js. Only a shell that says `OSC 133;A;redraw=1` gets this: bash draws nothing but the last line
//! again, and the text cut from the others would be lost.

use crate::screen::Screen;

/// What is known of the prompt on show; its first row is in [`Anchors`](crate::anchors::Anchors).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Prompt {
    /// The shell began to draw. What other programs print between the mark and that is not the prompt's.
    drawn: bool,
    /// Lines above the one text is typed on, known once the shell takes input.
    lines: Option<usize>,
    /// Lines down to the cursor after a resize the shell has not answered yet: a row that was full is not
    /// when the screen gets wider again, and looks like the end of a line.
    unanswered: usize,
}

/// Rows a reflow leaves alone if they are what the shell will draw again.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Held {
    /// The first row, counted from the oldest.
    pub(crate) top: usize,
    /// Lines from there to the one with the cursor. With more, another program has written below the
    /// prompt, and nobody draws that again.
    pub(crate) lines: usize,
}

impl Screen {
    /// A shell's `OSC 133`.
    pub(crate) fn shell_mark(&mut self, payload: &[u8]) {
        let mut fields = payload.split(|byte| *byte == b';');
        let begins = match fields.next() {
            Some(b"A") => fields.any(|field| field == b"redraw=1"),
            Some(b"C" | b"D") => false,
            _ => return,
        };
        self.prompt = Prompt::default();
        self.anchors.prompt = (begins && !self.alt).then(|| self.origin() + self.buf.y as u64);
    }

    /// The screen is cleared from the cursor on, which is how zsh begins to draw its prompt. It also
    /// clears what it listed below that.
    pub(crate) fn prompt_drawn(&mut self) {
        let row = self.origin() + self.buf.y as u64;
        if let Some(top) = self.anchors.prompt.as_mut().filter(|_| !self.alt) {
            if !self.prompt.drawn || row < *top {
                *top = row;
            }
            self.prompt.drawn = true;
            self.prompt.unanswered = 0;
        }
    }

    /// Lines from the prompt's first row to the cursor's.
    fn prompt_lines(&self) -> Option<usize> {
        let top = self.anchors.prompt.filter(|_| !self.alt)?;
        let top = top.checked_sub(self.evicted)? as usize;
        let rows = top + 1..=self.history_rows() + self.buf.y;
        Some(rows.filter(|row| !self.is_wrapped(*row)).count())
    }

    /// The program takes pastes in brackets: a shell's prompt is complete.
    pub(crate) fn prompt_complete(&mut self) {
        if self.prompt.lines.is_none() {
            self.prompt.lines = self.prompt_lines();
        }
    }

    /// The rows to hold in a resize, if the oldest row has the absolute number `first`.
    pub(crate) fn held(&self, first: u64) -> Option<Held> {
        Some(Held {
            top: self.anchors.prompt?.checked_sub(first)? as usize,
            lines: self.prompt.lines.unwrap_or(0).max(self.prompt.unanswered),
        })
    }

    /// The rows of the prompt were held, and wait for the shell.
    pub(crate) fn prompt_held(&mut self) {
        self.prompt.unanswered = self.prompt_lines().unwrap_or(0);
    }
}
