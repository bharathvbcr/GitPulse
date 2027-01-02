// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The frame builder: a grid and a view in, the instance memory of `DRAW.md` out.
//!
//! A row keeps its slot while it stays visible, because the slot is its absolute number
//! modulo the slot count. A frame therefore rebuilds a row only when it enters the view, its
//! [`TermGrid::row_stamp`] changes, or a highlight or block cursor on it changes. Once the
//! buffers have grown to the grid's size a frame allocates nothing, new glyphs aside.

use crate::atlas::{request_flag, Atlas, Full, COLOR_GLYPH, MAX_SPAN_CELLS};
pub use crate::atlas::{GlyphRequest, MaskFn, Metrics, MetricsError};
use crate::grid::{attr, CursorShape, GridCell, RowBuf, TermGrid};
use crate::theme::{Palette, ResolvedStyle, Rgba};
use crate::view::View;

/// `slot_rows` value of a slot that holds nothing.
pub const EMPTY_SLOT: i32 = i32::MIN;

/// Zero-width marks of one cell that reach the rasteriser. Output can pile any number onto
/// a cell; text needs only a few.
const MAX_MARKS: usize = 16;

const WIDE_GLYPH: u32 = 1 << 17;
const DECO_STRIKE: u32 = 1 << 3;
const DECO_OVERLINE: u32 = 1 << 4;
const DECO_UNDERLINE_MASK: u32 = 0b111;

/// One cell, 16 bytes. Fields are described in `DRAW.md`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Instance {
    pub glyph: u32,
    pub fg: u32,
    pub bg: u32,
    pub deco: u32,
}

const _: () = assert!(std::mem::size_of::<Instance>() == 16);

/// Half-open range of slots to upload.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirtyRange {
    pub start: u32,
    pub end: u32,
}

/// What the drawing layer has to do about the cursor.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CursorDraw {
    /// Hidden, blinked off or scrolled out of view.
    #[default]
    None = 0,
    /// Already in the cell's own colours; nothing to draw.
    Block = 1,
    Underline = 2,
    Bar = 3,
    Hollow = 4,
}

/// The cursor in the same row coordinates as `slot_rows`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cursor {
    pub col: u32,
    pub row: i32,
    pub width_cells: u32,
    pub shape: CursorDraw,
    pub rgba: u32,
}

/// How the host wants the cursor shown now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorLook {
    /// An unfocused pane draws a hollow cursor.
    pub focused: bool,
    /// False during the dark half of a blink. The host owns the blink timer;
    /// [`crate::grid::GridCursor::blinking`] says whether the program wants one.
    pub visible: bool,
}

impl Default for CursorLook {
    fn default() -> Self {
        Self {
            focused: true,
            visible: true,
        }
    }
}

/// Outcome of [`FrameBuilder::build`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameStatus {
    /// Nothing differs from the last frame: draw nothing.
    Unchanged,
    /// Upload the dirty slots and draw.
    Changed,
    /// The grid is part-way through a synchronized update. The frame still holds the last
    /// complete picture; keep it on screen and call again.
    Held,
}

/// Work done by the last build, for tests and diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FrameStats {
    pub rows_built: u32,
    /// Visible cells left blank, in this build or an earlier one, because one screen needs more
    /// glyphs than the atlas holds. Make a builder with a larger `atlas_px`; this one keeps
    /// drawing what fits.
    pub glyphs_dropped: u32,
}

/// What a slot's instances were built from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RowKey {
    abs: i64,
    epoch: u64,
    stamp: u64,
    marks: u64,
}

/// Why the caller wants cells recoloured, in no particular order: a row's marks are drawn
/// in the order given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkKind {
    SearchMatch,
    ActiveSearchMatch,
    Selection,
    /// The link under the pointer: underlined.
    Link,
}

/// A half-open column range of one line to recolour. It grows to whole glyphs where it ends
/// inside a wide one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark {
    pub start: u32,
    pub end: u32,
    pub kind: MarkKind,
}

