// SPDX-FileCopyrightText: 2026 Stencil Labs, Inc.
// SPDX-FileCopyrightText: 2012-2019 The xterm.js authors, SourceLair and Christopher Jeffrey
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT

//! Resizing and reflow.
//!
//! What lands where follows xterm.js (`buffer/Buffer.ts`, `buffer/BufferReflow.ts`), because shells
//! repaint their prompt from where they believe the cursor went. The wrapped line the cursor is on is
//! not reflowed, or that repaint would leave a second prompt behind. As in Tern, rows stream from the old
//! history into a new one, so a long history is never held unpacked; a row that needs no change is
//! copied as it is packed.

use std::ops::RangeInclusive;

use crate::cell::{Cell, Line};
use crate::history::History;
use crate::pack;
use crate::prompt::Held;
use crate::screen::{Buffer, Screen};

/// A logical line that takes another number of rows after the reflow.
struct Group {
    /// Index of its first row, and its rows.
    start: usize,
    rows: usize,
    /// Rows it takes afterwards.
    after: usize,
    /// It holds the cursor and stays as it is.
    skipped: bool,
}

/// The normal buffer's rows, history first.
struct Source<'a> {
    history: &'a History,
    live: &'a mut Vec<Line>,
}

impl Source<'_> {
    fn len(&self) -> usize {
        self.history.len() + self.live.len()
    }

    fn is_wrapped(&self, index: usize) -> bool {
        match index.checked_sub(self.history.len()) {
            None => pack::is_wrapped(self.history.packed(index)),
            Some(row) => self.live[row].wrapped,
        }
    }

    fn take(&mut self, index: usize) -> Line {
        match index.checked_sub(self.history.len()) {
            None => self.history.read(index),
            Some(row) => std::mem::take(&mut self.live[row]),
        }
    }

    fn trimmed(&self, index: usize) -> usize {
        match index.checked_sub(self.history.len()) {
            None => self.history.read(index).trimmed(),
            Some(row) => self.live[row].trimmed(),
        }
    }

    /// The first of the rows not to be laid out anew: the prompt's if that is all there is down to the
    /// cursor, else the cursor's.
    fn held_from(&self, held: Held, cursor: usize, cols: usize) -> usize {
        // zsh clears the row it goes on in, and the mark that it continues the full one above.
        let begins = |row: &usize| !self.is_wrapped(*row) && !self.is_full(row - 1, cols);
        // Each row is read once at most, and no more than a screen of them.
        let near = held.top < cursor && cursor - held.top < self.live.len();
        if near && (held.top + 1..=cursor).filter(begins).count() <= held.lines {
            held.top
        } else {
            cursor
        }
    }

    fn is_full(&self, index: usize, cols: usize) -> bool {
        let last = |line: &Line| line.cell(cols - 1).has_content();
        match index.checked_sub(self.history.len()) {
            None => last(&self.history.read(index)),
            Some(row) => last(&self.live[row]),
        }
    }

    /// Whether the row's cells all lie in the first `cols` columns.
    fn fits(&self, index: usize, cols: usize) -> bool {
        match index.checked_sub(self.history.len()) {
            None => pack::cells(self.history.packed(index)) <= cols,
            Some(row) => self.live[row].len() <= cols,
        }
    }
}

/// How many cells of row `at` of a logical line belong to its text. A blank last column in front of a
/// wide character is where that one did not fit.
fn text_len(lines: &[Line], at: usize, cols: usize) -> usize {
    match lines.get(at + 1) {
        Some(next) => full(&lines[at], next, cols),
        None => lines[at].trimmed().min(cols),
    }
}

/// The same for a row that `next` continues.
fn full(line: &Line, next: &Line, cols: usize) -> usize {
    let last = line.cell(cols - 1);
    if !last.has_content() && last.width() == 1 && next.cell(0).width() == 2 {
        cols - 1
    } else {
        cols
    }
}

/// Lays the text of one logical line out at `cols` columns.
fn rewrap(lines: &[Line], old_cols: usize, cols: usize) -> Vec<Line> {
    let mut out = vec![Line::with_room(cols)];
    out[0].wrapped = lines[0].wrapped;
    let mut used = 0;
    for (at, line) in lines.iter().enumerate() {
        for col in 0..text_len(lines, at, old_cols) {
            let cell = line.cell(col);
            if used == cols || used + 1 == cols && cell.width() == 2 {
                let mut next = Line::with_room(cols);
                next.wrapped = true;
                out.push(next);
                used = 0;
            }
            let row = out.last_mut().expect("starts with a row");
            row.push_from(cell, line);
            used += 1;
        }
    }
    out
}

