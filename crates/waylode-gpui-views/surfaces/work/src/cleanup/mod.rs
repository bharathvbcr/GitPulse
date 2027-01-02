// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Branches that are merged and tags that hold nothing: found, then deleted.

pub mod model;
mod view;

pub use view::CleanupView;

#[cfg(test)]
mod view_tests;