/// Grows a column range so that it never covers half of a wide glyph, and clamps it.
pub(crate) fn whole_glyphs(cells: &[GridCell], start: usize, end: usize) -> std::ops::Range<usize> {
    let (mut start, mut end) = (start.min(cells.len()), end.min(cells.len()));
    if start >= end {
        return start..start;
    }
    if start > 0 && cells[start].is_wide_tail() && cells[start - 1].is_wide() {
        start -= 1;
    }
    if end < cells.len() && cells[end - 1].is_wide() && cells[end].is_wide_tail() {
        end += 1;
    }
    start..end
}

#[inline]
fn mix(hash: u64, word: u64) -> u64 {
    (hash.rotate_left(5) ^ word).wrapping_mul(0x517c_c1b7_2722_0a95)
}

/// What the cached rows were read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Source {
    view: u64,
    revision: u64,
    theme: u64,
}

/// Deliberate cache defects for proving that the oracle test can fail.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Fault {
    #[default]
    None,
    IgnoreStamps,
    IgnoreMarks,
    IgnoreEntering,
}

/// Builds and owns the frame of one grid.
#[derive(Debug)]
pub struct FrameBuilder {
    atlas: Atlas,
    rows: usize,
    cols: usize,
    instances: Vec<Instance>,
    keys: Vec<Option<RowKey>>,
    slot_rows: Vec<i32>,
    previous_slot_rows: Vec<i32>,
    rebuilt: Vec<bool>,
    /// Grid revision each slot's key was last checked at. A row can change while it is out of
    /// view, so a key says nothing about any other revision.
    checked: Vec<u64>,
    /// Cells of each slot left blank for want of a glyph slot.
    dropped: Vec<u32>,
    /// Slots unchanged since emptying the atlas last failed to make room for one screen.
    unfit: Vec<bool>,
    dirty: Vec<DirtyRange>,
    offset_px: f32,
    cursor: Cursor,
    /// The scroll position and look `cursor` was placed for.
    cursor_placed: Option<(i32, CursorLook)>,
    background: Rgba,
    palette: Option<Palette>,
    source: Option<Source>,
    marks: Vec<Mark>,
    row_buf: RowBuf,
    stats: FrameStats,
    ligatures: bool,
    #[cfg(test)]
    pub(crate) fault: Fault,
}

impl FrameBuilder {
    pub fn new(metrics: Metrics, mask: Option<MaskFn>) -> Result<Self, MetricsError> {
        Ok(Self {
            atlas: Atlas::new(metrics, mask)?,
            rows: 0,
            cols: 0,
            instances: Vec::new(),
            keys: Vec::new(),
            slot_rows: Vec::new(),
            previous_slot_rows: Vec::new(),
            rebuilt: Vec::new(),
            checked: Vec::new(),
            dropped: Vec::new(),
            unfit: Vec::new(),
            dirty: Vec::new(),
            offset_px: 0.0,
            cursor: Cursor::default(),
            cursor_placed: None,
            background: Rgba::TRANSPARENT,
            palette: None,
            source: None,
            marks: Vec::new(),
            row_buf: RowBuf::default(),
            stats: FrameStats::default(),
            ligatures: false,
            #[cfg(test)]
            fault: Fault::None,
        })
    }

    /// Whether contiguous single-column ASCII runs are coalesced for font ligatures.
    pub fn ligatures(&self) -> bool {
        self.ligatures
    }

    /// Turns multi-cell ASCII run coalescing on or off; rebuilds visible rows on the next build.
    pub fn set_ligatures(&mut self, enabled: bool) {
        if self.ligatures != enabled {
            self.ligatures = enabled;
            self.keys.fill(None);
        }
    }

    /// Forgets everything drawn so far, glyphs included. For a lost GPU context or a changed
    /// font: the next build fills every slot and asks for every glyph again.
    pub fn invalidate(&mut self) {
        self.atlas.reset();
        self.keys.fill(None);
        self.source = None;
        self.offset_px = f32::NAN;
    }

    /// `slots * cols` instances; slot `s` starts at `s * cols`.
    pub fn instances(&self) -> &[Instance] {
        &self.instances
    }

