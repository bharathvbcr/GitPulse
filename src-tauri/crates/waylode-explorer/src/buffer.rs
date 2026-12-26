// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The editable text behind a native editor view.
//!
//! Text is one string per line, so typing touches one line and a newline moves
//! line handles, never file content. Each line remembers its own ending, which
//! is what lets a CRLF or mixed file be saved without rewriting lines nobody
//! edited. UTF-16 offsets are over the text as displayed: one unit per line
//! break, whatever the file uses.

use std::ops::Range;

/// Undo steps kept. Older ones are counted in [`TextBuffer::dropped_undo`].
pub const MAX_UNDO_STEPS: usize = 5_000;
/// Text the undo history may hold; the latest step is kept whatever its size.
pub const MAX_UNDO_BYTES: usize = 64 * 1024 * 1024;

const BOM: char = '\u{feff}';
const ZWJ: char = '\u{200d}';

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    CrLf,
}

impl LineEnding {
    fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::CrLf => "\r\n",
        }
    }
}

/// A line, and a byte column in it that is always a character boundary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Position {
    pub line: usize,
    pub column: usize,
}

impl Position {
    pub fn new(line: usize, column: usize) -> Self {
        Self { line, column }
    }
}

/// `head` is the cursor; `anchor` is where the selection began.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    pub anchor: Position,
    pub head: Position,
}

impl Selection {
    pub fn is_empty(self) -> bool {
        self.anchor == self.head
    }

    pub fn start(self) -> Position {
        self.anchor.min(self.head)
    }

