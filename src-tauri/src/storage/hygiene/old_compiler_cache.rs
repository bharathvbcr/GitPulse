// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Compiler caches that 0.2.0-beta.1 and early builds of 0.2.0-beta.2 kept inside
//! each repository's Git folder (`<git-common-dir>/gitpulse/build-cache`).
//!
//! The cache is per user now and nothing reads or writes the old folders, which
//! can hold several GiB each. They are listed for a person, and removed only
//! through the user-confirmed hygiene path (`prepare` then `execute` on an
//! `old-compiler-cache:<folder>` target): [`super::requires_user_confirmation`]
//! names the target kind, and no scheduled or agent run may select one.
use super::{discovery, tree, CacheEntry};
use crate::engine::git_cli::validate_repo;
use crate::engine::process::canonicalize_plain;
use crate::ipc_error::CommandError;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// Target prefix of a removal; the rest is the folder's absolute path. It is also
/// the prefix of the entry's id, so that the id is the target.
pub(super) const TARGET_PREFIX: &str = "old-compiler-cache:";
/// `HygienePlan.scope` of a removal: no retention age applies, because the
/// person chose this exact folder.
pub(super) const SCOPE: &str = "old-compiler-cache";
/// Shown on the preview and in the native confirmation: one copy of the text.
pub(super) const WARNING: &str = "Removes compiled Rust dependencies that an earlier beta kept in this repository's Git folder. This version does not use them. Your commits, branches and files are not touched.";
const NOTE: &str = "Left by 0.2.0-beta.1 or an early build of 0.2.0-beta.2, which kept compiled Rust dependencies in the repository's Git folder. This version does not use it. Nothing removes it unless you do.";
const LISTING_BUDGET: Duration = Duration::from_secs(45);

/// The folders the person chose for the cleaner, and the ones they left out.
#[derive(Default)]
pub(super) struct Selection {
    pub roots: Vec<PathBuf>,
    pub excludes: Vec<PathBuf>,
}

impl Selection {
    pub(super) fn saved() -> Result<Self, CommandError> {
        let config = super::global::service()?.state()?.config;
        Ok(Self {
            roots: discovery::roots(&config.roots, false)?,
            excludes: discovery::roots(&config.exclusions, true)?,
        })
    }

    fn covers(&self, path: &Path) -> bool {
        self.roots.iter().any(|root| path.starts_with(root))
            && !self.excludes.iter().any(|left| path.starts_with(left))
    }
}

/// Where the old cache of the repository at `repo` would be. Read from its Git
/// files, with no program started.
fn dir_of(repo: &Path) -> Option<PathBuf> {
    let common = crate::portable_repo_id::resolve_common_git_dir_fs(repo)?;
    let common = canonicalize_plain(&common).ok()?;
    Some(crate::build_cache::repo_build_cache_dir_in(&common))
}

fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

fn row(id: String, label: String) -> CacheEntry {
    CacheEntry {
        id,
        label,
        path: None,
        bytes: None,
        action: None,
        note: NOTE.into(),
        error: None,
        modified_at: None,
        confirm_only: true,
    }
}

/// The name of the repository that owns the cache folder `dir`.
fn repo_name(dir: &Path) -> String {
    let common = dir.ancestors().nth(2).unwrap_or(dir);
    let owner = match common.file_name() {
        Some(name) if name == ".git" => common.parent().unwrap_or(common),
        _ => common,
    };
    owner
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "repository".into())
}

/// The old caches of `repo` (the repository on screen) and of the repositories
/// under the cleaner's folders, one row for each. What could not be looked at is a
/// row with the reason, never a shorter list.
pub(super) fn entries(
    repo: Option<&str>,
    selection: Result<Selection, CommandError>,
) -> Vec<CacheEntry> {
    let started = Instant::now();
    let mut problem = None;
    let own = match repo.map(validate_repo) {
        Some(Ok(repo)) => Some(repo),
        Some(Err(error)) => {
            problem = Some(error.into_message());
            None
        }
        None => None,
    };
    let selection = selection.unwrap_or_else(|error| {
        problem = Some(error.into_message());
        Selection::default()
    });
    let own_dir = own.as_deref().and_then(dir_of);
    let mut dirs: BTreeSet<PathBuf> = own_dir.iter().cloned().collect();
    if !selection.roots.is_empty() {
        let found = discovery::discover(
            &selection.roots,
            &selection.excludes,
            &AtomicBool::new(false),
        );
        dirs.extend(found.repos.iter().filter_map(|repo| dir_of(repo)));
        if found.partial {
            problem = Some(match found.issues.first() {
                Some(first) => format!("Not every repository was looked at. {first}"),
                None => "Not every repository was looked at.".into(),
            });
        }
    }
    let mut rows = Vec::new();
    for dir in dirs.into_iter().filter(|dir| is_real_dir(dir)) {
        let path = dir.to_string_lossy().into_owned();
        let mut item = row(
            format!("{TARGET_PREFIX}{path}"),
            format!("Old compiler cache of {}", repo_name(&dir)),
        );
        item.path = Some(path);
        let measured = if started.elapsed() > LISTING_BUDGET {
            Err("The time for this scan was used up; this folder was not measured".into())
        } else {
            tree::snapshot(&dir, false, &AtomicBool::new(false))
        };
        match measured {
            Ok(seen) => {
                item.bytes = Some(seen.bytes);
                if own_dir.as_ref() == Some(&dir) || selection.covers(&dir) {
                    item.action = Some("Remove this old cache".into());
                } else {
                    item.error = Some(
                        "It is outside the cleaner's folders. Open its repository to remove it."
                            .into(),
                    );
                }
            }
            Err(error) => item.error = Some(error),
        }
        rows.push(item);
    }
    if let Some(problem) = problem {
        let mut item = row(
            "old-compiler-caches".into(),
            "Old compiler caches in repositories".into(),
        );
        item.error = Some(problem);
        rows.push(item);
    }
    rows
}

/// The one folder an `old-compiler-cache:<folder>` target may remove: the old
/// cache of `repo`, or of a repository under the cleaner's folders. Anything else
/// is refused, whatever the page asked for.
pub(super) fn resolve(
    repo: &Path,
    target: &str,
    selection: impl FnOnce() -> Result<Selection, CommandError>,
) -> Result<PathBuf, CommandError> {
    const REFUSAL: &str = "Not an old compiler cache";
    let path = Path::new(target);
    let common = path.ancestors().nth(2).ok_or(REFUSAL)?;
    if !path.is_absolute()
        || crate::build_cache::repo_build_cache_dir_in(common) != path
        || !common.join("HEAD").is_file()
        || !common.join("objects").is_dir()
    {
        return Err(REFUSAL.into());
    }
    tree::no_symlinks(path)?;
    if !is_real_dir(path) || canonicalize_plain(path).ok().as_deref() != Some(path) {
        return Err(REFUSAL.into());
    }
    if dir_of(repo).as_deref() != Some(path) && !selection()?.covers(path) {
        return Err("This old cache is outside the cleaner's folders".into());
    }
    Ok(path.to_owned())
}

#[cfg(test)]
#[path = "old_compiler_cache_tests.rs"]
mod tests;
