//! Fail-closed enforcement for Team Space kill switch state.
//!
//! Local files only: no network, no git subprocess.
//!
//! Precedence:
//! 1. `team-state.json` exists and cannot be read/validated -> `Verdict::Unusable`
//!    (fail-closed so corrupt state never bypasses a pause).
//! 2. The target Space (or repository's attached Space) has an accepted
//!    `paused` kill switch -> `Verdict::Paused`.
//! 3. Otherwise -> `Verdict::Free`.

use super::state::{self, TeamState};
use std::path::{Path, PathBuf};

/// Where the local Team Space state file lives.
#[derive(Debug, Clone)]
pub struct Paths {
    pub state: Option<PathBuf>,
}

impl Paths {
    pub fn from_config_dir(config_dir: Option<&Path>) -> Self {
        Self {
            state: config_dir.map(|dir| dir.join(state::FILE_NAME)),
        }
    }

    pub fn user() -> Self {
        Self::from_config_dir(crate::tool_config::default_config_dir().as_deref())
    }
}

/// Kill switch enforcement verdict for a repository or Space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Nothing refuses work here.
    Free,
    /// The Space is paused.
    Paused { space_id: String, verified: bool },
    /// Local state could not be read or validated, so a pause cannot be ruled out.
    Unusable(&'static str),
}

/// Canonical attachment key for `dir`: the repository's canonical common Git
/// directory, shared by every linked worktree.
pub fn repo_key(dir: &Path) -> Option<(String, PathBuf)> {
    let root = crate::engine::git_cli::find_git_root(dir)?;
    let common = crate::repository_trust::git_directories(&root)
        .ok()
        .map(|(_, common)| common.canonicalize().unwrap_or(common))?;
    Some((common.to_string_lossy().into_owned(), root))
}

/// Checks whether the repository containing `dir` is attached to a paused Space.
pub fn check(paths: &Paths, dir: &Path) -> Verdict {
    let Some(state_path) = paths.state.as_deref() else {
        return Verdict::Free;
    };
    match state::load(state_path) {
        Ok(None) => Verdict::Free,
        Ok(Some(state)) => judge_dir(&state, dir),
        Err(error) => Verdict::Unusable(error.0),
    }
}

/// Checks whether a specific `space_id` is paused (used to fail closed on Space
/// backlog pushes).
pub fn check_space(paths: &Paths, space_id: &str) -> Verdict {
    let Some(state_path) = paths.state.as_deref() else {
        return Verdict::Unusable("Team Space config directory is unavailable");
    };
    match state::load(state_path) {
        Ok(None) => Verdict::Free,
        Ok(Some(state)) => judge_space(&state, space_id),
        Err(error) => Verdict::Unusable(error.0),
    }
}

fn judge_dir(state: &TeamState, dir: &Path) -> Verdict {
    if state.attachments.is_empty() {
        return Verdict::Free;
    }
    let Some((key, _)) = repo_key(dir) else {
        return Verdict::Free;
    };
    let Some(space_id) = state.space_for(&key) else {
        return Verdict::Free;
    };
    judge_space(state, space_id)
}

fn judge_space(state: &TeamState, space_id: &str) -> Verdict {
    let Some(record) = state.spaces.get(space_id) else {
        return Verdict::Free;
    };
    let Some(accepted) = &record.accepted else {
        return Verdict::Free;
    };
    if accepted.is_paused() {
        return Verdict::Paused {
            space_id: space_id.to_string(),
            verified: accepted.verified,
        };
    }
    Verdict::Free
}

/// Converts a [`Verdict`] into a human-readable refusal reason, or `None` when free.
pub fn refusal(verdict: &Verdict) -> Option<String> {
    match verdict {
        Verdict::Free => None,
        Verdict::Paused { space_id, .. } => Some(format!(
            "Space '{space_id}' is paused by the Team Space kill switch; backlog pushes and paused-space operations are blocked until an admin resumes the space."
        )),
        Verdict::Unusable(reason) => Some(format!(
            "Team Space state is unusable ({reason}); failing closed until team-state.json is repaired."
        )),
    }
}
