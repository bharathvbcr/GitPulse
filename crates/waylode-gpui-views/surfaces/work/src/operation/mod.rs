// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A merge, rebase or the like that stopped half-way: what to call it, and the
//! way out.

mod banner;
pub mod model;

pub use banner::OperationBanner;
pub use model::OperationState;
