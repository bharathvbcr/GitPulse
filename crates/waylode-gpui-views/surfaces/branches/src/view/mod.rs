// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The views: [`Sidebar`] and [`RemotesView`], over one [`Repo`] that the host
//! makes and points at the open repository.

mod agent_panel;
mod branch_list;
mod changes;
mod cleanup;
mod composer;
mod desk;
mod hands;
mod merge;
mod parts;
mod remotes;
mod repo;
mod sidebar;
mod stash;
mod tag;
#[cfg(test)]
mod tests;

pub use branch_list::RowLayout;
pub use composer::CommitTarget;
pub use desk::HistoryRequest;
pub use remotes::RemotesView;
pub use repo::{Repo, Switched};
pub use sidebar::Sidebar;

/// Installs the keys of these views. Call it once, after
/// [`kit::bind_keys`](waylode_gpui_views::kit::bind_keys).
pub fn bind_keys(cx: &mut gpui::App) {
    branch_list::bind_keys(cx);
    changes::bind_keys(cx);
    composer::bind_keys(cx);
    merge::bind_keys(cx);
    sidebar::bind_keys(cx);
    stash::bind_keys(cx);
}
