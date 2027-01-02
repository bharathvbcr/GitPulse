// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The worktrees of a repository: what is in each, making, moving, merging and
//! removing them, and landing several together.

mod form;
mod landing;
pub mod model;
mod row;
pub mod view;

pub use view::{bind_keys, WorktreeEvent, WorktreesView};

#[cfg(test)]
mod view_tests;
