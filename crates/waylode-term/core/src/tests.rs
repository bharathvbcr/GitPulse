// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The view and the frame builder over a grid that is easy to check by eye.

use std::collections::HashMap;

use crate::frame::{
    CursorDraw, CursorLook, DirtyRange, Fault, FrameBuilder, FrameStatus, Instance, Mark, MarkKind,
    Metrics, EMPTY_SLOT,
};
use crate::grid::{
    attr, CursorShape, GridCell, GridCursor, RgbColor, RowBuf, Style, TermColor, TermGrid,
};
use crate::test_grid::{Glyph, TestGrid};
use crate::theme::{Rgba, Theme};
use crate::view::{Moved, View, SYNC_TIMEOUT_MS};

const CELL_H: u32 = 16;
const H: f64 = CELL_H as f64;
const METRICS: Metrics = Metrics {
    cell_w: 8,
    cell_h: CELL_H,
    atlas_px: 1024,
};
const WIDE_BIT: u32 = 1 << 17;

/// Text, request flags, and the instance without its slot number.
type Drawn = (String, u16, Instance);

/// What a drawing layer ends up with: memory written only through dirty ranges, and glyphs
/// known only through requests.
#[derive(Default)]
struct Gpu {
    instances: Vec<Instance>,
    slot_rows: Vec<i32>,
    glyphs: HashMap<u16, (String, u16)>,
    epoch: u32,
    cols: usize,
    offset: f32,
}

impl Gpu {
    fn take(&mut self, frame: &FrameBuilder, status: FrameStatus) {
        if status == FrameStatus::Held {
            return;
        }
        if frame.atlas_epoch() != self.epoch {
            self.glyphs.clear();
            self.epoch = frame.atlas_epoch();
        }
        for r in frame.requests() {
            let bytes = &frame.arena()[r.text_off as usize..][..r.text_len as usize];
            let text = String::from_utf8(bytes.to_vec()).expect("no masks here");
            let known = self.glyphs.insert(r.slot, (text, r.flags));
            assert!(known.is_none(), "slot {} handed out twice", r.slot);
        }
        let resized = frame.instances().len() != self.instances.len() || frame.cols() != self.cols;
        if resized {
            self.instances = vec![Instance::default(); frame.instances().len()];
            self.cols = frame.cols();
        }
        let mut end = 0;
        for d in frame.dirty() {
            assert!(
                d.start < d.end && (d.start > end || end == 0),
                "merged, ascending"
            );
            end = d.end;
            let cells = d.start as usize * self.cols..d.end as usize * self.cols;
            self.instances[cells.clone()].copy_from_slice(&frame.instances()[cells]);
        }
        self.slot_rows = frame.slot_rows().to_vec();
        self.offset = frame.offset_px();
    }

    /// Screen row to its cells, with glyph slots replaced by the text drawn there.
    fn picture(&self) -> Vec<(i32, Vec<Drawn>)> {
        let mut rows: Vec<_> = self
            .slot_rows
            .iter()
            .enumerate()
            .filter(|(_, row)| **row != EMPTY_SLOT)
            .map(|(slot, row)| {
                let cells = &self.instances[slot * self.cols..][..self.cols];
                (*row, cells.iter().map(|i| self.cell(*i)).collect())
            })
            .collect();
        rows.sort_by_key(|(row, _)| *row);
        rows
    }

    fn cell(&self, i: Instance) -> Drawn {
        let slot = (i.glyph & 0xffff) as u16;
        let (text, flags) = match slot {
            0 => (String::new(), 0),
            slot => self.glyphs[&slot].clone(),
        };
        let bare = Instance {
            glyph: i.glyph & !0xffff,
            ..i
        };
        (text, flags, bare)
    }

    fn text(&self, row: i32) -> String {
        let picture = self.picture();
        let cells = &picture.iter().find(|(r, _)| *r == row).expect("row").1;
        let text: String = cells
            .iter()
            .map(|(t, ..)| if t.is_empty() { " " } else { t })
            .collect();
        text.trim_end().to_owned()
    }

    /// Top edge on screen of the row whose text is `text`.
    fn y_of(&self, text: &str) -> Option<f64> {
        self.slot_rows
            .iter()
            .filter(|r| **r != EMPTY_SLOT)
            .find(|r| self.text(**r) == text)
            .map(|r| *r as f64 * H + self.offset as f64)
    }
}

/// A grid, the view on it, a builder and what a drawing layer would show.
struct Rig {
    grid: TestGrid,
    view: View,
    frame: FrameBuilder,
    gpu: Gpu,
    marks: Vec<(i64, Mark)>,
    look: CursorLook,
    now: f64,
}

impl Rig {
    fn new(grid: TestGrid) -> Self {
        Self {
            grid,
            view: View::new(H),
            frame: FrameBuilder::new(METRICS, None).expect("metrics"),
            gpu: Gpu::default(),
            marks: Vec::new(),
            look: CursorLook::default(),
            now: 0.0,
        }
    }

    fn draw(&mut self) -> FrameStatus {
        self.view.tick(&mut self.grid, self.now);
        let status = Self::build(
            &mut self.frame,
            &self.grid,
            &mut self.view,
            self.look,
            &self.marks,
        );
        self.gpu.take(&self.frame, status);
        status
    }

    fn build(
        frame: &mut FrameBuilder,
        grid: &TestGrid,
        view: &mut View,
        look: CursorLook,
        marks: &[(i64, Mark)],
    ) -> FrameStatus {
        let origin = grid.origin();
        frame.build(grid, view, look, |line, out| {
            let of_line = marks.iter().filter(|(l, _)| *l == origin + line as i64);
            out.extend(of_line.map(|(_, m)| *m));
        })
    }

    /// Advances one 120 Hz frame and draws it.
    fn frame(&mut self) -> FrameStatus {
        self.now += 1000.0 / 120.0;
        self.draw()
    }

    /// The picture a builder without a past makes of the same state.
    fn rebuild(&mut self) -> (Gpu, FrameBuilder) {
        let mut frame = FrameBuilder::new(self.frame.metrics(), None).expect("metrics");
        let status = Self::build(
            &mut frame,
            &self.grid,
            &mut self.view,
            self.look,
            &self.marks,
        );
        let mut gpu = Gpu::default();
        gpu.take(&frame, status);
        (gpu, frame)
    }

    /// Compares what the drawing layer holds with a build from scratch.
    fn matches_scratch(&mut self) -> Result<(), String> {
        let (gpu, frame) = self.rebuild();
        let (have, want) = (self.gpu.picture(), gpu.picture());
        for (h, w) in have.iter().zip(&want) {
            if h != w {
                return Err(format!("row {}:\nhave {:?}\nwant {:?}", w.0, h.1, w.1));
            }
        }
        if have.len() != want.len() {
            return Err(format!("{} rows, want {}", have.len(), want.len()));
        }
        if self.gpu.offset.to_bits() != gpu.offset.to_bits() {
            return Err(format!("offset {}, want {}", self.gpu.offset, gpu.offset));
        }
        if self.frame.cursor() != frame.cursor() || self.frame.background() != frame.background() {
            return Err("cursor or background".to_owned());
        }
        Ok(())
    }

