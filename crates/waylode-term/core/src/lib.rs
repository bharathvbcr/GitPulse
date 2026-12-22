// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The terminal engine above the grid: platform-independent, GPU-independent, clock-free.
//!
//! * [`grid::TermGrid`] is what a grid answers. This crate brings no grid of its own.
//! * [`view::View`] is where the pane looks: sub-row scroll position, wheel glide, anchoring
//!   to content, scrollbar, theme, and the clock for synchronized output.
//! * [`frame::FrameBuilder`] turns a grid and a view into the instance memory described in
//!   `DRAW.md`.
//!
//! Every time argument is milliseconds as `f64` from any monotonic clock the caller has
//! (`performance.now()` in a worker). Nothing here reads a clock, a file or the environment,
//! and there are no dependencies, so it builds for `wasm32-unknown-unknown` as it is.

#![forbid(unsafe_code)]

mod atlas;
pub mod frame;
pub mod grid;
pub mod scroll;
#[cfg(test)]
mod test_grid;
#[cfg(test)]
mod tests;
pub mod theme;
pub mod view;
