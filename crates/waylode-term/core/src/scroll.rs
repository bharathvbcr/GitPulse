// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Scroll position as engine state.
//!
//! The position is whole rows plus a pixel remainder, not one pixel count: anchoring to
//! content while output streams then adds an integer to an integer, and the picture cannot
//! creep by rounding. Pixels are the caller's units for a cell's height; the frame builder
//! uses device pixels.
//!
//! The wheel glide is a critically damped spring evaluated in closed form from its start, so
//! a 60 Hz and a 144 Hz caller read the same curve at different points, and a new notch in
//! mid-flight carries position and velocity over. The spring's time constant, its launch from
//! rest and the reversal rule are Tern's (`lib/ui/src/wheel_scroll.rs`, Stencil Labs); the code
//! is not.

/// Natural frequency of the glide, per millisecond: 90% of the way after about 80 ms, 99%
/// after about 150 ms.
const GLIDE_OMEGA: f64 = 1.0 / 25.0;
/// Speed a glide from rest starts at, as a share of `distance * GLIDE_OMEGA`. Zero would ease in
/// from a standstill, which feels like lag; from 0.5 up the speed only falls.
const LAUNCH: f64 = 0.5;
/// The glide ends within this distance of its target...
const SETTLE_PX: f64 = 0.25;
/// ...once it also moves less than this per millisecond (0.25 px in a 60 Hz frame).
const SETTLE_PX_PER_MS: f64 = 0.015;

/// A position this close to a whole pixel is on it: rounding in fractional cell heights.
const WHOLE_PX: f64 = 1e-6;

/// Distance above the live bottom.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ScrollPosition {
    /// Whole rows.
    pub rows: usize,
    /// Pixels beyond them, `0.0 <= sub_px < cell height`.
    pub sub_px: f64,
}

impl ScrollPosition {
    const BOTTOM: Self = Self {
        rows: 0,
        sub_px: 0.0,
    };

    fn is_bottom(self) -> bool {
        self == Self::BOTTOM
    }

    /// Pixels above the live bottom.
    pub fn px(self, cell_h: f64) -> f64 {
        self.rows as f64 * cell_h + self.sub_px
    }

    /// Moves by `delta` pixels, clamped to `0..=max_rows`.
    fn offset(self, delta: f64, cell_h: f64, max_rows: usize) -> Self {
        let sub = self.sub_px + delta;
        let whole = (sub / cell_h).floor();
        let rows = self.rows as f64 + whole;
        if rows < 0.0 {
            return Self::BOTTOM;
        }
        if rows >= max_rows as f64 {
            return Self {
                rows: max_rows,
                sub_px: 0.0,
            };
        }
        let sub_px = sub - whole * cell_h;
        // `sub - floor(sub / h) * h` can round to `h` itself, or to just under zero.
        if sub_px >= cell_h {
            return Self {
                rows: rows as usize + 1,
                sub_px: 0.0,
            };
        }
        Self {
            rows: rows as usize,
            sub_px: sub_px.max(0.0),
        }
    }

    /// The next position a whole number of pixels from the bottom, in the direction of
    /// `toward`, so that coming to rest never moves against the gesture.
    fn snapped(self, toward: f64, cell_h: f64, max_rows: usize) -> Self {
        let px = self.px(cell_h);
        let nearest = px.round();
        let whole = if (px - nearest).abs() < WHOLE_PX {
            nearest
        } else if toward > 0.0 {
            px.ceil()
        } else {
            px.floor()
        };
        self.offset(whole - px, cell_h, max_rows)
    }

    /// Signed pixels from `self` to `other`.
    fn px_to(self, other: Self, cell_h: f64) -> f64 {
        (other.rows as f64 - self.rows as f64) * cell_h + (other.sub_px - self.sub_px)
    }
}

/// A spring in flight: `origin` plus a displacement that runs from 0 to `travel`.
#[derive(Debug, Clone, Copy)]
struct Glide {
    origin: ScrollPosition,
    start_ms: f64,
    travel: f64,
    /// Velocity at the start, px/ms.
    velocity: f64,
    /// Aimed at the live bottom: the distance to it runs out whatever output does.
    to_bottom: bool,
}

