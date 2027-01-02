// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Native GPUI views: the dashboard, worktrees, conflicts, branch chains and campaigns.

pub mod agent_worktree;
pub mod backend;
pub mod campaigns;
pub mod checkpoints;
pub mod cleanup;
pub mod conflict;
pub mod dashboard;
pub mod operation;
pub mod provenance;
pub mod restack;
pub mod section;
pub mod stack;
pub mod text;
pub mod ui;
pub mod wire;
mod work_view;
pub mod worktrees;

pub use backend::{Host, Scripted, WorkBackend};
pub use checkpoints::CheckpointsView;
pub use cleanup::CleanupView;
pub use conflict::ConflictsView;
pub use dashboard::DashboardView;
pub use section::Section;
pub use stack::StackView;
pub use work_view::WorkView;
pub use worktrees::{WorktreeEvent, WorktreesView};

/// Binds the keys of every view here. The host calls it once.
pub fn bind_keys(cx: &mut gpui::App) {
    checkpoints::bind_keys(cx);
    conflict::bind_keys(cx);
    worktrees::bind_keys(cx);
}

#[cfg(test)]
mod work_view_tests;
