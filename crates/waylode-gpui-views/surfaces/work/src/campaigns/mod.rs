// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Campaigns (one chain of agents) and best-of-N races.

pub mod consent;
pub mod model;
pub mod retired;
mod view;
#[cfg(test)]
mod view_tests;

pub use view::{CampaignsView, Tab};