impl Glide {
    /// Displacement and velocity `elapsed` ms after the start.
    fn at(&self, elapsed: f64) -> (f64, f64) {
        let a = -self.travel;
        let b = self.velocity + GLIDE_OMEGA * a;
        let decay = (-GLIDE_OMEGA * elapsed).exp();
        let remaining = (a + b * elapsed) * decay;
        let velocity = (b - GLIDE_OMEGA * (a + b * elapsed)) * decay;
        (self.travel + remaining, velocity)
    }
}

/// The scroll position and the glide moving it.
#[derive(Debug, Clone, Default)]
pub struct ScrollState {
    position: ScrollPosition,
    glide: Option<Glide>,
    /// The last direct scroll; its sign is the gesture's direction.
    direction: f64,
    now_ms: f64,
}

impl ScrollState {
    pub fn position(&self) -> ScrollPosition {
        self.position
    }

    pub fn is_gliding(&self) -> bool {
        self.glide.is_some()
    }

    /// Where the view is, or the bottom if it is on its way there.
    pub(crate) fn place(&self) -> ScrollPosition {
        match self.glide {
            Some(Glide {
                to_bottom: true, ..
            }) => ScrollPosition::BOTTOM,
            _ => self.position,
        }
    }

    /// Jumps to a whole row and stops any glide.
    pub(crate) fn jump_to_row(&mut self, rows: usize, max_rows: usize) {
        self.glide = None;
        self.position = ScrollPosition {
            rows: rows.min(max_rows),
            sub_px: 0.0,
        };
    }

    /// Puts the view where it was, and stops any glide. A cell that has shrunk since loses the pixels.
    pub(crate) fn rest_at(&mut self, position: ScrollPosition, cell_h: f64, max_rows: usize) {
        self.glide = None;
        let whole = position.sub_px >= cell_h;
        self.position = ScrollPosition {
            sub_px: if whole { 0.0 } else { position.sub_px },
            ..position
        };
        self.settle(cell_h, max_rows);
    }

    /// Trackpad and momentum deltas: one to one, no smoothing. Takes over from a glide.
    pub(crate) fn scroll_by(&mut self, delta_px: f64, cell_h: f64, max_rows: usize) {
        if !delta_px.is_finite() {
            return;
        }
        self.glide = None;
        if delta_px != 0.0 {
            self.direction = delta_px;
        }
        self.position = self.position.offset(delta_px, cell_h, max_rows);
    }

    /// The gesture is over: rest on a whole pixel.
    pub(crate) fn settle(&mut self, cell_h: f64, max_rows: usize) {
        if self.glide.is_none() {
            self.position = self.position.snapped(self.direction, cell_h, max_rows);
        }
    }

    /// Adds `delta_px` to where the view is heading and glides there. A turn the other way
    /// starts from where the view is.
    pub(crate) fn glide_by(&mut self, delta_px: f64, now_ms: f64, cell_h: f64, max_rows: usize) {
        if !delta_px.is_finite() {
            return;
        }
        self.tick(now_ms, cell_h, max_rows);
        let heading = self
            .glide
            .map(|g| g.origin.offset(g.travel, cell_h, max_rows))
            .filter(|h| self.position.px_to(*h, cell_h) * delta_px > 0.0)
            .unwrap_or(self.position);
        let target = heading
            .offset(delta_px, cell_h, max_rows)
            .snapped(delta_px, cell_h, max_rows);
        self.aim(target, cell_h);
    }

    /// Glides to the live bottom and keeps following it while output streams.
    pub(crate) fn glide_to_bottom(&mut self, now_ms: f64, cell_h: f64, max_rows: usize) {
        self.tick(now_ms, cell_h, max_rows);
        self.aim(ScrollPosition::BOTTOM, cell_h);
    }

    /// Starts a glide from the current position at `self.now_ms`, keeping the speed of one
    /// already going that way.
    fn aim(&mut self, target: ScrollPosition, cell_h: f64) {
        let travel = self.position.px_to(target, cell_h);
        let velocity = self
            .glide
            .map(|g| g.at((self.now_ms - g.start_ms).max(0.0)).1)
            .filter(|v| v * travel > 0.0)
            .unwrap_or(LAUNCH * travel * GLIDE_OMEGA);
        self.glide = (travel != 0.0).then_some(Glide {
            origin: self.position,
            start_ms: self.now_ms,
            travel,
            velocity,
            to_bottom: target.is_bottom(),
        });
    }