    /// Every pixel of the pane that has content is covered by a slot holding the right line.
    fn assert_covered(&self) {
        let rows = self.grid.screen_rows() as i32;
        let position = self.view.position();
        let above = position.rows as i32 + i32::from(position.sub_px > 0.0);
        assert!(self.gpu.offset > -(H as f32) && self.gpu.offset <= 0.0);
        let last = if self.gpu.offset < 0.0 {
            rows
        } else {
            rows - 1
        };
        for row in 0..=last {
            let line = row - above;
            if line >= -(self.grid.history_rows() as i32) && line < rows {
                assert!(self.gpu.slot_rows.contains(&row), "gap at row {row}");
            }
        }
    }

    /// The text drawn is the text of the grid, read without the builder's code.
    fn assert_text(&self) {
        let position = self.view.position();
        let above = position.rows as i32 + i32::from(position.sub_px > 0.0);
        for (row, cells) in self.gpu.picture() {
            let line = self.grid.line(row - above);
            for ((text, flags, bare), (glyph, style)) in cells.iter().zip(&line.cells) {
                let (want, wide) = match glyph {
                    _ if style.attrs & attr::HIDDEN != 0 => (String::new(), false),
                    Glyph::Text(' ', marks) if marks.is_empty() => (String::new(), false),
                    Glyph::Text(base, marks) => {
                        (std::iter::once(base).chain(marks).collect(), false)
                    }
                    Glyph::Wide(base) => (base.to_string(), true),
                    Glyph::Tail | Glyph::MarginBlank => (String::new(), false),
                };
                assert_eq!(*text, want, "row {row}");
                assert_eq!(bare.glyph == WIDE_BIT, wide);
                if !text.is_empty() {
                    let bold = style.attrs & attr::BOLD != 0;
                    let italic = style.attrs & attr::ITALIC != 0;
                    let want = u16::from(bold) | u16::from(italic) << 1 | u16::from(wide) << 2;
                    assert_eq!(*flags, want);
                }
            }
        }
    }
}

fn mark(start: u32, end: u32, kind: MarkKind) -> Mark {
    Mark { start, end, kind }
}

fn fg(color: TermColor) -> Style {
    Style {
        fg: color,
        ..Style::default()
    }
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 16) % n as u64) as usize
    }

    fn style(&mut self) -> Style {
        let color = |rng: &mut Self| match rng.below(4) {
            0 => TermColor::Indexed(rng.below(256) as u8),
            1 => TermColor::Rgb(RgbColor::new(rng.below(256) as u8, 10, 200)),
            _ => TermColor::Default,
        };
        Style {
            fg: color(self),
            bg: color(self),
            underline: (self.below(4) == 0).then(|| color(self)),
            attrs: if self.below(2) == 0 {
                0
            } else {
                self.below(1 << 12) as u16
            },
        }
    }

    fn text(&mut self) -> String {
        const PIECES: [&str; 12] = [
            "a",
            "Zebra ",
            "日",
            "漢字",
            "e\u{301}",
            "🚀",
            "x\u{300}\u{301}",
            " ",
            "─│┌",
            "é",
            "0",
            "  ",
        ];
        (0..1 + self.below(12))
            .map(|_| PIECES[self.below(PIECES.len())])
            .collect()
    }
}

/// One random change to anything a frame depends on.
fn random_step(rig: &mut Rig, rng: &mut Rng) {
    let rows = rig.grid.screen_rows();
    let cols = rig.grid.columns();
    match rng.below(26) {
        0..=3 => {
            for _ in 0..rng.below(4) {
                let text = rng.text();
                rig.grid.print(&text);
            }
        }
        4..=6 => {
            let (row, col) = (rng.below(rows), rng.below(cols));
            let (text, style) = (rng.text(), rng.style());
            rig.grid.write(row, col, &text, style);
        }
        7..=9 => {
            let px = rng.below(4000) as f64 / 40.0 - 50.0;
            rig.view.scroll_by_px(&rig.grid, px);
        }
        10 => rig.view.end_scroll(&rig.grid),
        11..=13 => {
            let px = (rng.below(400) as f64 - 200.0) * 1.5;
            rig.view.wheel(&rig.grid, px, rig.now);
        }
        14 => rig.view.glide_to_bottom(&rig.grid, rig.now),
        15 => rig.view.jump_to_row(&rig.grid, rng.below(30)),
        16 | 17 => {
            rig.marks.clear();
            for _ in 0..rng.below(4) {
                let line = rig.grid.origin() + rng.below(rows * 2) as i64 - rows as i64;
                let start = rng.below(cols) as u32;
                let kind = [
                    MarkKind::Selection,
                    MarkKind::SearchMatch,
                    MarkKind::ActiveSearchMatch,
                    MarkKind::Link,
                ][rng.below(4)];
                let end = start + rng.below(cols + 3) as u32;
                rig.marks.push((line, mark(start, end, kind)));
            }
        }
        18 | 19 => {
            rig.grid.cursor.line = rng.below(rows);
            rig.grid.cursor.col = rng.below(cols);
            rig.grid.cursor.visible = rng.below(5) != 0;
            rig.grid.cursor.shape = [CursorShape::Block, CursorShape::Beam][rng.below(2)];
            rig.grid.changed();
        }
        20 => {
            rig.look = CursorLook {
                focused: rng.below(3) != 0,
                visible: rng.below(3) != 0,
            }
        }
        21 => {
            let slot = [1, 256, 257, 258][rng.below(4)];
            rig.grid.palette[slot] =
                (rng.below(2) == 0).then(|| RgbColor::new(rng.below(256) as u8, 1, 2));
            rig.grid.changed();
        }
        22 => {
            let mut theme = Theme::GITHUB_DARK;
            theme.bold_is_bright = rng.below(2) == 0;
            theme.background.a = rng.below(256) as u8;
            rig.view.set_theme(theme);
        }
        23 => {
            let (r, c) = (1 + rng.below(12), 2 + rng.below(30));
            let keep_width = rng.below(2) == 0;
            rig.grid.resize(r, if keep_width { cols } else { c });
        }
        24 => {
            let on = !rig.grid.alt_screen();
            rig.grid.set_alt(on);
        }
        _ => match rng.below(4) {
            0 => rig.grid.clear_history(),
            1 => rig.view.set_cell_height(H),
            _ => {
                let id = rig.grid.revision();
                rig.grid.update = Some(id);
                rig.grid.torn = rng.below(2) == 0;
                rig.grid.changed();
            }
        },
    }
}