/// Cuts a row to `cols` cells; half a wide character at the edge goes.
fn cut(line: &mut Line, cols: usize) {
    line.truncate(cols);
    if line.cell(cols - 1).width() == 2 {
        line.set(cols - 1, Cell::BLANK);
    }
}

impl Screen {
    /// Where row `index` stands in the line that wraps over it: that line's first row, and the cells of
    /// its text in front of `index`. Both outlast a change of width.
    pub(crate) fn place_of(&self, index: usize) -> (usize, usize) {
        let (mut start, mut cells) = (index, 0);
        while start > 0 && self.is_wrapped(start) {
            start -= 1;
            cells += self.cells_of(start);
        }
        (start, cells)
    }

    /// The row with cell `cells` of the line that begins at row `start`.
    pub(crate) fn row_at(&self, start: usize, mut cells: usize) -> usize {
        let mut row = start;
        while self.is_wrapped(row + 1) && cells >= self.cells_of(row) {
            cells -= self.cells_of(row);
            row += 1;
        }
        row
    }

    fn cells_of(&self, index: usize) -> usize {
        match (self.row(index), self.row(index + 1)) {
            (Some(line), Some(next)) => full(&line, &next, self.cols),
            _ => self.cols,
        }
    }

    pub(crate) fn resize(&mut self, cols: usize, rows: usize) {
        if (cols, rows) == (self.cols, self.rows) {
            return;
        }
        let widens = cols != self.cols;
        let (normal, alternate) = match self.alt {
            true => (&mut self.other, &mut self.buf),
            false => (&mut self.buf, &mut self.other),
        };
        // xterm resizes the normal buffer first and in this order: rows, then columns.
        let mut dropped = resize_rows(normal, Some(&mut self.history), cols, rows);
        resize_rows(alternate, None, cols, rows);
        // Programs repaint this one, so what no longer fits is dropped.
        alternate.rows.iter_mut().for_each(|line| cut(line, cols));
        self.reopened += 1;
        // Rows below the cursor may be gone.
        let end = self.evicted + (dropped + self.history.len() + rows) as u64;
        self.anchors.map(|row| Some(row).filter(|row| *row < end));
        let mut holds = false;
        if widens {
            let first = self.evicted + dropped as u64;
            let held = self.held(first);
            let normal = if self.alt {
                &mut self.other
            } else {
                &mut self.buf
            };
            let (more, held, moved) = reflow(normal, &mut self.history, self.cols, cols, held);
            holds = held;
            self.anchors.map(|row| match row.checked_sub(first) {
                // Already gone, and told so with the next drain.
                None => Some(row),
                Some(index) => moved(index as usize).map(|index| first + index as u64),
            });
            dropped += more;
        }
        self.evicted += dropped as u64;
        (self.cols, self.rows) = (cols, rows);
        for buffer in [&mut self.buf, &mut self.other] {
            let from = match buffer.is_tab(cols) {
                true => cols,
                false => (0..cols).rev().find(|col| buffer.is_tab(*col)).unwrap_or(0),
            };
            buffer.add_tabs(from, cols);
        }
        if widens || dropped > 0 {
            self.renumbered();
        }
        if holds {
            self.prompt_held();
        }
    }
}

/// Adds rows, out of history when the cursor is at the bottom, or takes some away: those below the
/// cursor first, then from the top into history. Returns how many rows history dropped.
fn resize_rows(
    buffer: &mut Buffer,
    mut history: Option<&mut History>,
    cols: usize,
    rows: usize,
) -> usize {
    let (mut pulled, mut dropped) = (0, 0);
    while buffer.rows.len() < rows {
        let from_history = match &mut history {
            Some(history) if buffer.rows.len() <= buffer.y + pulled + 1 => history.pop(),
            _ => None,
        };
        match from_history {
            Some(line) => {
                buffer.rows.push_front(line);
                pulled += 1;
            }
            None => buffer.rows.push_back(Line::default()),
        }
    }
    while buffer.rows.len() > rows {
        if buffer.rows.len() > buffer.y + 1 {
            buffer.rows.pop_back();
        } else if let Some(line) = buffer.rows.pop_front() {
            dropped += history.as_mut().map_or(1, |history| history.push(&line));
        }
    }
    buffer.x = buffer.x.min(cols - 1);
    buffer.y = buffer.y.min(rows - 1) + pulled;
    buffer.saved.x = buffer.saved.x.min(cols - 1);
    buffer.saved.index = buffer.saved.index.saturating_sub(dropped);
    (buffer.top, buffer.bottom) = (0, rows - 1);
    dropped
}