    /// Moves the glide to `now_ms`. A clock that runs backwards or is not a number counts
    /// as standing still.
    pub(crate) fn tick(&mut self, now_ms: f64, cell_h: f64, max_rows: usize) {
        if now_ms.is_finite() && (now_ms > self.now_ms || self.glide.is_none()) {
            self.now_ms = now_ms;
        }
        let Some(g) = self.glide else {
            return;
        };
        let (moved, velocity) = g.at((self.now_ms - g.start_ms).max(0.0));
        let arrived = (g.travel - moved).abs() < SETTLE_PX && velocity.abs() < SETTLE_PX_PER_MS;
        // Fast enough into a short distance the spring would swing past its target.
        let passed = (g.travel - moved) * g.travel <= 0.0;
        if arrived || passed {
            self.position = g
                .origin
                .offset(g.travel, cell_h, max_rows)
                .snapped(g.travel, cell_h, max_rows);
            self.glide = None;
            return;
        }
        self.position = g.origin.offset(moved, cell_h, max_rows);
    }

    /// Content moved `rows` up (negative: down). A view at the live bottom stays there, and one
    /// gliding to it keeps its distance: held to its content instead, it would trail steady
    /// output by some rows for as long as that lasts. Any other view moves with its content,
    /// exactly. Content past `max_rows` is gone, and the view rests on the oldest row left.
    pub(crate) fn shift(&mut self, rows: i64, max_rows: usize) {
        let follows = match self.glide {
            Some(g) => g.to_bottom,
            None => self.position.is_bottom(),
        };
        if follows {
            return;
        }
        let moved = |p: ScrollPosition| -> Option<ScrollPosition> {
            let to = p.rows as i64 + rows;
            let fits =
                to >= 0 && (to < max_rows as i64 || (to == max_rows as i64 && p.sub_px == 0.0));
            fits.then_some(ScrollPosition {
                rows: to as usize,
                sub_px: p.sub_px,
            })
        };
        match moved(self.position) {
            Some(position) => {
                self.position = position;
                self.glide = self
                    .glide
                    .and_then(|g| moved(g.origin).map(|origin| Glide { origin, ..g }));
            }
            None => {
                let to = (self.position.rows as i64 + rows).max(0) as usize;
                self.jump_to_row(to, max_rows);
            }
        }
    }

    /// Keeps the position in range after history shrank.
    pub(crate) fn clamp(&mut self, max_rows: usize) {
        if self.position.rows >= max_rows {
            self.jump_to_row(max_rows, max_rows);
        }
    }

