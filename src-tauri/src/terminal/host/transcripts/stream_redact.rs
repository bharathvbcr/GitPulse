// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Credentials taken out of a session's output before it is saved.
//!
//! The rules (`ledger::redact`) read text; a terminal's output is text with
//! escape sequences in it. So the output is read as a terminal reads it, into
//! what is printed and what is not, and the rules see only what is printed. A
//! colour code neither hides a secret nor is taken for part of one, and what is
//! removed is the secret's own characters: every escape sequence stays, in
//! order, with [`REDACTED`] where the secret began.
//!
//! **Segments.** Text is joined across what does not move the cursor (colours,
//! titles, modes) and cut wherever the next character is printed somewhere else:
//! a line's end, a cursor move, an erase. A rule sees one segment at a time, so a
//! value ends there too and one secret never takes the rest of a screen with it.
//!
//! **What this misses**, because it reads the bytes and not the screen they
//! draw: a secret, or a name and its value, drawn in parts with cursor moves
//! between them (some full-screen programs, a line being edited key by key),
//! one wrapped onto a second line by the program, one encoded in some other form
//! (base64, an image), a private key's lines without its first line, and any
//! secret with no name beside it and no known shape.

use super::key_marker;
use crate::ledger::redact::{may_hold_secret, merged, secret_spans, SecretSpan, REDACTED};
use crate::terminal::orchestrate::session_token_spans;
use std::ops::Range;

/// Most bytes of an unfinished segment held back. A longer one is saved in
/// pieces.
const HELD_MAX: usize = 16 * 1024;
/// How much of a long segment stays held after a piece of it is saved, so what
/// crosses the cut is still seen whole.
const OVERLAP: usize = 4 * 1024;
/// The least a cut has to save, so a long segment costs time in proportion.
const CUT_MIN: usize = HELD_MAX / 4;
/// Longest control sequence read as one; a longer one is not a sequence.
const SEQUENCE_MAX: usize = 256;
/// The least base64 at a line's end that is taken for a line of a private key,
/// and how many other lines in a row end the key.
const KEY_LINE_MIN: usize = 16;
const KEY_GAP_MAX: u8 = 4;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
enum State {
    /// Printing.
    #[default]
    Ground,
    /// After `ESC`, which is at this offset.
    Escape(usize),
    /// In a control sequence whose `ESC` is at this offset.
    Control(usize),
    /// In a string (a title, a link, an image) whose text starts at `text`.
    /// `osc` ones also end at a bell.
    Text { text: usize, osc: bool },
    /// After an `ESC` in that string.
    TextEscape { text: usize, osc: bool },
}

/// What of a secret goes on past a piece already saved.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
enum Carry {
    #[default]
    Nothing,
    /// To the end of the word.
    Word,
    /// To the private key's last line.
    Key,
}

#[derive(Debug, Clone, Copy, Default)]
struct KeyLines {
    /// Lines in a row that were not the key's.
    others: u8,
    /// The line before was one of the key's, so a short one is its last.
    after_line: bool,
}

#[derive(Debug, Clone, Default)]
pub(super) struct StreamRedactor {
    /// What is held, as printed.
    raw: Vec<u8>,
    /// Its printed characters alone, with a line feed at each segment's end.
    view: Vec<u8>,
    /// Where each unbroken run of `view` starts there, and in `raw`.
    runs: Vec<(usize, usize)>,
    /// Where each finished segment ends: in `raw`, past what ended it, and in
    /// `view`, past its line feed.
    ends: Vec<(usize, usize)>,
    /// The text of each finished string, in `raw`.
    strings: Vec<Range<usize>>,
    state: State,
    /// Where in `raw` a colour sequence ended with nothing after it yet.
    coloured: Option<usize>,
    carry: Carry,
    /// The unfinished string is one a secret was found in when a piece of it
    /// was saved. The rest of it goes too.
    string_hidden: bool,
    key: Option<KeyLines>,
}

impl StreamRedactor {
    /// For output that starts inside a private key.
    pub(super) fn inside_key() -> Self {
        Self {
            carry: Carry::Key,
            key: Some(KeyLines::default()),
            ..Self::default()
        }
    }

