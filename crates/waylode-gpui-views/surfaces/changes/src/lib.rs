// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Native GPUI views: the full diff viewer: staging, search, comments, images and file rail.

pub mod backend;
pub mod memory;
pub mod model;
pub mod reads;
pub mod view;
pub mod wire;

pub use view::{bind_keys, ChangesView, Defaults};
