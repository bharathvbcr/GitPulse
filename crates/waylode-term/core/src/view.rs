// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Where a pane looks at its grid, and how that changes with time and output.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::grid::TermGrid;
use crate::scroll::{ScrollPosition, ScrollState};
use crate::theme::Theme;

/// Longest a synchronized update may keep its picture back, in milliseconds: vte's limit.
pub const SYNC_TIMEOUT_MS: f64 = 150.0;

/// Shortest scrollbar thumb, in pixels.
const MIN_THUMB_PX: f64 = 20.0;

/// How content moved since the view last looked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moved {
    /// Up by this many rows (negative: down).
    By(i64),
    /// Its lines no longer name the same content (see [`TermGrid::epoch`]).
    Replaced,
}

/// The grid as the view last saw it.
#[derive(Debug, Clone, Copy)]
struct Seen {
    origin: i64,
    epoch: u64,
    switches: u64,
    columns: usize,
    alt: bool,
}

impl Seen {
    /// Whether the main screen's lines are named as they were then.
    fn same_main(&self, then: &Self) -> bool {
        self.epoch - self.switches == then.epoch - then.switches
    }
}

/// The view onto one grid. Pixels are the units of the cell height it was given; the frame
/// builder expects device pixels.
///
/// It needs no notice of output: every call that takes the grid first catches up with it,
/// so a view that is scrolled back stays on its rows however the grid was fed in between.
#[derive(Debug)]
pub struct View {
    id: u64,
    scroll: ScrollState,
    cell_h: f64,
    theme: Theme,
    theme_revision: u64,
    seen: Option<Seen>,
    /// While the alternate screen is up: where the view of the main one was, and what it saw.
    left: Option<(ScrollPosition, Seen)>,
    /// The open synchronized update and when it runs out.
    update: Option<(u64, f64)>,
}

fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Rows a grid can be scrolled back; the alternate screen has no history to show.
fn max_scroll<G: TermGrid>(grid: &G) -> usize {
    if grid.alt_screen() {
        0
    } else {
        grid.history_rows()
    }
}

