// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the sidebar, the composer and the remotes panel decide, with no GPUI.
//!
//! Grouping, folding and filtering of branches are not here: they are those of
//! [`waylode_gpui_views::sidebar::model`], which [`rows`] feeds.

pub mod agent;
pub mod commit;
pub mod deadbranch;
pub mod files;
pub mod health;
pub mod layout;
pub mod pins;
pub mod preview;
pub mod pull_request;
pub mod refs;
pub mod remotes;
pub mod rows;
pub mod stash;
pub mod text;
pub mod tooltip;

/// Where settings are kept. An alias, because the helpers of the kit are on the
/// object without a borrowed lifetime.
pub type Store = dyn waylode_gpui_views::kit::Prefs;

#[cfg(test)]
pub(crate) fn branch(name: &str) -> crate::wire::BranchInfo {
    crate::wire::BranchInfo {
        name: name.to_string(),
        tip_commit_id: "abc1234def5678".to_string(),
        upstream: Some(format!("origin/{name}")),
        last_author: "Ada".to_string(),
        last_summary: "work".to_string(),
        commits_ahead_of_base: 1,
        compared_to: Some("main".to_string()),
        ..Default::default()
    }
}