    /// Takes the next chunk and returns what may be saved now.
    pub(super) fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(chunk.len() + self.raw.len());
        for piece in chunk.chunks(HELD_MAX) {
            self.read(piece);
            self.save_finished(&mut out);
            while self.raw.len() >= HELD_MAX {
                self.save_piece(&mut out);
            }
        }
        out
    }

    /// Lets go of what is held, redacted, because something else is about to be
    /// written after it (a gap marker).
    pub(super) fn flush(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        self.end_text();
        self.end_segment();
        self.save_finished(&mut out);
        out
    }

    /// The last of the output, when the session or the host ends.
    pub(super) fn finish(mut self) -> Vec<u8> {
        self.flush()
    }

    /// What is held, as it would be saved if the output ended here. The
    /// redactor itself is left as it is.
    #[cfg(test)]
    pub(super) fn held(&self) -> Vec<u8> {
        self.clone().finish()
    }

    /// Bytes of output taken in and not yet given back.
    pub(super) fn held_len(&self) -> usize {
        self.raw.len()
    }

    // -- reading what a terminal would print ---------------------------------

    fn read(&mut self, bytes: &[u8]) {
        let mut at = 0;
        while at < bytes.len() {
            if self.state == State::Ground {
                let printed = bytes[at..]
                    .iter()
                    .position(|b| (*b < 0x20 && *b != b'\t') || *b == 0x7f)
                    .unwrap_or(bytes.len() - at);
                if printed > 0 {
                    self.print(&bytes[at..at + printed]);
                    at += printed;
                    continue;
                }
            }
            self.control(bytes[at]);
            at += 1;
        }
    }

    fn print(&mut self, text: &[u8]) {
        let here = (self.view.len(), self.raw.len());
        // Goes on from the run before when nothing was between them, not even
        // a segment's end: the segments before are dropped with their runs.
        let follows = self.view.last() != Some(&b'\n')
            && self
                .runs
                .last()
                .is_some_and(|(view, raw)| here.0 - view == here.1 - raw);
        if !follows {
            self.runs.push(here);
        }
        self.view.extend_from_slice(text);
        self.raw.extend_from_slice(text);
        self.coloured = None;
    }

    fn control(&mut self, byte: u8) {
        self.raw.push(byte);
        let here = self.raw.len();
        match self.state {
            State::Ground => match byte {
                0x1b => self.state = State::Escape(here - 1),
                b'\n' | b'\r' | 0x08 | 0x0b | 0x0c => self.end_segment(),
                _ => {}
            },
            State::Escape(start) => match byte {
                b'[' => self.state = State::Control(start),
                b']' => {
                    self.state = State::Text {
                        text: here,
                        osc: true,
                    }
                }
                b'P' | b'X' | b'^' | b'_' => {
                    self.state = State::Text {
                        text: here,
                        osc: false,
                    }
                }
                // Intermediates, as in `ESC ( B`.
                0x20..=0x2f if here - start <= SEQUENCE_MAX => {}
                // Cursor saved, restored or moved, or the terminal reset. Not
                // after an intermediate, where the same byte means a font.
                b'7' | b'8' | b'D' | b'E' | b'M' | b'c' if here - start == 2 => {
                    self.state = State::Ground;
                    self.end_segment();
                }
                // The other sequences of two that are in use, and a font's name.
                b'=' | b'>' | b'H' | b'Z' => self.state = State::Ground,
                0x30..=0x7e if here - start > 2 => self.state = State::Ground,
                // Not a sequence. The character may begin a secret.
                _ => self.again(byte),
            },
            State::Control(start) => match byte {
                0x20..=0x3f if here - start <= SEQUENCE_MAX => {}
                0x40..=0x7e => {
                    self.state = State::Ground;
                    self.end_control(start);
                }
                _ => self.again(byte),
            },
            State::Text { text, osc } => match byte {
                0x07 if osc => self.end_string(text, here - 1),
                0x18 | 0x1a => self.end_string(text, here - 1),
                0x1b => self.state = State::TextEscape { text, osc },
                _ => {}
            },
            State::TextEscape { text, .. } => {
                self.end_string(text, here - 2);
                // Anything but the string's own end starts a sequence.
                if byte != b'\\' {
                    self.raw.pop();
                    self.state = State::Escape(here - 2);
                    self.control(byte);
                }
            }
        }
    }

    /// `byte` does not go on the sequence it is in: that one is over, and the
    /// byte is read on its own.
    fn again(&mut self, byte: u8) {
        self.raw.pop();
        self.state = State::Ground;
        self.read(&[byte]);
    }

    fn end_control(&mut self, start: usize) {
        let body = &self.raw[start + 2..];
        let (parameters, last) = body.split_at(body.len() - 1);
        let private = matches!(parameters.first(), Some(b'<'..=b'?'));
        let whole_screen = || {
            parameters[1..]
                .split(|b| *b == b';')
                .any(|mode| matches!(mode, b"47" | b"1047" | b"1049"))
        };
        let moves = match last[0] {
            b'm' => {
                self.coloured = Some(self.raw.len());
                return;
            }
            // `grep` and `gcc` erase the rest of the line after every colour.
            // The next character is printed right after the last one.
            b'K' if matches!(parameters, b"" | b"0") => self.coloured != Some(start),
            b'h' | b'l' => private && whole_screen(),
            b'c' | b'g' | b'n' | b'p' | b'q' | b't' => false,
            b'u' => !private,
            _ => true,
        };
        if moves {
            self.end_segment();
        }
    }

    fn end_string(&mut self, text: usize, end: usize) {
        self.strings.push(text..end);
        self.state = State::Ground;
    }

    /// The secrets in the text of the string `text`.
    fn string_cuts(&self, text: &Range<usize>, mut found: impl FnMut(Range<usize>)) {
        if self.string_hidden && self.strings.first() == Some(text) {
            found(0..text.len());
        } else {
            string_secrets(&self.raw[text.clone()], found);
        }
    }

    /// Ends whatever sequence is unfinished, as if the output stopped here.
    fn end_text(&mut self) {
        if let State::Text { text, .. } | State::TextEscape { text, .. } = self.state {
            self.strings.push(text..self.raw.len());
        }
        self.state = State::Ground;
    }

    fn end_segment(&mut self) {
        self.view.push(b'\n');
        self.ends.push((self.raw.len(), self.view.len()));
        self.coloured = None;
    }

    // -- saving ---------------------------------------------------------------

    /// Moves every finished segment to `out`, redacted.
    fn save_finished(&mut self, out: &mut Vec<u8>) {
        let Some(&(raw_end, view_end)) = self.ends.last() else {
            return;
        };
        let clean = self.key.is_none()
            && self.carry == Carry::Nothing
            && !self.string_hidden
            && !may_hold_secret(&self.view[..view_end])
            && self
                .strings
                .iter()
                .all(|text| !holds_something(&self.raw[text.clone()]));
        if clean {
            out.extend_from_slice(&self.raw[..raw_end]);
        } else {
            let mut from = 0;
            let mut secrets = Vec::new();
            for (_, end) in std::mem::take(&mut self.ends) {
                // Without the line feed that ends it.
                secrets.extend(self.segment_secrets(from..end - 1).0);
                self.carry = Carry::Nothing;
                from = end;
            }
            self.save(raw_end, &secrets, out);
            self.string_hidden = false;
        }
        self.drop_first(raw_end, view_end);
    }

    /// Saves the first part of a segment that is too long to hold.
    fn save_piece(&mut self, out: &mut Vec<u8>) {
        let raw_len = self.raw.len();
        let target = raw_len - OVERLAP;
        // Nothing but the text of one long string (an image): it is cut itself.
        if let State::Text { text, osc } | State::TextEscape { text, osc } = self.state {
            if text <= target {
                let mut secret = None;
                string_secrets(&self.raw[text..], |found| {
                    if found.end > target - text {
                        secret.get_or_insert(text + found.start);
                    }
                });
                let hidden = self.string_hidden || secret.is_some();
                self.strings.push(text..target);
                let (secrets, _) = self.segment_secrets(0..self.view.len());
                self.save(target, &secrets, out);
                self.string_hidden = hidden;
                self.drop_first(target, self.view.len());
                self.state = match self.state {
                    State::TextEscape { .. } => State::TextEscape { text: 0, osc },
                    _ => State::Text { text: 0, osc },
                };
                return;
            }
        }
        let (secrets, wholes) = self.segment_secrets(0..self.view.len());
        // Where the unfinished sequence starts, which is never cut.
        let sequence = match self.state {
            State::Ground => raw_len,
            State::Escape(start) | State::Control(start) => start,
            State::Text { text, .. } | State::TextEscape { text, .. } => text - 2,
        };
        let mut cut = self.view_offset(target);
        while cut > 0 && self.view.get(cut).is_some_and(|b| b & 0xc0 == 0x80) {
            cut -= 1;
        }
        let mut carried = Carry::Nothing;
        if let Some(whole) = wholes.iter().find(|w| w.start < cut && cut < w.end) {
            if self.raw_offset(whole.start) >= CUT_MIN {
                cut = whole.start;
            } else {
                cut = whole.end;
                if cut == self.view.len() {
                    let lower = String::from_utf8_lossy(&self.view).to_ascii_lowercase();
                    let open = self.carry == Carry::Key && key_marker(&lower, "-----end").is_none();
                    carried = if open || opens_key(&lower) {
                        Carry::Key
                    } else {
                        Carry::Word
                    };
                }
            }
        }
        let raw_cut = if cut == self.view.len() || self.raw_offset(cut) < CUT_MIN {
            sequence
        } else {
            self.raw_offset(cut)
        };
        self.save(raw_cut, &secrets, out);
        let rest = self.raw.split_off(raw_cut);
        let key = self.key;
        *self = Self {
            carry: carried,
            key,
            ..Self::default()
        };
        self.read(&rest);
        // A sequence that alone is too long to hold is not one.
        if self.raw.len() >= HELD_MAX {
            self.end_text();
            let (len, view) = (self.raw.len(), self.view.len());
            self.save(len, &[], out);
            self.drop_first(len, view);
        }
    }

    /// The secrets in one segment of `view`, and in each what it was known by.
    fn segment_secrets(&mut self, segment: Range<usize>) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
        // One byte of text for each byte of output, so offsets agree.
        let mut text = String::with_capacity(segment.len());
        for chunk in self.view[segment.clone()].utf8_chunks() {
            text.push_str(chunk.valid());
            text.extend(chunk.invalid().iter().map(|_| '?'));
        }
        let mut found = Vec::new();
        let mut from = 0;
        let mask = |range: Range<usize>| SecretSpan {
            secret: range.clone(),
            whole: range,
        };
        match self.carry {
            Carry::Nothing => {}
            Carry::Word => {
                from = text
                    .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ','))
                    .unwrap_or(text.len());
                found.push(mask(0..from));
            }
            Carry::Key => {
                from = match key_marker(&text.to_ascii_lowercase(), "-----end") {
                    Some((_, end)) => {
                        self.key = None;
                        end
                    }
                    None => text.len(),
                };
                found.push(mask(0..from));
            }
        }
        if let Some(line) = self.key_line(&text[from..]) {
            found.push(mask(from + line.start..from + line.end));
            from += line.end;
        }
        let rest = &text[from..];
        if may_hold_secret(rest.as_bytes()) {
            let tokens = session_token_spans(rest).map(mask);
            found.extend(
                secret_spans(rest)
                    .into_iter()
                    .chain(tokens)
                    .map(|span| SecretSpan {
                        secret: from + span.secret.start..from + span.secret.end,
                        whole: from + span.whole.start..from + span.whole.end,
                    }),
            );
            if self.key.is_none() && opens_key(&rest.to_ascii_lowercase()) {
                self.key = Some(KeyLines::default());
            }
        }
        let place = |range: Range<usize>| segment.start + range.start..segment.start + range.end;
        merged(found)
            .into_iter()
            .map(|span| (place(span.secret), place(span.whole)))
            .unzip()
    }

    /// The part of `text` that belongs to the private key being printed, if one
    /// is. The key ends with its last line, or once other lines follow.
    fn key_line(&mut self, text: &str) -> Option<Range<usize>> {
        let mut key = self.key?;
        if text.trim().is_empty() {
            return None;
        }
        let marker = key_marker(&text.to_ascii_lowercase(), "-----end");
        let body = &text[..marker.map_or(text.len(), |(start, _)| start)];
        let line = key_body(body, key.after_line);
        if let Some((start, end)) = marker {
            self.key = None;
            return Some(line.map_or(start, |line| line.start)..end);
        }
        key.after_line = line.as_ref().is_some_and(|l| l.len() >= KEY_LINE_MIN);
        key.others = if line.is_some() { 0 } else { key.others + 1 };
        self.key = (key.others < KEY_GAP_MAX).then_some(key);
        line
    }

    /// Writes the first `raw_end` bytes held to `out` without the secrets,
    /// which are in `view`, or those in the text of a string.
    fn save(&self, raw_end: usize, secrets: &[Range<usize>], out: &mut Vec<u8>) {
        let mut cuts: Vec<(Range<usize>, bool)> = Vec::new();
        for secret in secrets {
            let mut at = secret.start;
            while at < secret.end {
                let run = self.runs.partition_point(|(view, _)| *view <= at) - 1;
                let next = self.runs.get(run + 1).map_or(usize::MAX, |(view, _)| *view);
                let end = secret.end.min(next);
                let (view, raw) = self.runs[run];
                cuts.push((raw + at - view..raw + end - view, at == secret.start));
                at = end;
            }
        }
        for text in &self.strings {
            self.string_cuts(text, |secret| {
                cuts.push((text.start + secret.start..text.start + secret.end, true));
            });
        }
        cuts.sort_by_key(|(range, _)| range.start);
        let mut at = 0;
        for (range, first) in cuts {
            if range.start >= raw_end {
                break;
            }
            out.extend_from_slice(&self.raw[at..range.start]);
            if first {
                out.extend_from_slice(REDACTED.as_bytes());
            }
            at = range.end.min(raw_end);
        }
        out.extend_from_slice(&self.raw[at..raw_end]);
    }

    /// Forgets the first `raw` bytes held, whose text is the first `view`.
    fn drop_first(&mut self, raw: usize, view: usize) {
        self.raw.drain(..raw);
        self.view.drain(..view);
        self.ends.clear();
        self.strings.retain(|text| text.start >= raw);
        for text in &mut self.strings {
            *text = text.start - raw..text.end - raw;
        }
        // What is left is less than one segment: its runs all start after.
        self.runs.retain(|(run, _)| *run >= view);
        for (in_view, in_raw) in &mut self.runs {
            *in_view -= view;
            *in_raw -= raw;
        }
        self.coloured = self.coloured.and_then(|at| at.checked_sub(raw));
        match &mut self.state {
            State::Ground => {}
            State::Escape(at)
            | State::Control(at)
            | State::Text { text: at, .. }
            | State::TextEscape { text: at, .. } => *at = at.saturating_sub(raw),
        }
    }

    /// How much of `view` is printed before `raw` offset `at`.
    fn view_offset(&self, at: usize) -> usize {
        let next = self.runs.partition_point(|(_, raw)| *raw <= at);
        let end = self
            .runs
            .get(next)
            .map_or(self.view.len(), |(view, _)| *view);
        match next.checked_sub(1).map(|run| self.runs[run]) {
            Some((view, raw)) => (view + at - raw).min(end),
            None => 0,
        }
    }

    /// Where the `view` offset `at` is in `raw`.
    fn raw_offset(&self, at: usize) -> usize {
        let next = self.runs.partition_point(|(view, _)| *view <= at);
        next.checked_sub(1).map_or(0, |run| {
            let (view, raw) = self.runs[run];
            raw + at - view
        })
    }
}