    /// The on-screen row of each slot, or [`EMPTY_SLOT`].
    pub fn slot_rows(&self) -> &[i32] {
        &self.slot_rows
    }

    /// Slots written by the last build, merged and ascending.
    pub fn dirty(&self) -> &[DirtyRange] {
        &self.dirty
    }

    /// Top edge of row 0 in device pixels, `-cell_h < offset_px <= 0`.
    pub fn offset_px(&self) -> f32 {
        self.offset_px
    }

    pub fn cursor(&self) -> Cursor {
        self.cursor
    }

    /// Colour behind cells whose `bg` alpha is 0.
    pub fn background(&self) -> Rgba {
        self.background
    }

    pub fn cols(&self) -> usize {
        self.cols
    }

    /// Glyphs the last build allocated. Serve them before uploading [`dirty`](Self::dirty).
    pub fn requests(&self) -> &[GlyphRequest] {
        &self.atlas.requests
    }

    /// Text and coverage bytes the requests point into.
    pub fn arena(&self) -> &[u8] {
        &self.atlas.arena
    }

    /// Rises each time the atlas is emptied.
    pub fn atlas_epoch(&self) -> u32 {
        self.atlas.epoch()
    }

    pub fn metrics(&self) -> Metrics {
        self.atlas.metrics()
    }

    pub fn stats(&self) -> FrameStats {
        self.stats
    }

    /// The drawing layer rasterised `slot` and found colour. Every instance using a slot
    /// requested by the last build lies in that build's dirty rows, so patching those is
    /// enough, provided this is called before they are uploaded.
    pub fn glyph_is_colour(&mut self, slot: u16) {
        if !self.atlas.set_color(slot) {
            return;
        }
        for range in &self.dirty {
            let cells = range.start as usize * self.cols..range.end as usize * self.cols;
            for instance in &mut self.instances[cells] {
                if instance.glyph & 0xffff == slot as u32 {
                    instance.glyph |= COLOR_GLYPH;
                }
            }
        }
    }

    /// Brings the frame up to date with `grid` as `view` shows it. Call [`View::tick`] first.
    ///
    /// `marks` adds a line's selection, search and link ranges to the vector, which it gets
    /// empty; it is asked once for each visible line.
    pub fn build<G: TermGrid>(
        &mut self,
        grid: &G,
        view: &mut View,
        look: CursorLook,
        mut marks: impl FnMut(i32, &mut Vec<Mark>),
    ) -> FrameStatus {
        self.dirty.clear();
        self.atlas.requests.clear();
        self.atlas.arena.clear();
        self.stats = FrameStats::default();
        if grid.is_torn() {
            return FrameStatus::Held;
        }
        view.follow(grid);

        let source = Source {
            view: view.id(),
            revision: grid.revision(),
            theme: view.theme_revision(),
        };
        let same_source = self.source == Some(source);
        if !same_source {
            self.adopt(grid, view, source);
        }
        self.rebuilt.fill(false);

        let position = view.position();
        let cell_h = self.atlas.metrics().cell_h as f32;
        let fraction = position.sub_px / view.cell_height();
        // Row 0 shows the bottom `fraction` of its line, so it is one line further back.
        let above = position.rows as i32 + i32::from(fraction > 0.0);
        let offset_px = if fraction > 0.0 {
            // A remainder too small for f32 must not round to a whole cell.
            ((fraction - 1.0) as f32 * cell_h).max(-cell_h.next_down())
        } else {
            0.0
        };

        let old_cursor = self.cursor;
        // Finding a wide glyph under the cursor means reading its row.
        if !same_source || self.cursor_placed != Some((above, look)) {
            self.cursor = self.place_cursor(grid, above, look);
            self.cursor_placed = Some((above, look));
        }

        std::mem::swap(&mut self.slot_rows, &mut self.previous_slot_rows);
        self.fill_slots(grid, view, above, same_source, &mut marks);
        // A full atlas is emptied and the screen built again. When even that left cells blank,
        // the next try waits until half of that screen has changed: until then it would
        // rasterise everything anew each frame, most likely for nothing.
        let unfit = self.visible(&self.unfit).filter(|unfit| *unfit).count();
        let may_empty = unfit * 2 <= self.visible(&self.unfit).count();
        if may_empty && self.has_blanks() {
            self.atlas.reset();
            self.keys.fill(None);
            self.fill_slots(grid, view, above, false, &mut marks);
            let overflowed = self.has_blanks();
            self.unfit.fill(overflowed);
        }
        self.stats.glyphs_dropped = self.visible(&self.dropped).sum();
        self.collect_dirty();

        let changed = !self.dirty.is_empty()
            || self.offset_px.to_bits() != offset_px.to_bits()
            || self.slot_rows != self.previous_slot_rows
            || self.cursor != old_cursor;
        self.offset_px = offset_px;
        if changed {
            FrameStatus::Changed
        } else {
            FrameStatus::Unchanged
        }
    }