/// Walks at random, comparing after every frame. Returns the first difference.
fn walk(seed: u64, steps: usize, fault: Fault) -> Result<(), String> {
    let mut rng = Rng(seed);
    let mut rig = Rig::new(TestGrid::new(6, 20, 25));
    rig.frame.fault = fault;
    for step in 0..steps {
        for _ in 0..1 + rng.below(3) {
            random_step(&mut rig, &mut rng);
        }
        let status = rig.frame();
        if status == FrameStatus::Held {
            assert!(rig.grid.torn);
            continue;
        }
        rig.matches_scratch()
            .map_err(|e| format!("seed {seed:#x} step {step}: {e}"))?;
        if fault == Fault::None {
            rig.assert_covered();
            rig.assert_text();
            assert_eq!(rig.draw(), FrameStatus::Unchanged, "step {step}");
            assert!(rig.frame.dirty().is_empty());
        }
    }
    Ok(())
}

#[test]
fn a_random_walk_draws_what_a_full_rebuild_draws() {
    for seed in [0x9e37_79b9, 0xdead_beef_cafe, 0x1234_5678_9abc_def1, 42] {
        walk(seed, 3000, Fault::None).unwrap_or_else(|e| panic!("{e}"));
    }
}

#[test]
fn the_oracle_notices_every_kind_of_broken_cache() {
    for fault in [
        Fault::IgnoreStamps,
        Fault::IgnoreMarks,
        Fault::IgnoreEntering,
    ] {
        assert!(walk(42, 3000, fault).is_err(), "{fault:?} went unnoticed");
    }
}

#[test]
fn a_scrolled_back_row_stays_put_while_output_streams() {
    let mut rig = Rig::new(TestGrid::numbered(10, 20, 500, 200));
    rig.view.scroll_by_px(&rig.grid, 40.0 * H + 5.25);
    rig.draw();
    let y = rig.gpu.y_of("155").expect("visible");
    for i in 200..600 {
        rig.grid.print(&i.to_string());
        rig.frame();
        assert_eq!(rig.gpu.y_of("155"), Some(y), "after line {i}");
        rig.assert_covered();
    }
}

#[test]
fn the_view_holds_at_the_history_cap_until_its_rows_are_evicted() {
    let mut rig = Rig::new(TestGrid::numbered(10, 20, 100, 400));
    assert_eq!(rig.grid.history_rows(), 100);
    rig.view.scroll_by_px(&rig.grid, 30.0 * H + 3.5);
    rig.draw();
    let y = rig.gpu.y_of("365").expect("visible");
    for i in 400..469 {
        rig.grid.print(&i.to_string());
        rig.frame();
        assert_eq!(rig.gpu.y_of("365"), Some(y), "after line {i}");
    }
    // The top row is evicted: the view rests on the oldest row, whole.
    rig.grid.print("469");
    rig.frame();
    assert_eq!(rig.view.position().rows, 100);
    assert_eq!(rig.view.position().sub_px, 0.0);
    assert_eq!(rig.gpu.offset, 0.0);
    assert_eq!(rig.gpu.text(0), rig_text(&rig.grid, -100));
}

fn rig_text(grid: &TestGrid, line: i32) -> String {
    let cells = &grid.line(line).cells;
    let text: String = cells
        .iter()
        .map(|(g, _)| if let Glyph::Text(c, _) = g { *c } else { ' ' })
        .collect();
    text.trim_end().to_owned()
}

#[test]
fn a_view_at_the_bottom_follows_output() {
    let mut rig = Rig::new(TestGrid::numbered(5, 20, 100, 50));
    rig.draw();
    for i in 50..80 {
        rig.grid.print(&i.to_string());
        rig.frame();
        assert_eq!(rig.gpu.text(4), i.to_string());
        assert!(rig.view.is_at_bottom());
        // The new row, and the block cursor leaving one row for another.
        assert!(rig.frame.stats().rows_built <= 3);
    }
}

/// Runs `frames` frames of streaming output and checks that one row of content moves only in
/// `direction` (positive: down the screen).
fn assert_one_way(rig: &mut Rig, direction: f64, frames: usize, label: &str) {
    let mut last = f64::NAN;
    for i in 0..frames {
        if i % 3 == 0 {
            rig.grid.print(&format!("s{i}"));
        }
        if rig.frame() == FrameStatus::Held {
            continue;
        }
        // Position of absolute line 0 on screen, whether or not it is drawn.
        let position = rig.view.position();
        let y = position.px(H) - rig.grid.origin() as f64 * H;
        let shown = rig.gpu.offset as f64
            + (position.rows as f64 + f64::from(u8::from(position.sub_px > 0.0))) * H
            - rig.grid.origin() as f64 * H;
        assert!(
            (y - shown).abs() < 1e-3,
            "{label}: the frame shows the view"
        );
        assert!(
            last.is_nan() || (y - last) * direction >= -1e-9,
            "{label}: moved from {last} to {y} at frame {i}"
        );
        last = y;
    }
}

#[test]
fn no_frame_moves_against_the_gesture() {
    let mut rig = Rig::new(TestGrid::numbered(10, 20, 5000, 1000));
    rig.view.wheel(&rig.grid, 120.0, rig.now);
    assert_one_way(&mut rig, 1.0, 4, "wheel up");
    rig.view.wheel(&rig.grid, 120.0, rig.now);
    assert_one_way(&mut rig, 1.0, 80, "second notch, to rest");
    for step in [0.4, 3.7, 0.1, 25.0, 0.3] {
        rig.view.scroll_by_px(&rig.grid, step);
        assert_one_way(&mut rig, 1.0, 2, "trackpad up");
        let before = rig.view.position().px(H);
        rig.view.end_scroll(&rig.grid);
        assert!(rig.view.position().px(H) >= before, "rest after {step}");
        assert_eq!(rig.view.position().px(H).fract(), 0.0);
    }
    // A notch smaller than a pixel, from a fractional position.
    rig.view.scroll_by_px(&rig.grid, 10.3);
    let before = rig.view.position().px(H);
    rig.view.wheel(&rig.grid, 0.1, rig.now);
    assert_one_way(&mut rig, 1.0, 40, "tiny notch");
    assert!(rig.view.position().px(H) >= before);
    // Turning round answers at once.
    rig.view.wheel(&rig.grid, 300.0, rig.now);
    assert_one_way(&mut rig, 1.0, 5, "up again");
    rig.view.wheel(&rig.grid, -60.0, rig.now);
    assert_one_way(&mut rig, -1.0, 80, "reversed");
    rig.view.wheel(&rig.grid, 900.0, rig.now);
    assert_one_way(&mut rig, 1.0, 100, "far up");
    rig.view.glide_to_bottom(&rig.grid, rig.now);
    assert_one_way(&mut rig, -1.0, 200, "to the bottom");
    assert!(rig.view.is_at_bottom());
}

