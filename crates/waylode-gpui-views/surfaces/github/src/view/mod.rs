// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The GitHub view.

mod ai;
mod check;
mod create;
mod desk;
mod firebase;
mod forge;
mod inbox;
mod issues;
mod local;
mod orchestrate;
mod panel;
mod parts;
mod patch;
mod pull;
mod releases;
mod reviews;
mod rows;
mod runs;
mod thread;
mod watch;

use gpui::App;
use waylode_gpui_views::kit::SurfaceEvent;

pub use crate::model::stack::DetailTab;
pub use panel::GitHubView;
pub use reviews::ReviewRequestsView;

/// Call once, after `kit::bind_keys`.
pub fn bind_keys(cx: &mut App) {
    patch::bind_keys(cx);
}

/// Where text for an agent goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentTarget {
    /// The prompt of the agent in this repository's terminal.
    Terminal,
    /// A new Manvi thread.
    Manvi,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitHubEvent {
    Surface(SurfaceEvent),
    /// Put this text where the person can read it and send it. Much of it was
    /// written by other people, so it is never sent by itself.
    HandToAgent {
        text: String,
        to: AgentTarget,
    },
}