/// Whether the text of a string is worth looking into.
fn holds_something(text: &[u8]) -> bool {
    text.starts_with(b"52;") || may_hold_secret(text)
}

/// The secrets in the text of a string, each line on its own. What a program
/// puts on the clipboard (`52`) is base64, which no rule reads, and is there to
/// be pasted, not seen: it goes whole.
fn string_secrets(text: &[u8], mut found: impl FnMut(Range<usize>)) {
    if text.starts_with(b"52;") {
        if let Some(second) = text[3..].iter().position(|b| *b == b';') {
            let from = 3 + second + 1;
            if !matches!(&text[from..], b"" | b"?") {
                found(from..text.len());
            }
        }
        return;
    }
    if !may_hold_secret(text) {
        return;
    }
    let mut start = 0;
    for line in text.split(|b| matches!(b, b'\n' | b'\r')) {
        let clean: String = line
            .utf8_chunks()
            .flat_map(|chunk| {
                chunk
                    .valid()
                    .chars()
                    .chain(chunk.invalid().iter().map(|_| '?'))
            })
            .collect();
        let spans = secret_spans(&clean);
        let spans = spans.into_iter().map(|span| span.secret);
        for secret in spans.chain(session_token_spans(&clean)) {
            found(start + secret.start..start + secret.end);
        }
        start += line.len() + 1;
    }
}

