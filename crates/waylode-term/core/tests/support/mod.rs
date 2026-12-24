// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The frames a pane draws, repeatable at any count: shared by the allocation test and
//! `examples/frame_bench.rs`.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use waylode_term_core::frame::{CursorLook, FrameBuilder, FrameStatus, Metrics};
use waylode_term_core::grid::{
    attr, GridCell, GridCursor, RgbColor, RowBuf, Style, TermColor, TermGrid,
};
use waylode_term_core::view::View;

/// Counts the allocations of the calling thread.
pub struct CountingAllocator;

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

pub fn allocations() -> u64 {
    ALLOCATIONS.get()
}

fn count() {
    // Fails only while the thread is being torn down, when nothing is measured.
    let _ = ALLOCATIONS.try_with(|n| n.set(n.get() + 1));
}

// SAFETY: every call is passed on unchanged to `System`, whose contract is the same. The
// counter is a `Cell` without a destructor, so counting never allocates.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        System.alloc(layout)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count();
        System.realloc(ptr, layout, new_size)
    }
}

pub const ROWS: usize = 60;
pub const COLUMNS: usize = 200;
const HISTORY: usize = 2000;
/// Distinct rows of content.
const POOL: usize = 211;
/// A 13 px font on a 2x display, about.
const METRICS: Metrics = Metrics {
    cell_w: 16,
    cell_h: 34,
    atlas_px: 2048,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Content {
    /// Log lines: some 120 of the columns filled, five styles a row, a few wide characters
    /// and combining marks.
    Log,
    /// Every cell filled, each with a true colour of its own: the worst a row can cost.
    Dense,
}

struct PoolRow {
    cells: Vec<(char, bool, Style)>,
}

/// Rows made up front, so that reading one costs only the conversion.
struct PoolGrid {
    pool: Vec<PoolRow>,
    revision: u64,
    /// Changes every row's content.
    repaint: u64,
    /// Changes one row's content.
    edits: u64,
}

const EDITED_ROW: i32 = 30;

impl PoolGrid {
    fn key(&self, line: i32) -> u64 {
        let edits = if line == EDITED_ROW { self.edits } else { 0 };
        (HISTORY as i64 + line as i64) as u64 + (self.repaint + edits) * 10_007
    }
}

impl TermGrid for PoolGrid {
    fn columns(&self) -> usize {
        COLUMNS
    }

    fn screen_rows(&self) -> usize {
        ROWS
    }

    fn history_rows(&self) -> usize {
        HISTORY
    }

    fn read_row(&self, line: i32, buf: &mut RowBuf) {
        buf.clear();
        for (ch, marked, style) in &self.pool[self.key(line) as usize % POOL].cells {
            let style = buf.style_index(*style);
            let cell = match (*ch, *marked) {
                ('\0', _) => GridCell::wide_tail(style),
                (ch, true) => buf.text_cell(ch, &['\u{301}'], style),
                (ch, false) if ch >= '\u{4e00}' => GridCell::new(ch, style).wide(),
                (ch, false) => GridCell::new(ch, style),
            };
            buf.cells.push(cell);
        }
    }

    fn row_stamp(&self, line: i32) -> u64 {
        self.key(line)
    }

    fn revision(&self) -> u64 {
        self.revision
    }

    fn origin(&self) -> i64 {
        HISTORY as i64
    }

    fn epoch(&self) -> u64 {
        0
    }

    fn alt_screen(&self) -> bool {
        false
    }

    fn cursor(&self) -> GridCursor {
        GridCursor {
            line: ROWS - 1,
            col: 3,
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

fn log_row(i: usize) -> PoolRow {
    let fg = |index, attrs| Style {
        fg: TermColor::Indexed(index),
        attrs,
        ..Style::default()
    };
    let level = [("INFO ", 2), ("WARN ", 3), ("ERROR", 1)][i % 3];
    let runs = [
        (
            format!("12:{:02}:{:02}.{:03} ", i % 60, i * 7 % 60, i),
            fg(8, attr::DIM),
        ),
        (format!("{} ", level.0), fg(level.1, attr::BOLD)),
        (
            format!("src/module_{i}/file_{}.rs:{} ", i * 3, i * 11),
            fg(4, attr::UNDERLINE),
        ),
        (
            format!(
                "request {i} finished in {} ms with status {}; ",
                i * 13,
                200 + i % 5
            ),
            Style::default(),
        ),
        (
            "retry=false cache=hit region=eu-west-1".to_owned(),
            fg(6, attr::ITALIC),
        ),
    ];
    let mut cells: Vec<_> = runs
        .iter()
        .flat_map(|(text, style)| text.chars().map(|ch| (ch, false, *style)))
        .collect();
    if i.is_multiple_of(8) {
        for ch in "日本語の行".chars() {
            cells.extend([
                (ch, false, Style::default()),
                ('\0', false, Style::default()),
            ]);
        }
        cells.push(('e', true, Style::default()));
    }
    cells.resize(COLUMNS, (' ', false, Style::default()));
    PoolRow { cells }
}

fn dense_row(i: usize) -> PoolRow {
    let cell = |col: usize| {
        let color = |k: usize| {
            TermColor::Rgb(RgbColor::new(
                (i + col * k) as u8,
                (i * k) as u8,
                (col * 5) as u8,
            ))
        };
        let style = Style {
            fg: color(3),
            bg: color(7),
            ..Style::default()
        };
        (char::from(b'!' + ((i + col) % 90) as u8), false, style)
    };
    PoolRow {
        cells: (0..COLUMNS).map(cell).collect(),
    }
}

/// What happens between one frame and the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Case {
    Idle,
    OneDirtyRow,
    FullRepaint,
    /// One device pixel. A row enters every 34 frames.
    ScrollPixel,
    ScrollRow,
}

pub const CASES: [Case; 5] = [
    Case::Idle,
    Case::OneDirtyRow,
    Case::FullRepaint,
    Case::ScrollPixel,
    Case::ScrollRow,
];

pub struct Scenario {
    case: Case,
    grid: PoolGrid,
    view: View,
    frame: FrameBuilder,
    /// Pixels a scrolling frame moves; turns round before either end of the history.
    step: f64,
    now_ms: f64,
}

impl Scenario {
    /// Ready to measure: every buffer has its size and every glyph its slot.
    pub fn new(case: Case, content: Content) -> Self {
        let make = match content {
            Content::Log => log_row,
            Content::Dense => dense_row,
        };
        let grid = PoolGrid {
            pool: (0..POOL).map(make).collect(),
            revision: 0,
            repaint: 0,
            edits: 0,
        };
        let mut view = View::new(METRICS.cell_h as f64);
        let step = match case {
            Case::ScrollPixel => 1.0,
            Case::ScrollRow => METRICS.cell_h as f64,
            _ => 0.0,
        };
        if step != 0.0 {
            view.jump_to_row(&grid, HISTORY / 2);
        }
        let mut scenario = Self {
            case,
            grid,
            view,
            frame: FrameBuilder::new(METRICS, None).expect("valid metrics"),
            step,
            now_ms: 0.0,
        };
        // Shows every row of the pool, then settles in the case's own rhythm.
        for _ in 0..POOL {
            scenario.grid.repaint += 1;
            scenario.grid.revision += 1;
            scenario.draw();
        }
        scenario.run(300);
        scenario
    }

    fn draw(&mut self) -> FrameStatus {
        self.now_ms += 1000.0 / 120.0;
        self.view.tick(&mut self.grid, self.now_ms);
        let look = CursorLook {
            focused: true,
            visible: true,
        };
        self.frame
            .build(&self.grid, &mut self.view, look, |_, _| {})
    }

    /// Draws `frames` frames. Returns the rows built, which shows that the case does the
    /// work its name says.
    pub fn run(&mut self, frames: u32) -> u64 {
        let mut built = 0;
        for _ in 0..frames {
            match self.case {
                Case::Idle => {}
                Case::OneDirtyRow => {
                    self.grid.edits += 1;
                    self.grid.revision += 1;
                }
                Case::FullRepaint => {
                    self.grid.repaint += 1;
                    self.grid.revision += 1;
                }
                Case::ScrollPixel | Case::ScrollRow => {
                    let rows = self.view.position().rows;
                    if (rows >= HISTORY - 2 && self.step > 0.0) || (rows <= 2 && self.step < 0.0) {
                        self.step = -self.step;
                    }
                    self.view.scroll_by_px(&self.grid, self.step);
                }
            }
            let status = self.draw();
            let idle = self.case == Case::Idle;
            assert_eq!(status == FrameStatus::Unchanged, idle, "{:?}", self.case);
            built += u64::from(self.frame.stats().rows_built);
        }
        built
    }
}