#[test]
fn resizing_rows_keeps_the_content_and_a_new_width_keeps_the_distance() {
    let mut rig = Rig::new(TestGrid::numbered(10, 20, 500, 200));
    rig.view.scroll_by_px(&rig.grid, 40.0 * H + 5.0);
    rig.draw();
    let y = rig.gpu.y_of("155").expect("visible");
    for rows in [7, 12, 3, 30, 10] {
        rig.grid.resize(rows, 20);
        rig.frame();
        let still_in_view = y < rows as f64 * H;
        assert_eq!(
            rig.gpu.y_of("155"),
            still_in_view.then_some(y),
            "{rows} rows"
        );
        rig.assert_covered();
        rig.matches_scratch().expect("same picture");
    }
    let before = rig.view.position();
    rig.grid.resize(10, 33);
    rig.frame();
    assert_eq!(rig.view.position(), before);
    rig.matches_scratch().expect("same picture");
}

#[test]
fn the_alternate_screen_has_no_history_and_the_view_comes_back_to_where_it_was() {
    let mut rig = Rig::new(TestGrid::numbered(5, 20, 100, 50));
    rig.view.scroll_by_px(&rig.grid, 103.0);
    rig.draw();
    let (before, top) = (rig.view.position(), rig.gpu.text(0));
    rig.view.wheel(&rig.grid, 100.0, rig.now);
    rig.grid.set_alt(true);
    assert_eq!(rig.view.follow(&rig.grid), Moved::Replaced);
    rig.frame();
    assert!(rig.view.is_at_bottom() && !rig.view.needs_tick(&rig.grid));
    assert_eq!(rig.view.scrollbar(&rig.grid), None);
    rig.view.scroll_by_px(&rig.grid, 100.0);
    rig.view.wheel(&rig.grid, 100.0, rig.now);
    rig.frame();
    assert!(rig.view.is_at_bottom());
    rig.grid.set_alt(false);
    rig.frame();
    assert_eq!((rig.view.position(), rig.gpu.text(0)), (before, top));
    rig.matches_scratch().expect("same picture");
    // Up and away again between two frames, with output around it.
    rig.grid.print("one");
    rig.grid.set_alt(true);
    rig.grid.set_alt(false);
    rig.grid.print("two");
    rig.frame();
    assert_eq!(rig.view.position().rows, before.rows + 2);
    // Its history is gone: there is nothing to come back to.
    rig.grid.set_alt(true);
    rig.frame();
    rig.grid.set_alt(false);
    rig.grid.clear_history();
    rig.frame();
    assert!(rig.view.is_at_bottom());
    // From the bottom it comes back to the bottom.
    rig.grid.set_alt(true);
    rig.frame();
    rig.grid.set_alt(false);
    rig.grid.print("three");
    rig.frame();
    assert!(rig.view.is_at_bottom());
}

#[test]
fn a_glide_to_the_bottom_that_a_program_cuts_off_counts_as_there() {
    let mut rig = Rig::new(TestGrid::numbered(5, 20, 100, 50));
    rig.view.scroll_by_px(&rig.grid, 400.0);
    rig.frame();
    rig.view.glide_to_bottom(&rig.grid, rig.now);
    rig.frame();
    assert!(!rig.view.is_at_bottom());
    rig.grid.set_alt(true);
    rig.frame();
    rig.grid.set_alt(false);
    rig.frame();
    assert!(rig.view.is_at_bottom());
}

#[test]
fn a_torn_update_keeps_the_last_picture_until_it_ends_or_runs_out() {
    let mut rig = Rig::new(TestGrid::numbered(5, 20, 100, 50));
    rig.draw();
    let before = rig.gpu.picture();
    rig.grid.update = Some(1);
    rig.grid.torn = true;
    rig.grid.print("half");
    let opened = rig.now;
    while rig.frame() == FrameStatus::Held {
        assert!(rig.frame.dirty().is_empty() && rig.frame.requests().is_empty());
        assert_eq!(rig.gpu.picture(), before);
        assert!(rig.view.needs_tick(&rig.grid));
        assert!(rig.now - opened < 2.0 * SYNC_TIMEOUT_MS, "never expired");
    }
    // The clock starts at the first tick that sees the update.
    assert!(rig.now - opened >= SYNC_TIMEOUT_MS);
    assert_eq!(rig.gpu.text(4), "half");
    rig.matches_scratch().expect("same picture");
}

#[test]
fn a_held_update_expires_by_its_own_clock_and_a_new_one_gets_a_new_one() {
    let mut rig = Rig::new(TestGrid::numbered(5, 20, 100, 50));
    // A grid that hides the update itself: frames go on, scrolling included.
    rig.grid.update = Some(1);
    rig.view.scroll_by_px(&rig.grid, 20.0);
    assert_eq!(rig.draw(), FrameStatus::Changed);
    rig.now = 100.0;
    rig.draw();
    rig.grid.update = Some(2);
    rig.now = 200.0;
    rig.draw();
    assert_eq!(rig.grid.update, Some(2), "the second one is new");
    rig.now = 349.0;
    rig.draw();
    assert_eq!(rig.grid.update, Some(2));
    rig.now = 350.0;
    rig.draw();
    assert_eq!(rig.grid.update, None);
}

#[test]
fn scrolling_builds_only_the_rows_that_enter() {
    let mut rig = Rig::new(TestGrid::numbered(20, 20, 500, 300));
    rig.view.scroll_by_px(&rig.grid, 50.0 * H + 1.0);
    rig.draw();
    // Within one row nothing is built at all, whatever the fraction.
    for _ in 0..14 {
        rig.view.scroll_by_px(&rig.grid, 1.0);
        assert_eq!(rig.draw(), FrameStatus::Changed);
        assert_eq!(rig.frame.stats().rows_built, 0);
        assert!(rig.frame.dirty().is_empty());
        rig.assert_covered();
    }
    rig.view.scroll_by_px(&rig.grid, H);
    rig.draw();
    assert_eq!(rig.frame.stats().rows_built, 1);
    assert_eq!(rig.frame.dirty().len(), 1);
    // One changed row is one dirty slot.
    rig.view.jump_to_row(&rig.grid, 0);
    rig.draw();
    rig.grid.write(7, 0, "changed", Style::default());
    rig.draw();
    assert_eq!(rig.frame.stats().rows_built, 1);
    let slot = rig
        .frame
        .slot_rows()
        .iter()
        .position(|r| *r == 7)
        .expect("7") as u32;
    let only = DirtyRange {
        start: slot,
        end: slot + 1,
    };
    assert_eq!(rig.frame.dirty(), [only]);
}

