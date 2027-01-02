// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! How far a commit's recorded checks can be trusted, and who wrote it.

pub mod badge;
mod chip;
pub mod table;

pub use chip::freshness_chip;
pub use table::FreshnessTable;
