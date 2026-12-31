// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Reads a [`RepoTab`] from a real repository, through `waylode_lib`.
//!
//! Which repositories are open, their groups and their order are not here:
//! only the Svelte app's store holds those today.

use std::sync::Arc;

use gpui::{Image, ImageFormat};

use waylode_lib::engine::git_cli::resolve_repo_git_safe;
use waylode_lib::engine::git_reader::GitReader;
use waylode_lib::engine::worktree::agent_layout;

use super::logo::{rank_candidates, MAX_ATTEMPTS};
use super::model::{family_of, RepoTab};
use crate::explorer::backend::{ExplorerBackend, FileContent};
use crate::explorer::WaylodeExplorerBackend;

/// Whether two spellings of a path that differ only in case are one path, by
/// the same rule as the app's store.
pub const CASE_INSENSITIVE_PATHS: bool = cfg!(any(target_os = "macos", target_os = "windows"));

/// A tab for the repository at `path`, without its status. Only reads, so it
/// asks no more of a repository than Git reads need.
pub fn open_tab(path: &str) -> Result<RepoTab, String> {
    let repo = resolve_repo_git_safe(path).map_err(|error| error.message().to_string())?;
    let family = repo
        .common_dir
        .as_deref()
        .and_then(|dir| family_of(dir, CASE_INSENSITIVE_PATHS));
    let (family, family_root) = family.unzip();
    Ok(RepoTab {
        id: repo.path.clone(),
        label: repo.name,
        agent_slug: agent_layout(&repo.path).map(|layout| layout.slug),
        path: repo.path,
        family,
        family_root,
        ..RepoTab::default()
    })
}

/// What changes while a repository is open.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TabStatus {
    pub branch: Option<String>,
    pub dirty: bool,
    pub conflicts: usize,
}

impl TabStatus {
    /// Runs Git; call it off the main thread.
    pub fn read(path: &str) -> Result<Self, String> {
        let files = GitReader::get_status(path).map_err(|error| error.message().to_string())?;
        let branch =
            GitReader::current_branch(path).map_err(|error| error.message().to_string())?;
        Ok(Self {
            branch,
            dirty: !files.is_empty(),
            conflicts: files.iter().filter(|file| file.is_conflicted).count(),
        })
    }
}

impl RepoTab {
    /// Shows a status, or why there is none. A failed read clears the marks:
    /// old ones would read as current.
    pub fn set_status(&mut self, status: Result<TabStatus, String>) {
        let (status, error) = match status {
            Ok(status) => (status, None),
            Err(error) => (TabStatus::default(), Some(error)),
        };
        self.branch = status.branch;
        self.dirty = status.dirty;
        self.conflicts = status.conflicts;
        self.error = error;
    }
}

/// The repository's own logo, when one of its likeliest files is an image this
/// can draw. Reads files; call it off the main thread. The bytes come from the
/// repository, so they are only ever drawn as a picture.
pub fn read_logo(path: &str) -> Option<Arc<Image>> {
    let files = WaylodeExplorerBackend::new(path);
    let listing = files.list_files().ok()?;
    rank_candidates(&listing, MAX_ATTEMPTS)
        .iter()
        .find_map(|file| match files.read(file).ok()? {
            FileContent::Image { mime, bytes } => {
                let format = ImageFormat::from_mime_type(&mime)?;
                Some(Arc::new(Image::from_bytes(format, bytes)))
            }
            FileContent::Text { text, .. } if super::logo::mime(file) == Some("image/svg+xml") => {
                Some(Arc::new(Image::from_bytes(
                    ImageFormat::Svg,
                    text.into_bytes(),
                )))
            }
            _ => None,
        })
}
