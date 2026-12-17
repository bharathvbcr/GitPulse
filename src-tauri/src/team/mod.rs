//! Team Space lifecycle, signed roster management, kill switch enforcement,
//! and Git-native Space backlogs stored on isolated orphan Git refs
//! (`refs/waylode/space/<space_id>/backlog`).
//!
//! Opt-in behind `tool_config::TeamSpaceSettings::enabled` (default `false`).
//! Local Git operations and single-user `workbench.sqlite` boards never require
//! Space configuration, orphan refs, or cloud relay access.

pub mod backlog_cache;
pub mod backlog_git;
pub mod backlog_merge;
pub mod backlog_schema;
pub mod enforce;
pub mod roster;
pub mod service;
pub mod state;
pub mod types;

#[cfg(test)]
mod tests;

use std::path::Path;

/// Why a new agent launch in the repository containing `dir` must be refused,
/// or `None` when it may go ahead. Local files only.
pub fn launch_refusal(dir: &Path) -> Option<String> {
    enforce::refusal(&enforce::check(&enforce::Paths::user(), dir))
}

/// The text of a hook refusal for the repository containing `cwd`, or `None`.
pub fn hook_refusal(cwd: &str) -> Option<String> {
    let dir = if cwd.is_empty() {
        std::env::current_dir().ok()?
    } else {
        std::path::PathBuf::from(cwd)
    };
    launch_refusal(&dir)
}