    /// The entries of `per_slot` for slots that hold a row.
    fn visible<'a, T: Copy>(&'a self, per_slot: &'a [T]) -> impl Iterator<Item = T> + 'a {
        let slots = per_slot.iter().zip(&self.slot_rows);
        slots
            .filter(|(_, row)| **row != EMPTY_SLOT)
            .map(|(entry, _)| *entry)
    }

    /// Whether a visible cell is blank for want of a glyph slot.
    fn has_blanks(&self) -> bool {
        self.visible(&self.dropped).any(|cells| cells > 0)
    }

    /// Takes over the grid's size and colours after anything about them may have changed.
    fn adopt<G: TermGrid>(&mut self, grid: &G, view: &View, source: Source) {
        let (rows, cols) = (grid.screen_rows(), grid.columns());
        if (rows, cols) != (self.rows, self.cols) {
            let slots = rows + 2;
            (self.rows, self.cols) = (rows, cols);
            self.instances.clear();
            self.instances.resize(slots * cols, Instance::default());
            self.keys.clear();
            self.keys.resize(slots, None);
            self.slot_rows.clear();
            self.slot_rows.resize(slots, EMPTY_SLOT);
            self.previous_slot_rows.clear();
            self.previous_slot_rows.resize(slots, EMPTY_SLOT);
            self.rebuilt.clear();
            self.rebuilt.resize(slots, false);
            self.checked.clear();
            self.checked.resize(slots, 0);
            self.dropped.clear();
            self.dropped.resize(slots, 0);
            self.unfit.clear();
            self.unfit.resize(slots, false);
        }
        if self.source.is_none_or(|s| s.view != source.view) {
            self.keys.fill(None);
        }
        let palette = Palette::new(view.theme(), grid);
        if self.palette.as_ref() != Some(&palette)
            || self.source.is_none_or(|s| s.theme != source.theme)
        {
            self.keys.fill(None);
            let bg = palette.background();
            self.background = Rgba {
                a: view.theme().background.a,
                ..Rgba::opaque(bg)
            };
            self.palette = Some(palette);
        }
        self.source = Some(source);
    }

    fn place_cursor<G: TermGrid>(&mut self, grid: &G, above: i32, look: CursorLook) -> Cursor {
        let cursor = grid.cursor();
        if !cursor.visible || !look.visible || cursor.line >= self.rows || self.cols == 0 {
            return Cursor::default();
        }
        let row = cursor.line as i32 + above;
        if row > self.rows as i32 {
            return Cursor::default();
        }
        let mut col = cursor.col.min(self.cols - 1);
        grid.read_row(cursor.line as i32, &mut self.row_buf);
        let cells = &self.row_buf.cells;
        let wide = |col: usize| cells.get(col).is_some_and(|c| c.is_wide());
        if col > 0 && cells.get(col).is_some_and(|c| c.is_wide_tail()) && wide(col - 1) {
            col -= 1;
        }
        let shape = match cursor.shape {
            _ if !look.focused => CursorDraw::Hollow,
            CursorShape::Block => CursorDraw::Block,
            CursorShape::Underline => CursorDraw::Underline,
            CursorShape::Beam => CursorDraw::Bar,
            CursorShape::HollowBlock => CursorDraw::Hollow,
        };
        Cursor {
            col: col as u32,
            row,
            width_cells: if wide(col) && col + 1 < self.cols {
                2
            } else {
                1
            },
            shape,
            rgba: self
                .palette
                .as_ref()
                .map_or(0, |p| Rgba::opaque(p.cursor()).packed()),
        }
    }