#[test]
fn no_fraction_of_a_row_exposes_a_gap() {
    let mut rig = Rig::new(TestGrid::numbered(4, 8, 50, 30));
    for sub in [1e-300, 1e-9, 0.001, 0.5, 7.99, 15.0, 15.999, 16.0 - 1e-12] {
        for rows in [0.0, 1.0, 10.0, 25.0] {
            rig.view.jump_to_row(&rig.grid, 0);
            rig.view.scroll_by_px(&rig.grid, rows * H);
            rig.view.scroll_by_px(&rig.grid, sub);
            rig.draw();
            rig.assert_covered();
            rig.matches_scratch().expect("same picture");
        }
    }
}

#[test]
fn extreme_sizes_build() {
    for (rows, cols) in [(1, 1), (1, 2), (2, 1), (700, 900)] {
        let mut rig = Rig::new(TestGrid::numbered(rows, cols, 10, 20));
        rig.grid.write(0, 0, "日本e\u{301}", Style::default());
        rig.view.scroll_by_px(&rig.grid, 3.0);
        rig.draw();
        rig.assert_covered();
        rig.assert_text();
        rig.matches_scratch().expect("same picture");
    }
    // An empty grid that has printed nothing.
    let mut rig = Rig::new(TestGrid::new(3, 5, 0));
    assert_eq!(rig.draw(), FrameStatus::Changed);
    rig.assert_covered();
    assert_eq!(rig.draw(), FrameStatus::Unchanged);
}

#[test]
fn wide_and_combining_cells() {
    let mut rig = Rig::new(TestGrid::new(3, 6, 10));
    let underlined = Style {
        bg: TermColor::Indexed(4),
        attrs: attr::UNDERLINE,
        ..Style::default()
    };
    rig.grid.write(0, 0, "日e\u{301}", underlined);
    rig.grid.write(1, 0, "abcde日", Style::default());
    rig.grid.cursor.visible = false;
    rig.draw();
    rig.assert_text();
    let picture = rig.gpu.picture();
    let row = &picture.iter().find(|(r, _)| *r == 0).expect("row 0").1;
    assert_eq!((row[0].0.as_str(), row[0].1), ("日", 4));
    assert_eq!(row[0].2.glyph, WIDE_BIT);
    // The right half carries everything but the glyph.
    assert_eq!(row[1].0, "");
    assert_eq!(
        (row[1].2.fg, row[1].2.bg, row[1].2.deco),
        (row[0].2.fg, row[0].2.bg, row[0].2.deco)
    );
    assert_eq!(row[1].2.deco & 7, 1);
    assert_eq!(row[2].0, "e\u{301}");
    // A selection that covers half a wide glyph covers all of it.
    let origin = rig.grid.origin();
    for (start, end) in [(0, 1), (1, 2)] {
        rig.marks = vec![(origin, mark(start, end, MarkKind::Selection))];
        rig.draw();
        let selection = Theme::GITHUB_DARK.selection.packed();
        let picture = rig.gpu.picture();
        let row = &picture.iter().find(|(r, _)| *r == 0).expect("row 0").1;
        assert_eq!((row[0].2.bg, row[1].2.bg), (selection, selection));
        assert_ne!(row[2].2.bg, selection);
    }
    // So does a block cursor, from either half.
    rig.marks.clear();
    rig.grid.cursor.visible = true;
    rig.grid.cursor.col = 1;
    rig.grid.changed();
    rig.draw();
    let cursor = rig.frame.cursor();
    assert_eq!((cursor.col, cursor.width_cells), (0, 2));
    assert_eq!(cursor.shape, CursorDraw::Block);
}

#[test]
fn marks_follow_a_match_across_wrapped_rows_while_it_scrolls() {
    let mut rig = Rig::new(TestGrid::numbered(5, 10, 100, 20));
    rig.grid.print("xxxxxxxhel");
    rig.grid.print("loyyyyyyyy");
    rig.grid.cursor.visible = false;
    let first = rig.grid.origin() + 3;
    rig.marks = vec![
        (first, mark(7, 10, MarkKind::ActiveSearchMatch)),
        (first + 1, mark(0, 2, MarkKind::ActiveSearchMatch)),
    ];
    let lit = |rig: &Rig| -> Vec<String> {
        let active = Theme::GITHUB_DARK.active_search_match.packed();
        rig.gpu
            .picture()
            .iter()
            .map(|(_, cells)| {
                cells
                    .iter()
                    .filter(|c| c.2.bg == active)
                    .map(|c| c.0.as_str())
                    .collect()
            })
            .filter(|s: &String| !s.is_empty())
            .collect()
    };
    rig.draw();
    assert_eq!(lit(&rig), ["hel", "lo"]);
    rig.grid.print("more");
    rig.draw();
    assert_eq!(lit(&rig), ["hel", "lo"]);
    rig.view.scroll_by_px(&rig.grid, 9.0);
    rig.draw();
    assert_eq!(lit(&rig), ["hel", "lo"]);
    rig.marks.clear();
    rig.draw();
    assert!(lit(&rig).is_empty());
    assert_eq!(rig.frame.stats().rows_built, 2);
}

#[test]
fn an_atlas_too_small_for_one_screen_says_so_and_settles() {
    let mut rig = Rig::new(TestGrid::new(8, 40, 200));
    // 24 px wide slots of 20 px height: 5 * 6 = 30 shelf-packed slots fit in 128x128.
    let small = Metrics {
        atlas_px: 128,
        ..METRICS
    };
    rig.frame = FrameBuilder::new(small, None).expect("metrics");
    let distinct =
        |from: u32, n: u32| -> String { (from..from + n).filter_map(char::from_u32).collect() };
    for row in 0..8 {
        rig.grid.write(
            row,
            0,
            &distinct(0x4e00 + 20 * row as u32, 10),
            Style::default(),
        );
    }
    rig.draw();
    assert!(rig.frame.stats().glyphs_dropped > 0);
    let drawn = |rig: &Rig| {
        rig.gpu
            .picture()
            .iter()
            .flat_map(|r| &r.1)
            .filter(|c| !c.0.is_empty())
            .count()
    };
    assert_eq!(drawn(&rig), 30, "what fits is drawn");
    // It does not keep trying: same content, no work; one more row, no emptying.
    let epoch = rig.frame.atlas_epoch();
    for i in 0..20 {
        assert_eq!(rig.draw(), FrameStatus::Unchanged);
        rig.grid.write(7, 30, &i.to_string(), Style::default());
        rig.frame();
        assert_eq!(rig.frame.stats().rows_built, 1);
        assert_eq!(rig.frame.atlas_epoch(), epoch);
    }
    assert!(rig.frame.stats().glyphs_dropped > 0);
    // Content that fits again is drawn in full, and the flag goes.
    for i in 0..30 {
        rig.grid.print(&format!("line {i}"));
        rig.frame();
    }
    assert_eq!(rig.frame.stats().glyphs_dropped, 0);
    rig.assert_text();
    // A larger atlas holds the same screen.
    let mut big = Rig::new(TestGrid::new(8, 40, 200));
    for row in 0..8 {
        big.grid.write(
            row,
            0,
            &distinct(0x4e00 + 20 * row as u32, 10),
            Style::default(),
        );
    }
    big.draw();
    assert_eq!(big.frame.stats().glyphs_dropped, 0);
    big.assert_text();
}

