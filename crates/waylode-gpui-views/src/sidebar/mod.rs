// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A repository's changed files and its branches, as one list beside the work.
//!
//! [`model`] decides the rows, [`SidebarView`] draws them. It only reads: what
//! changes a repository (checkout, stage, delete) goes through the app's guard,
//! which this view does not reach.

pub mod model;
mod view;
#[cfg(feature = "waylode-backend")]
pub mod waylode;

pub use view::{bind_keys, Churn, Read, SidebarEvent, SidebarState, SidebarView};

#[cfg(test)]
mod tests;