    /// Assigns the visible rows to slots and builds the stale ones.
    fn fill_slots<G: TermGrid>(
        &mut self,
        grid: &G,
        view: &View,
        above: i32,
        same_source: bool,
        marks: &mut impl FnMut(i32, &mut Vec<Mark>),
    ) {
        let (origin, epoch, revision) = (grid.origin(), grid.epoch(), grid.revision());
        let oldest = -(grid.history_rows() as i32);
        let slots = self.keys.len() as i64;
        self.slot_rows.fill(EMPTY_SLOT);
        for row in -1..=self.rows as i32 {
            let line = row - above;
            if line < oldest || line >= self.rows as i32 {
                continue;
            }
            let abs = origin + line as i64;
            let slot = abs.rem_euclid(slots) as usize;
            self.slot_rows[slot] = row;
            self.marks.clear();
            marks(line, &mut self.marks);
            let mut marks = self.marks.iter().fold(0, |hash, m| {
                let ends = (m.start as u64) << 32 | m.end as u64;
                mix(mix(hash, ends), 1 + m.kind as u64)
            });
            if self.block_cursor_on(row)
                || (self.ligatures
                    && self.cursor.shape != CursorDraw::None
                    && self.cursor.row == row)
            {
                let ends = (self.cursor.col as u64) << 32 | self.cursor.width_cells as u64;
                marks = mix(mix(marks, ends), 1 << 32);
            }
            let old = self.keys[slot].filter(|k| k.abs == abs && k.epoch == epoch);
            let stamp = match old {
                Some(key) if same_source && self.checked[slot] == revision => key.stamp,
                _ => grid.row_stamp(line),
            };
            let key = RowKey {
                abs,
                epoch,
                stamp,
                marks,
            };
            self.checked[slot] = revision;
            if old == Some(key) || self.faulty_hit(slot, key) {
                continue;
            }
            self.dropped[slot] = self.build_row(grid, view, line, row, slot);
            self.keys[slot] = Some(key);
            self.unfit[slot] = false;
            self.rebuilt[slot] = true;
            self.stats.rows_built += 1;
        }
    }

    /// Whether a block cursor recolours a cell of this row.
    fn block_cursor_on(&self, row: i32) -> bool {
        self.cursor.shape == CursorDraw::Block && self.cursor.row == row
    }

    #[cfg(not(test))]
    fn faulty_hit(&self, _slot: usize, _key: RowKey) -> bool {
        false
    }

    #[cfg(test)]
    fn faulty_hit(&self, slot: usize, key: RowKey) -> bool {
        let Some(old) = self.keys[slot] else {
            return false;
        };
        match self.fault {
            Fault::None => false,
            Fault::IgnoreStamps => {
                RowKey {
                    stamp: key.stamp,
                    ..old
                } == key
            }
            Fault::IgnoreMarks => {
                RowKey {
                    marks: key.marks,
                    ..old
                } == key
            }
            Fault::IgnoreEntering => old.abs != key.abs,
        }
    }