#[test]
fn a_full_atlas_is_emptied_and_the_same_frame_is_whole() {
    let small = Metrics {
        atlas_px: 128,
        ..METRICS
    };
    let mut rig = Rig::new(TestGrid::new(4, 10, 500));
    rig.frame = FrameBuilder::new(small, None).expect("metrics");
    let mut epochs = 0;
    for i in 0..400u32 {
        let text: String = (0..3)
            .filter_map(|k| char::from_u32(0x400 + (i * 3 + k) % 250))
            .collect();
        rig.grid.print(&text);
        rig.frame();
        assert_eq!(rig.frame.stats().glyphs_dropped, 0);
        rig.assert_text();
        rig.matches_scratch().expect("same picture");
        epochs = rig.frame.atlas_epoch();
    }
    assert!(epochs > 10, "the atlas never filled");
}

#[test]
fn colour_glyphs_are_flagged_in_place_and_ever_after() {
    let mut rig = Rig::new(TestGrid::new(3, 10, 10));
    rig.grid.write(0, 0, "🚀a🚀", Style::default());
    rig.view.tick(&mut rig.grid, 0.0);
    let look = CursorLook {
        focused: true,
        visible: false,
    };
    rig.frame.build(&rig.grid, &mut rig.view, look, |_, _| {});
    let rocket = rig.frame.requests()[0].slot;
    rig.frame.glyph_is_colour(rocket);
    rig.frame.glyph_is_colour(0);
    rig.frame.glyph_is_colour(9999);
    let colour = |f: &FrameBuilder| -> Vec<u32> {
        f.instances()
            .iter()
            .filter(|i| i.glyph & (1 << 16) != 0)
            .map(|i| i.glyph & 0xffff)
            .collect()
    };
    assert_eq!(colour(&rig.frame), [rocket as u32; 2]);
    rig.grid.write(1, 0, "🚀", Style::default());
    rig.frame.build(&rig.grid, &mut rig.view, look, |_, _| {});
    assert!(rig.frame.requests().is_empty());
    assert_eq!(colour(&rig.frame), [rocket as u32; 3]);
}

#[test]
fn masks_come_from_the_function_that_knows_the_character() {
    fn blocks_only(ch: char, cell_w: u32, cell_h: u32, out: &mut [u8]) -> bool {
        assert_eq!(out.len() as u32, 3 * cell_w * (cell_h + 4));
        out.fill(7);
        ch == '█'
    }
    let mut frame = FrameBuilder::new(METRICS, Some(blocks_only)).expect("metrics");
    let mut grid = TestGrid::new(1, 10, 0);
    grid.write(0, 0, "x█日", Style::default());
    let mut view = View::new(H);
    frame.build(&grid, &mut view, CursorLook::default(), |_, _| {});
    let requests = frame.requests();
    let text =
        |i: usize| &frame.arena()[requests[i].text_off as usize..][..requests[i].text_len as usize];
    assert_eq!(
        requests.iter().map(|r| r.flags).collect::<Vec<_>>(),
        [0, 8, 4]
    );
    assert_eq!(text(0), b"x");
    assert_eq!(text(1), vec![7; 24 * 20]);
    assert_eq!(text(2), "日".as_bytes());
}

#[test]
fn unusable_metrics_are_refused() {
    let bad = [
        (0, 16, 1024),
        (8, 0, 1024),
        (8, 16, 20),
        (2000, 16, 8192),
        (8, 16, 1 << 20),
    ];
    for (cell_w, cell_h, atlas_px) in bad {
        let metrics = Metrics {
            cell_w,
            cell_h,
            atlas_px,
        };
        assert!(FrameBuilder::new(metrics, None).is_err(), "{metrics:?}");
    }
}

#[test]
fn colours_resolve_from_the_theme_and_the_programs_overrides() {
    let mut rig = Rig::new(TestGrid::new(2, 8, 0));
    rig.grid.cursor.visible = false;
    let theme = Theme::GITHUB_DARK;
    let styles = [
        fg(TermColor::Indexed(1)),
        fg(TermColor::Indexed(196)),
        Style {
            attrs: attr::INVERSE,
            ..Style::default()
        },
        Style {
            attrs: attr::BOLD,
            ..fg(TermColor::Indexed(1))
        },
        Style {
            attrs: attr::HIDDEN | attr::UNDERLINE,
            ..Style::default()
        },
    ];
    for (col, style) in styles.into_iter().enumerate() {
        rig.grid.write(0, col, "x", style);
    }
    let row = |rig: &Rig| rig.gpu.picture().remove(0).1;
    let opaque = |c: RgbColor| Rgba::opaque(c).packed();
    rig.draw();
    let cells = row(&rig);
    assert_eq!((cells[0].2.fg, cells[0].2.bg), (opaque(theme.ansi[1]), 0));
    assert_eq!(cells[1].2.fg, opaque(RgbColor::new(255, 0, 0)));
    assert_eq!(cells[2].2.bg, opaque(theme.foreground));
    assert_eq!(cells[3].2.fg, opaque(theme.ansi[1]));
    assert_eq!((cells[4].0.as_str(), cells[4].2.deco), ("", 0));
    rig.view.set_theme(Theme {
        bold_is_bright: true,
        ..theme
    });
    rig.grid.palette[196] = Some(RgbColor::new(9, 9, 9));
    rig.grid.palette[257] = Some(RgbColor::new(1, 2, 3));
    rig.grid.changed();
    rig.draw();
    let cells = row(&rig);
    assert_eq!(cells[3].2.fg, opaque(theme.ansi[9]));
    assert_eq!(cells[1].2.fg, opaque(RgbColor::new(9, 9, 9)));
    assert_eq!(cells[2].2.fg, opaque(RgbColor::new(1, 2, 3)));
    assert_eq!(rig.frame.background(), Rgba::new(1, 2, 3, 255));
}

#[test]
fn an_invalidated_frame_is_whole_again() {
    let mut rig = Rig::new(TestGrid::numbered(5, 20, 100, 50));
    rig.draw();
    rig.frame.invalidate();
    assert_eq!(rig.draw(), FrameStatus::Changed);
    assert_eq!(rig.frame.stats().rows_built, 6);
    rig.matches_scratch().expect("same picture");
}

