// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The dashboard: what needs a person, what is due, and who is working on it.

pub mod cards;
mod cards_view;
pub mod focus;
mod here_view;
pub mod load;
pub mod projection;
mod rows_view;
pub mod view;

pub use view::{CardId, DashboardView, Open};

#[cfg(test)]
mod view_tests;