    /// Writes a row's instances. Returns how many glyphs had no slot.
    fn build_row<G: TermGrid>(
        &mut self,
        grid: &G,
        view: &View,
        line: i32,
        screen_row: i32,
        slot: usize,
    ) -> u32 {
        let Some(palette) = &self.palette else {
            return 0;
        };
        let mut dropped = 0;
        grid.read_row(line, &mut self.row_buf);
        let row = &self.row_buf;
        let out = &mut self.instances[slot * self.cols..][..self.cols];
        out.fill(Instance::default());

        let mut last_style = None;
        let mut attrs = 0;
        let mut base = Instance::default();
        if !self.ligatures {
            for (col, (cell, instance)) in row.cells.iter().zip(out.iter_mut()).enumerate() {
                let wide_tail = cell.is_wide_tail() && col > 0 && row.cells[col - 1].is_wide();
                if !wide_tail && last_style != Some(cell.style) {
                    let style = row.style(*cell);
                    last_style = Some(cell.style);
                    attrs = style.attrs;
                    let resolved = palette.resolve(&style);
                    base = Instance {
                        glyph: 0,
                        fg: Rgba::opaque(resolved.fg).packed(),
                        bg: resolved.bg.map_or(0, |c| Rgba::opaque(c).packed()),
                        deco: decoration(attrs, &resolved),
                    };
                }
                // A wide glyph's second half keeps its colours and decoration.
                *instance = base;
                if cell.is_spacer() || attrs & attr::HIDDEN != 0 {
                    continue;
                }
                let (ch, marks) = row.text(*cell);
                if marks.is_empty() && ch.is_whitespace() {
                    continue;
                }
                let wide = cell.is_wide() && col + 1 < self.cols;
                let style = flag(attrs & attr::BOLD != 0, request_flag::BOLD)
                    | flag(attrs & attr::ITALIC != 0, request_flag::ITALIC)
                    | flag(wide, request_flag::WIDE);
                let marks = &marks[..marks.len().min(MAX_MARKS)];
                match self.atlas.glyph(ch, marks, style) {
                    Ok(bits) => instance.glyph = bits | if wide { WIDE_GLYPH } else { 0 },
                    Err(Full) => dropped += 1,
                }
            }
        } else {
            let n = row.cells.len().min(self.cols);
            let row_cells = &row.cells[..n];
            let max_span = self.atlas.max_span_cells();
            let cursor_cols = (self.cursor.shape != CursorDraw::None
                && self.cursor.row == screen_row)
                .then_some((
                    self.cursor.col as usize,
                    (self.cursor.col + self.cursor.width_cells) as usize,
                ));
            let in_cursor = |c: usize| cursor_cols.is_some_and(|(s, e)| c >= s && c < e);
            let is_mark_boundary = |c: usize| {
                !self.marks.is_empty()
                    && self.marks.iter().any(|m| {
                        let r = whole_glyphs(row_cells, m.start as usize, m.end as usize);
                        r.start == c || r.end == c
                    })
            };
            let mut run_buf = [0u8; MAX_SPAN_CELLS];
            let mut col = 0;
            while col < n {
                let cell = row_cells[col];
                let wide_tail = cell.is_wide_tail() && col > 0 && row_cells[col - 1].is_wide();
                if !wide_tail && last_style != Some(cell.style) {
                    let style = row.style(cell);
                    last_style = Some(cell.style);
                    attrs = style.attrs;
                    let resolved = palette.resolve(&style);
                    base = Instance {
                        glyph: 0,
                        fg: Rgba::opaque(resolved.fg).packed(),
                        bg: resolved.bg.map_or(0, |c| Rgba::opaque(c).packed()),
                        deco: decoration(attrs, &resolved),
                    };
                }
                out[col] = base;
                if cell.is_spacer() || attrs & attr::HIDDEN != 0 {
                    col += 1;
                    continue;
                }
                let (ch, marks) = row.text(cell);
                if marks.is_empty() && ch.is_whitespace() {
                    col += 1;
                    continue;
                }
                if max_span >= 2
                    && !cell.is_wide()
                    && marks.is_empty()
                    && ch.is_ascii_graphic()
                    && !in_cursor(col)
                {
                    run_buf[0] = ch as u8;
                    let mut len = 1usize;
                    while col + len < n && len < max_span {
                        let next_col = col + len;
                        if in_cursor(next_col) || is_mark_boundary(next_col) {
                            break;
                        }
                        let next_cell = row_cells[next_col];
                        if next_cell.style != cell.style
                            || next_cell.is_spacer()
                            || next_cell.is_wide()
                        {
                            break;
                        }
                        let (next_ch, next_marks) = row.text(next_cell);
                        if !next_marks.is_empty() || !next_ch.is_ascii_graphic() {
                            break;
                        }
                        run_buf[len] = next_ch as u8;
                        len += 1;
                    }
                    if len >= 2 {
                        for inst in &mut out[col + 1..col + len] {
                            *inst = base;
                        }
                        let style = flag(attrs & attr::BOLD != 0, request_flag::BOLD)
                            | flag(attrs & attr::ITALIC != 0, request_flag::ITALIC);
                        match self.atlas.run(&run_buf[..len], style) {
                            Ok(bits) => out[col].glyph = bits,
                            Err(Full) => dropped += len as u32,
                        }
                        col += len;
                        continue;
                    }
                }
                let wide = cell.is_wide() && col + 1 < self.cols;
                let style = flag(attrs & attr::BOLD != 0, request_flag::BOLD)
                    | flag(attrs & attr::ITALIC != 0, request_flag::ITALIC)
                    | flag(wide, request_flag::WIDE);
                let marks = &marks[..marks.len().min(MAX_MARKS)];
                match self.atlas.glyph(ch, marks, style) {
                    Ok(bits) => out[col].glyph = bits | if wide { WIDE_GLYPH } else { 0 },
                    Err(Full) => dropped += 1,
                }
                col += 1;
            }
        }

        let theme = view.theme();
        let cells = &row.cells[..row.cells.len().min(self.cols)];
        for mark in &self.marks {
            let cols = whole_glyphs(cells, mark.start as usize, mark.end as usize);
            for instance in &mut out[cols] {
                match mark.kind {
                    MarkKind::SearchMatch => tint(instance, theme.search_match),
                    MarkKind::ActiveSearchMatch => tint(instance, theme.active_search_match),
                    MarkKind::Selection => {
                        tint(instance, theme.selection);
                        if let Some(text) = theme.selection_text {
                            instance.fg = Rgba::opaque(text).packed();
                        }
                    }
                    MarkKind::Link if instance.deco & DECO_UNDERLINE_MASK == 0 => {
                        instance.deco = (instance.deco & 0xff) | 1 | (instance.fg << 8);
                    }
                    MarkKind::Link => {}
                }
            }
        }
        if self.cursor.shape == CursorDraw::Block && self.cursor.row == screen_row {
            let text = theme.cursor_text.unwrap_or(palette.background());
            let from = self.cursor.col as usize;
            for instance in &mut out[from..from + self.cursor.width_cells as usize] {
                instance.bg = Rgba::opaque(palette.cursor()).packed();
                instance.fg = Rgba::opaque(text).packed();
            }
        }
        dropped
    }