#[test]
fn the_scrollbar_moves_with_the_sub_row_offset_and_spans_the_track() {
    let mut rig = Rig::new(TestGrid::numbered(10, 20, 1000, 100));
    let (top, height) = rig.view.scrollbar(&rig.grid).expect("history");
    assert_eq!(top + height, 10.0 * H);
    rig.view.scroll_by_px(&rig.grid, 0.5);
    let (moved, _) = rig.view.scrollbar(&rig.grid).expect("history");
    assert!(moved < top && moved > top - 1.0);
    rig.view.jump_to_row(&rig.grid, usize::MAX);
    assert_eq!(rig.view.scrollbar(&rig.grid).expect("history").0, 0.0);
}

#[test]
fn a_point_names_the_line_drawn_under_it() {
    let mut rig = Rig::new(TestGrid::numbered(10, 20, 1000, 100));
    rig.view.scroll_by_px(&rig.grid, 23.0 * H + 6.5);
    rig.draw();
    for y in 0..160 {
        let row = ((y as f64 - rig.gpu.offset as f64) / H).floor() as i32;
        let line = rig.view.line_at(&rig.grid, y as f64);
        assert_eq!(rig_text(&rig.grid, line), rig.gpu.text(row), "y {y}");
    }
    assert_eq!(rig.view.line_at(&rig.grid, f64::NAN), 0);
    assert_eq!(
        rig.view.line_at(&rig.grid, -1e300),
        -(rig.grid.history_rows() as i32)
    );
    assert_eq!(rig.view.line_at(&rig.grid, 1e300), 9);
}

#[test]
fn revealing_a_line_centres_it_unless_it_is_visible() {
    let mut rig = Rig::new(TestGrid::numbered(10, 20, 1000, 100));
    rig.view.reveal_line(&rig.grid, 5);
    assert!(rig.view.is_at_bottom());
    rig.view.reveal_line(&rig.grid, -50);
    rig.draw();
    assert_eq!(rig.gpu.text(5), rig_text(&rig.grid, -50));
    // Half hidden is not visible.
    rig.view.scroll_by_px(&rig.grid, 5.0 * H - 1.0);
    let before = rig.view.position();
    rig.view.reveal_line(&rig.grid, before_top(&rig));
    assert_ne!(rig.view.position(), before);
}

/// The line cut by the top edge.
fn before_top(rig: &Rig) -> i32 {
    -(rig.view.position().rows as i32) - 1
}

#[test]
fn a_row_that_changed_out_of_view_is_redrawn_when_it_returns() {
    // At the oldest line the slot above row 0 has no row to hold and keeps an old one: line 3.
    let mut rig = Rig::new(TestGrid::numbered(5, 20, 100, 3));
    rig.draw();
    rig.view.jump_to_row(&rig.grid, 3);
    rig.draw();
    assert!(rig.gpu.slot_rows.contains(&EMPTY_SLOT));
    rig.grid.write(3, 0, "changed", Style::default());
    // A frame at the new revision that does not show the row...
    rig.draw();
    // ...must not vouch for it when it comes back at that same revision.
    rig.view.jump_to_row(&rig.grid, 0);
    rig.draw();
    assert_eq!(rig.gpu.text(3), "changed");
}

#[test]
fn one_row_that_never_changes_does_not_keep_glyphs_blank() {
    let mut rig = Rig::new(TestGrid::new(8, 40, 200));
    let small = Metrics {
        atlas_px: 128,
        ..METRICS
    };
    rig.frame = FrameBuilder::new(small, None).expect("metrics");
    for row in 0..8 {
        let distinct = (0..10).filter_map(|i| char::from_u32(0x4e00 + 20 * row as u32 + i));
        let distinct: String = distinct.collect();
        rig.grid.write(row, 0, &distinct, Style::default());
    }
    rig.draw();
    // Frames that find nothing to do, and know what the last one failed for.
    for _ in 0..3 {
        assert_eq!(rig.draw(), FrameStatus::Unchanged);
        assert!(rig.frame.stats().glyphs_dropped > 0);
    }
    // A program redraws all but its status line, in place, with text that fits.
    for row in 0..7 {
        rig.grid.write(row, 0, &"ab ".repeat(14), Style::default());
    }
    rig.draw();
    rig.draw();
    assert_eq!(rig.frame.stats().glyphs_dropped, 0);
    rig.assert_text();
}

/// A grid that keeps none of the promises of [`TermGrid`].
struct Hostile {
    rows: usize,
    columns: usize,
    history: usize,
    cells: usize,
    cursor: usize,
}

impl TermGrid for Hostile {
    fn columns(&self) -> usize {
        self.columns
    }

    fn screen_rows(&self) -> usize {
        self.rows
    }

    fn history_rows(&self) -> usize {
        self.history
    }

    fn read_row(&self, _line: i32, buf: &mut RowBuf) {
        buf.clear();
        // Halves of wide glyphs only, and a style that is not in the table.
        for i in 0..self.cells {
            buf.cells.push(match i % 3 {
                0 => GridCell::wide_tail(9),
                _ => GridCell::new('日', 9).wide(),
            });
        }
    }

    fn row_stamp(&self, line: i32) -> u64 {
        line as u64
    }

    fn revision(&self) -> u64 {
        0
    }

    fn origin(&self) -> i64 {
        -7
    }

    fn epoch(&self) -> u64 {
        0
    }

    fn alt_screen(&self) -> bool {
        false
    }

    fn cursor(&self) -> GridCursor {
        GridCursor {
            line: self.cursor,
            col: self.cursor,
            visible: true,
            ..GridCursor::default()
        }
    }

    fn palette_override(&self, _slot: usize) -> Option<RgbColor> {
        None
    }

    fn open_update(&self) -> Option<u64> {
        None
    }

    fn end_update(&mut self) {}
}

#[test]
fn a_grid_that_breaks_its_promises_cannot_bring_the_pane_down() {
    let look = CursorLook {
        focused: true,
        visible: true,
    };
    for (rows, columns, history) in [(0, 0, 0), (0, 5, 0), (0, 5, 9), (3, 0, 9), (3, 5, 9)] {
        for cells in [0, 1, columns, columns + 4] {
            // `columns` is where a cursor waits to wrap in some terminals.
            for cursor in [0, 2, columns, rows, usize::MAX] {
                let mut grid = Hostile {
                    rows,
                    columns,
                    history,
                    cells,
                    cursor,
                };
                let mut view = View::new(H);
                let mut frame = FrameBuilder::new(METRICS, None).expect("metrics");
                for px in [0.0, 20.5, 1e12, -1e12] {
                    view.scroll_by_px(&grid, px);
                    view.wheel(&grid, px, 0.0);
                    view.tick(&mut grid, 8.0);
                    frame.build(&grid, &mut view, look, |_, marks| {
                        marks.push(mark(0, u32::MAX, MarkKind::Selection));
                        marks.push(mark(u32::MAX, 1, MarkKind::Link));
                    });
                    assert_eq!(frame.instances().len(), (rows + 2) * columns);
                    for y in [-1e9, 0.0, 30.0, 1e9] {
                        view.line_at(&grid, y);
                    }
                    view.scrollbar(&grid);
                    for line in [i32::MIN, -1, 0, i32::MAX] {
                        view.reveal_line(&grid, line);
                    }
                }
            }
        }
    }
}