    /// The cell height changed: keep the same row and the same fraction of it.
    pub(crate) fn rescale(&mut self, old_cell_h: f64, new_cell_h: f64) {
        self.glide = None;
        let sub_px = self.position.sub_px / old_cell_h * new_cell_h;
        if sub_px >= new_cell_h {
            self.position.sub_px = 0.0;
        } else {
            self.position.sub_px = sub_px;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: f64 = 17.0;

    /// Glides two notches, the second at 40 ms, sampled every `frame_ms`.
    fn trace(frame_ms: f64) -> Vec<(f64, f64)> {
        let mut s = ScrollState::default();
        s.glide_by(120.0, 0.0, H, 1000);
        let mut out = Vec::new();
        let mut retargeted = false;
        for i in 1.. {
            let t = i as f64 * frame_ms;
            if t >= 40.0 && !retargeted {
                s.glide_by(120.0, 40.0, H, 1000);
                retargeted = true;
            }
            s.tick(t, H, 1000);
            out.push((t, s.position().px(H)));
            if !s.is_gliding() {
                break;
            }
        }
        out
    }

    #[test]
    fn glide_traces_one_curve_at_every_frame_rate() {
        // A sampling rate fine enough to hold every other rate's sample times exactly.
        let reference = trace(1000.0 / 720.0);
        let at = |t: f64| {
            let i = (t / (1000.0 / 720.0)).round() as usize;
            reference
                .get(i - 1)
                .map_or(reference[reference.len() - 1].1, |p| p.1)
        };
        for hz in [60.0, 120.0, 144.0, 240.0] {
            let samples = trace(1000.0 / hz);
            for &(t, px) in &samples {
                assert!(
                    (px - at(t)).abs() <= SETTLE_PX + 1e-6,
                    "{hz} Hz at {t} ms: {px} against {}",
                    at(t)
                );
            }
            assert_eq!(samples[samples.len() - 1].1, 240.0, "{hz} Hz end");
        }
    }

    #[test]
    fn glide_never_moves_backwards_and_keeps_velocity_across_a_retarget() {
        let samples = trace(1.0);
        let steps: Vec<f64> = samples.windows(2).map(|w| w[1].1 - w[0].1).collect();
        assert!(steps.iter().all(|&d| d >= 0.0));
        // No jump in speed anywhere, the retarget at 40 ms included.
        let jerk = steps[..steps.len() - 2]
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f64::max);
        assert!(jerk < 0.2, "speed jumped by {jerk} px/ms");
    }

    #[test]
    fn glide_clamps_at_both_ends_and_stops() {
        let mut s = ScrollState::default();
        s.glide_by(1e9, 0.0, H, 3);
        s.tick(10_000.0, H, 3);
        assert_eq!(
            s.position(),
            ScrollPosition {
                rows: 3,
                sub_px: 0.0
            }
        );
        assert!(!s.is_gliding());
        s.glide_by(-1e9, 10_000.0, H, 3);
        s.tick(20_000.0, H, 3);
        assert!(s.position().is_bottom() && !s.is_gliding());
    }

    #[test]
    fn trackpad_deltas_add_up_exactly_and_rest_on_a_whole_pixel() {
        let mut s = ScrollState::default();
        for _ in 0..40 {
            s.scroll_by(0.25, H, 100);
        }
        assert_eq!(s.position().px(H), 10.0);
        s.scroll_by(0.3, H, 100);
        s.settle(H, 100);
        assert_eq!(s.position().px(H), 11.0, "onwards, never back");
        s.scroll_by(-0.3, H, 100);
        s.settle(H, 100);
        assert_eq!(s.position().px(H), 10.0);
        // A fractional cell height still rests on whole pixels from the bottom.
        let mut s = ScrollState::default();
        s.scroll_by(100.4, 15.6, 100);
        s.settle(15.6, 100);
        assert!((s.position().px(15.6) - 101.0).abs() < 1e-9);
    }

    #[test]
    fn shift_is_exact_and_leaves_the_live_bottom_alone() {
        let mut s = ScrollState::default();
        s.shift(5, 100);
        assert!(s.position().is_bottom());
        s.scroll_by(40.1, H, 100);
        let before = s.position();
        for _ in 0..1000 {
            s.shift(1, 100_000);
        }
        assert_eq!(s.position().rows, before.rows + 1000);
        assert_eq!(s.position().sub_px.to_bits(), before.sub_px.to_bits());
        // Past the cap the content is gone: rest on the oldest row.
        s.shift(1, 1000);
        assert_eq!(
            s.position(),
            ScrollPosition {
                rows: 1000,
                sub_px: 0.0
            }
        );
    }

    #[test]
    fn glide_to_the_bottom_arrives_while_output_streams() {
        let mut s = ScrollState::default();
        s.scroll_by(400.0, H, 1000);
        s.glide_to_bottom(0.0, H, 1000);
        for i in 1..=120 {
            // Faster than the glide's own closing speed near the end, and never pausing.
            s.shift(1, 1000);
            s.tick(i as f64 * 8.0, H, 1000);
        }
        assert!(s.position().is_bottom(), "{:?}", s.position());
        assert!(!s.is_gliding());
    }

    #[test]
    fn hostile_numbers_change_nothing() {
        let mut s = ScrollState::default();
        s.scroll_by(30.0, H, 100);
        let before = s.position();
        s.scroll_by(f64::NAN, H, 100);
        s.scroll_by(f64::INFINITY, H, 100);
        s.glide_by(f64::NAN, 0.0, H, 100);
        s.tick(f64::NAN, H, 100);
        assert_eq!(s.position(), before);
        s.glide_by(50.0, 100.0, H, 100);
        s.tick(110.0, H, 100);
        let moving = s.position();
        s.tick(50.0, H, 100);
        assert_eq!(
            s.position(),
            moving,
            "a clock running backwards stands still"
        );
    }
}