    fn collect_dirty(&mut self) {
        for (slot, _) in self.rebuilt.iter().enumerate().filter(|(_, r)| **r) {
            let slot = slot as u32;
            match self.dirty.last_mut() {
                Some(last) if last.end == slot => last.end += 1,
                _ => self.dirty.push(DirtyRange {
                    start: slot,
                    end: slot + 1,
                }),
            }
        }
    }
}

const fn flag(on: bool, bit: u16) -> u16 {
    if on {
        bit
    } else {
        0
    }
}

/// Draws a highlight under the text and over the cell's background.
fn tint(instance: &mut Instance, color: Rgba) {
    let [r, g, b, a] = instance.bg.to_le_bytes();
    instance.bg = color.over(Rgba::new(r, g, b, a)).packed();
}

fn decoration(attrs: u16, resolved: &ResolvedStyle) -> u32 {
    if attrs & attr::HIDDEN != 0 {
        return 0;
    }
    let has = |bit: u16| attrs & bit != 0;
    let underline = if has(attr::UNDERCURL) {
        3
    } else if has(attr::DOUBLE_UNDERLINE) {
        2
    } else if has(attr::DOTTED_UNDERLINE) {
        4
    } else if has(attr::DASHED_UNDERLINE) {
        5
    } else {
        u32::from(has(attr::UNDERLINE))
    };
    let mut deco = underline;
    if has(attr::STRIKEOUT) {
        deco |= DECO_STRIKE;
    }
    if has(attr::OVERLINE) {
        deco |= DECO_OVERLINE;
    }
    if deco != 0 {
        let c = resolved.underline;
        deco |= u32::from_le_bytes([0, c.r, c.g, c.b]);
    }
    deco
}