    pub fn end(self) -> Position {
        self.anchor.max(self.head)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    Left,
    Right,
    Up,
    Down,
    WordLeft,
    WordRight,
    /// First non-blank character, then column 0.
    LineStart,
    LineEnd,
    DocumentStart,
    DocumentEnd,
    PageUp(usize),
    PageDown(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndentStyle {
    Tabs,
    Spaces(usize),
}

impl IndentStyle {
    fn unit(self) -> String {
        match self {
            Self::Tabs => "\t".to_string(),
            Self::Spaces(width) => " ".repeat(width.max(1)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Line {
    text: String,
    utf16_len: usize,
    /// `None` only on the last line.
    ending: Option<LineEnding>,
}

impl Line {
    fn new(text: String, ending: Option<LineEnding>) -> Self {
        Self {
            utf16_len: utf16_len(&text),
            text,
            ending,
        }
    }

    fn saved_len(&self) -> usize {
        self.text.len() + self.ending.map_or(0, |ending| ending.as_str().len())
    }

    fn utf16_at(&self, column: usize) -> usize {
        if self.utf16_len == self.text.len() {
            column
        } else {
            utf16_len(&self.text[..column])
        }
    }

    /// Rounds down when `units` lands inside a surrogate pair.
    fn column_at(&self, units: usize) -> usize {
        if units >= self.utf16_len {
            return self.text.len();
        }
        if self.utf16_len == self.text.len() {
            return units;
        }
        let mut seen = 0;
        for (at, c) in self.text.char_indices() {
            seen += c.len_utf16();
            if seen > units {
                return at;
            }
        }
        self.text.len()
    }
}

fn utf16_len(text: &str) -> usize {
    if text.is_ascii() {
        text.len()
    } else {
        text.chars().map(char::len_utf16).sum()
    }
}

/// A run of text cut at its line breaks. The last piece has no ending.
type Fragment = Vec<(String, Option<LineEnding>)>;

#[derive(Clone, Debug)]
struct Change {
    start: Position,
    removed: Fragment,
    inserted: Fragment,
}

#[derive(Clone, Debug)]
struct UndoStep {
    changes: Vec<Change>,
    selection_before: Selection,
    selection_after: Selection,
    state_before: u64,
    state_after: u64,
    bytes: usize,
}

/// What an edit may merge with to form one undo step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditKind {
    Typing,
    DeleteBack,
    DeleteForward,
    Composition,
    Single,
}

#[derive(Clone, Debug)]
pub struct TextBuffer {
    lines: Vec<Line>,
    selection: Selection,
    /// Column, in user-perceived characters, that vertical moves aim for.
    goal: Option<usize>,
    marked: Option<(Position, Position)>,
    indent: IndentStyle,
    ending: LineEnding,
    has_bom: bool,
    undo: Vec<UndoStep>,
    redo: Vec<UndoStep>,
    undo_bytes: usize,
    dropped_undo: usize,
    /// The kind the next edit may join, if it is the same.
    open: Option<EditKind>,
    state: u64,
    next_state: u64,
    base: String,
    base_state: Option<u64>,
    /// Bytes [`Self::to_saved`] would write, without the byte order mark.
    saved_len: usize,
}

fn end_of(start: Position, fragment: &Fragment) -> Position {
    let last = fragment.last().map_or(0, |(text, _)| text.len());
    match fragment.len() {
        0 | 1 => Position::new(start.line, start.column + last),
        count => Position::new(start.line + count - 1, last),
    }
}

fn weight(fragment: &Fragment) -> usize {
    fragment.iter().map(|(text, _)| text.len() + 2).sum()
}

fn leading_whitespace(text: &str) -> usize {
    text.len() - text.trim_start_matches([' ', '\t']).len()
}

impl TextBuffer {
    pub fn new(text: &str) -> Self {
        let (has_bom, body) = match text.strip_prefix(BOM) {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        let mut lines = Vec::new();
        let mut crlf = 0;
        let mut rest = body;
        while let Some(at) = rest.find('\n') {
            let line = &rest[..at];
            let (line, ending) = match line.strip_suffix('\r') {
                Some(line) => (line, LineEnding::CrLf),
                None => (line, LineEnding::Lf),
            };
            crlf += usize::from(ending == LineEnding::CrLf);
            lines.push(Line::new(line.to_string(), Some(ending)));
            rest = &rest[at + 1..];
        }
        lines.push(Line::new(rest.to_string(), None));
        let ending = if crlf * 2 > lines.len() - 1 {
            LineEnding::CrLf
        } else {
            LineEnding::Lf
        };
        Self {
            indent: detect_indent(&lines),
            lines,
            selection: Selection::default(),
            goal: None,
            marked: None,
            ending,
            has_bom,
            undo: Vec::new(),
            redo: Vec::new(),
            undo_bytes: 0,
            dropped_undo: 0,
            open: None,
            state: 0,
            next_state: 1,
            base: body.to_string(),
            base_state: Some(0),
            saved_len: body.len(),
        }
    }

    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// A line without its ending; empty past the end.
    pub fn line(&self, index: usize) -> &str {
        self.lines.get(index).map_or("", |line| &line.text)
    }

    pub fn end(&self) -> Position {
        let line = self.lines.len() - 1;
        Position::new(line, self.lines[line].text.len())
    }

    /// The ending new lines get: the one most of the file uses.
    pub fn line_ending(&self) -> LineEnding {
        self.ending
    }

    pub fn indent_style(&self) -> IndentStyle {
        self.indent
    }

    pub fn set_indent_style(&mut self, indent: IndentStyle) {
        self.indent = indent;
    }

    /// The text as displayed, with `\n` breaks.
    pub fn text(&self) -> String {
        self.text_in(Position::default(), self.end())
    }

    fn text_in(&self, start: Position, end: Position) -> String {
        if start.line == end.line {
            return self.lines[start.line].text[start.column..end.column].to_string();
        }
        let mut out = self.lines[start.line].text[start.column..].to_string();
        for line in &self.lines[start.line + 1..end.line] {
            out.push('\n');
            out.push_str(&line.text);
        }
        out.push('\n');
        out.push_str(&self.lines[end.line].text[..end.column]);
        out
    }

    /// The bytes to write to disk: original endings and byte order mark.
    pub fn to_saved(&self) -> String {
        let mut out = String::with_capacity(self.saved_len + 3);
        if self.has_bom {
            out.push(BOM);
        }
        self.write_body(&mut out);
        out
    }

    fn write_body(&self, out: &mut String) {
        for line in &self.lines {
            out.push_str(&line.text);
            if let Some(ending) = line.ending {
                out.push_str(ending.as_str());
            }
        }
    }

    /// Whether the content differs from the base. Typing something and
    /// deleting it again is not a change, however it was undone.
    pub fn is_dirty(&self) -> bool {
        if self.base_state == Some(self.state) {
            return false;
        }
        if self.saved_len != self.base.len() {
            return true;
        }
        let mut rest = self.base.as_str();
        !self.lines.iter().all(|line| {
            let after = rest
                .strip_prefix(line.text.as_str())
                .and_then(|rest| rest.strip_prefix(line.ending.map_or("", LineEnding::as_str)));
            rest = after.unwrap_or(rest);
            after.is_some()
        })
    }

    /// The content now on disk is the content here.
    pub fn mark_saved(&mut self) {
        let mut base = String::with_capacity(self.saved_len);
        self.write_body(&mut base);
        self.base = base;
        self.base_state = Some(self.state);
        self.open = None;
    }

    /// The file changed on disk under this buffer: compare against that, and
    /// keep the text and its history.
    pub fn set_base(&mut self, text: &str) {
        self.base = text.strip_prefix(BOM).unwrap_or(text).to_string();
        self.base_state = None;
        self.open = None;
    }

    // Positions

    /// The nearest valid position at or before `position`, never inside a
    /// character or a combining sequence.
    pub fn clamp(&self, position: Position) -> Position {
        let Some(line) = self.lines.get(position.line) else {
            return self.end();
        };
        Position::new(
            position.line,
            floor_grapheme(&line.text, position.column.min(line.text.len())),
        )
    }

    pub fn utf16_len(&self) -> usize {
        self.lines
            .iter()
            .map(|line| line.utf16_len + 1)
            .sum::<usize>()
            - 1
    }

    pub fn position_to_utf16(&self, position: Position) -> usize {
        let position = self.clamp(position);
        self.to_utf16(position)
    }

    fn to_utf16(&self, position: Position) -> usize {
        let before: usize = self.lines[..position.line]
            .iter()
            .map(|line| line.utf16_len + 1)
            .sum();
        before + self.lines[position.line].utf16_at(position.column)
    }

    /// Past the end answers with the end; inside a surrogate pair rounds down.
    pub fn utf16_to_position(&self, mut offset: usize) -> Position {
        for (index, line) in self.lines.iter().enumerate() {
            if offset <= line.utf16_len {
                return Position::new(index, line.column_at(offset));
            }
            offset -= line.utf16_len + 1;
        }
        self.end()
    }

    pub fn text_in_utf16(&self, range: Range<usize>) -> String {
        let (start, end) = self.span(range);
        self.text_in(start, end)
    }

    fn span(&self, range: Range<usize>) -> (Position, Position) {
        let start = self.utf16_to_position(range.start);
        (start, self.utf16_to_position(range.end).max(start))
    }

    // Selection and movement

    pub fn selection(&self) -> Selection {
        self.selection
    }

    pub fn cursor(&self) -> Position {
        self.selection.head
    }

    /// The selection as UTF-16 offsets, and whether the cursor is at its start.
    pub fn selection_utf16(&self) -> (Range<usize>, bool) {
        let Selection { anchor, head } = self.selection;
        let range = self.to_utf16(self.selection.start())..self.to_utf16(self.selection.end());
        (range, head < anchor)
    }

    pub fn selected_text(&self) -> String {
        self.text_in(self.selection.start(), self.selection.end())
    }

    /// Any deliberate move ends the undo step and an IME composition.
    fn place(&mut self, selection: Selection) {
        self.selection = selection;
        self.goal = None;
        self.open = None;
        self.marked = None;
    }

    pub fn set_cursor(&mut self, position: Position) {
        self.set_selection(position, position);
    }

    pub fn set_selection(&mut self, anchor: Position, head: Position) {
        self.place(Selection {
            anchor: self.clamp(anchor),
            head: self.clamp(head),
        });
    }

    pub fn select_all(&mut self) {
        self.place(Selection {
            anchor: Position::default(),
            head: self.end(),
        });
    }

    /// Selects the word, or run of punctuation or blanks, at a position.
    pub fn select_word(&mut self, position: Position) {
        let at = self.clamp(position);
        let text = self.line(at.line);
        let after = text[at.column..].chars().next();
        let before = text[..at.column].chars().next_back();
        // A double-click just past a word means that word.
        let class = match (after.map(class_of), before.map(class_of)) {
            (Some(Class::Word), _) | (Some(_), None) => after.map(class_of),
            (_, Some(Class::Word)) | (None, _) => before.map(class_of),
            (class, _) => class,
        };
        let Some(class) = class else {
            self.set_cursor(at);
            return;
        };
        let start = run_start(text, at.column, class);
        let end = run_end(text, at.column, class);
        self.set_selection(Position::new(at.line, start), Position::new(at.line, end));
    }

    /// Moves the cursor; `extend` keeps the anchor, as Shift does.
    pub fn move_cursor(&mut self, motion: Motion, extend: bool) {
        let selection = self.selection;
        let goal = self.goal;
        let mut next_goal = None;
        let head = match motion {
            Motion::Left if !extend && !selection.is_empty() => selection.start(),
            Motion::Right if !extend && !selection.is_empty() => selection.end(),
            Motion::Up | Motion::Down | Motion::PageUp(_) | Motion::PageDown(_) => {
                let head = selection.head;
                let column =
                    goal.unwrap_or_else(|| grapheme_count(&self.line(head.line)[..head.column]));
                next_goal = Some(column);
                self.vertical(head, motion, column)
            }
            _ => self.target(selection.head, motion),
        };
        let anchor = if extend { selection.anchor } else { head };
        self.place(Selection { anchor, head });
        self.goal = next_goal;
    }

    fn vertical(&self, from: Position, motion: Motion, column: usize) -> Position {
        let (up, count) = match motion {
            Motion::Up => (true, 1),
            Motion::PageUp(count) => (true, count),
            Motion::PageDown(count) => (false, count),
            _ => (false, 1),
        };
        let line = if up {
            match from.line {
                0 => return Position::default(),
                line => line.saturating_sub(count),
            }
        } else {
            let last = self.lines.len() - 1;
            if from.line == last {
                return self.end();
            }
            from.line.saturating_add(count).min(last)
        };
        Position::new(line, grapheme_column(self.line(line), column))
    }

    fn target(&self, from: Position, motion: Motion) -> Position {
        let Position { line, column } = from;
        let text = self.line(line);
        match motion {
            Motion::Left | Motion::WordLeft if column == 0 => match line {
                0 => from,
                _ => Position::new(line - 1, self.line(line - 1).len()),
            },
            Motion::Right | Motion::WordRight if column == text.len() => {
                if line + 1 < self.lines.len() {
                    Position::new(line + 1, 0)
                } else {
                    from
                }
            }
            Motion::Left => Position::new(line, previous_grapheme(text, column)),
            Motion::Right => Position::new(line, next_grapheme(text, column)),
            Motion::WordLeft => Position::new(line, word_left(text, column)),
            Motion::WordRight => Position::new(line, word_right(text, column)),
            Motion::LineStart => {
                let indent = leading_whitespace(text);
                Position::new(line, if column == indent { 0 } else { indent })
            }
            Motion::LineEnd => Position::new(line, text.len()),
            Motion::DocumentStart => Position::default(),
            Motion::DocumentEnd => self.end(),
            Motion::Up | Motion::Down | Motion::PageUp(_) | Motion::PageDown(_) => {
                let goal = grapheme_count(&text[..column]);
                self.vertical(from, motion, goal)
            }
        }
    }

    // Editing

    fn fragment(&self, text: &str) -> Fragment {
        let mut pieces = Vec::new();
        let mut rest = text;
        while let Some(at) = rest.find(['\n', '\r']) {
            pieces.push((rest[..at].to_string(), Some(self.ending)));
            let skip = if rest[at..].starts_with("\r\n") { 2 } else { 1 };
            rest = &rest[at + skip..];
        }
        pieces.push((rest.to_string(), None));
        pieces
    }

    /// Replaces a span and returns what was there. Records nothing.
    fn splice(&mut self, start: Position, end: Position, new: &Fragment) -> Fragment {
        if let (true, [(text, _)]) = (start.line == end.line, new.as_slice()) {
            let line = &mut self.lines[start.line];
            let removed = line.text[start.column..end.column].to_string();
            line.text.replace_range(start.column..end.column, text);
            line.utf16_len = line.utf16_len + utf16_len(text) - utf16_len(&removed);
            self.saved_len = self.saved_len + text.len() - removed.len();
            return vec![(removed, None)];
        }
        let old = &self.lines[start.line..=end.line];
        self.saved_len -= old.iter().map(Line::saved_len).sum::<usize>();
        let last = old.len() - 1;
        let removed = old
            .iter()
            .enumerate()
            .map(|(index, line)| {
                let from = if index == 0 { start.column } else { 0 };
                let to = if index == last {
                    end.column
                } else {
                    line.text.len()
                };
                let ending = if index == last { None } else { line.ending };
                (line.text[from..to].to_string(), ending)
            })
            .collect();
        let head = &old[0].text[..start.column];
        let tail = &old[last].text[end.column..];
        let tail_ending = old[last].ending;
        let final_piece = new.len() - 1;
        let fresh: Vec<Line> = new
            .iter()
            .enumerate()
            .map(|(index, (text, ending))| {
                let mut line = String::new();
                if index == 0 {
                    line.push_str(head);
                }
                line.push_str(text);
                if index == final_piece {
                    line.push_str(tail);
                }
                Line::new(
                    line,
                    if index == final_piece {
                        tail_ending
                    } else {
                        *ending
                    },
                )
            })
            .collect();
        self.saved_len += fresh.iter().map(Line::saved_len).sum::<usize>();
        self.lines.splice(start.line..=end.line, fresh);
        removed
    }

    /// Runs one command as one undo step, or as more of the last step when
    /// both are of the same mergeable kind and nothing came between.
    fn edit(&mut self, kind: EditKind, commands: impl FnOnce(&mut Self)) {
        let joins = kind != EditKind::Single && self.open == Some(kind) && !self.undo.is_empty();
        if !joins {
            self.undo.push(UndoStep {
                changes: Vec::new(),
                selection_before: self.selection,
                selection_after: self.selection,
                state_before: self.state,
                state_after: self.state,
                bytes: 0,
            });
        }
        commands(self);
        self.goal = None;
        self.marked = None;
        self.open = (kind != EditKind::Single).then_some(kind);
        let selection = self.selection;
        let Some(step) = self.undo.last_mut() else {
            return;
        };
        if step.changes.is_empty() {
            // Nothing happened, or a composition ended where it began.
            self.state = step.state_before;
            self.undo_bytes -= step.bytes;
            self.undo.pop();
            self.open = None;
            return;
        }
        step.selection_after = selection;
        step.state_after = self.state;
        self.trim_undo();
    }

    /// Replaces a span inside [`Self::edit`] and returns the end of the new text.
    fn change(&mut self, start: Position, end: Position, inserted: Fragment) -> Position {
        let removed = self.splice(start, end, &inserted);
        let new_end = end_of(start, &inserted);
        self.touch(weight(&removed) + weight(&inserted));
        if let Some(step) = self.undo.last_mut() {
            step.changes.push(Change {
                start,
                removed,
                inserted,
            });
        }
        new_end
    }

    fn touch(&mut self, bytes: usize) {
        self.redo.clear();
        self.state = self.next_state;
        self.next_state += 1;
        self.undo_bytes += bytes;
        if let Some(step) = self.undo.last_mut() {
            step.bytes += bytes;
        }
    }

    fn trim_undo(&mut self) {
        let mut excess = 0;
        while self.undo.len() - excess > 1
            && (self.undo.len() - excess > MAX_UNDO_STEPS || self.undo_bytes > MAX_UNDO_BYTES)
        {
            self.undo_bytes -= self.undo[excess].bytes;
            excess += 1;
        }
        self.undo.drain(..excess);
        self.dropped_undo += excess;
    }

    /// Steps that can no longer be undone because the history was full.
    pub fn dropped_undo(&self) -> usize {
        self.dropped_undo
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) -> bool {
        let Some(step) = self.undo.pop() else {
            return false;
        };
        for change in step.changes.iter().rev() {
            let end = end_of(change.start, &change.inserted);
            self.splice(change.start, end, &change.removed);
        }
        self.undo_bytes -= step.bytes;
        self.state = step.state_before;
        self.place(step.selection_before);
        self.redo.push(step);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(step) = self.redo.pop() else {
            return false;
        };
        for change in &step.changes {
            let end = end_of(change.start, &change.removed);
            self.splice(change.start, end, &change.inserted);
        }
        self.undo_bytes += step.bytes;
        self.state = step.state_after;
        self.place(step.selection_after);
        self.undo.push(step);
        true
    }

    fn replace_selection(&mut self, inserted: Fragment) {
        let (start, end) = (self.selection.start(), self.selection.end());
        if start == end && weight(&inserted) == 2 {
            return;
        }
        let head = self.change(start, end, inserted);
        self.selection = Selection { anchor: head, head };
    }

    /// Types or pastes `text` over the selection. Typed characters undo a word
    /// at a time; a paste undoes on its own.
    pub fn insert(&mut self, text: &str) {
        let mut chars = text.chars();
        let typed = match (chars.next(), chars.next()) {
            (Some(c), None) if c != '\n' && c != '\r' => Some(c),
            _ => None,
        };
        let kind = if let Some(c) = typed {
            let at = self.cursor();
            let after_blank = self.line(at.line)[..at.column].ends_with(char::is_whitespace);
            if !self.selection.is_empty() || (after_blank && !c.is_whitespace()) {
                self.open = None;
            }
            EditKind::Typing
        } else {
            EditKind::Single
        };
        let fragment = self.fragment(text);
        self.edit(kind, |buffer| buffer.replace_selection(fragment));
    }

    /// Enter: keeps the indentation, adds a level after an opening bracket or
    /// a colon, and puts a matching closing bracket on a line of its own.
    pub fn newline(&mut self) {
        let (start, end) = (self.selection.start(), self.selection.end());
        let text = self.line(start.line);
        let mut indent = text[..leading_whitespace(text).min(start.column)].to_string();
        let opener = text[..start.column].trim_end().chars().next_back();
        let next = self.line(end.line)[end.column..].chars().next();
        let ending = Some(self.ending);
        let mut fragment = vec![(String::new(), ending)];
        if matches!(opener, Some('{' | '[' | '(' | ':')) {
            let outer = indent.clone();
            indent.push_str(&self.indent.unit());
            if matches!(
                (opener, next),
                (Some('{'), Some('}')) | (Some('['), Some(']')) | (Some('('), Some(')'))
            ) {
                fragment.push((indent.clone(), ending));
                indent = outer;
            }
        }
        fragment.push((indent, None));
        let cursor = Position::new(start.line + 1, fragment[1].0.len());
        self.edit(EditKind::Single, |buffer| {
            buffer.replace_selection(fragment);
            buffer.selection = Selection {
                anchor: cursor,
                head: cursor,
            };
        });
    }

    /// Deletes the selection, or from the cursor to where `motion` leads.
    /// `Left` is Backspace, `Right` is Delete, `WordLeft` is Ctrl+Backspace.
    pub fn delete(&mut self, motion: Motion) {
        let kind = match motion {
            Motion::Left => EditKind::DeleteBack,
            Motion::Right => EditKind::DeleteForward,
            _ => EditKind::Single,
        };
        if !self.selection.is_empty() {
            self.edit(EditKind::Single, |buffer| {
                buffer.replace_selection(vec![(String::new(), None)]);
            });
            return;
        }
        let from = self.cursor();
        let mut to = self.target(from, motion);
        if let (Motion::Left, IndentStyle::Spaces(width)) = (motion, self.indent) {
            // Inside the indentation, Backspace goes back a whole level.
            let before = &self.line(from.line)[..from.column];
            if !before.is_empty() && before.bytes().all(|byte| byte == b' ') {
                to.column = (from.column - 1) / width.max(1) * width.max(1);
            }
        }
        self.edit(kind, |buffer| {
            if from != to {
                let start = from.min(to);
                buffer.change(start, from.max(to), vec![(String::new(), None)]);
                buffer.selection = Selection {
                    anchor: start,
                    head: start,
                };
            }
        });
    }

    /// The lines the selection touches. One ending at the start of a line does
    /// not touch that line.
    fn selected_lines(&self) -> Range<usize> {
        let (start, end) = (self.selection.start(), self.selection.end());
        if end.line > start.line && end.column == 0 {
            start.line..end.line
        } else {
            start.line..end.line + 1
        }
    }

    /// Edits within one line, carrying the selection along.
    fn change_in_line(&mut self, line: usize, at: usize, delete: usize, insert: &str) {
        let start = Position::new(line, at);
        let end = Position::new(line, at + delete);
        self.change(start, end, vec![(insert.to_string(), None)]);
        let was_cursor = self.selection.is_empty();
        let shift = |position: &mut Position| {
            if position.line != line || position.column < at {
                return;
            }
            if position.column == at && !(was_cursor && delete == 0) {
                return;
            }
            position.column = position.column.max(at + delete) - delete + insert.len();
        };
        shift(&mut self.selection.anchor);
        shift(&mut self.selection.head);
    }

    /// The Tab key: indents a multi-line selection, otherwise inserts one
    /// level, stopping at the next tab stop.
    pub fn tab(&mut self) {
        if self.selection.start().line != self.selection.end().line {
            self.indent();
            return;
        }
        match self.indent {
            IndentStyle::Tabs => self.insert("\t"),
            IndentStyle::Spaces(width) => {
                let width = width.max(1);
                let start = self.selection.start();
                let column = grapheme_count(&self.line(start.line)[..start.column]);
                self.insert(&" ".repeat(width - column % width));
            }
        }
    }

    pub fn indent(&mut self) {
        let unit = self.indent.unit();
        let lines = self.selected_lines();
        let single = lines.len() == 1;
        self.edit(EditKind::Single, |buffer| {
            for line in lines {
                if single || !buffer.line(line).is_empty() {
                    buffer.change_in_line(line, 0, 0, &unit);
                }
            }
        });
    }

    pub fn outdent(&mut self) {
        let width = match self.indent {
            IndentStyle::Tabs => 4,
            IndentStyle::Spaces(width) => width.max(1),
        };
        let lines = self.selected_lines();
        self.edit(EditKind::Single, |buffer| {
            for line in lines {
                let text = buffer.line(line);
                let remove = if text.starts_with('\t') {
                    1
                } else {
                    text.bytes()
                        .take(width)
                        .take_while(|&byte| byte == b' ')
                        .count()
                };
                if remove > 0 {
                    buffer.change_in_line(line, 0, remove, "");
                }
            }
        });
    }

    /// Comments the selected lines with `token` (`//`, `#`), or uncomments
    /// them when every non-blank one already is.
    pub fn toggle_line_comment(&mut self, token: &str) {
        let lines = self.selected_lines();
        let blank = |text: &str| text.trim().is_empty();
        let all_blank = lines.clone().all(|line| blank(self.line(line)));
        let affected: Vec<usize> = lines
            .filter(|&line| all_blank || !blank(self.line(line)))
            .collect();
        if token.is_empty() {
            return;
        }
        let commented = affected
            .iter()
            .all(|&line| self.line(line)[leading_whitespace(self.line(line))..].starts_with(token));
        // One shared column keeps the block's shape readable.
        let column = affected
            .iter()
            .map(|&line| leading_whitespace(self.line(line)))
            .min()
            .unwrap_or(0);
        self.edit(EditKind::Single, |buffer| {
            for line in affected {
                if commented {
                    let text = buffer.line(line);
                    let at = leading_whitespace(text);
                    let space = text[at + token.len()..].starts_with(' ');
                    buffer.change_in_line(line, at, token.len() + usize::from(space), "");
                } else {
                    buffer.change_in_line(line, column, 0, &format!("{token} "));
                }
            }
        });
    }

    /// Swaps the selected lines with the one above or below.
    pub fn move_lines(&mut self, direction: Direction) {
        let lines = self.selected_lines();
        let (first, last) = match direction {
            Direction::Up if lines.start > 0 => (lines.start - 1, lines.end - 1),
            Direction::Down if lines.end < self.lines.len() => (lines.start, lines.end),
            _ => return,
        };
        // Endings stay where they are: only the last line of a file has none.
        let mut texts: Vec<String> = (first..=last)
            .map(|line| self.line(line).to_string())
            .collect();
        match direction {
            Direction::Up => texts.rotate_left(1),
            Direction::Down => texts.rotate_right(1),
        }
        let fragment: Fragment = texts
            .into_iter()
            .zip(first..=last)
            .map(|(text, line)| (text, self.lines[line].ending.filter(|_| line < last)))
            .collect();
        let end = Position::new(last, self.line(last).len());
        self.edit(EditKind::Single, |buffer| {
            buffer.change(Position::new(first, 0), end, fragment);
            for position in [&mut buffer.selection.anchor, &mut buffer.selection.head] {
                match direction {
                    Direction::Up => position.line -= 1,
                    Direction::Down => position.line += 1,
                }
            }
            // A selection ending at column 0 of the line past the last one.
            let (anchor, head) = (buffer.selection.anchor, buffer.selection.head);
            buffer.selection = Selection {
                anchor: buffer.clamp(anchor),
                head: buffer.clamp(head),
            };
        });
    }

    /// Copies the selected lines. The cursor goes with the copy in the
    /// direction named.
    pub fn duplicate_lines(&mut self, direction: Direction) {
        let lines = self.selected_lines();
        let count = lines.len();
        let mut fragment: Fragment = vec![(String::new(), Some(self.ending))];
        fragment.extend(
            lines
                .clone()
                .map(|line| (self.line(line).to_string(), self.lines[line].ending)),
        );
        if let Some(last) = fragment.last_mut() {
            last.1 = None;
        }
        let at = Position::new(lines.end - 1, self.line(lines.end - 1).len());
        self.edit(EditKind::Single, |buffer| {
            buffer.change(at, at, fragment);
            if direction == Direction::Down {
                buffer.selection.anchor.line += count;
                buffer.selection.head.line += count;
            }
        });
    }

    // Input method support, in the UTF-16 offsets platform text input uses

    /// The text an IME is still composing.
    pub fn marked_utf16(&self) -> Option<Range<usize>> {
        self.marked
            .map(|(start, end)| self.to_utf16(start)..self.to_utf16(end))
    }

    /// Accepts the composition as it stands.
    pub fn unmark(&mut self) {
        if self.marked.take().is_some() {
            self.open = None;
        }
    }

    /// Commits text: over `range`, else the composition, else the selection.
    pub fn replace_utf16(&mut self, range: Option<Range<usize>>, text: &str) {
        if range.is_none() && self.marked.is_none() {
            self.insert(text);
            return;
        }
        if self.marked.is_none() {
            self.open = None;
        }
        self.compose(range, text);
        self.open = None;
    }

    /// Shows text still being composed. `selected` is relative to it; without
    /// one the cursor goes to its end. A whole composition is one undo step.
    pub fn replace_and_mark_utf16(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
    ) {
        if self.marked.is_none() {
            self.open = None;
        }
        let (start, end) = self.compose(range, text);
        if start == end {
            return;
        }
        self.marked = Some((start, end));
        if let Some(selected) = selected {
            let from = self.to_utf16(start);
            let at = |units: usize| self.utf16_to_position(from.saturating_add(units)).min(end);
            self.selection = Selection {
                anchor: at(selected.start),
                head: at(selected.end),
            };
        }
    }

    fn compose(&mut self, range: Option<Range<usize>>, text: &str) -> (Position, Position) {
        let (start, end) = match (range, self.marked) {
            (Some(range), _) => self.span(range),
            (None, Some(marked)) => marked,
            (None, None) => (self.selection.start(), self.selection.end()),
        };
        let inserted = self.fragment(text);
        let new_end = end_of(start, &inserted);
        self.edit(EditKind::Composition, |buffer| {
            // Rewriting the text just composed replaces that change, so the
            // step holds the original text and the final one, not each stage.
            let rewrites = buffer
                .undo
                .last()
                .and_then(|step| step.changes.last())
                .is_some_and(|last| {
                    last.start == start && end_of(last.start, &last.inserted) == end
                });
            if !rewrites {
                if start != end || start != new_end {
                    buffer.change(start, end, inserted);
                }
            } else {
                buffer.splice(start, end, &inserted);
                buffer.touch(weight(&inserted));
                if let Some(step) = buffer.undo.last_mut() {
                    if let Some(last) = step.changes.last_mut() {
                        last.inserted = inserted;
                        if weight(&last.inserted) == 2 && weight(&last.removed) == 2 {
                            step.changes.pop();
                        }
                    }
                }
            }
            buffer.selection = Selection {
                anchor: new_end,
                head: new_end,
            };
        });
        (start, new_end)
    }
}

fn detect_indent(lines: &[Line]) -> IndentStyle {
    let mut tabs = 0;
    let mut steps = [0usize; 9];
    let mut previous = 0;
    // The first lines settle it; this is a default the host can override.
    for line in lines.iter().take(2_000) {
        if line.text.trim().is_empty() {
            continue;
        }
        if line.text.starts_with('\t') {
            tabs += 1;
            continue;
        }
        let width = line.text.bytes().take_while(|&byte| byte == b' ').count();
        if let 2..=8 = width.abs_diff(previous) {
            steps[width.abs_diff(previous)] += 1;
        }
        previous = width;
    }
    let spaces: usize = steps.iter().sum();
    if tabs > spaces {
        return IndentStyle::Tabs;
    }
    let mut best = 4;
    for width in [2, 4, 8, 3, 5, 6, 7] {
        if steps[width] > steps[best] {
            best = width;
        }
    }
    IndentStyle::Spaces(best)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Blank,
    Word,
    Punctuation,
}

fn class_of(c: char) -> Class {
    if c.is_whitespace() {
        Class::Blank
    } else if c.is_alphanumeric() || c == '_' || is_extend(c) {
        Class::Word
    } else {
        Class::Punctuation
    }
}

fn run_start(text: &str, column: usize, class: Class) -> usize {
    let rest = text[..column].trim_end_matches(|c| class_of(c) == class);
    floor_grapheme(text, rest.len())
}

fn run_end(text: &str, column: usize, class: Class) -> usize {
    let rest = text[column..].trim_start_matches(|c| class_of(c) == class);
    let end = text.len() - rest.len();
    match floor_grapheme(text, end) {
        floor if floor == end => end,
        floor => next_grapheme(text, floor),
    }
}

fn word_left(text: &str, column: usize) -> usize {
    let word_end = run_start(text, column, Class::Blank);
    match text[..word_end].chars().next_back() {
        Some(c) => run_start(text, word_end, class_of(c)),
        None => 0,
    }
}

fn word_right(text: &str, column: usize) -> usize {
    let word_start = run_end(text, column, Class::Blank);
    match text[word_start..].chars().next() {
        Some(c) => run_end(text, word_start, class_of(c)),
        None => text.len(),
    }
}

// Grapheme boundaries. std has no segmentation tables, so this covers what
// editors meet in practice: combining marks, emoji sequences, flags, Hangul
// jamo and Indic vowel signs. A script it misses moves by code point.

fn is_extend(c: char) -> bool {
    let code = c as u32;
    match code {
        0..=0x2ff => false,
        // Dependent signs sit at the same offsets in Devanagari to Malayalam.
        0x0900..=0x0d7f => {
            code != 0x0b83 && matches!(code & 0x7f, 1..=3 | 0x3c | 0x3e..=0x4d | 0x62 | 0x63)
        }
        _ => matches!(
            code,
            0x0300..=0x036f
                | 0x0483..=0x0489
                | 0x0591..=0x05bd
                | 0x05bf
                | 0x05c1..=0x05c2
                | 0x05c4..=0x05c5
                | 0x05c7
                | 0x0610..=0x061a
                | 0x064b..=0x065f
                | 0x0670
                | 0x06d6..=0x06dc
                | 0x06df..=0x06e4
                | 0x06e7..=0x06e8
                | 0x06ea..=0x06ed
                | 0x0711
                | 0x0730..=0x074a
                | 0x0dca
                | 0x0dcf..=0x0ddf
                | 0x0e31
                | 0x0e34..=0x0e3a
                | 0x0e47..=0x0e4e
                | 0x0eb1
                | 0x0eb4..=0x0ebc
                | 0x0ec8..=0x0ece
                | 0x1ab0..=0x1aff
                | 0x1dc0..=0x1dff
                | 0x200c..=0x200d
                | 0x20d0..=0x20ff
                | 0x3099..=0x309a
                | 0xfe00..=0xfe0f
                | 0xfe20..=0xfe2f
                | 0x1f3fb..=0x1f3ff
                | 0xe0020..=0xe007f
                | 0xe0100..=0xe01ef
        ),
    }
}

fn is_flag_half(c: char) -> bool {
    matches!(c, '\u{1f1e6}'..='\u{1f1ff}')
}

/// Whether `next` always belongs to the character before it.
fn joins(previous: char, next: char) -> bool {
    if is_extend(next) {
        return true;
    }
    let (a, b) = (previous as u32, next as u32);
    if previous == ZWJ {
        return matches!(b, 0x2190..=0x2bff | 0x1f000..=0x1faff);
    }
    let leading = matches!(a, 0x1100..=0x115f);
    let vowel = matches!(b, 0x1160..=0x11a7);
    let trailing = matches!(b, 0x11a8..=0x11ff);
    let syllable = matches!(a, 0xac00..=0xd7a3);
    let open_syllable = syllable && (a - 0xac00).is_multiple_of(28);
    (leading && (vowel || matches!(b, 0x1100..=0x115f | 0xac00..=0xd7a3)))
        || ((matches!(a, 0x1160..=0x11a7) || open_syllable) && (vowel || trailing))
        || ((syllable || matches!(a, 0x11a8..=0x11ff)) && trailing)
}

/// The boundary after `at`, which must itself be one.
fn next_grapheme(text: &str, at: usize) -> usize {
    let mut chars = text[at..].char_indices();
    let Some((_, mut previous)) = chars.next() else {
        return text.len();
    };
    let mut flag_open = is_flag_half(previous);
    for (offset, c) in chars {
        if !joins(previous, c) && !(flag_open && is_flag_half(c)) {
            return at + offset;
        }
        flag_open = false;
        previous = c;
    }
    text.len()
}

/// The boundary before `at`.
fn previous_grapheme(text: &str, at: usize) -> usize {
    // Back up to a certain boundary, then walk forward: whether two flag
    // halves pair depends on how many come before them.
    let mut start = at;
    let mut chars = text[..at].char_indices().rev().peekable();
    while let Some((offset, c)) = chars.next() {
        start = offset;
        let joined = chars
            .peek()
            .is_some_and(|&(_, p)| joins(p, c) || (is_flag_half(p) && is_flag_half(c)));
        if !joined {
            break;
        }
    }
    loop {
        let next = next_grapheme(text, start);
        if next >= at || next == start {
            return start;
        }
        start = next;
    }
}

fn floor_grapheme(text: &str, mut at: usize) -> usize {
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    if at == 0 || at == text.len() {
        return at;
    }
    let previous = previous_grapheme(text, at);
    if next_grapheme(text, previous) == at {
        at
    } else {
        previous
    }
}

fn grapheme_count(text: &str) -> usize {
    if text.is_ascii() {
        return text.len();
    }
    let (mut at, mut count) = (0, 0);
    while at < text.len() {
        at = next_grapheme(text, at);
        count += 1;
    }
    count
}

/// The byte column after `count` user-perceived characters.
fn grapheme_column(text: &str, count: usize) -> usize {
    if text.is_ascii() {
        return count.min(text.len());
    }
    let mut at = 0;
    for _ in 0..count {
        if at == text.len() {
            break;
        }
        at = next_grapheme(text, at);
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(line: usize, column: usize) -> Position {
        Position::new(line, column)
    }

    fn buffer(text: &str, line: usize, column: usize) -> TextBuffer {
        let mut buffer = TextBuffer::new(text);
        buffer.set_cursor(at(line, column));
        buffer
    }

    fn type_text(buffer: &mut TextBuffer, text: &str) {
        for c in text.chars() {
            buffer.insert(c.encode_utf8(&mut [0; 4]));
        }
    }

    #[test]
    fn endings_and_bom_survive_a_save() {
        for text in [
            "",
            "\n",
            "a",
            "a\r\nb\nc\r\n",
            "\u{feff}x\r\n",
            "a\rb",
            "a\r\r\n",
        ] {
            assert_eq!(TextBuffer::new(text).to_saved(), text, "{text:?}");
        }
        let mut buffer = buffer("a\r\nb\r\nc\n", 0, 1);
        buffer.newline();
        buffer.insert("p\nq\rr\r\ns");
        assert_eq!(buffer.to_saved(), "a\r\np\r\nq\r\nr\r\ns\r\nb\r\nc\n");
        assert_eq!(buffer.text(), "a\np\nq\nr\ns\nb\nc\n");
    }

    #[test]
    fn joining_mixed_endings_and_undoing_restores_each() {
        let text = "a\r\nb\nc\r\nd";
        let mut buffer = TextBuffer::new(text);
        buffer.set_selection(at(0, 1), at(2, 0));
        buffer.delete(Motion::Left);
        assert_eq!(buffer.to_saved(), "ac\r\nd");
        assert!(buffer.is_dirty());
        assert!(buffer.undo());
        assert_eq!(buffer.to_saved(), text);
        assert_eq!(buffer.selection().head, at(2, 0));
        assert!(!buffer.is_dirty());
    }

    #[test]
    fn typing_undoes_word_by_word_and_a_move_ends_the_step() {
        let mut buffer = TextBuffer::new("");
        type_text(&mut buffer, "foo bar");
        buffer.undo();
        assert_eq!(buffer.text(), "foo ");
        buffer.undo();
        assert_eq!(buffer.text(), "");
        assert!(!buffer.undo());
        buffer.redo();
        buffer.redo();
        assert_eq!(buffer.text(), "foo bar");
        assert_eq!(buffer.cursor(), at(0, 7));
        buffer.move_cursor(Motion::Left, false);
        type_text(&mut buffer, "x");
        assert!(!buffer.can_redo());
        type_text(&mut buffer, "y");
        buffer.undo();
        assert_eq!(buffer.text(), "foo bar");
        buffer.set_cursor(at(0, 7));
        for _ in 0..3 {
            buffer.delete(Motion::Left);
        }
        assert_eq!(buffer.text(), "foo ");
        buffer.undo();
        assert_eq!(buffer.text(), "foo bar");
    }

    #[test]
    fn dirty_compares_content_not_history() {
        let mut buffer = buffer("ab\n", 0, 2);
        type_text(&mut buffer, "c");
        assert!(buffer.is_dirty());
        buffer.delete(Motion::Left);
        assert!(!buffer.is_dirty());
        type_text(&mut buffer, "c");
        buffer.mark_saved();
        assert!(!buffer.is_dirty());
        buffer.undo();
        assert!(buffer.is_dirty());
        buffer.redo();
        assert!(!buffer.is_dirty());
        buffer.set_base("abd\n");
        assert!(buffer.is_dirty());
        // Same length, other ending: still a change.
        let mut other = TextBuffer::new("a\r\nb");
        other.set_base("a\nbc");
        assert!(other.is_dirty());
    }

    #[test]
    fn a_no_op_leaves_no_undo_step() {
        let mut buffer = TextBuffer::new("a");
        buffer.delete(Motion::Left);
        buffer.insert("");
        buffer.outdent();
        buffer.move_lines(Direction::Up);
        assert!(!buffer.can_undo() && !buffer.is_dirty());
    }

    #[test]
    fn enter_indents_like_the_line_above() {
        let mut b = buffer("    if x {}", 0, 10);
        b.newline();
        assert_eq!(b.text(), "    if x {\n        \n    }");
        assert_eq!(b.cursor(), at(1, 8));
        b.undo();
        assert_eq!(b.text(), "    if x {}");
        let mut b = buffer("\tx = 1", 0, 6);
        b.newline();
        assert_eq!(b.text(), "\tx = 1\n\t");
        // Splitting inside the indentation does not deepen it.
        let mut b = buffer("    x", 0, 2);
        b.newline();
        assert_eq!(b.text(), "  \n    x");
    }

    #[test]
    fn indent_and_outdent_carry_the_selection_and_skip_blank_lines() {
        let mut b = TextBuffer::new("a\n\n  b\nc");
        b.set_indent_style(IndentStyle::Spaces(4));
        b.set_selection(at(0, 0), at(3, 0));
        b.tab();
        assert_eq!(b.text(), "    a\n\n      b\nc");
        assert_eq!(b.selection().anchor, at(0, 0));
        b.outdent();
        b.outdent();
        assert_eq!(b.text(), "a\n\nb\nc");
        assert!(b.undo() && b.undo() && b.undo());
        assert_eq!(b.text(), "a\n\n  b\nc");
        b.set_cursor(at(2, 3));
        b.indent();
        assert_eq!(b.cursor(), at(2, 7));
        b.set_cursor(at(3, 1));
        b.tab();
        assert_eq!(b.line(3), "c   ");
    }

    #[test]
    fn backspace_in_indentation_goes_back_a_level() {
        let mut b = buffer("a\n      b", 1, 6);
        b.set_indent_style(IndentStyle::Spaces(4));
        b.delete(Motion::Left);
        assert_eq!(b.line(1), "    b");
        b.delete(Motion::Left);
        assert_eq!(b.line(1), "b");
        b.delete(Motion::Left);
        assert_eq!(b.text(), "ab");
    }

    #[test]
    fn line_comments_align_and_toggle_back() {
        let text = "  a\n\n    b\n";
        let mut b = TextBuffer::new(text);
        b.select_all();
        b.toggle_line_comment("//");
        assert_eq!(b.text(), "  // a\n\n  //   b\n");
        b.toggle_line_comment("//");
        assert_eq!(b.text(), text);
        let mut b = TextBuffer::new("#x\ny");
        b.select_all();
        b.toggle_line_comment("#");
        assert_eq!(b.text(), "# #x\n# y", "a half-commented block is commented");
        let mut b = TextBuffer::new("");
        b.toggle_line_comment("#");
        assert_eq!(b.text(), "# ");
        assert_eq!(b.cursor(), at(0, 2));
    }

    #[test]
    fn moving_lines_keeps_the_file_ending() {
        let mut b = buffer("a\r\nb\r\nc", 2, 1);
        b.move_lines(Direction::Up);
        assert_eq!(b.to_saved(), "a\r\nc\r\nb");
        assert_eq!(b.cursor(), at(1, 1));
        b.move_lines(Direction::Up);
        b.move_lines(Direction::Up);
        assert_eq!(b.to_saved(), "c\r\na\r\nb");
        b.set_selection(at(0, 0), at(2, 0));
        b.move_lines(Direction::Down);
        assert_eq!(b.to_saved(), "b\r\nc\r\na");
        assert_eq!(b.selected_text(), "c\na");
        b.undo();
        assert_eq!(b.to_saved(), "c\r\na\r\nb");
    }

    #[test]
    fn duplicating_lines_moves_the_cursor_with_the_named_copy() {
        let mut b = buffer("a\nbc", 1, 1);
        b.duplicate_lines(Direction::Down);
        assert_eq!((b.text().as_str(), b.cursor()), ("a\nbc\nbc", at(2, 1)));
        b.duplicate_lines(Direction::Up);
        assert_eq!((b.line_count(), b.cursor()), (4, at(2, 1)));
        b.set_selection(at(0, 0), at(1, 1));
        b.duplicate_lines(Direction::Down);
        assert_eq!(b.text(), "a\nbc\na\nbc\nbc\nbc");
        assert_eq!(b.selected_text(), "a\nb");
    }

    #[test]
    fn movement_never_stops_inside_a_character() {
        let clusters = [
            "e\u{301}",
            "👩\u{200d}💻",
            "👍\u{1f3fd}",
            "🇫🇷",
            "🇯🇵",
            "각",
            "\u{1112}\u{1161}\u{11ab}",
            "नी",
            "❤\u{fe0f}",
            "x",
        ];
        let text = clusters.concat();
        let mut b = TextBuffer::new(&text);
        let mut stops = vec![0];
        for cluster in clusters {
            stops.push(stops.last().unwrap() + cluster.len());
        }
        for &stop in &stops {
            assert_eq!(b.cursor().column, stop);
            b.move_cursor(Motion::Right, false);
        }
        for &stop in stops.iter().rev() {
            assert_eq!(b.cursor().column, stop);
            b.move_cursor(Motion::Left, false);
        }
        for column in 0..=text.len() + 2 {
            b.set_cursor(at(0, column));
            assert!(stops.contains(&b.cursor().column), "{column}");
        }
        b.set_cursor(at(0, stops[2]));
        b.delete(Motion::Left);
        assert!(b.text().starts_with("e\u{301}👍"));
    }

    #[test]
    fn words_and_lines() {
        let mut b = TextBuffer::new("  let foo_bar = é1+2;\nnext");
        let mut stops = Vec::new();
        while b.cursor() != b.end() {
            b.move_cursor(Motion::WordRight, false);
            stops.push((b.cursor().line, b.cursor().column));
        }
        assert_eq!(
            stops,
            [
                (0, 5),
                (0, 13),
                (0, 15),
                (0, 19),
                (0, 20),
                (0, 21),
                (0, 22),
                (1, 0),
                (1, 4)
            ]
        );
        b.set_cursor(at(0, 13));
        b.move_cursor(Motion::WordLeft, true);
        assert_eq!(b.selected_text(), "foo_bar");
        b.move_cursor(Motion::Left, false);
        assert_eq!(b.cursor(), at(0, 6), "an arrow collapses the selection");
        b.move_cursor(Motion::LineStart, false);
        assert_eq!(b.cursor(), at(0, 2));
        b.move_cursor(Motion::LineStart, false);
        assert_eq!(b.cursor(), at(0, 0));
        b.select_word(at(0, 13));
        assert_eq!(b.selected_text(), "foo_bar");
        b.set_cursor(at(0, 9));
        b.delete(Motion::WordLeft);
        assert_eq!(b.line(0), "  let _bar = é1+2;");
    }

    #[test]
    fn vertical_moves_remember_the_column() {
        let mut b = buffer("abcdef\né\nabcdef", 0, 4);
        b.move_cursor(Motion::Down, false);
        assert_eq!(b.cursor(), at(1, 2));
        b.move_cursor(Motion::Down, false);
        assert_eq!(b.cursor(), at(2, 4));
        b.move_cursor(Motion::Down, false);
        assert_eq!(b.cursor(), at(2, 6));
        b.move_cursor(Motion::PageUp(100), false);
        assert_eq!(b.cursor(), at(0, 4));
        b.move_cursor(Motion::PageDown(usize::MAX), true);
        assert_eq!(b.selected_text(), "ef\né\nabcd");
    }

    #[test]
    fn utf16_offsets_round_trip_over_the_displayed_text() {
        let b = TextBuffer::new("a😀b\r\né\r\n");
        assert_eq!(b.utf16_len(), 7);
        assert_eq!(b.position_to_utf16(at(1, 2)), 6);
        assert_eq!(b.utf16_to_position(3), at(0, 5));
        assert_eq!(b.utf16_to_position(2), at(0, 1), "inside a surrogate pair");
        assert_eq!(b.utf16_to_position(5), at(1, 0));
        assert_eq!(b.utf16_to_position(99), b.end());
        assert_eq!(b.text_in_utf16(3..6), "b\né");
        assert_eq!(b.text_in_utf16(Range { start: 6, end: 3 }), "");
    }

    #[test]
    fn a_composition_is_marked_and_undoes_as_one_step() {
        let mut b = buffer("ab", 0, 1);
        b.replace_and_mark_utf16(None, "に", None);
        b.replace_and_mark_utf16(None, "にほ", Some(1..2));
        assert_eq!(b.marked_utf16(), Some(1..3));
        assert_eq!(b.selection_utf16(), (2..3, false));
        b.replace_utf16(None, "日本");
        assert_eq!((b.text().as_str(), b.marked_utf16()), ("a日本b", None));
        type_text(&mut b, "x");
        b.undo();
        assert_eq!(b.text(), "a日本b");
        b.undo();
        assert_eq!(b.text(), "ab");
        b.redo();
        assert_eq!(b.text(), "a日本b");
    }

    #[test]
    fn a_cancelled_composition_leaves_nothing_behind() {
        let mut b = buffer("ab", 0, 1);
        b.replace_and_mark_utf16(None, "に", None);
        b.replace_and_mark_utf16(None, "", None);
        assert_eq!((b.text().as_str(), b.marked_utf16()), ("ab", None));
        assert!(!b.can_undo() && !b.is_dirty());
        // Over a selection, cancelling has still deleted it.
        b.select_all();
        b.replace_and_mark_utf16(None, "に", None);
        b.replace_and_mark_utf16(None, "", None);
        assert_eq!(b.text(), "");
        b.undo();
        assert_eq!(b.text(), "ab");
        // Moving away accepts the text.
        b.replace_and_mark_utf16(Some(0..1), "x", None);
        b.set_cursor(at(0, 0));
        assert_eq!((b.text().as_str(), b.marked_utf16()), ("xb", None));
    }

    #[test]
    fn undo_history_is_bounded_and_says_so() {
        let mut b = TextBuffer::new("");
        for _ in 0..MAX_UNDO_STEPS + 7 {
            b.insert("ab");
        }
        assert_eq!(b.dropped_undo(), 7);
        while b.undo() {}
        assert_eq!(b.text(), "ab".repeat(7));
        assert_eq!(b.undo_bytes, 0);
    }

    #[test]
    fn indentation_is_detected() {
        let style = |text: &str| TextBuffer::new(text).indent_style();
        assert_eq!(style("a\n\tb\n\tc"), IndentStyle::Tabs);
        assert_eq!(style("a\n  b\n    c\nd"), IndentStyle::Spaces(2));
        assert_eq!(style("a"), IndentStyle::Spaces(4));
    }
}