impl View {
    /// A view at the live bottom. A cell height that is not a number of at least 1 counts
    /// as 1.
    pub fn new(cell_height: f64) -> Self {
        let mut view = Self {
            id: next_id(),
            scroll: ScrollState::default(),
            cell_h: 1.0,
            theme: Theme::default(),
            theme_revision: 0,
            seen: None,
            left: None,
            update: None,
        };
        view.set_cell_height(cell_height);
        view
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    pub fn set_theme(&mut self, theme: Theme) {
        if self.theme != theme {
            self.theme = theme;
            self.theme_revision += 1;
        }
    }

    pub(crate) fn theme_revision(&self) -> u64 {
        self.theme_revision
    }

    pub fn cell_height(&self) -> f64 {
        self.cell_h
    }

    /// Changes the cell height, keeping the same row and fraction of it at the top.
    /// Anything but a finite number of at least 1 is ignored.
    pub fn set_cell_height(&mut self, cell_height: f64) {
        if cell_height.is_finite() && cell_height >= 1.0 && cell_height != self.cell_h {
            self.scroll.rescale(self.cell_h, cell_height);
            self.cell_h = cell_height;
        }
    }

    /// Distance above the live bottom, as of the last call that took the grid.
    pub fn position(&self) -> ScrollPosition {
        self.scroll.position()
    }

    /// The same, but the bottom while the view is on its way there.
    pub fn place(&self) -> ScrollPosition {
        self.scroll.place()
    }

    pub fn is_at_bottom(&self) -> bool {
        self.position() == ScrollPosition::default()
    }

    /// Catches up with the grid. A view at the live bottom stays there; one that is scrolled
    /// back moves with its content by whole rows, exactly, and rests on the oldest row once
    /// the history cap has evicted that content. When the content was replaced the view
    /// returns to the bottom, or after a reflow stays as far from it as it was. The alternate
    /// screen is seen from its bottom; the view of the main one is then where it was.
    pub fn follow<G: TermGrid>(&mut self, grid: &G) -> Moved {
        let max = max_scroll(grid);
        let now = Seen {
            origin: grid.origin(),
            epoch: grid.epoch(),
            switches: grid.switches(),
            columns: grid.columns(),
            alt: grid.alt_screen(),
        };
        let moved = match self.seen.replace(now) {
            None => Moved::By(0),
            Some(before) if before.switches != now.switches => {
                let left = if before.alt {
                    self.left
                } else {
                    Some((self.place(), before))
                };
                self.left = left.filter(|_| now.alt);
                self.scroll.jump_to_row(0, max);
                if let Some((mut position, then)) = left.filter(|_| !now.alt) {
                    if now.same_main(&then) && position != ScrollPosition::default() {
                        // Before `rest_at` holds it to the history there is now.
                        let rows = position.rows as i64 + now.origin - then.origin;
                        position.rows = rows.max(0) as usize;
                    }
                    if now.same_main(&then) || now.columns != then.columns {
                        self.scroll.rest_at(position, self.cell_h, max);
                    }
                }
                Moved::Replaced
            }
            Some(before) if before.epoch != now.epoch => {
                if before.columns == now.columns {
                    self.scroll.jump_to_row(0, max);
                }
                Moved::Replaced
            }
            Some(before) => {
                let rows = now.origin - before.origin;
                if rows != 0 {
                    self.scroll.shift(rows, max);
                }
                Moved::By(rows)
            }
        };
        self.scroll.clamp(max);
        moved
    }

    /// Moves time forward: advances a glide and ends a synchronized update that has been open
    /// for [`SYNC_TIMEOUT_MS`] of ticks. Call once per frame, before building it.
    pub fn tick<G: TermGrid>(&mut self, grid: &mut G, now_ms: f64) {
        if !now_ms.is_finite() {
            return;
        }
        self.update = grid.open_update().map(|id| match self.update {
            Some((seen, deadline)) if seen == id => (id, deadline),
            _ => (id, now_ms + SYNC_TIMEOUT_MS),
        });
        if self.update.is_some_and(|(_, deadline)| deadline <= now_ms) {
            grid.end_update();
            self.update = None;
        }
        self.follow(grid);
        self.scroll.tick(now_ms, self.cell_h, max_scroll(grid));
    }

    /// Milliseconds until time alone changes the picture, 0 for the next frame. An update that stays
    /// open needs no frames until its time is up.
    pub fn next_tick<G: TermGrid>(&self, grid: &G, now_ms: f64) -> Option<f64> {
        if self.scroll.is_gliding() {
            return Some(0.0);
        }
        grid.open_update().map(|id| match self.update {
            Some((seen, deadline)) if seen == id => (deadline - now_ms).max(0.0),
            _ => 0.0,
        })
    }

    /// Whether time alone will change the picture, so the caller should keep ticking.
    pub fn needs_tick<G: TermGrid>(&self, grid: &G) -> bool {
        self.scroll.is_gliding() || grid.open_update().is_some()
    }

    /// Scrolls by exactly `delta_px` (positive = up into history), for trackpad and momentum
    /// deltas. Ends a glide.
    pub fn scroll_by_px<G: TermGrid>(&mut self, grid: &G, delta_px: f64) {
        self.follow(grid);
        self.scroll
            .scroll_by(delta_px, self.cell_h, max_scroll(grid));
    }

    /// The gesture and its momentum are over: rest on a whole pixel.
    pub fn end_scroll<G: TermGrid>(&mut self, grid: &G) {
        self.follow(grid);
        self.scroll.settle(self.cell_h, max_scroll(grid));
    }

    /// Glides by `delta_px` (positive = up into history), for the notches of a wheel. Another
    /// notch the same way adds to where the view is heading.
    pub fn wheel<G: TermGrid>(&mut self, grid: &G, delta_px: f64, now_ms: f64) {
        self.follow(grid);
        self.scroll
            .glide_by(delta_px, now_ms, self.cell_h, max_scroll(grid));
    }

    /// Glides to the live bottom and stays with it while output streams.
    pub fn glide_to_bottom<G: TermGrid>(&mut self, grid: &G, now_ms: f64) {
        self.follow(grid);
        self.scroll
            .glide_to_bottom(now_ms, self.cell_h, max_scroll(grid));
    }

    /// Jumps to `rows` whole rows above the live bottom, 0 being the bottom itself.
    pub fn jump_to_row<G: TermGrid>(&mut self, grid: &G, rows: usize) {
        self.follow(grid);
        self.scroll.jump_to_row(rows, max_scroll(grid));
    }

    /// As [`jump_to_row`](Self::jump_to_row), but by whole rows: what shows of a row at the top stays.
    pub fn move_to_row<G: TermGrid>(&mut self, grid: &G, rows: usize) {
        self.follow(grid);
        let position = ScrollPosition {
            rows,
            ..self.position()
        };
        self.scroll.rest_at(position, self.cell_h, max_scroll(grid));
    }

    /// Brings `line` to the middle of the view, unless all of it is visible already.
    pub fn reveal_line<G: TermGrid>(&mut self, grid: &G, line: i32) {
        self.follow(grid);
        let rows = grid.screen_rows() as i64;
        let position = self.position();
        let above = position.rows as i64;
        let below = above + i64::from(position.sub_px > 0.0);
        let line = line as i64;
        if line < -above || line >= rows - below {
            let target = (rows / 2 - line).max(0) as usize;
            self.scroll.jump_to_row(target, max_scroll(grid));
        }
    }

    /// The line under `y` pixels from the pane's top edge, clamped to the lines that exist.
    /// For pointer hits; exact under any sub-row offset.
    pub fn line_at<G: TermGrid>(&self, grid: &G, y: f64) -> i32 {
        let position = self.position();
        let line = ((y - position.sub_px) / self.cell_h).floor() - position.rows as f64;
        // A NaN or out-of-range `f64` casts to a bound or zero, inside the limits either way.
        let newest = grid.screen_rows() as i64 - 1;
        (line as i64).min(newest).max(-(grid.history_rows() as i64)) as i32
    }

    /// Scrollbar thumb as (top, height) in pixels from the pane's top edge, or `None` when
    /// there is nothing to scroll. Moves with the sub-row offset.
    pub fn scrollbar<G: TermGrid>(&self, grid: &G) -> Option<(f64, f64)> {
        let max = max_scroll(grid) as f64 * self.cell_h;
        if max == 0.0 {
            return None;
        }
        let track = grid.screen_rows() as f64 * self.cell_h;
        let height = (track * track / (max + track)).max(MIN_THUMB_PX).min(track);
        let from_top = 1.0 - self.position().px(self.cell_h) / max;
        Some((from_top.clamp(0.0, 1.0) * (track - height), height))
    }
}
