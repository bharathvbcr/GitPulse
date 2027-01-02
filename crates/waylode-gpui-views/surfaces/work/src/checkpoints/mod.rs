// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The working tree as it was after each turn of an agent.

pub mod model;
mod view;

pub use view::{bind_keys, CheckpointsView};

#[cfg(test)]
mod view_tests;