/// Lays the normal buffer out at `cols` columns. Returns how many rows history dropped, whether it left
/// the prompt's alone, and where the row of an index went, both counted from the oldest row before the call.
fn reflow(
    buffer: &mut Buffer,
    history: &mut History,
    old_cols: usize,
    cols: usize,
    held: Option<Held>,
) -> (usize, bool, impl Fn(usize) -> Option<usize> + use<>) {
    let rows = buffer.rows.len();
    let mut live: Vec<Line> = std::mem::take(&mut buffer.rows).into();
    let old = std::mem::replace(history, History::new(history.limit()));
    let mut source = Source {
        history: &old,
        live: &mut live,
    };
    let cursor = old.len() + buffer.y;
    let from = held.map_or(cursor, |held| source.held_from(held, cursor, old_cols));
    let mut groups = find_groups(&mut source, old_cols, cols, from..=cursor);
    // Rows left, rows above the screen, and rows cut off the end.
    let len = source.len();
    let (above, popped) = if cols > old_cols {
        (widen(buffer, &groups, old.len()), 0)
    } else {
        narrow(
            buffer,
            &mut groups,
            len,
            old.len(),
            old.limit().saturating_add(rows),
        )
    };

    let mut dropped = 0;
    let mut index = 0;
    let mut emit = |line: Emitted<'_>| {
        if index < above {
            dropped += match line {
                Emitted::Packed(row) => history.push_packed(row),
                Emitted::Line(line) => history.push(&line),
            };
        } else if buffer.rows.len() < rows {
            buffer.rows.push_back(match line {
                Emitted::Packed(row) => {
                    let mut line = Line::with_room(cols);
                    pack::unpack(row, &mut line);
                    line
                }
                Emitted::Line(line) => line,
            });
        }
        index += 1;
    };
    let kept = len - popped;
    let mut at = 0;
    let mut groups_left = groups.iter().filter(|group| !group.skipped).peekable();
    while at < len {
        if let Some(group) = groups_left.next_if(|group| group.start == at) {
            let lines: Vec<Line> = (at..at + group.rows).map(|i| source.take(i)).collect();
            let mut laid = rewrap(&lines, old_cols, cols);
            if cols < old_cols && laid.len() == group.rows {
                keep_background(&lines[group.rows - 1], &mut laid[group.rows - 1], cols);
            }
            laid.truncate(group.after);
            for (row, line) in laid.into_iter().enumerate() {
                // Rows cut off the end are the last ones there were, not ones a line gained.
                if at + row < kept || row >= group.rows {
                    emit(Emitted::Line(line));
                }
            }
            at += group.rows;
        } else {
            if at >= kept {
                // Cut off the end.
            } else if at < old.len() && source.fits(at, cols) {
                emit(Emitted::Packed(old.packed(at)));
            } else {
                let mut line = source.take(at);
                cut(&mut line, cols);
                emit(Emitted::Line(line));
            }
            at += 1;
        }
    }
    buffer.rows.resize_with(rows, Line::default);
    buffer.y = buffer.y.min(rows - 1);

    let moved = move |index: usize| {
        if index >= kept {
            return None;
        }
        let mut to = index;
        for group in groups.iter().filter(|group| !group.skipped) {
            if group.start + group.rows <= index {
                to = to + group.after - group.rows;
            } else if group.start <= index && index - group.start >= group.after {
                return None;
            }
        }
        Some(to)
    };
    (dropped, from < cursor, moved)
}

enum Emitted<'a> {
    Packed(&'a [u8]),
    Line(Line),
}

