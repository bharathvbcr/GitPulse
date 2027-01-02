// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Merge conflicts: in the working tree, and in proposals that exist only as
//! Git objects.

mod blocks;
pub mod compare;
pub mod drafts;
pub mod model;
pub mod proposal;
mod proposal_view;
mod view;
#[cfg(test)]
mod view_tests;

pub use blocks::bind_keys;
pub use drafts::Drafts;
pub use proposal_view::ProposalView;
pub use view::ConflictsView;
