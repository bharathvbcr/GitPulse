// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Branch chains: what stands on what, moving them along, and their pull
//! requests.

pub mod submit;
pub mod sync;
pub mod tree;
pub mod view;

pub use view::StackView;

#[cfg(test)]
mod view_tests;