const SPAN_SHIFT: u32 = 18;
const SPAN_MASK: u32 = 0xf << SPAN_SHIFT;

fn span_of(glyph: u32) -> u32 {
    if glyph & 0xffff == 0 {
        0
    } else {
        ((glyph & SPAN_MASK) >> SPAN_SHIFT) + 1
    }
}

#[test]
fn ligatures_coalesce_two_to_eight_cell_runs_and_contextual_ascii() {
    let mut rig = Rig::new(TestGrid::new(3, 32, 0));
    rig.grid.cursor.visible = false;
    rig.frame.set_ligatures(true);
    assert!(rig.frame.ligatures());
    // 2-cell, 3-cell, 8-cell, and contextual ASCII run (foo->bar = 8 cells) plus 10-cell split (8 + 2).
    rig.grid.write(0, 0, "-> !== ========", Style::default());
    rig.grid
        .write(1, 0, "foo->bar 0123456789", Style::default());
    rig.draw();

    let slot0 = rig.frame.slot_rows().iter().position(|&r| r == 0).unwrap();
    let row0 = &rig.frame.instances()[slot0 * 32..][..32];
    // "->" at 0..2
    assert_eq!(span_of(row0[0].glyph), 2);
    assert_eq!(row0[1].glyph, 0);
    // space at 2
    assert_eq!(row0[2].glyph, 0);
    // "!==" at 3..6
    assert_eq!(span_of(row0[3].glyph), 3);
    assert_eq!(row0[4].glyph, 0);
    assert_eq!(row0[5].glyph, 0);
    // "========" at 7..15 (8-cell)
    assert_eq!(span_of(row0[7].glyph), 8);
    for c in 8..15 {
        assert_eq!(row0[c].glyph, 0);
        assert_eq!(row0[c].fg, row0[7].fg);
        assert_eq!(row0[c].bg, row0[7].bg);
    }

    let slot1 = rig.frame.slot_rows().iter().position(|&r| r == 1).unwrap();
    let row1 = &rig.frame.instances()[slot1 * 32..][..32];
    // "foo->bar" at 0..8 (8-cell contextual run)
    assert_eq!(span_of(row1[0].glyph), 8);
    for c in 1..8 {
        assert_eq!(row1[c].glyph, 0);
    }
    // "0123456789" splits at MAX_SPAN_CELLS (8) into 8 + 2
    assert_eq!(span_of(row1[9].glyph), 8);
    assert_eq!(span_of(row1[17].glyph), 2);
    assert_eq!(row1[18].glyph, 0);

    // Check shelf-packed pixel rects on the requests.
    let reqs = rig.frame.requests();
    let by_text = |needle: &str| {
        reqs.iter()
            .find(|r| {
                &rig.frame.arena()[r.text_off as usize..][..r.text_len as usize]
                    == needle.as_bytes()
            })
            .unwrap_or_else(|| panic!("missing request for {needle:?}"))
    };
    let r2 = by_text("->");
    let r3 = by_text("!==");
    let r8 = by_text("========");
    let pad_x = METRICS.cell_w.div_ceil(2) as u16;
    assert_eq!(r2.span, 2);
    assert_eq!(r2.w, 2 * METRICS.cell_w as u16 + 2 * pad_x);
    assert_eq!(r2.h, METRICS.cell_h as u16 + 4);
    assert_eq!(r3.span, 3);
    assert_eq!(r3.w, 3 * METRICS.cell_w as u16 + 2 * pad_x);
    assert_eq!(r8.span, 8);
    assert_eq!(r8.w, 8 * METRICS.cell_w as u16 + 2 * pad_x);
    // Non-overlapping shelf coordinates.
    assert!(r3.x >= r2.x + r2.w || r3.y >= r2.y + r2.h);
}

#[test]
fn ligatures_split_at_cursor_and_highlight_boundaries_and_evict_cleanly() {
    let mut rig = Rig::new(TestGrid::new(2, 20, 0));
    rig.frame.set_ligatures(true);
    rig.grid.write(0, 0, "=====", Style::default());
    // Place a bar cursor at column 2 (middle of "=====").
    rig.grid.cursor = GridCursor {
        col: 2,
        line: 0,
        visible: true,
        blinking: false,
        shape: CursorShape::Beam,
    };
    rig.draw();
    let slot0 = rig.frame.slot_rows().iter().position(|&r| r == 0).unwrap();
    let row0 = &rig.frame.instances()[slot0 * 20..][..20];
    // cols 0..2 => "==" (span 2), col 2 => "=" (span 1 under cursor), cols 3..5 => "==" (span 2)
    assert_eq!(span_of(row0[0].glyph), 2);
    assert_eq!(row0[1].glyph, 0);
    assert_eq!(span_of(row0[2].glyph), 1);
    assert_eq!(span_of(row0[3].glyph), 2);
    assert_eq!(row0[4].glyph, 0);

    // Move cursor to column 3 (and bump grid revision as a terminal cursor move does):
    // row must rebuild and re-split as "===" (3), "=" (1), "=" (1).
    rig.grid.cursor.col = 3;
    rig.grid.write(1, 0, "->", Style::default());
    assert_eq!(rig.draw(), FrameStatus::Changed);
    let row0 = &rig.frame.instances()[slot0 * 20..][..20];
    assert_eq!(span_of(row0[0].glyph), 3);
    assert_eq!(span_of(row0[3].glyph), 1);
    assert_eq!(span_of(row0[4].glyph), 1);

    // Selection boundary inside "->": select only col 1 ('>') on row 1.
    rig.marks
        .push((rig.grid.origin() + 1, mark(1, 2, MarkKind::Selection)));
    rig.draw();
    let slot1 = rig.frame.slot_rows().iter().position(|&r| r == 1).unwrap();
    let row1 = &rig.frame.instances()[slot1 * 20..][..20];
    assert_eq!(span_of(row1[0].glyph), 1);
    assert_eq!(span_of(row1[1].glyph), 1);

    // Atlas eviction under many unique multi-cell runs in a small atlas.
    let small = Metrics {
        atlas_px: 128,
        ..METRICS
    };
    let mut evict = Rig::new(TestGrid::new(2, 16, 100));
    evict.grid.cursor.visible = false;
    evict.frame = FrameBuilder::new(small, None).expect("metrics");
    evict.frame.set_ligatures(true);
    for i in 0..80u32 {
        evict.grid.print(&format!("r{i:02}->x{i:02}"));
        evict.frame();
        assert_eq!(evict.frame.stats().glyphs_dropped, 0);
    }
    assert!(
        evict.frame.atlas_epoch() > 0,
        "small atlas should evict and advance epoch"
    );
}