/// xterm leaves the coloured blanks after the end of a line that keeps its number of rows.
fn keep_background(old: &Line, new: &mut Line, cols: usize) {
    let end = new.len();
    for col in end + 1..cols.min(old.len()) {
        let cell = old.cell(col);
        if !cell.has_content() && cell != Cell::BLANK {
            new.set(col, cell);
        }
    }
}

/// The logical lines the new width lays out anew, oldest first.
fn find_groups(
    source: &mut Source<'_>,
    old_cols: usize,
    cols: usize,
    held: RangeInclusive<usize>,
) -> Vec<Group> {
    let prompt = held.start() < held.end();
    let mut groups = Vec::new();
    let len = source.len();
    let mut start = 0;
    while start < len {
        let mut end = start + 1;
        while end < len && source.is_wrapped(end) {
            end += 1;
        }
        let rows = end - start;
        // A lone first row that says it is wrapped has lost its beginning.
        let alone = rows == 1 && (cols > old_cols || !source.is_wrapped(start));
        // Nor is there anything to lay out in a row without text.
        let alone = alone || rows == 1 && source.trimmed(start) == 0;
        let changes =
            !alone || cols < old_cols && !source.fits(start, cols) && source.trimmed(start) > cols;
        if changes {
            // On widening xterm decides here, on narrowing while it moves the cursor along.
            let skipped =
                (cols > old_cols || prompt) && start <= *held.end() && *held.start() < end;
            let after = if skipped {
                rows
            } else {
                rows_after(source, start..end, old_cols, cols)
            };
            groups.push(Group {
                start,
                rows,
                after,
                skipped,
            });
        }
        start = end;
    }
    groups
}

/// How many rows a logical line takes at `cols` columns.
fn rows_after(
    source: &mut Source<'_>,
    rows: std::ops::Range<usize>,
    old_cols: usize,
    cols: usize,
) -> usize {
    let above = source.history.len();
    let lines: Vec<Line> = rows.clone().map(|index| source.take(index)).collect();
    let laid = rewrap(&lines, old_cols, cols);
    let mut after = laid.len();
    if cols > old_cols {
        // Rows without text at the end go with the ones no longer needed.
        while after > 1 && laid[after - 1].trimmed() == 0 {
            after -= 1;
        }
        after = after.min(lines.len());
    } else {
        after = after.max(lines.len());
    }
    // Rows on screen were taken out to be read.
    for (index, line) in rows.zip(lines).filter(|(index, _)| *index >= above) {
        source.live[index - above] = line;
    }
    after
}

/// Moves the cursor for rows that joined; returns how many rows are above the screen.
fn widen(buffer: &mut Buffer, groups: &[Group], above: usize) -> usize {
    let removed: usize = groups.iter().map(|group| group.rows - group.after).sum();
    buffer.y = buffer.y.saturating_sub(removed.saturating_sub(above));
    buffer.saved.index = buffer.saved.index.saturating_sub(removed);
    above.saturating_sub(removed)
}

/// Moves the cursor for rows that split, last line first as xterm does: while history is empty the
/// cursor goes down and the last row is cut off, afterwards rows go up into history. Returns how many
/// rows are above the screen and how many were cut off.
fn narrow(
    buffer: &mut Buffer,
    groups: &mut [Group],
    mut len: usize,
    mut above: usize,
    most: usize,
) -> (usize, usize) {
    let (rows, full) = (buffer.rows_wanted(), len);
    let mut added = 0;
    for group in groups.iter_mut().rev() {
        let cursor = above + buffer.y;
        if group.skipped || (group.start..group.start + group.rows).contains(&cursor) {
            group.skipped = true;
            continue;
        }
        let more = group.after - group.rows;
        let trimmed = match above == 0 && buffer.y + 1 != len {
            true => (buffer.y + more).saturating_sub(most),
            false => (len + more).saturating_sub(most),
        };
        added += more;
        for _ in 0..more.saturating_sub(trimmed) {
            if above > 0 {
                above += usize::from(above < most.min(len + added) - rows);
            } else if buffer.y + 1 < rows {
                buffer.y += 1;
                len -= 1;
            } else {
                above += 1;
            }
        }
        buffer.saved.index = (buffer.saved.index + more).min(above + rows - 1);
    }
    // xterm counts what is above from the rows it keeps, this module from all of them.
    (above + (len + added).saturating_sub(most), full - len)
}

impl Buffer {
    fn rows_wanted(&self) -> usize {
        self.bottom + 1
    }
}