/// Whether a private key's first line is in `lower` with no last one after it.
fn opens_key(lower: &str) -> bool {
    let mut from = 0;
    while let Some((_, begun)) = key_marker(&lower[from..], "-----begin") {
        from += begun;
        match key_marker(&lower[from..], "-----end") {
            Some((_, end)) => from += end,
            None => return true,
        }
    }
    false
}

/// The base64 at the end of a private key's line, after whatever numbers it or
/// says which file it is from. `last` also takes a short one that is all there
/// is on its line.
fn key_body(text: &str, last: bool) -> Option<Range<usize>> {
    let mut end = text.len();
    loop {
        let line = text[..end].trim_end_matches(|c: char| {
            c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | '\\')
        });
        // A line break written out, as in a JSON string.
        let line = line
            .strip_suffix("\\n")
            .or_else(|| line.strip_suffix("\\r"))
            .unwrap_or(line);
        // A string joined to the next.
        let line = line
            .strip_suffix('+')
            .filter(|rest| rest.ends_with([' ', '"', '\'']))
            .unwrap_or(line);
        if line.len() == end {
            break;
        }
        end = line.len();
    }
    let start = text[..end]
        .rfind(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=')))
        .map_or(0, |at| {
            at + text[at..].chars().next().map_or(1, char::len_utf8)
        });
    let alone = text[..start].trim().is_empty();
    (end - start >= KEY_LINE_MIN || (last && alone && end > start)).then_some(start..end)
}

#[cfg(test)]
#[path = "stream_redact_tests.rs"]
mod tests;
