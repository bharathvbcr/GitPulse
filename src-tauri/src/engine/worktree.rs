// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Linked-worktree support.
//!
//! AI coding agents parallelize by checking a task out into its own worktree,
//! so a client that only understands "the repository" breaks down the moment
//! an agent's workflow starts. This module lists every worktree of a
//! repository — including the main checkout and bare entries — and creates and
//! removes them through the same validated, harness-gated paths as every other
//! write.

use crate::engine::git_cli::{
    git_text, git_text_capped, git_text_with_timeout, resolve_git_common_dir, resolve_git_dir,
    validate_repo, validate_repo_git_safe,
};
use crate::engine::git_writer::is_full_oid;
use crate::engine::git_writer::validate_oid_or_revision;
use crate::engine::git_writer::validate_ref_name;
use crate::engine::git_writer::{Autostash, GitWriter, MergeMode, SquashFailure};
use crate::engine::index_notes::{
    has_submodule_repositories, index_notes, named, submodule_advice, submodules_may_hold_work,
};
use crate::engine::process::{
    is_slot_wait_timeout, is_timed_out, plain_path_text, MAX_OUTPUT_BYTES,
};
use crate::engine::worktree_undo::{refuse_if_worked_in, undo_new_worktree, MadeWorktree};
use crate::harness::removal::{remove_unchanged, Absent};
use crate::harness::{GateArgv, HostCommand, HostRoute};
use crate::ipc_error::{CommandError, IpcErrorKind};
use crate::lru_map::LruMap;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// Canonical address of one checkout inside a linked-worktree family.
///
/// `anchor` is the primary worktree (the first entry in Git's porcelain
/// listing), which owns repository-wide `.devcouncil` state. `worktree` is the
/// actual checkout an operation targets. Keeping both prevents two opposite
/// mistakes: splitting one repository's ledger between sibling directories,
/// and erasing which checkout an action happened in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeFamily {
    pub anchor: std::path::PathBuf,
    pub worktree: std::path::PathBuf,
    /// Every active checkout authenticated by Git for this common directory.
    /// Callers use this to consolidate pre-family state without scanning or
    /// trusting arbitrary sibling paths from the filesystem.
    pub members: Vec<std::path::PathBuf>,
}

/// Resolves and authenticates a repository/worktree pair.
///
/// A common git directory is necessary but not sufficient: a directory with a
/// hand-written gitfile can point at another checkout's git directory without
/// being a registered worktree. The target must also appear in `git worktree
/// list`, and both paths must resolve to the same common directory.
pub fn resolve_worktree_family(
    repo_path: &str,
    worktree_path: &str,
) -> Result<WorktreeFamily, CommandError> {
    admit_worktree_pair(repo_path, worktree_path)?.authenticate()
}

/// [`resolve_worktree_family`] for a reader: it also resolves the family of an
/// inert repository. What is done with the family is the caller's, and a caller
/// that does more than read stays on [`resolve_worktree_family`].
pub fn resolve_worktree_family_git_safe(
    repo_path: &str,
    worktree_path: &str,
) -> Result<WorktreeFamily, CommandError> {
    admit_worktree_pair_git_safe(repo_path, worktree_path)?.authenticate()
}

/// A repository/worktree pair admitted from filesystem metadata alone.
///
/// Both paths are trusted checkouts sharing one common Git directory. Nothing
/// has run Git yet, so membership is *not* established: a hand-written gitfile
/// passes this step. [`AdmittedPair::authenticate`] is what proves it.
#[derive(Debug, Clone)]
pub struct AdmittedPair {
    repo: PathBuf,
    worktree: PathBuf,
    common: PathBuf,
}

/// Linked-worktree registry entries read before the metadata view gives up.
/// Far above any real family; past it the caller asks Git instead.
const MAX_REGISTRY_ENTRIES: usize = 1024;

/// A registry `gitdir` pointer is one path; anything longer is not one.
const MAX_GITDIR_POINTER: u64 = 4096;

/// The trust and common-directory checks of [`resolve_worktree_family`],
/// which run before it spawns Git and fail with the same messages.
pub fn admit_worktree_pair(
    repo_path: &str,
    worktree_path: &str,
) -> Result<AdmittedPair, CommandError> {
    admit_pair(repo_path, worktree_path, validate_repo)
}

/// [`admit_worktree_pair`] for a reader: an inert repository is admitted too.
pub fn admit_worktree_pair_git_safe(
    repo_path: &str,
    worktree_path: &str,
) -> Result<AdmittedPair, CommandError> {
    admit_pair(repo_path, worktree_path, validate_repo_git_safe)
}

fn admit_pair(
    repo_path: &str,
    worktree_path: &str,
    admit: fn(&str) -> Result<PathBuf, CommandError>,
) -> Result<AdmittedPair, CommandError> {
    let repo = admit(repo_path)?;
    let repo_common = resolve_git_common_dir(&repo)?;
    let worktree = if Path::new(worktree_path) == repo {
        repo.clone()
    } else {
        admit(worktree_path)?
    };

    let worktree_common = if worktree == repo {
        repo_common.clone()
    } else {
        resolve_git_common_dir(&worktree)?
    };
    if repo_common != worktree_common {
        return Err(format!(
            "Worktree '{}' does not belong to repository '{}'",
            worktree.display(),
            repo.display()
        )
        .into());
    }
    Ok(AdmittedPair {
        repo,
        worktree,
        common: repo_common,
    })
}

pub(crate) fn worktree_relative_paths_supported() -> bool {
    crate::engine::git_cli::git_supports(crate::engine::git_cli::WORKTREE_RELATIVE_PATHS)
}

impl AdmittedPair {
    /// Every checkout the repository's own metadata names: the primary
    /// working tree and each registered linked worktree, plus the admitted
    /// pair itself. Read from the common directory, never from Git.
    ///
    /// A necessary-condition view, not an authentication: a caller may use it
    /// to conclude that *no* checkout holds some state, and must ask Git
    /// ([`Self::authenticate`]) for anything else. `None` when the metadata
    /// cannot account for the whole family — a primary working tree that does
    /// not hold the common directory directly, a configured `core.worktree`
    /// (also written by `--separate-git-dir`), an unreadable registry entry,
    /// or an oversized registry — so a caller falls back to Git rather than
    /// act on a partial list.
    pub fn metadata_checkouts(&self) -> Option<Vec<PathBuf>> {
        self.scan_checkouts(true)
    }

    /// [`Self::metadata_checkouts`] without the admitted pair: the primary
    /// working tree first, then each linked worktree the registry names. What
    /// the metadata says is registered, whatever the caller asked about.
    pub(crate) fn registered_checkouts(&self) -> Option<Vec<PathBuf>> {
        self.scan_checkouts(false)
    }

    pub(crate) fn repo_path(&self) -> &Path {
        &self.repo
    }

    pub(crate) fn common_dir(&self) -> &Path {
        &self.common
    }

    /// Best-effort zero-spawn list of *registered* checkouts sharing [`Self::common_dir`],
    /// excluding unverified caller inputs so a hand-written gitfile cannot claim
    /// membership when `git worktree list` is shed under severe host load.
    pub(crate) fn best_effort_registered_checkouts(&self) -> Vec<PathBuf> {
        let raw = match self.registered_checkouts() {
            Some(paths) => paths,
            None => {
                let mut paths = Vec::new();
                let primary = if self.common.file_name() == Some(std::ffi::OsStr::new(".git")) {
                    self.common.parent().map(Path::to_path_buf)
                } else {
                    Some(self.common.clone())
                };
                if let Some(primary) = primary {
                    if matches!(
                        crate::repository_trust::git_directories(&primary),
                        Ok((private, common)) if private == self.common && common == self.common
                    ) {
                        paths.push(primary);
                    }
                }
                if let Ok(entries) = std::fs::read_dir(self.common.join("worktrees")) {
                    for entry in entries.take(MAX_REGISTRY_ENTRIES).flatten() {
                        let entry_dir = entry.path();
                        let Ok(Some(pointer)) = read_registry_pointer(&entry_dir.join("gitdir"))
                        else {
                            continue;
                        };
                        let Some(checkout) =
                            entry_dir.join(pointer).parent().map(Path::to_path_buf)
                        else {
                            continue;
                        };
                        let Ok(canonical) = std::fs::canonicalize(checkout) else {
                            continue;
                        };
                        if matches!(
                            crate::repository_trust::git_directories(&canonical),
                            Ok((_, common)) if common == self.common
                        ) {
                            paths.push(canonical);
                        }
                    }
                }
                paths
            }
        };
        let mut seen = std::collections::BTreeSet::new();
        let mut deduped = Vec::with_capacity(raw.len());
        for path in raw {
            if seen.insert(path.clone()) {
                deduped.push(path);
            }
        }
        deduped
    }

    /// Best-effort zero-spawn list of checkouts sharing [`Self::common_dir`],
    /// used when `git worktree list` is shed under severe host load.
    ///
    /// Prefers [`Self::metadata_checkouts`] when complete; when an `[include]`
    /// stanza or unreadable entry prevents a proven-complete metadata view,
    /// still collects the primary working tree (when its metadata proves this
    /// common directory), the admitted pair, and every readable
    /// `<common>/worktrees/<entry>/gitdir` checkout whose own Git metadata points
    /// back to [`Self::common_dir`].
    pub(crate) fn best_effort_checkouts(&self) -> Vec<PathBuf> {
        let mut out = self.best_effort_registered_checkouts();
        for extra in [&self.repo, &self.worktree] {
            if !out.contains(extra) {
                out.push(extra.clone());
            }
        }
        out
    }

    fn scan_checkouts(&self, with_pair: bool) -> Option<Vec<PathBuf>> {
        // Git lists the primary working tree first: the directory holding
        // `.git`, or the repository itself when it is bare. The candidate is
        // proved the way `repository_trust` proves a main checkout — its own
        // metadata must name this common directory as its private one.
        let primary = if self.common.file_name() == Some(std::ffi::OsStr::new(".git")) {
            self.common.parent()?.to_path_buf()
        } else {
            self.common.clone()
        };
        match crate::repository_trust::git_directories(&primary) {
            Ok((private, common)) if private == self.common && common == self.common => {}
            _ => return None,
        }
        // `core.worktree` (which `--separate-git-dir` also writes) moves the
        // primary working tree somewhere this layout cannot see. A possible
        // setting gives up — a false alarm costs one Git call.
        if config_mentions_worktree(&self.common).unwrap_or(true) {
            return None;
        }
        let mut checkouts = vec![primary];
        if with_pair {
            checkouts.push(self.repo.clone());
            checkouts.push(self.worktree.clone());
        }

        let entries = match std::fs::read_dir(self.common.join("worktrees")) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some(checkouts),
            Err(_) => return None,
        };
        for (index, entry) in entries.enumerate() {
            if index >= MAX_REGISTRY_ENTRIES {
                return None;
            }
            let entry_dir = entry.ok()?.path();
            let pointer = match read_registry_pointer(&entry_dir.join("gitdir")) {
                Ok(Some(pointer)) => pointer,
                // Not a registration (Git's own registry count skips these too).
                Ok(None) => continue,
                Err(()) => return None,
            };
            // Git writes `<checkout>/.git`; relative pointers are relative to
            // the registry entry.
            let pointer = entry_dir.join(pointer);
            let checkout = pointer.parent()?;
            match std::fs::canonicalize(checkout) {
                Ok(canonical) => checkouts.push(canonical),
                // Prunable: `git worktree list` drops it from the family too.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return None,
            }
        }
        Some(checkouts)
    }

    /// Proves membership with `git worktree list` and names the family.
    ///
    /// Git is asked once per registry state, not once per call: a family that
    /// Git has authenticated is remembered for as long as the repository's own
    /// metadata ([`Self::metadata_checkouts`]) names the same checkouts, so a
    /// worktree added, removed, moved or pruned is seen on the next call. A
    /// repository whose metadata cannot account for its whole family is never
    /// remembered and asks Git every time, as before. Trust and the common
    /// directory are checked by [`admit_worktree_pair`] on every call, before
    /// this one: a revoked grant is refused whatever is remembered here.
    pub fn authenticate(self) -> Result<WorktreeFamily, CommandError> {
        // The registered checkouts, never including the pair asked about: a
        // worktree whose registration is gone must change the fingerprint, not
        // be written into it. The first is the primary working tree.
        let registered = self.registered_checkouts();
        let registry = registered.as_ref().map(|checkouts| {
            let mut sorted = checkouts.clone();
            sorted.sort();
            sorted.dedup();
            sorted
        });
        if let (Some(registered), Some(registry)) = (&registered, &registry) {
            if let Some(family) =
                remembered_family(&self.common, registry, &self.repo, &self.worktree)
            {
                return Ok(family);
            }
            // A fresh process has no memory of its own; an earlier one may have
            // left Git's answer for this very registry (`worktree_family_disk`).
            if let Some(family) = self.family_from_disk(registered, registry) {
                remember_family(self.common.clone(), registry.clone(), &family);
                return Ok(family);
            }
        }
        let common = self.common.clone();
        let family = self.authenticate_with_git()?;
        if let Some(registry) = registry {
            super::worktree_family_disk::store(&common, &registry, &family.members);
            remember_family(common, registry, &family);
        }
        Ok(family)
    }

    /// The family for this pair from what an earlier process stored, with
    /// nothing in the file trusted as a source of membership. The stored list
    /// is only Git's *order*: it is used when, as a set, it equals the registry
    /// the metadata names right now, and both paths of the pair are in that
    /// registry. The anchor is the primary working tree the metadata proved to
    /// hold this common directory (`registered[0]`): the checkout
    /// [`Self::authenticate_with_git`] takes from Git's first entry and then
    /// checks belongs to this repository, which is how [`Self::scan_checkouts`]
    /// found it. Anything else is a miss.
    fn family_from_disk(
        &self,
        registered: &[PathBuf],
        registry: &[PathBuf],
    ) -> Option<WorktreeFamily> {
        let anchor = registered.first()?.clone();
        if !registry.contains(&self.repo) || !registry.contains(&self.worktree) {
            return None;
        }
        let stored = super::worktree_family_disk::load(&self.common)?;
        let mut as_set = stored.members.clone();
        as_set.sort();
        as_set.dedup();
        if stored.registry != registry || as_set != registry {
            return None;
        }
        let mut members = vec![anchor.clone()];
        members.extend(stored.members.into_iter().filter(|path| path != &anchor));
        Some(WorktreeFamily {
            anchor,
            worktree: self.worktree.clone(),
            members,
        })
    }

    fn authenticate_with_git(self) -> Result<WorktreeFamily, CommandError> {
        let AdmittedPair {
            repo,
            worktree,
            common: repo_common,
        } = self;

        // IPC repository paths are UTF-8 strings, so an unrepresentable list
        // entry cannot equal either validated input and is safely ignored.
        let mut registered = Vec::new();
        for entry in read_worktree_entries(&repo)? {
            let Ok(canonical) = std::fs::canonicalize(&entry.path) else {
                // Prunable entries are history, not active authority targets.
                continue;
            };
            registered.push(canonical);
        }

        let Some(anchor) = registered.first().cloned() else {
            return Err("Git returned no active worktrees for this repository"
                .to_string()
                .into());
        };
        if !registered.iter().any(|path| path == &repo) {
            return Err(format!(
                "Repository '{}' is not a registered worktree",
                repo.display()
            )
            .into());
        }
        if !registered.iter().any(|path| path == &worktree) {
            return Err(format!(
                "Worktree '{}' is not registered with repository '{}'",
                worktree.display(),
                repo.display()
            )
            .into());
        }

        // The pair shares one common directory (admission checked it), so only a
        // third checkout as the anchor needs its own read.
        let anchor_common = if anchor == repo || anchor == worktree {
            repo_common.clone()
        } else {
            resolve_git_common_dir(&anchor)?
        };
        if anchor_common != repo_common {
            return Err("Git's primary worktree belongs to a different repository"
                .to_string()
                .into());
        }

        Ok(WorktreeFamily {
            anchor,
            worktree,
            members: registered,
        })
    }
}

/// What Git last said a repository's family is, and the registry state it said
/// it for. Kept per common directory, not per pair: every worktree of one
/// repository shares the answer, so eighteen worktrees cost one `git worktree
/// list`, not eighteen.
struct Remembered {
    registry: Vec<PathBuf>,
    /// Git's own listing, primary first.
    members: Vec<PathBuf>,
}

/// Families remembered at once. Far above the repositories one session opens;
/// past it the family used longest ago is dropped and its next call asks Git.
/// Only that one: emptying the whole memory on each new family made every
/// other family ask Git again.
const MAX_REMEMBERED_FAMILIES: usize = 256;

fn remembered_families() -> &'static Mutex<LruMap<PathBuf, Remembered>> {
    static REMEMBERED: OnceLock<Mutex<LruMap<PathBuf, Remembered>>> = OnceLock::new();
    REMEMBERED.get_or_init(|| Mutex::new(LruMap::new(MAX_REMEMBERED_FAMILIES)))
}

/// The remembered family for `common`, if the registry is still the one it was
/// authenticated against *and* both paths are in it. A pair outside the
/// remembered members is not answered here: Git decides, and says why.
fn remembered_family(
    common: &Path,
    registry: &[PathBuf],
    repo: &Path,
    worktree: &Path,
) -> Option<WorktreeFamily> {
    let mut held = remembered_families()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let remembered = held.get(common).filter(|r| r.registry == registry)?;
    let anchor = remembered.members.first()?.clone();
    if !remembered.members.iter().any(|path| path == repo)
        || !remembered.members.iter().any(|path| path == worktree)
    {
        return None;
    }
    Some(WorktreeFamily {
        anchor,
        worktree: worktree.to_path_buf(),
        members: remembered.members.clone(),
    })
}

/// Makes the next call in this process ask the disk, as a new process would.
#[cfg(all(test, unix))]
pub(crate) fn forget_in_process(common: &Path) {
    remembered_families()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(
            common.to_path_buf(),
            Remembered {
                registry: Vec::new(),
                members: Vec::new(),
            },
        );
}

/// Remembers families on disk, under test, in a directory on this thread.
#[cfg(all(test, unix))]
pub(crate) use super::worktree_family_disk::test_dir as family_disk_dir;

fn remember_family(common: PathBuf, registry: Vec<PathBuf>, family: &WorktreeFamily) {
    let mut held = remembered_families()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    held.insert(
        common,
        Remembered {
            registry,
            members: family.members.clone(),
        },
    );
}

/// Remembers a worktree family from an already-completed non-bare listing (such
/// as `list_worktrees_lite` or a running app's `AppFacets` answer) when
/// repository trust, the common directory and filesystem metadata independently
/// confirm every member. Costs zero `git` children and silently no-ops whenever
/// metadata cannot prove the set whole, leaving [`resolve_worktree_family`] to
/// ask Git.
pub(crate) fn remember_verified_member_paths(repo_path: &str, member_paths: &[&str]) {
    let Ok(pair) = admit_worktree_pair(repo_path, repo_path) else {
        return;
    };
    let Some(registered) = pair.registered_checkouts() else {
        return;
    };
    let Some(anchor) = registered.first().cloned() else {
        return;
    };
    let mut registry = registered;
    registry.sort();
    registry.dedup();
    if !registry.contains(&pair.repo) {
        return;
    }

    let mut canonical_members = Vec::with_capacity(member_paths.len());
    for member in member_paths {
        match std::fs::canonicalize(member) {
            Ok(canonical) => canonical_members.push(canonical),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return,
        }
    }
    let mut as_set = canonical_members.clone();
    as_set.sort();
    as_set.dedup();
    if as_set != registry {
        return;
    }

    let mut members = Vec::with_capacity(canonical_members.len().max(1));
    members.push(anchor.clone());
    for member in canonical_members {
        if member != anchor && !members.contains(&member) {
            members.push(member);
        }
    }

    let family = WorktreeFamily {
        anchor,
        worktree: pair.worktree,
        members,
    };
    super::worktree_family_disk::store(&pair.common, &registry, &family.members);
    remember_family(pair.common, registry, &family);
}

/// Largest repository `config` [`AdmittedPair::metadata_checkouts`] reads.
const MAX_CONFIG_SCAN: u64 = 64 * 1024;

/// Whether the common directory's `config` (or its `config.worktree`) may set
/// `core.worktree`: a line whose key is exactly `worktree`, or any `include`
/// section, which can pull that key in from a file not read here. `None` when
/// a file could not be read whole, which the caller treats as "yes".
///
/// Keys only, so `extensions.worktreeConfig` — common, and harmless here —
/// does not count.
fn config_mentions_worktree(common: &Path) -> Option<bool> {
    use std::io::Read;
    for name in ["config", "config.worktree"] {
        let file = match std::fs::File::open(common.join(name)) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        };
        let mut raw = Vec::new();
        file.take(MAX_CONFIG_SCAN + 1).read_to_end(&mut raw).ok()?;
        if raw.len() as u64 > MAX_CONFIG_SCAN {
            return None;
        }
        for line in String::from_utf8_lossy(&raw).lines() {
            let line = line.trim_start().to_ascii_lowercase();
            if line.starts_with('[') {
                if line.contains("include") {
                    return Some(true);
                }
                continue;
            }
            let key = line
                .split(|c: char| c == '=' || c.is_whitespace())
                .next()
                .unwrap_or_default();
            if key == "worktree" {
                return Some(true);
            }
        }
    }
    Some(false)
}

/// One registry entry's `gitdir` pointer: `Ok(None)` when the entry has none,
/// `Err(())` when it exists and could not be read whole.
fn read_registry_pointer(path: &Path) -> Result<Option<PathBuf>, ()> {
    use std::io::Read;
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    let mut raw = String::new();
    file.take(MAX_GITDIR_POINTER + 1)
        .read_to_string(&mut raw)
        .map_err(|_| ())?;
    if raw.len() as u64 > MAX_GITDIR_POINTER {
        return Err(());
    }
    let pointer = raw.trim_end_matches(['\n', '\r']);
    if pointer.is_empty() || pointer.contains('\0') {
        return Err(());
    }
    Ok(Some(PathBuf::from(pointer)))
}

/// Reads the checked-out local branch name (`refs/heads/<branch>`) of `checkout`
/// directly from its private `HEAD` file without spawning `git`. Returns `None`
/// for detached `HEAD`, unborn/corrupt `HEAD`, or unreadable metadata.
pub(crate) fn head_branch_from_metadata(checkout: &Path) -> Option<String> {
    let (private, _) = crate::repository_trust::git_directories(checkout).ok()?;
    let head = crate::repository_trust::bounded_text(&private.join("HEAD"), 512).ok()?;
    let branch = head.trim().strip_prefix("ref: refs/heads/")?.trim();
    if branch.is_empty() || branch.contains('\0') {
        return None;
    }
    Some(branch.to_string())
}

/// How many worktrees get a dirty-file scan when listing by default
/// (configurable via `fleet_limits.max_dirty_scans`). Matches the
/// snapshot/collision scan ceilings so 50- and 100-branch fleets scan
/// completely while keeping pathological repos bounded.
pub(crate) const MAX_DIRTY_SCANS: usize = 128;

/// Worktrees one listing scans at a time. A full scan is one to three git
/// children (status; a diff when status found changes; a `rev-list` when the
/// batched divergence could not be read); an unbounded parallel walk put all 32 scans' children in the
/// spawn gate's queue at once, ahead of everything else the app was asking.
const DIRTY_SCAN_FAN_OUT: usize = 4;

use crate::engine::cow_clone::clone_ignored_caches;
use crate::engine::portless::{detect_worktree_routes, PortlessSnapshot, WorktreeRouteInfo};
use crate::engine::worktree_hooks::{lists_hook, run_repo_hooks};

/// Diff stats for uncommitted changes in a worktree (`HEAD±`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorktreeDiffStat {
    pub files_changed: usize,
    pub insertions: usize,
    pub deletions: usize,
}

/// Divergence stats between a worktree branch and the repository's default branch (`base↕`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorktreeDivergence {
    pub ahead: usize,
    pub behind: usize,
}

/// One entry of `git worktree list`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeInfo {
    /// Absolute path of the worktree directory.
    pub path: String,
    /// Directory name, for display where the full path does not fit.
    pub name: String,
    pub head: String,
    /// Short branch name, `None` when detached or bare.
    pub branch: Option<String>,
    pub is_bare: bool,
    pub is_detached: bool,
    /// True for the repository's primary worktree (listed first by git).
    pub is_main: bool,
    pub is_locked: bool,
    /// Why it is locked, when whoever locked it said: their words, on one line,
    /// bounded and without hidden characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock_reason: Option<String>,
    pub is_prunable: bool,
    /// Why git would prune it, in git's words, bounded the same way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prunable_reason: Option<String>,
    /// Working-tree change count from `git status`; `None` when not
    /// scanned — `scan_note` says why.
    pub dirty_files: Option<usize>,
    /// Uncommitted line insertions/deletions diff stats.
    #[serde(default)]
    pub diff_stat: Option<WorktreeDiffStat>,
    /// Ahead/behind divergence against default branch.
    #[serde(default)]
    pub main_divergence: Option<WorktreeDivergence>,
    /// Active portless or dev server routes for this worktree.
    #[serde(default)]
    pub active_routes: Vec<WorktreeRouteInfo>,
    /// Why this entry's measurements are absent or partial: a bare entry,
    /// one past the scan cap, a missing directory, or a read that failed or
    /// was deferred under load. `None` when every measurement was taken, so
    /// an absent count never reads the same as a clean one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scan_note: Option<String>,
    /// The paths the same `git status` read that produced `dirty_files`
    /// returned, so a caller that wants both does not read twice. Never
    /// crosses IPC: it is a hand-off between Rust callers, not part of the
    /// listing's contract.
    #[serde(skip)]
    pub status_read: StatusRead,
}

/// What reading one worktree's status produced, beside its count.
///
/// Four states, because they mean four different things to a collision
/// scan: a worktree that was never read must be read (or reported unread), one
/// whose read failed must be reported failed and not asked again inside the
/// same pass, one that was read is not asked at all, and one whose directory
/// is gone has nothing to read and nothing to contend with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum StatusRead {
    /// No status read of this worktree is attached to the listing.
    #[default]
    NotRead,
    /// Repo-relative changed paths, cut at [`MAX_CHANGED_PATHS`] with
    /// `truncated` saying so.
    Read { paths: Vec<String>, truncated: bool },
    /// The read ran and failed, or was refused; the reason is the scan note.
    Failed(CommandError),
    /// The listing names a directory that does not exist and the worktree is
    /// not locked (a registered worktree whose checkout was deleted, which
    /// `git worktree prune` would remove). It has no files, so it is neither a
    /// read nor a failed read: a scan reports it by path and it does not make
    /// the answer partial. A locked worktree with no directory is `Failed`:
    /// the lock says it may live on a volume that is not mounted.
    Missing,
}

/// One point in time past which a scan stops starting work and stops waiting
/// on what it started. Handed down through every stage of a pass, so each
/// stage asks the same clock rather than being given its own slice of it.
#[derive(Clone, Copy, Debug)]
pub struct ScanDeadline {
    /// When the pass the deadline belongs to began: the moment its caller
    /// asked, which is what a status read shared inside the pass is measured
    /// against ([`status_cell`]).
    start: Instant,
    end: Instant,
}

impl ScanDeadline {
    /// The deadline `budget` after `start`.
    pub fn after(start: Instant, budget: Duration) -> Self {
        Self {
            start,
            end: start.checked_add(budget).unwrap_or(start),
        }
    }

    pub fn expired(&self) -> bool {
        Instant::now() >= self.end
    }

    pub fn remaining(&self) -> Duration {
        self.end.saturating_duration_since(Instant::now())
    }

    /// When the pass began.
    pub fn started(&self) -> Instant {
        self.start
    }
}

/// The least a git read already begun is given once the deadline has nearly
/// passed. Cutting a status that is a few milliseconds from finishing would
/// report a reachable worktree as unreadable; this is the most a pass
/// overruns its deadline by, apart from the process-exit grace.
pub(super) const STATUS_GRACE: Duration = Duration::from_millis(500);

/// One parsed block of `worktree list --porcelain -z`, before dirty counting.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ParsedWorktree {
    pub(crate) path: String,
    pub(crate) head: String,
    pub(crate) branch: Option<String>,
    pub(crate) is_bare: bool,
    pub(crate) is_detached: bool,
    pub(crate) is_locked: bool,
    pub(crate) lock_reason: Option<String>,
    pub(crate) is_prunable: bool,
    pub(crate) prunable_reason: Option<String>,
}

/// Git's reason for the one prunable state the in-process reader reports; it
/// leaves the others to git.
const PRUNABLE_GITDIR_GONE: &str = "gitdir file points to non-existent location";

/// The most of a worktree's `locked` file that is read for its reason.
const MAX_LOCK_REASON_BYTES: u64 = 4096;

/// A lock or prune reason as it may be shown. A lock's is free text from
/// whoever locked the worktree.
fn shown_reason(raw: &str) -> Option<String> {
    Some(crate::alerts::text::sanitize(raw)).filter(|reason| !reason.is_empty())
}

/// The reason in a worktree's `locked` file, `None` when it is empty or cannot
/// be read.
fn read_lock_reason(locked: &Path) -> Option<String> {
    use std::io::Read;
    // Opening a pipe would wait for a writer.
    if !locked.metadata().ok()?.is_file() {
        return None;
    }
    let mut raw = Vec::new();
    std::fs::File::open(locked)
        .ok()?
        .take(MAX_LOCK_REASON_BYTES)
        .read_to_end(&mut raw)
        .ok()?;
    shown_reason(&String::from_utf8_lossy(&raw))
}

/// Every worktree of `repo`, read in-process from `gix_pool` and
/// `<common_dir>/worktrees/<name>` admin files, falling back to
/// `git worktree list --porcelain -z` when `gix` cannot open the repository
/// (e.g. reftables) or an admin file cannot be resolved safely.
///
/// The one reader of the worktree list: the listing, the checked-out-branch
/// guards, the branch-cleanup plan and the agent-worktree reuse check all ask
/// here. Without `-z` a path containing a newline split into two fields (the
/// second read as an unknown line, or as a bogus entry), and a trailing space
/// was trimmed into a different directory.
pub(crate) fn read_worktree_entries(repo: &Path) -> Result<Vec<ParsedWorktree>, CommandError> {
    if let Some(entries) = read_worktree_entries_in_process(repo)? {
        #[cfg(test)]
        read_log::record(read_log::Kind::Listing, repo, read_log::Route::InProcess);
        return Ok(entries);
    }
    #[cfg(test)]
    read_log::record(read_log::Kind::Listing, repo, read_log::Route::Git);
    read_worktree_entries_cli(repo)
}

/// How often a directory was read, whichever route the reader took: the
/// in-process one leaves nothing in the process spawn log.
#[cfg(test)]
pub(crate) mod read_log {
    use crate::engine::process::{current_admission, Admission};
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, PoisonError};

    #[derive(Clone, Copy, PartialEq, Eq, Hash)]
    pub(crate) enum Kind {
        /// A repository's worktree list ([`super::read_worktree_entries`]).
        Listing,
        /// A worktree's line counts ([`super::measure_diff_stat`]).
        DiffStat,
        /// The graph's ref labels (`gix_refs::list_ref_decorations_payload`).
        /// Only the in-process route is recorded: a fallback is a
        /// `for-each-ref` child in the spawn log.
        RefDecorations,
        /// The branch list with its ahead/behind counts
        /// (`gix_refs::list_branches_payload`). Only the in-process route is
        /// recorded: a fallback is a `for-each-ref` child in the spawn log.
        BranchListing,
        /// One tip counted against a base (`gix_pool::ahead_behind_revs`).
        /// Only the in-process route is recorded: a fallback is a `rev-list`
        /// child in the spawn log.
        AheadBehind,
    }

    /// Who answered a read.
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Route {
        InProcess,
        /// A git child, which the process spawn log holds too.
        Git,
    }

    type Reads = HashMap<(Kind, PathBuf), Vec<(Route, Admission)>>;
    static READS: Mutex<Option<Reads>> = Mutex::new(None);

    fn key(dir: &Path) -> PathBuf {
        crate::engine::process::canonicalize_plain(dir).unwrap_or_else(|_| dir.to_path_buf())
    }

    pub(crate) fn record(kind: Kind, dir: &Path, route: Route) {
        let mut reads = READS.lock().unwrap_or_else(PoisonError::into_inner);
        reads
            .get_or_insert_default()
            .entry((kind, key(dir)))
            .or_default()
            .push((route, current_admission()));
    }

    fn recorded(kind: Kind, dir: &Path) -> Vec<(Route, Admission)> {
        let reads = READS.lock().unwrap_or_else(PoisonError::into_inner);
        reads
            .as_ref()
            .and_then(|reads| reads.get(&(kind, key(dir))))
            .cloned()
            .unwrap_or_default()
    }

    /// Reads by either route.
    pub(crate) fn reads_of(kind: Kind, dir: &Path) -> usize {
        recorded(kind, dir).len()
    }

    /// The class each in-process read ran in: the reads the spawn log cannot
    /// show, so a count of git children plus these counts every read once.
    pub(crate) fn in_process(kind: Kind, dir: &Path) -> Vec<Admission> {
        recorded(kind, dir)
            .into_iter()
            .filter(|(route, _)| *route == Route::InProcess)
            .map(|(_, class)| class)
            .collect()
    }
}

fn read_worktree_entries_cli(repo: &Path) -> Result<Vec<ParsedWorktree>, CommandError> {
    let run =
        crate::engine::git_cli::git_captured(repo, &["worktree", "list", "--porcelain", "-z"])
            .and_then(|run| run.require_complete("Worktree listing"))?;
    if !run.success {
        return Err(format!(
            "Could not list this repository's worktrees: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into());
    }
    Ok(parse_worktree_porcelain_z(&String::from_utf8_lossy(
        &run.stdout,
    )))
}

fn read_worktree_entries_in_process(
    repo: &Path,
) -> Result<Option<Vec<ParsedWorktree>>, CommandError> {
    #[cfg(test)]
    if crate::engine::process::forced_failure_matches_arg("worktree") {
        return Ok(None);
    }
    let Some(gix_repo) = crate::engine::gix_pool::open_repo(repo, "gix worktree list")? else {
        return Ok(None);
    };

    let config = gix_repo.config_snapshot();
    // Non-standard layouts (core.worktree or per-worktree config overrides)
    // defer to git_cli so every edge case matches Git's own config resolution.
    if config.string("core.worktree").is_some() {
        return Ok(None);
    }
    let is_linked_open = gix_repo.git_dir() != gix_repo.common_dir();
    if is_linked_open && config.boolean("extensions.worktreeconfig").unwrap_or(false) {
        return Ok(None);
    }

    let common_dir = crate::engine::process::canonicalize_plain(gix_repo.common_dir())
        .unwrap_or_else(|_| gix_repo.common_dir().to_path_buf());
    let main_is_bare = if !is_linked_open {
        gix_repo.workdir().is_none()
    } else {
        config.boolean("core.bare").unwrap_or(false)
    };

    let mut out = Vec::new();
    if main_is_bare {
        out.push(ParsedWorktree {
            path: plain_path_text(&common_dir.to_string_lossy()),
            is_bare: true,
            ..ParsedWorktree::default()
        });
    } else {
        if common_dir.file_name() != Some(std::ffi::OsStr::new(".git")) {
            return Ok(None);
        }
        let Some(main_parent) = common_dir.parent() else {
            return Ok(None);
        };
        let main_path = crate::engine::process::canonicalize_plain(main_parent)
            .unwrap_or_else(|_| main_parent.to_path_buf());
        let Some((head, branch, is_detached)) =
            parse_worktree_head_in_process(&gix_repo, &common_dir.join("HEAD"))
        else {
            return Ok(None);
        };
        out.push(ParsedWorktree {
            path: plain_path_text(&main_path.to_string_lossy()),
            head,
            branch,
            is_bare: false,
            is_detached,
            ..ParsedWorktree::default()
        });
    }

    let worktrees_dir = common_dir.join("worktrees");
    let entries = match std::fs::read_dir(&worktrees_dir) {
        Ok(rd) => rd,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Some(out)),
        Err(_) => return Ok(None),
    };

    let mut admin_dirs: Vec<(std::ffi::OsString, PathBuf)> = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            return Ok(None);
        };
        let path = entry.path();
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        admin_dirs.push((entry.file_name(), path));
    }
    admin_dirs.sort_by(|a, b| a.0.cmp(&b.0));

    for (_name, admin_dir) in admin_dirs {
        let Ok(gitdir_bytes) = std::fs::read(admin_dir.join("gitdir")) else {
            return Ok(None);
        };
        let Some(gitdir_raw) = strip_single_line_ending(&gitdir_bytes)
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
        else {
            return Ok(None);
        };
        if gitdir_raw.is_empty() {
            return Ok(None);
        }

        let raw_path = Path::new(gitdir_raw);
        let resolved_gitdir = if raw_path.is_absolute() {
            normalize_lexical_path(raw_path)
        } else {
            normalize_lexical_path(&admin_dir.join(raw_path))
        };
        if resolved_gitdir.file_name() != Some(std::ffi::OsStr::new(".git")) {
            return Ok(None);
        }
        let Some(wt_parent) = resolved_gitdir.parent() else {
            return Ok(None);
        };
        if wt_parent.as_os_str().is_empty() {
            return Ok(None);
        }

        let locked = admin_dir.join("locked");
        let is_locked = locked.symlink_metadata().is_ok();
        let gitdir_exists = resolved_gitdir.exists();
        let is_prunable = !is_locked && !gitdir_exists;

        let wt_path = if wt_parent.exists() {
            crate::engine::process::canonicalize_plain(wt_parent)
                .unwrap_or_else(|_| wt_parent.to_path_buf())
        } else {
            wt_parent.to_path_buf()
        };

        let Some((head, branch, is_detached)) =
            parse_worktree_head_in_process(&gix_repo, &admin_dir.join("HEAD"))
        else {
            return Ok(None);
        };

        out.push(ParsedWorktree {
            path: plain_path_text(&wt_path.to_string_lossy()),
            head,
            branch,
            is_bare: false,
            is_detached,
            is_locked,
            lock_reason: is_locked.then(|| read_lock_reason(&locked)).flatten(),
            is_prunable,
            prunable_reason: is_prunable.then(|| PRUNABLE_GITDIR_GONE.to_string()),
        });
    }

    Ok(Some(out))
}

fn strip_single_line_ending(bytes: &[u8]) -> Option<&[u8]> {
    let bytes = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
    if bytes.is_empty() {
        None
    } else {
        Some(bytes)
    }
}

fn normalize_lexical_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn parse_worktree_head_in_process(
    gix_repo: &gix::Repository,
    head_path: &Path,
) -> Option<(String, Option<String>, bool)> {
    let raw = std::fs::read_to_string(head_path).ok()?;
    let trimmed = raw.trim_end_matches(['\r', '\n']);
    if let Some(rest) = trimmed.strip_prefix("ref:") {
        let ref_name = rest.trim_start_matches([' ', '\t']);
        if ref_name.is_empty() {
            return None;
        }
        let head_oid = match gix_repo.try_find_reference(ref_name) {
            Ok(Some(mut reference)) => reference.peel_to_id().ok()?.to_hex().to_string(),
            Ok(None) if ref_name.starts_with("refs/heads/") => {
                gix::ObjectId::null(gix_repo.object_hash())
                    .to_hex()
                    .to_string()
            }
            _ => return None,
        };
        let branch = ref_name
            .strip_prefix("refs/heads/")
            .unwrap_or(ref_name)
            .to_string();
        Some((head_oid, Some(branch), false))
    } else if is_full_oid(trimmed) {
        Some((trimmed.to_string(), None, true))
    } else {
        None
    }
}

/// Parses `git worktree list --porcelain -z` output.
///
/// Fields are NUL-terminated and a block ends with an empty field:
/// `worktree <path>`, `HEAD <oid>`, one of `branch <ref>` / `detached`,
/// optionally `bare`, `locked [reason]`, `prunable [reason]`. Unknown fields
/// are skipped rather than rejected so a newer git can add some without
/// breaking this parser. Values are taken verbatim: a path may end in a space.
fn parse_worktree_porcelain_z(raw: &str) -> Vec<ParsedWorktree> {
    let mut out: Vec<ParsedWorktree> = Vec::new();
    let mut current: Option<ParsedWorktree> = None;
    let flush = |current: &mut Option<ParsedWorktree>, out: &mut Vec<ParsedWorktree>| {
        if let Some(entry) = current.take() {
            if !entry.path.is_empty() {
                out.push(entry);
            }
        }
    };

    for field in raw.split('\0') {
        if field.is_empty() {
            flush(&mut current, &mut out);
            continue;
        }
        // A field with no payload ("detached", "bare", a bare "locked") has
        // no space to split at.
        let (key, value) = field.split_once(' ').unwrap_or((field, ""));
        if key == "worktree" {
            flush(&mut current, &mut out);
            current = Some(ParsedWorktree {
                path: value.to_string(),
                ..ParsedWorktree::default()
            });
            continue;
        }
        let Some(entry) = current.as_mut() else {
            continue;
        };
        match key {
            "HEAD" => entry.head = value.to_string(),
            "branch" => entry.branch = Some(value.trim_prefix("refs/heads/").to_string()),
            "detached" => entry.is_detached = true,
            "bare" => entry.is_bare = true,
            "locked" => {
                entry.is_locked = true;
                entry.lock_reason = shown_reason(value);
            }
            "prunable" => {
                entry.is_prunable = true;
                entry.prunable_reason = shown_reason(value);
            }
            _ => {}
        }
    }
    flush(&mut current, &mut out);
    out
}

/// Says where `branch` is checked out, when a new worktree cannot have it for
/// that. Only the words are at stake: git refuses the same add itself, so a
/// list that cannot be read is no reason to stop here.
fn refuse_branch_in_use(repo: &Path, branch: &str) -> Result<(), CommandError> {
    let entries = read_worktree_entries(repo).unwrap_or_default();
    let Some((idx, holder)) = entries
        .iter()
        .enumerate()
        .find(|(_, entry)| entry.branch.as_deref() == Some(branch))
    else {
        return Ok(());
    };
    let path = &holder.path;
    Err(CommandError::plain(if idx == 0 {
        format!("Branch {branch} is already checked out in the main checkout, {path}. A branch can be checked out in one worktree at a time.")
    } else if holder.is_prunable {
        format!("Branch {branch} still belongs to the worktree at {path}, whose folder is gone. Prune stale worktrees, then try again.")
    } else {
        format!("Branch {branch} is already checked out in the worktree at {path}. A branch can be checked out in one worktree at a time.")
    }))
}

/// Counts entries in `git status --porcelain -z` output.
///
/// Rename/copy records carry two NUL-separated fields (new path, then origin);
/// both belong to one entry.
fn count_status_entries(bytes: &[u8]) -> usize {
    let mut count = 0usize;
    let mut i = 0usize;
    while i + 3 <= bytes.len() {
        let x = bytes[i] as char;
        let y = bytes[i + 1] as char;
        i += 3; // XY plus separator
        let end = match bytes[i..].iter().position(|&b| b == 0) {
            Some(n) => i + n,
            None => break,
        };
        i = end + 1;
        count += 1;
        if x == 'R' || x == 'C' || y == 'R' || y == 'C' {
            // Skip the paired original-path record.
            match bytes[i..].iter().position(|&b| b == 0) {
                Some(n) => i += n + 1,
                None => break,
            }
        }
    }
    count
}

fn display_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.to_string())
}

/// The directory name an agent nests its sessions under.
const WORKTREES_SEGMENT: &str = "worktrees";

/// A matched agent layout: the tool, and the session directory under it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentLayout {
    /// The hidden directory's name, without the leading dot. Never empty.
    pub kind: String,
    /// The session directory under `worktrees`, or empty when the path stops
    /// at the container itself. Empty means "this path names no session",
    /// never a session whose name could not be read.
    pub slug: String,
}

/// The agent's name when `segment` is the hidden directory one nests
/// worktrees under, else `None`.
///
/// Rejected, in order:
///
/// * anything not starting with a dot — an ordinary directory;
/// * a bare `.`, and anything starting with `..` — those are traversal, not
///   directory names, and no agent is called `.foo`. Without this,
///   `/repo/../worktrees/x` reported an agent of kind `.`;
/// * `git` in any case. On the case-insensitive volumes macOS and Windows
///   ship by default, `.GIT/worktrees` IS git's own metadata store; an
///   earlier case-sensitive comparison let `/repo/.GIT/worktrees` through as
///   an agent of kind `GIT`.
fn agent_directory_name(segment: &str) -> Option<&str> {
    let name = segment.strip_prefix('.')?;
    if name.is_empty() || name.starts_with('.') || name.eq_ignore_ascii_case("git") {
        return None;
    }
    Some(name)
}

/// The agent layout this path sits in, or `None` when it is not an agent
/// worktree.
///
/// Coding agents isolate a task under `<repo>/.<agent>/worktrees/<slug>`.
/// Detection is from directory layout, never from a branch name — a human can
/// name a branch `claude/…`. Git's own `.git/worktrees/` metadata is the same
/// shape and is excluded: that path is not a checkout.
///
/// The scan runs left to right over separator-normalised segments, so the
/// outermost layout wins and **the slug is always read from the match that
/// named the kind**. Deriving the two separately is what let an ancestor
/// directory called `worktrees` capture the slug: in
/// `/Users/me/worktrees/app/.claude/worktrees/session-abc` the slug came back
/// as `app`, collapsing every session under such a parent to one label.
///
/// Held with the frontend copy of this rule (`agentLayout` in
/// `src/lib/work/agentWorktree.ts`) to the shared corpus in
/// `src/lib/work/agentWorktree.cases.json`.
pub fn agent_layout(path: &str) -> Option<AgentLayout> {
    if path.is_empty() {
        return None;
    }
    // Splitting on both separators and dropping empties normalises Windows
    // paths and collapses `//` and any trailing slash in one pass.
    let segments: Vec<&str> = path
        .split(['/', '\\'])
        .filter(|segment| !segment.is_empty())
        .collect();
    for i in 0..segments.len().saturating_sub(1) {
        let Some(kind) = agent_directory_name(segments[i]) else {
            continue;
        };
        if segments[i + 1] != WORKTREES_SEGMENT {
            continue;
        }
        return Some(AgentLayout {
            kind: kind.to_string(),
            slug: segments.get(i + 2).copied().unwrap_or_default().to_string(),
        });
    }
    None
}

/// The agent that created this worktree (`claude`, `cursor`, `codex`, `grok`, `agy`, …).
///
/// `None` when the path is not an agent worktree. See [`agent_layout`].
pub fn agent_kind(path: &str) -> Option<String> {
    agent_layout(path).map(|layout| layout.kind)
}

/// The session slug when `path` is an agent worktree.
///
/// Claude Code appends a short hash so concurrent sessions on the same task
/// stay distinct. The whole segment is returned rather than a prettified
/// prefix — trimming it would merge two sessions in the reader's eye.
///
/// `None` covers both "not an agent worktree" and "the path names the
/// container rather than a session"; every caller renders the two the same
/// way, as no session name to show.
pub fn agent_session_slug(path: &str) -> Option<String> {
    agent_layout(path)
        .map(|layout| layout.slug)
        .filter(|slug| !slug.is_empty())
}

/// The agent kind GitPulse's own task worktrees carry: the hidden directory
/// `workbench::agent_worktree` places them under, without its dot.
///
/// The layout rule accepts any hidden directory, so `.gitpulse/worktrees/<slug>`
/// was reported as kind `gitpulse` only because nothing excluded it. Naming it
/// here makes it a decision: the provisioner builds its path from this
/// constant, and [`is_gitpulse_lane`] is how a reader recognises the result.
pub const GITPULSE_LANE_KIND: &str = "gitpulse";

/// Whether an agent kind names a worktree GitPulse provisioned for a task,
/// rather than one an external agent made for itself.
///
/// Case-insensitive: on the case-insensitive volumes macOS and Windows ship by
/// default, `.GitPulse/worktrees` is the same directory. Held to the shared
/// corpus with `isGitPulseLane` in `src/lib/work/agentWorktree.ts`.
pub fn is_gitpulse_lane(kind: &str) -> bool {
    kind.eq_ignore_ascii_case(GITPULSE_LANE_KIND)
}

/// GitPulse's task-worktree container relative to the main checkout, in the
/// `/`-separated form an `info/exclude` pattern takes. Always
/// `.<GITPULSE_LANE_KIND>/<WORKTREES_SEGMENT>`; a test holds the two together.
pub const GITPULSE_LANE_DIR: &str = ".gitpulse/worktrees";

/// The task-worktree container under a main checkout, built from the same
/// segments the layout rule reads, so the place GitPulse creates them and the
/// rule that recognises them cannot drift.
pub fn gitpulse_lane_container(main_checkout: &Path) -> PathBuf {
    main_checkout
        .join(format!(".{GITPULSE_LANE_KIND}"))
        .join(WORKTREES_SEGMENT)
}

pub const LANE_EXCLUDE_MARKER: &str =
    "# GitPulse: task agent worktrees (machine-generated, never committed)";

/// Placement layout for newly created worktrees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorktreeLayout {
    /// `<main_checkout>/.gitpulse/worktrees/<slug>` (default).
    #[default]
    Lane,
    /// `<main_checkout_parent>/<repo>.<slug>` (explicit opt-in).
    Sibling,
}

impl WorktreeLayout {
    pub const VALUES: &[&'static str] = &["lane", "sibling"];

    pub fn parse(raw: Option<&str>) -> Result<Self, CommandError> {
        match raw {
            None | Some("lane") => Ok(Self::Lane),
            Some("sibling") => Ok(Self::Sibling),
            Some(other) => Err(CommandError::plain(format!(
                "invalid worktree layout {other:?} (expected \"lane\" or \"sibling\")"
            ))),
        }
    }
}

/// Ensures `.gitpulse/worktrees/` is excluded via `$GIT_COMMON_DIR/info/exclude`
/// anchored at the main checkout so lanes stay out of `git status`.
pub fn ensure_gitpulse_lane_excluded(repo_or_worktree: &Path) -> Result<(), CommandError> {
    let anchor = resolve_main_checkout(repo_or_worktree)?;
    let outcome =
        crate::devmap::init::ensure_dir_excluded(&anchor, GITPULSE_LANE_DIR, LANE_EXCLUDE_MARKER);
    if !outcome.is_clean() {
        return Err(CommandError::plain(format!(
            "Waylode could not keep {GITPULSE_LANE_DIR}/ out of git status: {outcome:?}"
        )));
    }
    Ok(())
}

/// Refuses a hand-made worktree inside GitPulse's task-worktree container.
///
/// GitPulse's own lane creators (`workbench::agent_worktree`,
/// `gitpulse_worktree_create`, and `hooks::worktree`) exclude the container
/// from `git status` before adding and anchor at the main checkout. Hand-supplied
/// target paths (`cmd_add_worktree`, raw `base_target`) remain refused so
/// manual worktrees do not leak into `git add -A` in the main checkout.
/// Read from the path text, so it holds whether or not the target exists yet.
pub fn refuse_gitpulse_lane_target(target_path: &str) -> Result<(), CommandError> {
    match agent_layout(target_path) {
        Some(layout) if is_gitpulse_lane(&layout.kind) => Err(format!(
            "{target_path} is inside {GITPULSE_LANE_DIR}/, where Waylode places the worktrees it creates for task attempts. Start the task from the task board to get one, or choose a path outside {GITPULSE_LANE_DIR}/."
        ).into()),
        _ => Ok(()),
    }
}

/// Ceiling on paths returned by [`changed_paths`]. Collision detection only
/// needs identity; large active checkouts routinely touch several hundred
/// files, while a worktree that dirtied tens of thousands of files must still
/// stay bounded.
pub const MAX_CHANGED_PATHS: usize = 2048;

/// The spawn behind every `git status --porcelain -z` read of a worktree.
/// An unfiltered read is made only by [`status_cell`], which is the one owner
/// of "what status says about this worktree"; the pathspec-limited read
/// ([`changed_paths_only`]) is a different question with a different answer
/// and spawns here directly.
///
/// With a `deadline`, a read that has not started by then does not start, and
/// one in flight is given the time left (at least [`STATUS_GRACE`]) rather
/// than git's 90 s command timeout. Either way the caller gets an error that
/// says why, which is how a worktree it could not read stays "unknown".
///
/// `only` limits the read to some paths (`:(literal)` pathspecs, so `*?[` in a
/// name never widen them; `icase` too when the volume ignores case): the
/// answer to "is this file dirty here" without walking the rest of the tree's
/// changes.
fn spawn_porcelain(
    dir: &Path,
    deadline: Option<&ScanDeadline>,
    only: Option<OnlyPaths<'_>>,
) -> Result<String, CommandError> {
    #[cfg(test)]
    {
        status_probes::fire(dir);
        // Stands in for a hung git ending at its own time limit.
        if only.is_none() && status_probes::forced_timeout(dir) {
            return Err("git status timed out after 0.3s".to_string().into());
        }
    }
    if only.is_none() {
        if crate::engine::process::read_cancel::current()
            .as_ref()
            .is_some_and(crate::engine::process::read_cancel::ReadCancel::is_cancelled)
        {
            return Err(crate::engine::process::read_cancel::cancelled());
        }
        if deadline.is_some_and(ScanDeadline::expired) {
            return Err(DEADLINE_PASSED.to_string().into());
        }
        crate::engine::process::check_in_process_admission("git status")?;
        match crate::engine::gix_status::porcelain_v1_z(dir, deadline)? {
            crate::engine::gix_status::GixStatus::Porcelain(text) => {
                #[cfg(test)]
                status_reads::record(dir, status_reads::StatusBackend::Gix);
                return Ok(text);
            }
            crate::engine::gix_status::GixStatus::Fallback(_) => {
                #[cfg(test)]
                status_reads::record(dir, status_reads::StatusBackend::GitCli);
            }
        }
    }
    let magic = match only {
        Some(only) if only.ignore_case => ":(literal,icase)",
        _ => ":(literal)",
    };
    let specs: Vec<String> = only
        .iter()
        .flat_map(|only| only.paths.iter())
        .map(|path| format!("{magic}{path}"))
        .collect();
    let mut args: Vec<&str> = crate::engine::git_cli::STATUS_ARGV.to_vec();
    if !specs.is_empty() {
        args.push("--");
        args.extend(specs.iter().map(String::as_str));
    }
    match deadline {
        // The unfiltered read is the one an identical caller may share while
        // it is still queued at the spawn gate.
        None if only.is_none() => crate::engine::git_cli::git_text_shared(dir, &args),
        None => git_text(dir, &args),
        Some(deadline) if deadline.expired() => Err(DEADLINE_PASSED.to_string().into()),
        Some(deadline) => git_text_with_timeout(dir, &args, deadline.remaining().max(STATUS_GRACE)),
    }
}

/// The status of `dir` as of some moment no earlier than `not_before`, from
/// the worktree's [`status_cell`]: shared with every other reader of the same
/// worktree in the same admission class, and spawned at most once for all of
/// them.
pub(crate) fn read_status_since(
    dir: &Path,
    deadline: Option<&ScanDeadline>,
    not_before: Instant,
) -> Result<PorcelainRead, CommandError> {
    status_cell::read(dir, deadline, not_before)
}

/// Monotonic count of uncached worktree status scans executed through `status_cell`.
pub fn status_scan_count() -> u64 {
    status_cell::scan_count()
}

pub(crate) use status_cell::PorcelainRead;

/// How long ago `dir`'s status was last read and kept in the cell it is shared
/// through, in the caller's admission class. `None` when no read is kept.
pub(crate) fn status_age(dir: &Path) -> Option<Duration> {
    status_cell::age(dir)
}

/// How long ago the kept status of `dir` was really read, ignoring any watch's
/// word since (which [`status_age`] counts). A read handed out on that word is
/// still memory to a caller that re-reads every positive before believing it.
pub(crate) fn status_read_age(dir: &Path) -> Option<Duration> {
    status_cell::read_age(dir)
}

/// Cells kept at once, across every worktree of every repository.
#[cfg(test)]
pub(crate) const STATUS_CELL_CAP: usize = status_cell::MAX_CELLS;

/// The one owner of "what `git status` says about this worktree".
///
/// Every consumer used to spawn its own: the worktree listing, the insights
/// snapshot (twice for the main checkout), the collision scan and `get_status`
/// each read all of the worktrees, one after another, so a refresh paid for
/// each worktree about twice. They now ask here, and a worktree is read once
/// for all of them.
///
/// The rule that keeps this from handing anyone old news: a read is reused
/// only when it **started** at or after the moment the caller says it is not
/// willing to look further back than (`not_before`). A caller's default is the
/// moment it asked (the start of its pass), so it gets nothing it could not
/// have got by reading itself, and a read already under way when it arrives is
/// never handed to it (that read may not have seen what changed just before
/// the caller asked). A caller that has a longer tolerance, the hook-path
/// collision memo's five seconds, says so.
///
/// - A cell is keyed by canonical worktree path and admission class, as the
///   listing flights are: a background reader never serves a user-facing one,
///   and the other way round.
/// - One read at a time per cell. Callers that arrive while one runs wait on
///   it (bounded by their own deadline) and take its answer if it began late
///   enough for them, otherwise read after it.
/// - A failed read, a refused one and one cut by a deadline are never kept. A
///   failure is handed only to the callers that were waiting on that very
///   read, and a deadline's cut to nobody: it was the leader's clock.
/// - Bounded: [`MAX_CELLS`] cells, a cell keeps one answer, and an answer past
///   [`MAX_KEPT_BYTES`] reaches only the callers waiting on its read.
/// - Trust is checked before the cell is consulted, as at the spawn.
///
/// **Unchanged worktrees.** A caller that consents to it
/// ([`crate::engine::process::read_cancel::with_reuse_unchanged`]: the app's answers to agents'
/// insights and to the edit hook's collision check, never a user's refresh or a
/// read after a write) may be handed a kept read older than its `not_before`
/// when the live watch on the worktree vouches that nothing at all happened
/// since that read began (`watcher::vouch`; every rule is `PollSkip`'s). The
/// epoch is taken before the read starts, so a read an event raced is never
/// vouched for. A vouched read counts as made at the moment it was vouched for
/// (`valid_at`, what [`age`] reports); the watch's age cap still counts from
/// the real read. Callers without consent compare against the real read's
/// start only. Such a scan also asks for a watch on each worktree it read
/// (`watcher::scan_watch`), which only the app process keeps.
mod status_cell {
    use super::{spawn_porcelain, ScanDeadline, DEADLINE_PASSED};
    use crate::engine::process::{
        current_admission, is_timed_out,
        read_cancel::{self, ReadCancel},
        Admission, DEFAULT_TIMEOUT, TIMEOUT_MARKER,
    };
    use crate::ipc_error::CommandError;
    use crate::watcher::vouch::{voucher_for, Voucher};
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError, TryLockError};
    use std::time::{Duration, Instant};

    static STATUS_CELL_SCANS: AtomicU64 = AtomicU64::new(0);

    pub(super) fn scan_count() -> u64 {
        STATUS_CELL_SCANS.load(Ordering::Relaxed)
    }

    pub(super) const MAX_CELLS: usize = 512;
    /// The most one cell keeps. A status of a thousand changed files is a few
    /// tens of kilobytes; a bigger one is read again.
    const MAX_KEPT_BYTES: usize = 256 * 1024;

    /// One status read and when it began.
    #[derive(Clone, Debug)]
    pub(crate) struct PorcelainRead {
        pub(crate) bytes: Arc<str>,
        /// Taken before the child was spawned, so everything the read saw
        /// happened at or after it.
        pub(crate) started: Instant,
        /// This caller's own read made it, rather than another's.
        pub(crate) led: bool,
    }

    struct Fill {
        started: Instant,
        /// The leader ran under a caller's deadline, so a timeout it reports
        /// is that caller's clock; without one it is git's own limit, which
        /// every waiter would hit too.
        deadline_bound: bool,
        result: OnceLock<Result<PorcelainRead, CommandError>>,
        /// The watch and the epoch this read may be kept under, taken before
        /// it started; settled by the leader once the bytes are in.
        vouch: Mutex<Option<(Voucher, u64)>>,
    }

    /// The read a cell keeps.
    struct Held {
        /// `started` is the real read's start.
        read: PorcelainRead,
        /// The latest moment the read is known to be the worktree's status:
        /// its start, or the last time a watch vouched for it since.
        valid_at: Instant,
        /// The watch that may vouch for it, and the epoch it was read under.
        vouch: Option<(Voucher, u64)>,
    }

    impl Held {
        /// The kept read as handed to a caller, stamped at `at`.
        fn served(&self, at: Instant) -> PorcelainRead {
            PorcelainRead {
                bytes: Arc::clone(&self.read.bytes),
                started: at,
                led: false,
            }
        }
    }

    #[derive(Default)]
    struct State {
        held: Option<Held>,
        filling: Option<Arc<Fill>>,
    }

    #[derive(Default)]
    struct Cell {
        state: Mutex<State>,
        done: Condvar,
    }

    #[derive(Clone, PartialEq, Eq, Hash)]
    struct Key {
        dir: PathBuf,
        class: Admission,
    }

    #[derive(Default)]
    struct Table {
        cells: HashMap<Key, (u64, Arc<Cell>)>,
        tick: u64,
    }

    fn table() -> &'static Mutex<Table> {
        static TABLE: OnceLock<Mutex<Table>> = OnceLock::new();
        TABLE.get_or_init(|| Mutex::new(Table::default()))
    }

    fn key_for(dir: &Path) -> Key {
        Key {
            dir: dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf()),
            class: current_admission(),
        }
    }

    fn cell_for(key: &Key) -> Arc<Cell> {
        let mut table = table().lock().unwrap_or_else(PoisonError::into_inner);
        table.tick += 1;
        let tick = table.tick;
        if let Some((touched, cell)) = table.cells.get_mut(key) {
            *touched = tick;
            return Arc::clone(cell);
        }
        if table.cells.len() >= MAX_CELLS {
            evict_one(&mut table.cells);
        }
        let cell = Arc::new(Cell::default());
        table.cells.insert(key.clone(), (tick, Arc::clone(&cell)));
        cell
    }

    /// Drops one cell that is not being read: a worktree that is gone first,
    /// then the one asked about longest ago.
    fn evict_one(cells: &mut HashMap<Key, (u64, Arc<Cell>)>) {
        let idle = |cell: &Arc<Cell>| match cell.state.try_lock() {
            Ok(state) => state.filling.is_none(),
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner().filling.is_none(),
            Err(TryLockError::WouldBlock) => false,
        };
        let victim = cells
            .iter()
            .filter(|(_, (_, cell))| idle(cell))
            .min_by_key(|(key, (touched, _))| (key.dir.exists(), *touched))
            .map(|(key, _)| key.clone());
        if let Some(victim) = victim {
            cells.remove(&victim);
        }
    }

    fn forget(key: &Key) {
        table()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .cells
            .remove(key);
    }

    pub(super) fn age(dir: &Path) -> Option<Duration> {
        let key = key_for(dir);
        let cell = {
            let table = table().lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(&table.cells.get(&key)?.1)
        };
        let state = cell.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.held.as_ref().map(|held| held.valid_at.elapsed())
    }

    pub(super) fn read_age(dir: &Path) -> Option<Duration> {
        let key = key_for(dir);
        let cell = {
            let table = table().lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(&table.cells.get(&key)?.1)
        };
        let state = cell.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.held.as_ref().map(|held| held.read.started.elapsed())
    }

    /// Whether an error is this caller's or somebody's clock running out, or
    /// its asker leaving (a read cancelled for one caller), which no other
    /// caller should inherit.
    fn is_a_cut(error: &CommandError) -> bool {
        error.message() == DEADLINE_PASSED
            || is_timed_out(error.message())
            || crate::engine::process::read_cancel::is_cancelled_error(error)
    }

    /// A read that ran out of git's own time limit, as opposed to a deadline
    /// that was never given the chance to start it.
    fn is_a_hang(error: &CommandError) -> bool {
        error.message() != DEADLINE_PASSED && is_timed_out(error.message())
    }

    pub(super) fn read(
        dir: &Path,
        deadline: Option<&ScanDeadline>,
        not_before: Instant,
    ) -> Result<PorcelainRead, CommandError> {
        // The porcelain status read: one Git process, nothing else.
        crate::repository_trust::require_git_safe(dir)?;
        let key = key_for(dir);
        let cell = cell_for(&key);
        let reuse = read_cancel::reuse_unchanged();
        // Looked up before the cell is locked (it takes the watcher's locks),
        // and its epoch taken now, before any read this caller may lead: an
        // earlier epoch only ever vouches for less.
        let vouch = voucher_for(&key.dir)
            .and_then(|voucher| voucher.cover(Instant::now()).map(|epoch| (voucher, epoch)));
        let outcome = read_in(&cell, dir, deadline, not_before, reuse, vouch);
        if outcome.is_err() && !dir.is_dir() {
            // A worktree that was removed leaves no cell behind.
            forget(&key);
        }
        if reuse && outcome.is_ok() {
            crate::watcher::scan_watch::want(&key.dir);
        }
        outcome
    }

    /// Publishes a fill's outcome and frees the cell, also when the leader
    /// panics, so no caller is left waiting on a read that is not running.
    struct Settle<'a> {
        cell: &'a Cell,
        fill: &'a Arc<Fill>,
        settled: bool,
    }

    impl Settle<'_> {
        fn finish(mut self, outcome: Result<PorcelainRead, CommandError>) {
            self.publish(outcome);
        }

        fn publish(&mut self, outcome: Result<PorcelainRead, CommandError>) {
            self.settled = true;
            let mut state = self
                .cell
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            match &outcome {
                Ok(read) if read.bytes.len() <= MAX_KEPT_BYTES => {
                    let vouch = self
                        .fill
                        .vouch
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .take();
                    // Two reads under one watch at one epoch must agree; bytes
                    // that differ are a change no event announced.
                    if let (Some((voucher, epoch)), Some(previous)) = (&vouch, &state.held) {
                        if let Some((kept_by, kept_epoch)) = &previous.vouch {
                            if voucher.same_watch(kept_by) {
                                voucher.witness(
                                    *kept_epoch,
                                    *epoch,
                                    previous.read.bytes == read.bytes,
                                    Instant::now(),
                                );
                            }
                        }
                    }
                    state.held = Some(Held {
                        read: read.clone(),
                        valid_at: read.started,
                        vouch,
                    });
                }
                // A caller's own clock ran out: nothing was learned about the
                // worktree, so what is kept stands.
                Err(error) if is_a_cut(error) => {}
                // Too big to keep, or failed: what was kept is not trusted
                // past a read that could not be made.
                _ => state.held = None,
            }
            let _ = self.fill.result.set(outcome);
            if state
                .filling
                .as_ref()
                .is_some_and(|running| Arc::ptr_eq(running, self.fill))
            {
                state.filling = None;
            }
            self.cell.done.notify_all();
        }
    }

    impl Drop for Settle<'_> {
        fn drop(&mut self) {
            if !self.settled {
                self.publish(Err("the shared status read ended without a result".into()));
            }
        }
    }

    fn read_in(
        cell: &Cell,
        dir: &Path,
        deadline: Option<&ScanDeadline>,
        not_before: Instant,
        reuse: bool,
        vouch: Option<(Voucher, u64)>,
    ) -> Result<PorcelainRead, CommandError> {
        let cancel = read_cancel::current();
        let wait_started = Instant::now();
        let mut state = cell.state.lock().unwrap_or_else(PoisonError::into_inner);
        let fill = loop {
            if cancel.as_ref().is_some_and(ReadCancel::is_cancelled) {
                return Err(read_cancel::cancelled());
            }
            if let Some(held) = &mut state.held {
                // Only a caller that consented is judged by a vouched moment;
                // every other caller by when the read really began.
                let known_at = if reuse {
                    held.valid_at
                } else {
                    held.read.started
                };
                if known_at >= not_before {
                    return Ok(held.served(known_at));
                }
                if reuse {
                    if let Some((voucher, epoch)) = &held.vouch {
                        let now = Instant::now();
                        if voucher.vouches(*epoch, held.read.started, now) {
                            held.valid_at = now;
                            #[cfg(test)]
                            super::status_reads::record_vouched(dir);
                            return Ok(held.served(now));
                        }
                    }
                }
            }
            let Some(running) = state.filling.clone() else {
                let fill = Arc::new(Fill {
                    started: Instant::now(),
                    deadline_bound: deadline.is_some(),
                    result: OnceLock::new(),
                    vouch: Mutex::new(vouch.clone()),
                });
                state.filling = Some(Arc::clone(&fill));
                break fill;
            };
            while running.result.get().is_none() {
                if cancel.as_ref().is_some_and(ReadCancel::is_cancelled) {
                    return Err(read_cancel::cancelled());
                }
                state = match deadline {
                    None => {
                        let remaining = DEFAULT_TIMEOUT.saturating_sub(wait_started.elapsed());
                        if remaining.is_zero() {
                            return Err(format!(
                                "git status{TIMEOUT_MARKER}{}s",
                                DEFAULT_TIMEOUT.as_secs()
                            )
                            .into());
                        }
                        let slice = if cancel.is_some() {
                            remaining.min(Duration::from_millis(50))
                        } else {
                            remaining
                        };
                        cell.done
                            .wait_timeout(state, slice)
                            .unwrap_or_else(PoisonError::into_inner)
                            .0
                    }
                    Some(deadline) => {
                        if deadline.expired() {
                            return Err(DEADLINE_PASSED.to_string().into());
                        }
                        let remaining = deadline.remaining();
                        let slice = if cancel.is_some() {
                            remaining.min(Duration::from_millis(50))
                        } else {
                            remaining
                        };
                        cell.done
                            .wait_timeout(state, slice)
                            .unwrap_or_else(PoisonError::into_inner)
                            .0
                    }
                };
            }
            // A hung git ends every waiter at the same moment it ends the
            // leader, not one 90 s after another — even when the waiter's
            // `not_before` arrived after the leader started. Only a cut that
            // was a caller's deadline or cancellation is retried.
            if let Some(Err(error)) = running.result.get() {
                if !running.deadline_bound && is_a_hang(error) {
                    return Err(error.clone());
                }
            }
            // Only a read that began late enough for this caller is its
            // answer; otherwise the cell is free for it to read after.
            if running.started >= not_before {
                match running.result.get() {
                    Some(Ok(read)) => return Ok(read.clone()),
                    Some(Err(error)) if !is_a_cut(error) => return Err(error.clone()),
                    _ => {}
                }
            }
        };
        drop(state);

        let settle = Settle {
            cell,
            fill: &fill,
            settled: false,
        };
        STATUS_CELL_SCANS.fetch_add(1, Ordering::Relaxed);
        let outcome = spawn_porcelain(dir, deadline, None).map(|text| PorcelainRead {
            bytes: Arc::from(text),
            started: fill.started,
            led: false,
        });
        // Checked here, outside the cell's lock: a row under a directory the
        // watch leaves out widens the watch, which re-registers its stream.
        if let Ok(read) = &outcome {
            let mut vouch = fill.vouch.lock().unwrap_or_else(PoisonError::into_inner);
            if vouch
                .as_ref()
                .is_some_and(|(voucher, _)| !voucher.may_keep(read.bytes.as_bytes()))
            {
                *vouch = None;
            }
        }
        settle.finish(outcome.clone());
        outcome.map(|read| PorcelainRead { led: true, ..read })
    }

    #[cfg(test)]
    mod cut_tests {
        use super::is_a_cut;

        /// A read stopped because its asker left is that asker's, as a deadline
        /// is: a waiter on the same cell must read for itself, and what the cell
        /// holds is not thrown away for it.
        #[test]
        fn a_cancelled_read_is_a_cut_no_other_caller_inherits() {
            assert!(is_a_cut(&crate::engine::process::read_cancel::cancelled()));
            assert!(!is_a_cut(&"git status failed".to_string().into()));
            // By kind, not words: git's own text that happens to match is no
            // cancellation, and a wrapped cancellation still is one.
            assert!(!is_a_cut(
                &crate::engine::process::read_cancel::CANCELLED_MESSAGE
                    .to_string()
                    .into()
            ));
            assert!(is_a_cut(
                &crate::engine::process::read_cancel::cancelled()
                    .wrap(|e| format!("git status failed: {e}"))
            ));
        }
    }
}

/// The paths a limited status read is about.
#[derive(Clone, Copy)]
struct OnlyPaths<'a> {
    paths: &'a [&'a str],
    /// The worktree's volume treats `a` and `A` as one name.
    ignore_case: bool,
}

/// Whether the volume `repo` lives on ignores case, measured on the volume
/// itself: `.git` is there in every worktree, and under a case-insensitive
/// volume `.GIT` is the same file. Git's own `core.ignorecase` is probed the
/// same way at `init`, but reading it would cost a process per worktree.
fn volume_ignores_case(repo: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (
            std::fs::metadata(repo.join(".git")),
            std::fs::metadata(repo.join(".GIT")),
        ) {
            (Ok(real), Ok(flipped)) => (real.dev(), real.ino()) == (flipped.dev(), flipped.ino()),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        // Windows volumes ignore case unless a directory opted out.
        let _ = repo;
        true
    }
}

/// Proper ancestors of `path` in `repo` that prevent Git from descending to
/// `path`: a nested repository (`.git` entry inside the ancestor) or a
/// non-directory entry (file or symlink where `path` expects a parent
/// directory). Pathspec-limited status of `path` emits nothing for those, so
/// the blocker itself must be queried as well.
fn blocking_ancestors(repo: &Path, path: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut prefix = String::new();
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            break;
        }
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(part);
        let candidate = repo.join(&prefix);
        let is_non_dir = std::fs::symlink_metadata(&candidate).is_ok_and(|meta| !meta.is_dir());
        if is_non_dir || candidate.join(".git").exists() {
            found.push(prefix.clone());
        }
    }
    found
}

/// Folds status entries in `paths` that represent `focus` in `repo` onto
/// `focus` itself so callers matching by exact path see:
/// - case-variant spellings on case-insensitive volumes,
/// - descendant files when the other worktree has an untracked directory at
///   `focus` (e.g. `focus/inner.txt`), and
/// - blocking ancestor entries when the other worktree holds a file, symlink,
///   or nested repository / submodule along `focus`'s parent prefix.
pub(crate) fn fold_status_paths_for_focus(repo: &Path, focus: &str, paths: &mut Vec<String>) {
    let clean_focus = focus.trim_end_matches('/');
    if clean_focus.is_empty() {
        return;
    }
    let ignore_case = volume_ignores_case(repo);
    let eq_seg = |a: &str, b: &str| {
        if ignore_case {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    };
    let has_dir_prefix = |full: &str, dir: &str| {
        !dir.is_empty()
            && full.len() > dir.len()
            && full.as_bytes().get(dir.len()) == Some(&b'/')
            && full.is_char_boundary(dir.len())
            && eq_seg(&full[..dir.len()], dir)
    };
    for entry in paths.iter_mut() {
        let clean_entry = entry.trim_end_matches('/');
        if clean_entry.is_empty() {
            continue;
        }
        if eq_seg(clean_entry, clean_focus)
            || has_dir_prefix(clean_entry, clean_focus)
            || has_dir_prefix(clean_focus, clean_entry)
        {
            *entry = focus.to_string();
        }
    }
    let mut seen = std::collections::HashSet::with_capacity(paths.len());
    paths.retain(|p| seen.insert(p.clone()));
}

/// Why a status that never started did not.
pub(super) const DEADLINE_PASSED: &str =
    "the deadline passed before this worktree's status was read";

/// Test seam: records each unfiltered status read executed by [`spawn_porcelain`]
/// along with its backend (`Gix` vs `GitCli`) and caller [`Admission`], keyed by
/// canonical worktree path.
#[cfg(test)]
pub(crate) mod status_reads {
    use crate::engine::process::{canonicalize_plain, current_admission, Admission};
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, OnceLock, PoisonError};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum StatusBackend {
        Gix,
        GitCli,
    }

    type Entry = (StatusBackend, Admission);

    fn log() -> &'static Mutex<HashMap<PathBuf, Vec<Entry>>> {
        static LOG: OnceLock<Mutex<HashMap<PathBuf, Vec<Entry>>>> = OnceLock::new();
        LOG.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn key(dir: &Path) -> PathBuf {
        canonicalize_plain(dir).unwrap_or_else(|_| dir.to_path_buf())
    }

    pub(super) fn record(dir: &Path, backend: StatusBackend) {
        let mut guard = log().lock().unwrap_or_else(PoisonError::into_inner);
        guard
            .entry(key(dir))
            .or_default()
            .push((backend, current_admission()));
    }

    pub(crate) fn in_dir(dir: &Path) -> Vec<Entry> {
        let guard = log().lock().unwrap_or_else(PoisonError::into_inner);
        guard.get(&key(dir)).cloned().unwrap_or_default()
    }

    fn vouched_log() -> &'static Mutex<HashMap<PathBuf, usize>> {
        static LOG: OnceLock<Mutex<HashMap<PathBuf, usize>>> = OnceLock::new();
        LOG.get_or_init(|| Mutex::new(HashMap::new()))
    }

    /// A kept read of `dir` was handed out on a watch's word, with no read.
    pub(super) fn record_vouched(dir: &Path) {
        *vouched_log()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(key(dir))
            .or_default() += 1;
    }

    /// How many kept reads of `dir` were handed out on a watch's word.
    #[cfg(unix)]
    pub(crate) fn vouched_in(dir: &Path) -> usize {
        vouched_log()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key(dir))
            .copied()
            .unwrap_or(0)
    }
}

/// Test seam: runs a closure just before the status read of chosen worktrees,
/// so a test can make a read slow, or edit a worktree at a known moment,
/// without timing guesses. Keyed by canonical directory, so parallel tests in
/// their own temporary repositories never see each other's probes.
#[cfg(test)]
pub(crate) mod status_probes {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex, PoisonError};

    type Probe = Arc<dyn Fn(&Path) + Send + Sync>;
    static PROBES: Mutex<Vec<(u64, Vec<PathBuf>, Probe)>> = Mutex::new(Vec::new());
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    static FORCED_TIMEOUTS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    /// Whether the unfiltered status read of `dir` is to end as a git timeout.
    pub(super) fn forced_timeout(dir: &Path) -> bool {
        let canonical = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
        FORCED_TIMEOUTS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&canonical)
    }

    /// Runs `body` with every unfiltered status read of `dir` ending as a git
    /// timeout (after any probe has run).
    pub(crate) fn with_forced_timeout<T>(dir: &Path, body: impl FnOnce() -> T) -> T {
        let canonical = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
        struct Remove(PathBuf);
        impl Drop for Remove {
            fn drop(&mut self) {
                let mut forced = FORCED_TIMEOUTS
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if let Some(at) = forced.iter().position(|dir| *dir == self.0) {
                    forced.remove(at);
                }
            }
        }
        FORCED_TIMEOUTS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(canonical.clone());
        let _remove = Remove(canonical);
        body()
    }

    pub(super) fn fire(dir: &Path) {
        let canonical = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
        let hits: Vec<Probe> = PROBES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|(_, dirs, _)| dirs.contains(&canonical))
            .map(|(_, _, probe)| Arc::clone(probe))
            .collect();
        for probe in hits {
            probe(&canonical);
        }
    }

    /// Runs `body` with `probe` called before every status read in `dirs`.
    pub(crate) fn with_probe<T>(
        dirs: &[PathBuf],
        probe: impl Fn(&Path) + Send + Sync + 'static,
        body: impl FnOnce() -> T,
    ) -> T {
        struct Remove(u64);
        impl Drop for Remove {
            fn drop(&mut self) {
                PROBES
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .retain(|(id, _, _)| *id != self.0);
            }
        }
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dirs = dirs
            .iter()
            .map(|d| d.canonicalize().unwrap_or_else(|_| d.clone()))
            .collect();
        PROBES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((id, dirs, Arc::new(probe)));
        let _remove = Remove(id);
        body()
    }
}

/// Repo-relative paths with uncommitted changes in this worktree.
///
/// Porcelain only — no numstat — so collision scans stay cheap enough to run
/// across many worktrees. Past [`MAX_CHANGED_PATHS`] the vector is cut and
/// the caller sees `truncated`.
pub fn changed_paths(worktree_path: &str) -> Result<(Vec<String>, bool), CommandError> {
    changed_paths_within(worktree_path, None)
}

/// [`changed_paths`] that stops waiting on git when `deadline` passes. A read
/// that is cut returns an error saying so, never an empty list.
pub fn changed_paths_within(
    worktree_path: &str,
    deadline: Option<&ScanDeadline>,
) -> Result<(Vec<String>, bool), CommandError> {
    let not_before = deadline.map_or_else(Instant::now, ScanDeadline::started);
    changed_paths_since(worktree_path, deadline, not_before)
        .map(|read| (read.paths, read.truncated))
}

/// The changed paths of one worktree, and how old the read they came from is.
#[derive(Debug, Clone)]
pub struct ChangedPaths {
    pub paths: Vec<String>,
    pub truncated: bool,
    /// How long ago the status read began: zero for one made for this call.
    pub age: Duration,
}

/// [`changed_paths_within`] that accepts a status read of this worktree begun
/// at or after `not_before`, from whoever made it (see [`status_cell`]).
/// `Instant::now()` asks for a read of the caller's own.
pub fn changed_paths_since(
    worktree_path: &str,
    deadline: Option<&ScanDeadline>,
    not_before: Instant,
) -> Result<ChangedPaths, CommandError> {
    let repo = validate_repo_git_safe(worktree_path)?;
    if !repo.is_dir() {
        return Err(format!("worktree path is not a directory: {}", repo.display()).into());
    }
    let read = read_status_since(&repo, deadline, not_before)?;
    let (paths, truncated) = bounded_status_paths(read.bytes.as_bytes());
    Ok(ChangedPaths {
        paths,
        truncated,
        age: if read.led {
            Duration::ZERO
        } else {
            read.started.elapsed()
        },
    })
}

/// [`changed_paths_within`] for one path: the entries of a pathspec-limited
/// status of `worktree_path`. Empty means `path` is clean here; an error means
/// unknown, never clean.
pub fn changed_paths_only(
    worktree_path: &str,
    path: &str,
    deadline: Option<&ScanDeadline>,
) -> Result<(Vec<String>, bool), CommandError> {
    let repo = validate_repo_git_safe(worktree_path)?;
    if !repo.is_dir() {
        return Err(format!("worktree path is not a directory: {}", repo.display()).into());
    }
    let ignore_case = volume_ignores_case(&repo);
    let ancestors = blocking_ancestors(&repo, path);
    let mut asked: Vec<&str> = vec![path];
    asked.extend(ancestors.iter().map(String::as_str));
    let stdout = spawn_porcelain(
        &repo,
        deadline,
        Some(OnlyPaths {
            paths: &asked,
            ignore_case,
        }),
    )?;
    let (mut paths, truncated) = bounded_status_paths(stdout.as_bytes());
    // A row for another case spelling, a descendant under an untracked
    // directory, or an ancestor blocking descent (file, symlink, submodule) is
    // a row for this file: the caller matches rows by the path it asked about.
    fold_status_paths_for_focus(&repo, path, &mut paths);
    Ok((paths, truncated))
}

/// The changed paths of one status read, cut at [`MAX_CHANGED_PATHS`], and
/// whether anything was cut. Stops parsing at the cap, so a worktree that
/// dirtied a hundred thousand files costs 257 strings, not a hundred thousand.
fn bounded_status_paths(bytes: &[u8]) -> (Vec<String>, bool) {
    let mut paths = status_paths_up_to(bytes, MAX_CHANGED_PATHS + 1);
    let truncated = paths.len() > MAX_CHANGED_PATHS;
    if truncated {
        paths.truncate(MAX_CHANGED_PATHS);
    }
    (paths, truncated)
}

/// Paths from `git status --porcelain -z`, including the origin of a rename,
/// until at least `limit` have been read.
fn status_paths_up_to(bytes: &[u8], limit: usize) -> Vec<String> {
    let mut paths = Vec::new();
    let mut i = 0usize;
    while i + 3 <= bytes.len() && paths.len() < limit {
        let x = bytes[i] as char;
        let y = bytes[i + 1] as char;
        i += 3;
        let end = match bytes[i..].iter().position(|&b| b == 0) {
            Some(n) => i + n,
            None => break,
        };
        let path = String::from_utf8_lossy(&bytes[i..end]).into_owned();
        i = end + 1;
        if !path.is_empty() {
            paths.push(path);
        }
        if x == 'R' || x == 'C' || y == 'R' || y == 'C' {
            match bytes[i..].iter().position(|&b| b == 0) {
                Some(n) => {
                    let origin = String::from_utf8_lossy(&bytes[i..i + n]).into_owned();
                    i += n + 1;
                    if !origin.is_empty() {
                        paths.push(origin);
                    }
                }
                None => break,
            }
        }
    }
    paths
}

/// Lists every worktree of the repository without scanning any of them.
///
/// Exactly one `git` spawn, whatever the worktree count. [`list_worktrees`]
/// additionally runs `git status` in up to [`MAX_DIRTY_SCANS`] worktrees,
/// which is right for the Work view of ONE repository and wrong for a sweep
/// over a whole workspace: twenty-four repositories with a dozen agent
/// worktrees each is several hundred subprocesses for a column of counts.
///
/// Every entry comes back with `dirty_files: None`, which already means "not
/// scanned" in this type — so a caller cannot mistake an unscanned worktree
/// for a clean one.
pub fn list_worktrees_lite(repo_path: &str) -> Result<Vec<WorktreeInfo>, CommandError> {
    list_worktrees_scanned(repo_path, ScanDepth::Listing)
}

/// How much of each worktree a listing measures. Every level past
/// [`ScanDepth::Listing`] costs git children per worktree, so a caller asks
/// for what it reads and no more: the collision check reads paths and
/// branches, and used to pay for diff stats, divergence and routes it threw
/// away, on every Work refresh.
/// Ordered shallowest first, so a shared scan takes the deepest ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScanDepth {
    /// One `git worktree list`; every count is `None` ("not scanned").
    Listing,
    /// Adds the dirty-file count (`git status`) for each scanned worktree.
    Dirty,
    /// Adds diff stats (a `git diff` only where status found changes),
    /// divergence from the default branch, and portless routes.
    Full,
}

/// Measures uncommitted line insertions/deletions in a worktree.
pub fn measure_diff_stat(dir: &Path) -> Option<WorktreeDiffStat> {
    let in_process = crate::engine::gix_diff_stat::measure_diff_stat_inprocess(dir);
    #[cfg(test)]
    read_log::record(
        read_log::Kind::DiffStat,
        dir,
        match in_process {
            Ok(crate::engine::gix_diff_stat::GixShortstat::Fallback(_)) => read_log::Route::Git,
            _ => read_log::Route::InProcess,
        },
    );
    match in_process {
        Ok(crate::engine::gix_diff_stat::GixShortstat::Measured(stat)) => return Some(stat),
        Ok(crate::engine::gix_diff_stat::GixShortstat::Unborn) => return None,
        Ok(crate::engine::gix_diff_stat::GixShortstat::Fallback(_)) => {}
        Err(err) => {
            crate::engine::process::note_process_failure(&err);
            return None;
        }
    }
    let stdout = git_text(dir, &["diff", "HEAD", "--shortstat"]).ok()?;
    parse_shortstat(&stdout)
}

pub fn parse_shortstat(text: &str) -> Option<WorktreeDiffStat> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Some(WorktreeDiffStat::default());
    }
    let mut stat = WorktreeDiffStat::default();
    for part in trimmed.split(',') {
        let p = part.trim();
        if p.contains("file") {
            if let Some(num) = p.split_whitespace().next().and_then(|s| s.parse().ok()) {
                stat.files_changed = num;
            }
        } else if p.contains("insertion") {
            if let Some(num) = p.split_whitespace().next().and_then(|s| s.parse().ok()) {
                stat.insertions = num;
            }
        } else if p.contains("deletion") {
            if let Some(num) = p.split_whitespace().next().and_then(|s| s.parse().ok()) {
                stat.deletions = num;
            }
        }
    }
    Some(stat)
}

/// The repository's default base as (short name, commit oid): `None` when no
/// candidate resolves, `Err` when the lookup itself could not be answered.
/// The one owner is [`crate::engine::git_reader::default_base`], the same
/// answer the branch list measures against.
type BaseRead = Result<Option<(String, String)>, CommandError>;

fn read_base(repo: &Path) -> BaseRead {
    crate::engine::git_reader::default_base(repo)
        .checked()
        .map(|resolved| resolved.base)
}

/// Measures commit divergence (ahead/behind count) of `branch` from the
/// repository's default branch, whatever it is named.
pub fn measure_main_divergence(repo: &Path, branch: Option<&str>) -> Option<WorktreeDivergence> {
    let b = branch?;
    let (name, oid) = read_base(repo).ok()??;
    if b == name {
        return Some(WorktreeDivergence::default());
    }
    divergence_from(repo, &oid, b)
}

fn divergence_from(repo: &Path, base_oid: &str, b: &str) -> Option<WorktreeDivergence> {
    let stdout = git_text(
        repo,
        &[
            "rev-list",
            "--left-right",
            "--count",
            &format!("{base_oid}...refs/heads/{b}"),
        ],
    )
    .ok()?;
    let mut parts = stdout.split_whitespace();
    let behind = parts.next()?.parse().ok()?;
    let ahead = parts.next()?.parse().ok()?;
    Some(WorktreeDivergence { ahead, behind })
}

/// What a listing measures divergence against: the default base, and every
/// scanned branch's counts from one `for-each-ref` when that could be read.
struct Base {
    default: BaseRead,
    /// `None` when the batch was not asked or did not answer; each worktree
    /// then measures itself, as it always did.
    batch: Option<HashMap<String, WorktreeDivergence>>,
    /// The machine's portless routes, read and probed once for the listing.
    /// `None` outside a full listing, where a worktree's scan reads its own.
    routes: Option<PortlessSnapshot>,
}

impl Base {
    fn none() -> Self {
        Self {
            default: Ok(None),
            batch: None,
            routes: None,
        }
    }
}

/// Every branch's divergence from the base commit `base_oid` in one
/// `for-each-ref`, where the scan used to run one `rev-list` per worktree. The
/// `ahead-behind` atom needs git 2.42; an older git, or any other failure,
/// answers `None` and each worktree falls back to its own `rev-list`.
///
/// A pattern matches its whole namespace (`refs/heads/x` also selects
/// `refs/heads/x/y`), so a row counts only when its refname is exactly a
/// branch that was asked for.
fn batch_divergence(
    repo: &Path,
    base_oid: &str,
    branches: &[&str],
) -> Option<HashMap<String, WorktreeDivergence>> {
    if branches.is_empty() {
        return Some(HashMap::new());
    }
    let patterns: Vec<String> = branches.iter().map(|b| format!("refs/heads/{b}")).collect();
    let patterns: Vec<&str> = patterns.iter().map(String::as_str).collect();
    if let Ok(crate::engine::gix_refs::GixRead::Value(counts_by_ref)) =
        crate::engine::gix_refs::batch_ahead_behind(repo, base_oid, &patterns, false)
    {
        let mut out = HashMap::with_capacity(counts_by_ref.len());
        for (refname, (ahead, behind)) in counts_by_ref {
            if let Some(branch) = refname.strip_prefix("refs/heads/") {
                if branches.contains(&branch) {
                    out.insert(branch.to_string(), WorktreeDivergence { ahead, behind });
                }
            }
        }
        return Some(out);
    }
    let query = crate::engine::git_reader::RefQuery {
        namespaces: &["refs/heads"],
        command: &["for-each-ref"],
        patterns: &patterns,
        fields: "%(refname)",
    };
    let listing =
        crate::engine::git_reader::list_against(repo, &query, Some(base_oid), false).ok()?;
    let mut out = HashMap::new();
    for row in listing.rows().ok()? {
        let Some(branch) = row.fields[0].strip_prefix("refs/heads/") else {
            continue;
        };
        if !branches.contains(&branch) {
            continue;
        }
        if let Some((ahead, behind)) = row.counts {
            out.insert(branch.to_string(), WorktreeDivergence { ahead, behind });
        }
    }
    Some(out)
}

/// How far one checkout's HEAD commit is from the default base: commits it has
/// that the base lacks (`ahead`) and commits the base has that it lacks
/// (`behind`). Counted from the commit, so a detached HEAD has them too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeadDivergence {
    pub ahead: u32,
    pub behind: u32,
}

/// Most per-HEAD `rev-list` reads (cache misses for detached or fallback
/// commits) one [`measure_head_divergence`] pass makes. Branch-backed worktrees
/// resolve together in one `for-each-ref` call; a detached HEAD past this cap
/// is reported unmeasured, not read.
pub const MAX_HEAD_DIVERGENCE_MISSES: usize = 16;

/// Most `(repository, head, base)` answers remembered. The key is immutable (a
/// commit's ancestry never changes), so an entry is never stale; the bound
/// only keeps a long-lived process from growing with every commit it has seen.
const HEAD_DIVERGENCE_CACHE_CAPACITY: usize = 1024;

/// `(repository, shallow boundary, head, base)`. Ancestry is immutable only
/// while history is whole: a shallow clone's counts stop at its boundary, and
/// deepening it changes them for the same head and base, so the boundary file's
/// state is part of the key.
type DivergenceKey = (PathBuf, String, String, String);

/// The state of `<common dir>/shallow` as a key: empty when absent, otherwise
/// its length and modification time (git rewrites the file whenever the
/// boundary moves). Read without spawning. `None` when the common directory
/// or the file could not be read, in which case nothing is cached or served.
fn shallow_token(repo: &Path) -> Option<(String, bool)> {
    let file = resolve_git_common_dir(repo).ok()?.join("shallow");
    match std::fs::metadata(&file) {
        Ok(meta) => {
            let modified = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |since| since.as_nanos());
            Some((format!("{}:{modified}", meta.len()), true))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some((String::new(), false)),
        Err(_) => None,
    }
}

fn head_divergence_cache() -> &'static Mutex<LruMap<DivergenceKey, HeadDivergence>> {
    static CACHE: OnceLock<Mutex<LruMap<DivergenceKey, HeadDivergence>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(LruMap::new(HEAD_DIVERGENCE_CACHE_CAPACITY)))
}

/// What [`measure_head_divergence`] established.
#[derive(Debug, Default)]
pub struct HeadDivergences {
    /// Divergence by full HEAD oid, for every oid that was measured.
    pub by_head: HashMap<String, HeadDivergence>,
    /// Why anything is missing from `by_head`, always starting `unmeasured:`:
    /// no default base resolved, a read failed, the per-pass cap of
    /// [`MAX_HEAD_DIVERGENCE_MISSES`] was spent, or the deadline passed. `None`
    /// when every asked oid has an entry, so an absent count is never mistaken
    /// for zero.
    pub unread: Option<String>,
    /// The repository is a shallow clone: every count is bounded by the clone
    /// depth and is not the whole history's.
    pub shallow: bool,
}

/// Measures each distinct commit in `heads` against the repository's default
/// base, keyed by oid: a detached worktree has no branch for
/// [`measure_main_divergence`] to name, and worktrees on one commit share one
/// read. The base is the one default-base owner
/// ([`crate::engine::git_reader::default_base`]), the same answer the branch
/// list measures against.
///
/// An answer already known for the immutable `(head, base)` pair costs no
/// process, and a HEAD equal to the base is `(0, 0)` without spawning. When
/// more than one HEAD misses the cache, a single `for-each-ref` resolves every
/// branch-backed HEAD together; remaining detached (or git < 2.42 fallback)
/// misses run `rev-list --left-right --count` through the shared spawn gate, at
/// most [`MAX_HEAD_DIVERGENCE_MISSES`] per pass and each bounded by what the
/// deadline has left. Every HEAD past either limit is unmeasured.
pub fn measure_head_divergence(
    repo: &Path,
    heads: &[&str],
    deadline: &ScanDeadline,
) -> HeadDivergences {
    measure_head_divergence_inner(repo, heads, None, deadline, MAX_HEAD_DIVERGENCE_MISSES)
}

/// [`measure_head_divergence`] scoped to the worktrees' checked-out branches so
/// the batched `for-each-ref` touches only the uncached worktrees' branch refs
/// rather than every branch in the repository (and skips `for-each-ref`
/// completely when every uncached worktree is detached).
pub(crate) fn measure_head_divergence_for_worktrees(
    repo: &Path,
    worktrees: &[(&str, Option<&str>)],
    deadline: &ScanDeadline,
) -> HeadDivergences {
    let heads: Vec<&str> = worktrees.iter().map(|(head, _)| *head).collect();
    measure_head_divergence_inner(
        repo,
        &heads,
        Some(worktrees),
        deadline,
        MAX_HEAD_DIVERGENCE_MISSES,
    )
}

/// [`measure_head_divergence`] with the per-pass miss cap as an argument, so
/// the cold-cache-over-cap case is reachable without seventeen worktrees.
#[cfg(test)]
pub(crate) fn measure_head_divergence_capped(
    repo: &Path,
    heads: &[&str],
    deadline: &ScanDeadline,
    max_misses: usize,
) -> HeadDivergences {
    measure_head_divergence_inner(repo, heads, None, deadline, max_misses)
}

fn measure_head_divergence_inner(
    repo: &Path,
    heads: &[&str],
    worktree_branches: Option<&[(&str, Option<&str>)]>,
    deadline: &ScanDeadline,
    max_misses: usize,
) -> HeadDivergences {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let mut out = HeadDivergences::default();
    let mut distinct: Vec<&str> = Vec::new();
    for head in heads.iter().copied().filter(|h| is_full_oid(h)) {
        if !distinct.contains(&head) {
            distinct.push(head);
        }
    }
    if distinct.is_empty() {
        return out;
    }
    let base_oid = match read_base(repo) {
        Ok(Some((_, oid))) => oid,
        Ok(None) => {
            out.unread =
                Some("unmeasured: the repository has no default base to measure against".into());
            return out;
        }
        Err(reason) => {
            out.unread = Some(format!(
                "unmeasured: the default base could not be read: {reason}",
                reason = reason.message()
            ));
            return out;
        }
    };
    let boundary = shallow_token(repo);
    out.shallow = boundary.as_ref().is_some_and(|(_, shallow)| *shallow);
    let make_key = |head: &str| -> Option<DivergenceKey> {
        boundary.as_ref().map(|(token, _)| {
            (
                repo.to_path_buf(),
                token.clone(),
                head.to_string(),
                base_oid.clone(),
            )
        })
    };
    let cache_insert = |head: &str, counts: HeadDivergence| {
        if let Some(key) = make_key(head) {
            head_divergence_cache()
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(key, counts);
        }
    };

    let mut uncached: Vec<&str> = Vec::new();
    {
        let mut cache = head_divergence_cache()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for &head in &distinct {
            if let Some(known) = make_key(head).and_then(|key| cache.get(&key).copied()) {
                out.by_head.insert(head.to_string(), known);
            } else if head == base_oid && !deadline.expired() {
                let zero = HeadDivergence {
                    ahead: 0,
                    behind: 0,
                };
                if let Some(key) = make_key(head) {
                    cache.insert(key, zero);
                }
                out.by_head.insert(head.to_string(), zero);
            } else {
                uncached.push(head);
            }
        }
    }
    if uncached.is_empty() {
        return out;
    }

    let mut unread = 0usize;
    let mut first_reason: Option<String> = None;

    // When multiple HEADs missed the cache, resolve all branch-backed HEADs in
    // one `for-each-ref` call instead of spawning one `rev-list` per worktree.
    let uncached_branches: Option<Vec<&str>> = worktree_branches.map(|pairs| {
        let uncached_set: std::collections::HashSet<&str> = uncached.iter().copied().collect();
        pairs
            .iter()
            .filter_map(|(head, branch)| {
                if uncached_set.contains(head) {
                    branch.filter(|b| !b.is_empty())
                } else {
                    None
                }
            })
            .collect()
    });
    let should_batch = uncached.len() > 1
        && max_misses > 0
        && !deadline.expired()
        && uncached_branches
            .as_deref()
            .is_none_or(|list| !list.is_empty());
    let mut aborted_reason: Option<String> = None;
    if should_batch {
        match batch_head_divergence(
            repo,
            &base_oid,
            uncached_branches.as_deref().unwrap_or(&[]),
            deadline.remaining().max(STATUS_GRACE),
        ) {
            Ok(batched) => {
                let mut still_uncached = Vec::new();
                for head in uncached {
                    if let Some(&counts) = batched.get(head) {
                        cache_insert(head, counts);
                        out.by_head.insert(head.to_string(), counts);
                    } else {
                        still_uncached.push(head);
                    }
                }
                uncached = still_uncached;
            }
            Err(err)
                if crate::engine::process::is_deferred_under_load(err.message())
                    || crate::engine::process::read_cancel::is_cancelled_error(&err) =>
            {
                aborted_reason = Some(err.into_message());
            }
            Err(_) => {
                // Git < 2.42 lacks `%(ahead-behind:...)` or declined the ref
                // query; fall back to bounded per-HEAD `rev-list`.
            }
        }
    }

    if let Some(reason) = aborted_reason {
        unread = uncached.len();
        first_reason = Some(reason);
    } else if !uncached.is_empty() {
        let to_run = uncached.len().min(max_misses);
        let overflow = uncached.len() - to_run;
        let run_targets = &uncached[..to_run];

        #[cfg(test)]
        let serial = crate::engine::process::forced_failure_active();
        #[cfg(not(test))]
        let serial = false;

        let results: Vec<(&str, Result<HeadDivergence, String>)> = if to_run <= 1 || serial {
            let mut res = Vec::with_capacity(to_run);
            let mut halted: Option<String> = None;
            for &head in run_targets {
                if let Some(ref reason) = halted {
                    res.push((head, Err(reason.clone())));
                    continue;
                }
                if deadline.expired() {
                    res.push((head, Err("the deadline passed".to_string())));
                    continue;
                }
                match left_right_counts(repo, &base_oid, head, deadline.remaining()) {
                    Ok(counts) => res.push((head, Ok(counts))),
                    Err(err) => {
                        let stop = crate::engine::process::is_deferred_under_load(err.message())
                            || crate::engine::process::read_cancel::is_cancelled_error(&err);
                        let msg = err.into_message();
                        if stop {
                            halted = Some(msg.clone());
                        }
                        res.push((head, Err(msg)));
                    }
                }
            }
            res
        } else {
            let caller = crate::engine::process::read_cancel::CallerScope::capture();
            let workers = DIRTY_SCAN_FAN_OUT.min(to_run);
            let next = AtomicUsize::new(0);
            let stop = AtomicBool::new(false);
            let stop_reason: Mutex<Option<String>> = Mutex::new(None);
            std::thread::scope(|scope| {
                let handles: Vec<_> = (0..workers)
                    .map(|_| {
                        let next = &next;
                        let stop = &stop;
                        let stop_reason = &stop_reason;
                        let base_oid = base_oid.as_str();
                        let caller = &caller;
                        scope.spawn(move || {
                            caller.run(|| {
                                let mut local = Vec::new();
                                loop {
                                    let pos = next.fetch_add(1, Ordering::Relaxed);
                                    let Some(&head) = run_targets.get(pos) else {
                                        break;
                                    };
                                    if stop.load(Ordering::Acquire) {
                                        let reason = stop_reason
                                            .lock()
                                            .unwrap_or_else(PoisonError::into_inner)
                                            .clone()
                                            .unwrap_or_else(|| "stopped under load".to_string());
                                        local.push((head, Err(reason)));
                                        continue;
                                    }
                                    if deadline.expired() {
                                        local.push((head, Err("the deadline passed".to_string())));
                                        continue;
                                    }
                                    match left_right_counts(
                                        repo,
                                        base_oid,
                                        head,
                                        deadline.remaining(),
                                    ) {
                                        Ok(counts) => local.push((head, Ok(counts))),
                                        Err(err) => {
                                            let halt =
                                                crate::engine::process::is_deferred_under_load(
                                                    err.message(),
                                                ) || crate::engine::process::read_cancel::is_cancelled_error(
                                                    &err,
                                                );
                                            let msg = err.into_message();
                                            if halt {
                                                let mut slot = stop_reason
                                                    .lock()
                                                    .unwrap_or_else(PoisonError::into_inner);
                                                slot.get_or_insert_with(|| msg.clone());
                                                stop.store(true, Ordering::Release);
                                            }
                                            local.push((head, Err(msg)));
                                        }
                                    }
                                }
                                local
                            })
                        })
                    })
                    .collect();
                let mut combined = Vec::with_capacity(to_run);
                for handle in handles {
                    if let Ok(local) = handle.join() {
                        combined.extend(local);
                    }
                }
                combined
            })
        };

        for (head, result) in results {
            match result {
                Ok(counts) => {
                    cache_insert(head, counts);
                    out.by_head.insert(head.to_string(), counts);
                }
                Err(reason) => {
                    unread += 1;
                    first_reason.get_or_insert(reason);
                }
            }
        }
        if overflow > 0 {
            unread += overflow;
            first_reason
                .get_or_insert_with(|| format!("past the per-pass limit of {max_misses} reads"));
        }
    }

    if let Some(reason) = first_reason {
        out.unread = Some(format!(
            "unmeasured: {unread} of {} distinct HEAD commits not measured: {reason}",
            distinct.len()
        ));
    }
    out
}

/// Measures every named branch's (or every local branch's, when `branches` is
/// empty) HEAD commit against `base_oid` in one `for-each-ref` call bounded by
/// `timeout`.
fn batch_head_divergence(
    repo: &Path,
    base_oid: &str,
    branches: &[&str],
    timeout: Duration,
) -> Result<HashMap<String, HeadDivergence>, CommandError> {
    let patterns: Vec<String> = if branches.is_empty() {
        Vec::new()
    } else {
        let mut seen = std::collections::HashSet::new();
        branches
            .iter()
            .filter(|b| !b.is_empty() && seen.insert(**b))
            .map(|b| format!("refs/heads/{b}"))
            .collect()
    };
    let pattern_refs: Vec<&str> = patterns.iter().map(String::as_str).collect();
    if let Ok(crate::engine::gix_refs::GixRead::Value(counts_by_oid)) =
        crate::engine::gix_refs::batch_ahead_behind(repo, base_oid, &pattern_refs, true)
    {
        let mut out = HashMap::with_capacity(counts_by_oid.len());
        for (oid, (ahead, behind)) in counts_by_oid {
            if is_full_oid(&oid) {
                out.insert(
                    oid,
                    HeadDivergence {
                        ahead: u32::try_from(ahead).unwrap_or(u32::MAX),
                        behind: u32::try_from(behind).unwrap_or(u32::MAX),
                    },
                );
            }
        }
        return Ok(out);
    }
    let format_arg = format!("--format=%(objectname)%00%(ahead-behind:{base_oid})");
    let cli_patterns: Vec<String> = if patterns.is_empty() {
        vec!["refs/heads".to_string()]
    } else {
        patterns
    };
    let mut args: Vec<&str> = Vec::with_capacity(2 + cli_patterns.len());
    args.push("for-each-ref");
    args.push(&format_arg);
    for pat in &cli_patterns {
        args.push(pat.as_str());
    }
    let stdout = git_text_with_timeout(repo, &args, timeout)?;
    let mut out = HashMap::new();
    for line in stdout.lines() {
        let Some((oid, counts)) = line.split_once('\0') else {
            continue;
        };
        if !is_full_oid(oid) {
            continue;
        }
        let mut parts = counts.split_whitespace();
        let ahead = parts.next().and_then(|n| n.parse::<u32>().ok());
        let behind = parts.next().and_then(|n| n.parse::<u32>().ok());
        if let (Some(ahead), Some(behind)) = (ahead, behind) {
            out.insert(oid.to_string(), HeadDivergence { ahead, behind });
        }
    }
    Ok(out)
}

fn left_right_counts(
    repo: &Path,
    base_oid: &str,
    head_oid: &str,
    timeout: Duration,
) -> Result<HeadDivergence, CommandError> {
    let stdout = git_text_with_timeout(
        repo,
        &[
            "rev-list",
            "--left-right",
            "--count",
            &format!("{base_oid}...{head_oid}"),
        ],
        timeout,
    )?;
    let mut parts = stdout.split_whitespace();
    let behind = parts.next().and_then(|n| n.parse().ok());
    let ahead = parts.next().and_then(|n| n.parse().ok());
    match (ahead, behind) {
        (Some(ahead), Some(behind)) => Ok(HeadDivergence { ahead, behind }),
        _ => Err(format!("unreadable rev-list counts: {:?}", stdout.trim()).into()),
    }
}

/// Lists every worktree of the repository, main entry first, with dirty-file
/// counts, diff deltas, and detected portless routes for the worktrees closest to the front.
pub fn list_worktrees(repo_path: &str) -> Result<Vec<WorktreeInfo>, CommandError> {
    list_worktrees_scanned(repo_path, ScanDepth::Full)
}

/// Lists every worktree, measuring each scanned one to `depth`.
///
/// Identical asks share one scan. The sidebar's worktree panel and the Work
/// view both list on every activation, a few milliseconds apart, and each
/// used to scan every worktree. A caller joins a listing only while it has not
/// started reading — so no caller is ever handed an answer older than its own
/// request — and a caller arriving while one is reading waits for the one
/// follow-up listing everyone who arrived meanwhile shares. The shared scan
/// is as deep as its deepest caller asked. `Listing` depth is one process and
/// never waits for a scan.
pub fn list_worktrees_scanned(
    repo_path: &str,
    depth: ScanDepth,
) -> Result<Vec<WorktreeInfo>, CommandError> {
    if depth == ScanDepth::Listing {
        return scan_listing(repo_path, depth, Instant::now());
    }
    // Validated before joining, so a refusal is this caller's own answer.
    let repo = validate_repo_git_safe(repo_path)?;
    let key = FlightKey {
        repo,
        class: crate::engine::process::current_admission(),
    };
    let (flight, leader, previous) = {
        let mut lanes = flight_lanes()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let lane = lanes.entry(key.clone()).or_default();
        match &lane.open {
            Some(open) => {
                let mut state = open.state.lock().unwrap_or_else(PoisonError::into_inner);
                state.depth = state.depth.max(depth);
                state.latest_arrival = Instant::now();
                drop(state);
                (Arc::clone(open), false, None)
            }
            None => {
                let flight = Arc::new(Flight::new(depth));
                lane.open = Some(Arc::clone(&flight));
                (flight, true, lane.running.clone())
            }
        }
    };
    if !leader {
        return flight.wait();
    }

    // Let the other asks of the same moment arrive. Waiting out a listing
    // already reading serves the same purpose, and is required anyway: this
    // one must read after it.
    match previous {
        Some(running) => {
            let _ = running.wait();
        }
        None => std::thread::sleep(gather_window()),
    }
    let (depth, latest_arrival) = {
        let mut lanes = flight_lanes()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let lane = lanes.entry(key.clone()).or_default();
        lane.open = None;
        lane.running = Some(Arc::clone(&flight));
        let state = flight.state.lock().unwrap_or_else(PoisonError::into_inner);
        (state.depth, state.latest_arrival)
    };

    /// Publishes whatever the leader ended with and frees the lane, so a
    /// leader that panics cannot strand the callers waiting on it.
    struct Land<'a> {
        key: &'a FlightKey,
        flight: &'a Arc<Flight>,
        outcome: Option<Result<Vec<WorktreeInfo>, CommandError>>,
    }
    impl Drop for Land<'_> {
        fn drop(&mut self) {
            let outcome = self.outcome.take().unwrap_or_else(|| {
                Err("the shared worktree listing ended without a result".into())
            });
            {
                let mut lanes = flight_lanes()
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if let Some(lane) = lanes.get_mut(self.key) {
                    if lane
                        .running
                        .as_ref()
                        .is_some_and(|r| Arc::ptr_eq(r, self.flight))
                    {
                        lane.running = None;
                    }
                    if lane.running.is_none() && lane.open.is_none() {
                        lanes.remove(self.key);
                    }
                }
            }
            self.flight.publish(outcome);
        }
    }
    let mut land = Land {
        key: &key,
        flight: &flight,
        outcome: None,
    };
    // Every caller sharing this listing had arrived by `latest_arrival`, so a
    // status read begun after it is no older than any of their questions.
    //
    // A leader whose asker left (its `read_cancel` flag set) must not publish
    // that cancellation to the callers that joined it: they never left, and
    // the status cell's `is_a_cut` does this for its own single flight, which
    // this one has no equivalent of. It is safe today because no caller that
    // can carry a cancel flag lists through here: the cancellable asks (the
    // gate, the scan and the insights read in `desktop::instance`, the
    // commit-graph walk) list through the collision memo's `list_worktrees_lite`
    // or not at all, and `cmd_list_worktrees` names no request id. Whoever
    // makes this listing cancellable must make a cancelled leader hand its
    // joiners a follow-up scan instead of its error.
    let outcome = scan_listing(repo_path, depth, latest_arrival);
    #[cfg(test)]
    before_publish_hook();
    land.outcome = Some(outcome.clone());
    drop(land);
    outcome
}

/// How long the first ask of a listing waits for the others of its moment.
const GATHER_WINDOW: Duration = Duration::from_millis(20);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct FlightKey {
    repo: PathBuf,
    /// A background caller never shares a user-facing one's scan, nor the
    /// other way round: the class decides what the gate may refuse.
    class: crate::engine::process::Admission,
}

#[derive(Default)]
struct Lane {
    /// Still gathering: joinable.
    open: Option<Arc<Flight>>,
    /// Reading: not joinable; the next ask waits for it.
    running: Option<Arc<Flight>>,
}

struct Flight {
    state: Mutex<FlightState>,
    done: Condvar,
}

struct FlightState {
    depth: ScanDepth,
    /// When the last caller asked, the leader or a joiner.
    latest_arrival: Instant,
    result: Option<Result<Vec<WorktreeInfo>, CommandError>>,
}

impl Flight {
    fn new(depth: ScanDepth) -> Self {
        Self {
            state: Mutex::new(FlightState {
                depth,
                latest_arrival: Instant::now(),
                result: None,
            }),
            done: Condvar::new(),
        }
    }

    fn wait(&self) -> Result<Vec<WorktreeInfo>, CommandError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        while state.result.is_none() {
            state = self
                .done
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        state
            .result
            .clone()
            .unwrap_or_else(|| Err("the shared worktree listing was lost".into()))
    }

    fn publish(&self, outcome: Result<Vec<WorktreeInfo>, CommandError>) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.result = Some(outcome);
        self.done.notify_all();
    }
}

fn flight_lanes() -> &'static Mutex<HashMap<FlightKey, Lane>> {
    static LANES: OnceLock<Mutex<HashMap<FlightKey, Lane>>> = OnceLock::new();
    LANES.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(not(test))]
fn gather_window() -> Duration {
    GATHER_WINDOW
}

#[cfg(test)]
thread_local! {
    static GATHER_OVERRIDE: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
    static BEFORE_PUBLISH: std::cell::RefCell<Option<Box<dyn FnMut()>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn gather_window() -> Duration {
    GATHER_OVERRIDE
        .with(|cell| cell.get())
        .unwrap_or(GATHER_WINDOW)
}

#[cfg(test)]
fn before_publish_hook() {
    BEFORE_PUBLISH.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook();
        }
    });
}

/// One listing with no sharing: what [`list_worktrees_scanned`] runs.
/// True when a `git worktree list` entry is Waylode's internal pooled
/// verification scratch checkout (`<common>/gitpulse/verify-scratch/worktree`).
/// Hidden from user/agent worktree listings so it is never surfaced in the UI
/// or pruned by `waylode-worktree prune`.
fn is_internal_verify_scratch(entry: &ParsedWorktree) -> bool {
    if entry.branch.is_some() {
        return false;
    }
    let path = Path::new(&entry.path);
    let mut comps = path.components().rev();
    matches!(
        (comps.next(), comps.next(), comps.next()),
        (
            Some(std::path::Component::Normal(wt)),
            Some(std::path::Component::Normal(scratch)),
            Some(std::path::Component::Normal(gp)),
        ) if wt == "worktree" && scratch == "verify-scratch" && gp == "gitpulse"
    )
}

fn scan_listing(
    repo_path: &str,
    depth: ScanDepth,
    not_before: Instant,
) -> Result<Vec<WorktreeInfo>, CommandError> {
    let repo = validate_repo_git_safe(repo_path)?;
    let pass = ScanPass::asked_at(not_before);
    let parsed: Vec<ParsedWorktree> = read_worktree_entries(&repo)?
        .into_iter()
        .filter(|entry| !is_internal_verify_scratch(entry))
        .collect();
    crate::engine::gix_pool::note_active_worktrees(parsed.len());
    diff_stamp::note_active_worktrees(parsed.len());
    let member_paths: Vec<&str> = parsed
        .iter()
        .filter(|entry| !entry.is_bare)
        .map(|entry| entry.path.as_str())
        .collect();
    if let Some(repo_str) = repo.to_str() {
        remember_verified_member_paths(repo_str, &member_paths);
    }
    if depth == ScanDepth::Listing {
        return Ok(parsed
            .into_iter()
            .enumerate()
            .map(|(idx, entry)| {
                // A stat, not a spawn: the listing already knows a deleted
                // checkout has nothing to read, so no caller has to ask.
                // A locked one is left to the scan, which reports it failed: a
                // lock is how git keeps a worktree on removable media from being
                // pruned, so its files may exist on a volume that is not mounted.
                let scan = if !entry.is_bare
                    && !entry.is_locked
                    && directory_is_gone(Path::new(&entry.path))
                {
                    WorktreeScan::missing()
                } else {
                    WorktreeScan::default()
                };
                info_from(idx, entry, scan)
            })
            .collect());
    }

    let max_dirty_scans = crate::tool_config::fleet_limits().max_dirty_scans;
    let scan_targets: Vec<usize> = parsed
        .iter()
        .enumerate()
        .filter(|(_, entry)| !entry.is_bare)
        .map(|(idx, _)| idx)
        .take(max_dirty_scans)
        .collect();

    let caller = crate::engine::process::read_cancel::CallerScope::capture();
    // Asked once for the whole listing, whenever any scanned worktree is on a
    // branch: without the base no branch is known to be it, so even a lone
    // checkout of the default needs the answer to be called "no divergence".
    let needs_base =
        depth == ScanDepth::Full && scan_targets.iter().any(|&idx| parsed[idx].branch.is_some());
    let mut base = if needs_base {
        let default = read_base(&repo);
        let batch = match &default {
            Ok(Some((name, oid))) => {
                let branches: Vec<&str> = scan_targets
                    .iter()
                    .filter_map(|&idx| parsed[idx].branch.as_deref())
                    .filter(|branch| branch != name)
                    .collect();
                batch_divergence(&repo, oid, &branches)
            }
            _ => None,
        };
        Base {
            default,
            batch,
            routes: None,
        }
    } else {
        Base::none()
    };
    // Routes belong to the machine, not to a worktree: one read and one
    // budgeted batch probe across routes.json and worktree fallback ports.
    if depth == ScanDepth::Full {
        base.routes = Some(PortlessSnapshot::load_for_worktrees(
            scan_targets
                .iter()
                .map(|&idx| (parsed[idx].path.as_str(), parsed[idx].branch.as_deref())),
        ));
    }
    let mut metrics = scan_in_waves(&scan_targets, &caller, None, |idx| {
        scan_worktree(&repo, &parsed[idx], depth, &base, None, &pass)
    });

    Ok(parsed
        .into_iter()
        .enumerate()
        .map(|(idx, entry)| {
            let scan = metrics.remove(&idx).unwrap_or_else(|| WorktreeScan {
                note: Some(if entry.is_bare {
                    "bare entry: no working tree to scan".to_string()
                } else {
                    format!("not scanned: past the {max_dirty_scans}-worktree scan limit")
                }),
                ..WorktreeScan::default()
            });
            info_from(idx, entry, scan)
        })
        .collect())
}

/// Runs `scan` for each of `targets`, [`DIRTY_SCAN_FAN_OUT`] at a time, each
/// under `caller`'s admission class and cancel flag.
///
/// Scoped worker pool with bounded concurrency (`DIRTY_SCAN_FAN_OUT`) rather
/// than rayon's pool or chunk barriers: pool threads start in the default
/// admission class, whereas scoped workers put back `caller`'s admission class
/// and cancel flag and pull targets continuously from an atomic index so one
/// slow worktree never stalls the other workers.
///
/// With a `deadline`, no new target starts once it has passed or the caller
/// cancelled. A target that was never started has no entry in the result, which
/// is how a caller tells "cut off" from "scanned and found nothing"; the ones
/// already running are bounded by the same deadline inside their own status
/// read.
fn scan_in_waves<F>(
    targets: &[usize],
    caller: &crate::engine::process::read_cancel::CallerScope,
    deadline: Option<&ScanDeadline>,
    scan: F,
) -> HashMap<usize, WorktreeScan>
where
    F: Fn(usize) -> WorktreeScan + Sync,
{
    use crate::engine::process::read_cancel::{self, ReadCancel};
    use std::sync::atomic::{AtomicUsize, Ordering};

    if targets.is_empty() || deadline.is_some_and(ScanDeadline::expired) {
        return HashMap::new();
    }
    let workers = DIRTY_SCAN_FAN_OUT.min(targets.len());
    let next = AtomicUsize::new(0);
    #[cfg(test)]
    let probe_owner = crate::engine::portless::probe_log::current_owner();
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                let scan = &scan;
                let next = &next;
                scope.spawn(move || {
                    let run =
                        || {
                            caller.run(|| {
                                let mut local = Vec::new();
                                loop {
                                    if deadline.is_some_and(ScanDeadline::expired)
                                        || read_cancel::current()
                                            .as_ref()
                                            .is_some_and(ReadCancel::is_cancelled)
                                    {
                                        break;
                                    }
                                    let pos = next.fetch_add(1, Ordering::Relaxed);
                                    let Some(&idx) = targets.get(pos) else {
                                        break;
                                    };
                                    let result = std::panic::catch_unwind(
                                        std::panic::AssertUnwindSafe(|| scan(idx)),
                                    )
                                    .unwrap_or_else(|_| WorktreeScan {
                                        note: Some(
                                            "the scan panicked; nothing was measured".into(),
                                        ),
                                        ..WorktreeScan::default()
                                    });
                                    local.push((idx, result));
                                }
                                local
                            })
                        };
                    #[cfg(test)]
                    {
                        crate::engine::portless::probe_log::with_owner(probe_owner, run)
                    }
                    #[cfg(not(test))]
                    {
                        run()
                    }
                })
            })
            .collect();
        let mut metrics = HashMap::with_capacity(targets.len());
        for handle in handles {
            if let Ok(local) = handle.join() {
                for (idx, result) in local {
                    metrics.insert(idx, result);
                }
            }
        }
        metrics
    })
}

fn info_from(idx: usize, entry: ParsedWorktree, scan: WorktreeScan) -> WorktreeInfo {
    WorktreeInfo {
        name: display_name(&entry.path),
        is_main: idx == 0,
        dirty_files: scan.dirty,
        diff_stat: scan.diff_stat,
        main_divergence: scan.divergence,
        active_routes: scan.routes,
        scan_note: scan.note,
        status_read: scan.status_read,
        path: entry.path,
        head: entry.head,
        branch: entry.branch,
        is_bare: entry.is_bare,
        is_detached: entry.is_detached,
        is_locked: entry.is_locked,
        lock_reason: entry.lock_reason,
        is_prunable: entry.is_prunable,
        prunable_reason: entry.prunable_reason,
    }
}

/// Fills in the dirty-file count of one listed worktree, as a
/// [`ScanDepth::Dirty`] listing would have, without scanning its siblings.
pub fn scan_dirty(info: &mut WorktreeInfo) {
    let entry = ParsedWorktree {
        path: info.path.clone(),
        branch: info.branch.clone(),
        is_bare: info.is_bare,
        ..ParsedWorktree::default()
    };
    let scan = if info.is_bare {
        WorktreeScan {
            note: Some("bare entry: no working tree to scan".into()),
            ..WorktreeScan::default()
        }
    } else {
        // The repository path is read only at `Full` depth.
        scan_worktree(
            Path::new(&info.path),
            &entry,
            ScanDepth::Dirty,
            &Base::none(),
            None,
            &ScanPass::now(),
        )
    };
    info.dirty_files = scan.dirty;
    info.scan_note = scan.note;
    info.status_read = scan.status_read;
}

/// Reads the status of every scannable worktree of an already-made listing,
/// once, and attaches the answer to it: the dirty-file count, the changed
/// paths, or the reason there is neither. The listing and the read are separate
/// steps so a caller that wants the read to be the last thing it does can make
/// the listing first and the read when it has nothing else left to wait for.
///
/// Reads at most [`MAX_DIRTY_SCANS`] worktrees, [`DIRTY_SCAN_FAN_OUT`] at a
/// time, in the caller's admission class, and stops starting reads once
/// `deadline` has passed; one already running is given what time is left. A
/// worktree that was not read keeps `dirty_files: None` and a note that names
/// the deadline. Returns how many were cut off that way, so a caller can say
/// the pass was cut short instead of inferring it from a clock it read later.
pub fn read_dirty(list: &mut [WorktreeInfo], deadline: &ScanDeadline) -> usize {
    let max_dirty_scans = crate::tool_config::fleet_limits().max_dirty_scans;
    let targets: Vec<usize> = list
        .iter()
        .enumerate()
        .filter(|(_, info)| !info.is_bare)
        .map(|(idx, _)| idx)
        .take(max_dirty_scans)
        .collect();
    let entries: Vec<ParsedWorktree> = list
        .iter()
        .map(|info| ParsedWorktree {
            path: info.path.clone(),
            branch: info.branch.clone(),
            is_bare: info.is_bare,
            ..ParsedWorktree::default()
        })
        .collect();
    let caller = crate::engine::process::read_cancel::CallerScope::capture();
    // The pass began when its clock did, so a status any stage of it read since
    // (the main checkout's, for one) is this stage's answer too.
    let pass = ScanPass::asked_at(deadline.started());
    let mut scans = scan_in_waves(&targets, &caller, Some(deadline), |idx| {
        // The repository path is read only at `Full` depth.
        scan_worktree(
            Path::new(&entries[idx].path),
            &entries[idx],
            ScanDepth::Dirty,
            &Base::none(),
            Some(deadline),
            &pass,
        )
    });
    let mut cut = 0;
    for (idx, info) in list.iter_mut().enumerate() {
        let scan = match scans.remove(&idx) {
            Some(scan) => scan,
            None if targets.contains(&idx) => WorktreeScan::cut_off(),
            None => WorktreeScan {
                note: Some(if info.is_bare {
                    "bare entry: no working tree to scan".to_string()
                } else {
                    format!("not scanned: past the {max_dirty_scans}-worktree scan limit")
                }),
                ..WorktreeScan::default()
            },
        };
        cut += usize::from(scan.cut);
        info.dirty_files = scan.dirty;
        info.scan_note = scan.note;
        info.status_read = scan.status_read;
    }
    cut
}

/// What one worktree's scan measured, and why anything is missing.
#[derive(Default)]
struct WorktreeScan {
    dirty: Option<usize>,
    diff_stat: Option<WorktreeDiffStat>,
    divergence: Option<WorktreeDivergence>,
    routes: Vec<WorktreeRouteInfo>,
    note: Option<String>,
    status_read: StatusRead,
    /// The deadline passed before this worktree's status was read, so it was
    /// not: neither scanned nor failed, and counted as cut off.
    cut: bool,
}

/// Only a path the filesystem says does not exist is gone. One that exists
/// but is not a directory, or that cannot be stat'ed (permissions, an I/O
/// error), may still hold a checkout's files, so it is a failed read and not a
/// missing worktree.
fn directory_is_gone(path: &Path) -> bool {
    matches!(std::fs::metadata(path), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
}

impl WorktreeScan {
    /// The directory is gone: nothing to measure, and it is said so.
    fn missing() -> Self {
        Self {
            note: Some("the worktree directory is missing".to_string()),
            status_read: StatusRead::Missing,
            ..Self::default()
        }
    }

    fn cut_off() -> Self {
        Self {
            note: Some(format!("not scanned: {DEADLINE_PASSED}")),
            cut: true,
            ..Self::default()
        }
    }
}

/// Whether a listed `HEAD` names a commit: git lists an unborn branch's head
/// as all zeros, and an entry it gave no head for is empty.
fn head_is_born(head: &str) -> bool {
    head.len() >= 40
        && head.bytes().all(|b| b.is_ascii_hexdigit())
        && head.bytes().any(|b| b != b'0')
}

/// What one pass over a repository's worktrees shares between its stages and
/// its worker threads: how far back a status read may reach, and the clock
/// readings a shortstat stamp is judged on. Taken on the thread that starts the
/// pass, because the clock a test installs is that thread's own and the worker
/// threads of a wave would not see it.
#[derive(Clone, Copy)]
struct ScanPass {
    /// The status of a worktree is taken from any read that began at or after
    /// this: the moment the pass's caller asked, so a read is never older than
    /// the question.
    not_before: Instant,
    mono: Instant,
    /// Read only by the shortstat stamp, which exists on unix alone.
    #[cfg(unix)]
    wall: std::time::SystemTime,
    #[cfg(unix)]
    racy: Duration,
    real: Instant,
}

impl ScanPass {
    fn asked_at(not_before: Instant) -> Self {
        Self {
            not_before,
            mono: crate::engine::ref_cache::mono_now(),
            #[cfg(unix)]
            wall: crate::engine::ref_cache::wall_now(),
            #[cfg(unix)]
            racy: crate::engine::ref_cache::racy_window(),
            real: Instant::now(),
        }
    }

    fn now() -> Self {
        Self::asked_at(Instant::now())
    }

    fn mono_now(&self) -> Instant {
        self.mono + self.real.elapsed()
    }

    #[cfg(unix)]
    fn wall_now(&self) -> std::time::SystemTime {
        self.wall + self.real.elapsed()
    }
}

/// Evicts cached diff_stamp entries across all sibling worktrees sharing
/// `common_dir` (called on repository trust revocation).
pub(crate) fn evict_diff_stamps_for_repository(common_dir: &Path) {
    diff_stamp::evict_repository_family(common_dir);
}

/// Evicts cached diff_stamp entries for every worktree under `folder` (called
/// on trusted-folder revocation).
pub(crate) fn evict_diff_stamps_under_folder(folder: &Path) {
    diff_stamp::evict_under_folder(folder);
}

/// `git diff HEAD --shortstat` of a worktree, skipped when everything it is a
/// function of is provably what it was the last time it ran.
///
/// The measurement is a function of HEAD's commit, the index, the files git
/// reports as changed, and the config and attributes that shape a diff. A
/// stamp holds an identity for each (HEAD oid, the pass's status bytes
/// byte-for-byte, the index, every changed path's device, inode, size, mtime
/// and ctime including both sides of a rename, the repository's and the user's
/// config), and the previous answer is reused only when all of them match.
///
/// What keeps a stale answer from being served:
///
/// - The stamp is captured before the diff runs and again after it, and the
///   answer is kept only when the two are equal: a write that raced the child
///   leaves no entry.
/// - Every timestamp in it must be older than the racy window (the one
///   `ref_cache` uses): two writes inside one timestamp tick cannot be told
///   apart, and ctime is what catches an edit that restored mtime and size.
/// - A stamp that cannot be proven yields no skip and no entry: a changed path
///   that is a directory (a submodule, whose own commits move nothing here), a
///   path that is unreadable or absent without a deletion to explain it, a name
///   that is not UTF-8, an untracked `.gitattributes`, a HEAD that is not a
///   plain loose or packed ref, more changed paths than [`MAX_STAMPED_PATHS`],
///   a file system without a change time, any platform that is not unix.
/// - An entry lives [`DIFF_STAMP_TTL`] whatever the stamp says, which bounds
///   the inputs no stamp sees (files a config `include`s). Only measured
///   successes are kept, and at most [`diff_stamp::effective_capacity`] at once.
pub(crate) fn diff_stamp_trim_idle() -> usize {
    diff_stamp::trim_idle()
}

mod diff_stamp {
    use super::{ScanPass, WorktreeDiffStat};
    #[cfg(unix)]
    use crate::engine::ref_cache::user_config_paths;
    use crate::engine::ref_cache::ChangeStamp;
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex, OnceLock, PoisonError};
    use std::time::{Duration, Instant};

    pub(super) const DIFF_STAMP_TTL: Duration = Duration::from_secs(60);
    pub(super) const DIFF_STAMP_FLOOR: usize = 128;
    pub(super) const DIFF_STAMP_CEILING: usize = 512;
    #[cfg(unix)]
    const MAX_STAMPED_PATHS: usize = 1024;

    static ACTIVE_WORKTREES: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(DIFF_STAMP_FLOOR);

    pub(super) fn effective_capacity() -> usize {
        let from_watcher = crate::engine::gix_pool::active_worktrees().saturating_mul(2);
        ACTIVE_WORKTREES
            .load(std::sync::atomic::Ordering::Relaxed)
            .max(from_watcher)
            .clamp(DIFF_STAMP_FLOOR, DIFF_STAMP_CEILING)
    }

    pub(super) fn note_active_worktrees(count: usize) {
        let target = count
            .saturating_mul(2)
            .clamp(DIFF_STAMP_FLOOR, DIFF_STAMP_CEILING);
        ACTIVE_WORKTREES.fetch_max(target, std::sync::atomic::Ordering::Relaxed);
    }

    // Built only by the unix `capture`; elsewhere `capture` yields `None`.
    #[cfg_attr(not(unix), allow(dead_code))]
    #[derive(Debug, PartialEq, Eq)]
    pub(super) struct DiffStamp {
        head: String,
        status: Arc<str>,
        index: Option<ChangeStamp>,
        files: Vec<(String, Option<ChangeStamp>)>,
        config: Vec<(PathBuf, Option<ChangeStamp>)>,
    }

    struct Kept {
        stamp: DiffStamp,
        stat: WorktreeDiffStat,
        common_dir: Option<PathBuf>,
        stored: Instant,
        last_used_seq: u64,
    }

    #[derive(Default)]
    struct TableState {
        entries: HashMap<PathBuf, Kept>,
        seq: u64,
        hits: u64,
        misses: u64,
        evictions: u64,
    }

    #[cfg(all(test, unix))]
    thread_local! {
        static OWN_TABLE: std::cell::Cell<Option<&'static Mutex<TableState>>> =
            const { std::cell::Cell::new(None) };
    }

    /// Puts the calling thread back on the shared table when dropped.
    #[cfg(all(test, unix))]
    pub(super) struct OwnTableGuard(());

    #[cfg(all(test, unix))]
    impl Drop for OwnTableGuard {
        fn drop(&mut self) {
            OWN_TABLE.set(None);
        }
    }

    /// Gives the calling thread an empty table of its own until the guard is
    /// dropped, as `gix_pool::own_pool_for_test` does for the pool.
    #[cfg(all(test, unix))]
    pub(super) fn own_table_for_test() -> OwnTableGuard {
        OWN_TABLE.set(Some(Box::leak(Box::default())));
        OwnTableGuard(())
    }

    fn table() -> &'static Mutex<TableState> {
        #[cfg(all(test, unix))]
        if let Some(own) = OWN_TABLE.get() {
            return own;
        }
        static TABLE: OnceLock<Mutex<TableState>> = OnceLock::new();
        TABLE.get_or_init(|| Mutex::new(TableState::default()))
    }

    fn key(dir: &Path) -> PathBuf {
        dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf())
    }

    /// The measurement for `dir`, from memory when the stamp proves it, else
    /// from `measure` (kept when it succeeded and nothing moved meanwhile).
    pub(super) fn through(
        dir: &Path,
        status: &Arc<str>,
        pass: &ScanPass,
        measure: impl FnOnce() -> Option<WorktreeDiffStat>,
    ) -> Option<WorktreeDiffStat> {
        let key = key(dir);
        let Some(before) = DiffStamp::capture(dir, status, pass) else {
            forget(&key);
            return measure();
        };
        {
            let mut state = table().lock().unwrap_or_else(PoisonError::into_inner);
            state.seq = state.seq.wrapping_add(1);
            let seq = state.seq;
            if let Some(kept) = state.entries.get_mut(&key) {
                let young = pass
                    .mono_now()
                    .checked_duration_since(kept.stored)
                    .is_some_and(|age| age < DIFF_STAMP_TTL);
                if young && kept.stamp == before {
                    kept.last_used_seq = seq;
                    let stat = kept.stat.clone();
                    state.hits = state.hits.saturating_add(1);
                    return Some(stat);
                }
            }
            state.misses = state.misses.saturating_add(1);
        }
        let measured = measure();
        match &measured {
            Some(stat) if DiffStamp::capture(dir, status, pass).as_ref() == Some(&before) => {
                let common_dir = super::resolve_git_common_dir(dir)
                    .ok()
                    .map(|p| p.canonicalize().unwrap_or(p));
                let cap = effective_capacity();
                let mut state = table().lock().unwrap_or_else(PoisonError::into_inner);
                while state.entries.len() >= cap && !state.entries.contains_key(&key) {
                    let oldest = state
                        .entries
                        .iter()
                        .min_by_key(|(_, kept)| (kept.last_used_seq, kept.stored))
                        .map(|(key, _)| key.clone());
                    if let Some(oldest) = oldest {
                        state.entries.remove(&oldest);
                        state.evictions = state.evictions.saturating_add(1);
                    } else {
                        break;
                    }
                }
                state.seq = state.seq.wrapping_add(1);
                let seq = state.seq;
                state.entries.insert(
                    key,
                    Kept {
                        stamp: before,
                        stat: stat.clone(),
                        common_dir,
                        stored: pass.mono_now(),
                        last_used_seq: seq,
                    },
                );
            }
            _ => forget(&key),
        }
        measured
    }

    fn forget(key: &Path) {
        table()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entries
            .remove(key);
    }

    pub(super) fn evict_repository_family(common_dir: &Path) {
        let target = key(common_dir);
        let resolved_common = super::resolve_git_common_dir(&target)
            .ok()
            .map(|p| p.canonicalize().unwrap_or(p));
        let mut state = table().lock().unwrap_or_else(PoisonError::into_inner);
        state.entries.retain(|worktree_key, kept| {
            if worktree_key == &target || kept.common_dir.as_deref() == Some(target.as_path()) {
                return false;
            }
            if let Some(common) = &resolved_common {
                if kept.common_dir.as_deref() == Some(common.as_path()) {
                    return false;
                }
            }
            true
        });
    }

    pub(super) fn evict_under_folder(folder: &Path) {
        let target = key(folder);
        let mut state = table().lock().unwrap_or_else(PoisonError::into_inner);
        state.entries.retain(|worktree_key, kept| {
            !worktree_key.starts_with(&target)
                && !kept
                    .common_dir
                    .as_ref()
                    .is_some_and(|cd| cd.starts_with(&target))
        });
    }

    pub(super) fn evict_all() -> usize {
        let mut state = table().lock().unwrap_or_else(PoisonError::into_inner);
        let evicted = state.entries.len();
        if evicted > 0 {
            state.entries.clear();
            state.entries.shrink_to_fit();
        }
        evicted
    }

    pub(super) fn trim_idle() -> usize {
        evict_all()
    }

    #[cfg(all(test, unix))]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) struct DiffStampStats {
        pub len: usize,
        pub capacity: usize,
        pub hits: u64,
        pub misses: u64,
        pub evictions: u64,
    }

    #[cfg(all(test, unix))]
    pub(super) fn stats() -> DiffStampStats {
        let state = table().lock().unwrap_or_else(PoisonError::into_inner);
        DiffStampStats {
            len: state.entries.len(),
            capacity: effective_capacity(),
            hits: state.hits,
            misses: state.misses,
            evictions: state.evictions,
        }
    }

    #[cfg(all(test, unix))]
    pub(super) fn reset_for_tests() {
        let mut state = table().lock().unwrap_or_else(PoisonError::into_inner);
        state.entries.clear();
        state.seq = 0;
        state.hits = 0;
        state.misses = 0;
        state.evictions = 0;
        ACTIVE_WORKTREES.store(DIFF_STAMP_FLOOR, std::sync::atomic::Ordering::Relaxed);
    }

    #[cfg(all(test, unix))]
    pub(super) fn contains_worktree(dir: &Path) -> bool {
        let k = key(dir);
        table()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entries
            .contains_key(&k)
    }

    impl DiffStamp {
        #[cfg(not(unix))]
        pub(super) fn capture(_dir: &Path, _status: &Arc<str>, _pass: &ScanPass) -> Option<Self> {
            None
        }

        #[cfg(unix)]
        pub(super) fn capture(dir: &Path, status: &Arc<str>, pass: &ScanPass) -> Option<Self> {
            let (private, common) = crate::repository_trust::git_directories(dir).ok()?;
            let head = head_oid(&private, &common)?;
            let rows = changed_rows(status.as_bytes())?;
            let mut files = Vec::with_capacity(rows.len());
            for (path, may_be_absent) in rows {
                let full = dir.join(&path);
                match std::fs::symlink_metadata(&full) {
                    Ok(meta) if meta.is_dir() => return None,
                    Ok(meta) => files.push((path, Some(ChangeStamp::of(&meta)))),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound && may_be_absent => {
                        files.push((path, None));
                    }
                    Err(_) => return None,
                }
            }
            let index = ChangeStamp::at(&private.join("index"));
            let mut config_paths = vec![
                common.join("config"),
                private.join("config.worktree"),
                common.join("info").join("attributes"),
            ];
            config_paths.extend(user_config_paths());
            // Attributes files git reads for every diff besides the worktree's
            // own: the user's, wherever `XDG_CONFIG_HOME` puts it (or its
            // `~/.config` default), and the one `core.attributesFile` names.
            if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
                config_paths.push(PathBuf::from(xdg).join("git").join("attributes"));
            }
            if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
                config_paths.push(
                    PathBuf::from(home)
                        .join(".config")
                        .join("git")
                        .join("attributes"),
                );
            }
            let named = named_attributes_files(&config_paths)?;
            config_paths.extend(named);
            let config: Vec<(PathBuf, Option<ChangeStamp>)> = config_paths
                .into_iter()
                .map(|path| {
                    let identity = ChangeStamp::at(&path);
                    (path, identity)
                })
                .collect();

            let wall = pass.wall_now();
            let settled = |identity: &ChangeStamp| {
                identity
                    .newest_timestamp()
                    .and_then(|newest| wall.duration_since(newest).ok())
                    .is_some_and(|age| age >= pass.racy)
            };
            let all_settled = files
                .iter()
                .filter_map(|(_, identity)| identity.as_ref())
                .chain(index.as_ref())
                .chain(config.iter().filter_map(|(_, identity)| identity.as_ref()))
                .all(settled);
            all_settled.then_some(Self {
                head,
                status: Arc::clone(status),
                index,
                files,
                config,
            })
        }
    }

    /// The files `core.attributesFile` names in any of `configs`, to be stamped
    /// beside them. `None` (unprovable) when a config sets the key in a form
    /// read here with doubt: no `=`, a relative path, or a value carrying a
    /// quote, escape or comment character. A config that cannot be read is
    /// also unprovable; one that is absent has no key.
    #[cfg(unix)]
    fn named_attributes_files(configs: &[PathBuf]) -> Option<Vec<PathBuf>> {
        let mut named = Vec::new();
        for config in configs {
            let text = match std::fs::read_to_string(config) {
                Ok(text) => text,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => return None,
            };
            for line in text.lines() {
                let line = line.trim();
                let lower = line.to_ascii_lowercase();
                let Some(rest) = lower.strip_prefix("attributesfile") else {
                    continue;
                };
                if !rest.starts_with(|c: char| c.is_whitespace() || c == '=') {
                    continue;
                }
                let value = line["attributesfile".len()..].trim_start();
                let value = value.strip_prefix('=')?.trim();
                if value.is_empty() || value.contains(['"', '\\', '#', ';']) {
                    return None;
                }
                let path = match value.strip_prefix("~/") {
                    Some(tail) => PathBuf::from(std::env::var_os("HOME")?).join(tail),
                    None => PathBuf::from(value),
                };
                if !path.is_absolute() {
                    return None;
                }
                named.push(path);
            }
        }
        Some(named)
    }

    /// The paths a shortstat of HEAD depends on, from `status --porcelain -z`,
    /// each with whether its absence is explained by a deletion or a rename.
    /// Untracked and ignored rows are not in a diff of HEAD (their appearance
    /// changes the status bytes, which are in the stamp). `None` is
    /// unprovable.
    #[cfg(unix)]
    fn changed_rows(bytes: &[u8]) -> Option<Vec<(String, bool)>> {
        let mut rows = Vec::new();
        let mut i = 0usize;
        let field = |from: usize| -> Option<(String, usize)> {
            let n = bytes[from..].iter().position(|&b| b == 0)?;
            let text = std::str::from_utf8(&bytes[from..from + n]).ok()?;
            Some((text.to_string(), from + n + 1))
        };
        while i + 3 <= bytes.len() {
            let (x, y) = (bytes[i] as char, bytes[i + 1] as char);
            let (path, next) = field(i + 3)?;
            i = next;
            if x == '?' && y == '?' {
                // A `.gitattributes` that is not tracked changes how tracked
                // files diff, and its own edits move no status byte.
                if path.rsplit('/').next() == Some(".gitattributes") {
                    return None;
                }
                continue;
            }
            if x == '!' {
                continue;
            }
            rows.push((path, x == 'D' || y == 'D'));
            if x == 'R' || x == 'C' || y == 'R' || y == 'C' {
                let (origin, next) = field(i)?;
                i = next;
                rows.push((origin, true));
            }
            if rows.len() > MAX_STAMPED_PATHS {
                return None;
            }
        }
        Some(rows)
    }

    /// HEAD's commit read from files, without a process: a detached oid, or a
    /// branch's loose or packed ref. `None` for anything else (an unborn
    /// branch, a symbolic ref chain, a reftable store).
    #[cfg(unix)]
    fn head_oid(private: &Path, common: &Path) -> Option<String> {
        let head = std::fs::read_to_string(private.join("HEAD")).ok()?;
        let head = head.trim();
        let Some(name) = head.strip_prefix("ref: ") else {
            return is_oid(head).then(|| head.to_string());
        };
        if name.is_empty()
            || name.starts_with('/')
            || name.split('/').any(|part| part.is_empty() || part == "..")
            || name.contains('\0')
        {
            return None;
        }
        for dir in [private, common] {
            if let Ok(text) = std::fs::read_to_string(dir.join(name)) {
                let text = text.trim();
                return is_oid(text).then(|| text.to_string());
            }
        }
        let packed = std::fs::read_to_string(common.join("packed-refs")).ok()?;
        packed.lines().find_map(|line| {
            let (oid, refname) = line.split_once(' ')?;
            (refname == name && is_oid(oid)).then(|| oid.to_string())
        })
    }

    #[cfg(unix)]
    fn is_oid(text: &str) -> bool {
        matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
    }
}

fn scan_worktree(
    repo: &Path,
    entry: &ParsedWorktree,
    depth: ScanDepth,
    base: &Base,
    deadline: Option<&ScanDeadline>,
    pass: &ScanPass,
) -> WorktreeScan {
    let dir = Path::new(&entry.path);
    if directory_is_gone(dir) {
        if !entry.is_locked {
            return WorktreeScan::missing();
        }
        // `git worktree lock` is how a worktree on removable media is kept from
        // being pruned: its files may be on a volume that is not mounted, so it
        // is a read that could not be made, not a checkout that is gone.
        let note = "the worktree directory is missing and the worktree is locked: it may be on a volume that is not mounted".to_string();
        return WorktreeScan {
            status_read: StatusRead::Failed(note.clone().into()),
            note: Some(note),
            ..WorktreeScan::default()
        };
    }
    if !dir.is_dir() {
        // There is something at the path, and it cannot be read as a checkout
        // (a file, or a directory this process may not stat): a failed read.
        let note = "the worktree path is not a readable directory".to_string();
        return WorktreeScan {
            status_read: StatusRead::Failed(note.clone().into()),
            note: Some(note),
            ..WorktreeScan::default()
        };
    }
    // The measurements below swallow their own errors as "absent"; the
    // failure counter is what says whether one was a refusal rather than a
    // real absence (no upstream, no main branch).
    let failures = crate::engine::process::process_failures();
    let status = match read_status_since(dir, deadline, pass.not_before) {
        Ok(read) => read.bytes,
        Err(reason) if reason == DEADLINE_PASSED => return WorktreeScan::cut_off(),
        Err(reason) => {
            return WorktreeScan {
                status_read: StatusRead::Failed(reason.clone()),
                note: Some(format!(
                    "status could not be read: {reason}",
                    reason = reason.message()
                )),
                ..WorktreeScan::default()
            }
        }
    };
    let dirty = Some(count_status_entries(status.as_bytes()));
    let (paths, truncated) = bounded_status_paths(status.as_bytes());
    let status_read = StatusRead::Read { paths, truncated };
    if depth != ScanDepth::Full {
        return WorktreeScan {
            dirty,
            status_read,
            ..WorktreeScan::default()
        };
    }
    let branch = entry.branch.as_deref();
    let divergence = branch.and_then(|b| {
        let Ok(Some((name, oid))) = &base.default else {
            return None;
        };
        if b == name {
            Some(WorktreeDivergence::default())
        } else if let Some(batch) = &base.batch {
            // A branch the batch did not list is not a ref (unborn), which
            // its own `rev-list` could not measure either.
            batch.get(b).cloned()
        } else {
            divergence_from(repo, oid, b)
        }
    });
    let mut scan = WorktreeScan {
        dirty,
        diff_stat: if dirty == Some(0) && head_is_born(&entry.head) {
            // `git status` just found HEAD, the index and the files in
            // agreement, which is exactly an empty `git diff HEAD`; asking
            // again cost a second child per worktree, and most worktrees in
            // a listing are clean. An unborn or unknown HEAD is measured.
            Some(WorktreeDiffStat::default())
        } else {
            diff_stamp::through(dir, &status, pass, || measure_diff_stat(dir))
        },
        divergence,
        routes: match &base.routes {
            Some(snapshot) => snapshot.detect(&entry.path, branch),
            None => detect_worktree_routes(&entry.path, branch),
        },
        note: None,
        status_read,
        cut: false,
    };
    // The listing's one default-branch lookup failed outside this scan's
    // failure window, so it is named here or not at all. Without the base no
    // branch is known to be it, so every branch's divergence is unmeasured.
    if let (Err(reason), Some(_)) = (&base.default, branch) {
        scan.note = Some(format!(
            "some measurements were not taken: {reason}",
            reason = reason.message()
        ));
    }
    if crate::engine::process::process_failures() != failures {
        scan.note = Some(format!(
            "some measurements were not taken: {}",
            crate::engine::process::last_process_failure()
                .map(CommandError::into_message)
                .unwrap_or_else(|| "a git read produced no answer".into())
        ));
    }
    scan
}

use std::collections::HashMap;

pub(super) fn validate_target_path(target: &str) -> Result<(), String> {
    if target.is_empty() || target.contains('\0') || target.starts_with('-') {
        return Err("Invalid worktree path".into());
    }
    if !Path::new(target).is_absolute() {
        return Err("Worktree path must be absolute".into());
    }
    if target
        .split(std::path::is_separator)
        .any(|part| part == "." || part == "..")
    {
        return Err(
            "Worktree path must not have a `.` or `..` part: name the folder itself".into(),
        );
    }
    Ok(())
}

/// What git, or Waylode, keeps in a git directory, in lower case.
const GIT_DIRECTORY_NAMES: &[&str] = &[
    "annex",
    "branches",
    "commondir",
    "config",
    "config.worktree",
    "description",
    "gitdir",
    "gitpulse",
    "hooks",
    "index",
    "info",
    "lfs",
    "locked",
    "logs",
    "modules",
    "objects",
    "packed-refs",
    "rebase-apply",
    "rebase-merge",
    "refs",
    "reftable",
    "rr-cache",
    "sequencer",
    "shallow",
    "svn",
    "waylode",
    "worktrees",
];

/// Whether `place`, inside the git directory `git_dir`, is one of the worktrees
/// people keep beside git's own files in a bare repository, or in one.
fn beside_gits_own_files(git_dir: &Path, place: &Path) -> bool {
    let Some(first) = place
        .strip_prefix(git_dir)
        .ok()
        .and_then(|rest| rest.components().next())
        .and_then(|part| part.as_os_str().to_str())
    else {
        return false;
    };
    let name = first.to_ascii_lowercase();
    crate::repository_trust::core_bare_of(git_dir) == Some(true)
        && !GIT_DIRECTORY_NAMES.contains(&name.as_str())
        && !name.ends_with("head")
        && !name.ends_with(".lock")
}

/// Refuses a new worktree where git would write into a git directory or into a
/// checkout's agent settings. The place is read from the disk, so it is where
/// the folder will be, whatever the path is called. Asked right before git
/// starts; a folder replaced after that is not seen.
pub(super) fn refuse_misplaced_worktree(target: &str) -> Result<(), CommandError> {
    let refused = |why: &str| {
        Err(CommandError::plain(format!(
            "Waylode will not create a worktree at {target}: {why}"
        )))
    };
    let target = Path::new(target);
    let mut place = None;
    for dir in target.ancestors() {
        match std::fs::symlink_metadata(dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Ok(meta) if dir == target && meta.is_symlink() => return refused("that is a link"),
            _ => {}
        }
        let real = match dir.canonicalize() {
            Ok(real) => real,
            Err(e) => return refused(&format!("{} could not be read: {e}", dir.display())),
        };
        let missing = target.strip_prefix(dir).unwrap_or(Path::new(""));
        place = Some(real.join(missing));
        break;
    }
    let Some(place) = place else {
        return refused("no folder on the way there exists");
    };
    for dir in place.ancestors() {
        let named = |name: &str| {
            dir.file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case(name))
        };
        if named(".git")
            || crate::engine::git_cli::is_git_directory(dir) && !beside_gits_own_files(dir, &place)
        {
            return refused("it is inside a git directory");
        }
        let in_checkout = dir.parent().is_some_and(|p| p.join(".git").exists());
        if named(".claude")
            && in_checkout
            && place.parent() != Some(dir.join(WORKTREES_SEGMENT).as_path())
        {
            return refused("it is inside a repository's agent settings");
        }
    }
    Ok(())
}

use crate::engine::git_writer::repo_mutation_lock;

/// Creates a linked worktree. Exactly one of `new_branch` / `detach` shapes the
/// checkout; `start_point` may name any commit-ish.
pub fn add_worktree(
    repo_path: &str,
    target_path: &str,
    new_branch: Option<&str>,
    start_point: Option<&str>,
    detach: bool,
) -> Result<String, CommandError> {
    add_worktree_noting(
        repo_path,
        target_path,
        new_branch,
        start_point,
        detach,
        TargetDir::Any,
        &mut None,
    )
}

/// Whose directory a new worktree goes into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TargetDir {
    /// Whatever git accepts, and nothing is recorded: the caller never undoes
    /// the add.
    Any,
    /// This call makes it, in one step that fails if anything is at the path.
    /// `git worktree add` accepts an empty directory somebody else made, and an
    /// undo would then delete it.
    New,
    /// As [`Self::New`], or an empty directory a person chose, which an undo
    /// gives back empty.
    NewOrEmpty,
}

/// Makes the directory a worktree goes into. `true` when it was already there
/// ([`TargetDir::NewOrEmpty`]; git refuses one that is not empty).
fn claim_target_dir(target: &Path, dir: TargetDir) -> Result<bool, CommandError> {
    let made = target
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::create_dir(target));
    match made {
        Ok(()) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            if dir == TargetDir::NewOrEmpty {
                Ok(true)
            } else {
                Err(CommandError::plain(format!(
                    "Worktree path already exists: {}",
                    target.display()
                )))
            }
        }
        Err(error) => Err(CommandError::plain(format!(
            "Cannot create the worktree directory {}: {error}",
            target.display()
        ))),
    }
}

/// [`add_worktree`] for a caller that may have to undo it. `made` is set the
/// moment git has made the worktree, so it is there even when a later step
/// returns an error, and stays `None` when git made none.
fn add_worktree_noting(
    repo_path: &str,
    target_path: &str,
    new_branch: Option<&str>,
    start_point: Option<&str>,
    detach: bool,
    dir: TargetDir,
    made: &mut Option<MadeWorktree>,
) -> Result<String, CommandError> {
    let repo = validate_repo(repo_path)?;
    let _repo_lock = repo_mutation_lock(&repo);
    let _guard = _repo_lock.lock()?;

    validate_target_path(target_path)?;
    refuse_misplaced_worktree(target_path)?;
    if let Some(branch) = new_branch {
        validate_ref_name(branch)?;
    }
    if let Some(start) = start_point {
        validate_oid_or_revision(start)?;
        if new_branch.is_none() && !detach {
            refuse_branch_in_use(&repo, start)?;
        }
    }

    // The spelling the gate judged ([`add_worktree_argv`]): a verbatim
    // `\\?\` path from a canonicalized checkout is not one git can create.
    let target_path = plain_path_text(target_path);
    let target_path = target_path.as_str();

    let target = Path::new(target_path);
    let found_dir = match dir {
        TargetDir::Any => None,
        dir => Some(claim_target_dir(target, dir)?),
    };
    let mut git_made_it = || {
        record_created(target, new_branch);
        if let Some(found_dir) = found_dir {
            *made = Some(MadeWorktree::new(target_path, found_dir));
        }
    };
    let added = (|| {
        #[cfg(target_os = "macos")]
        if try_add_worktree_cow_macos(
            &repo,
            target_path,
            new_branch,
            start_point,
            detach,
            found_dir == Some(false),
            &mut git_made_it,
        )?
        .is_some()
        {
            return Ok(());
        }

        let mut args: Vec<&str> = vec!["worktree", "add"];
        if worktree_relative_paths_supported() {
            args.push("--relative-paths");
        }
        if let Some(branch) = new_branch {
            args.push("-b");
            args.push(branch);
        } else if detach {
            args.push("--detach");
        }
        args.push(target_path);
        if let Some(start) = start_point {
            args.push(start);
        }
        git_text(&repo, &args)?;
        git_made_it();
        Ok(())
    })();
    if let Err(error) = added {
        // Git clears its own failed add. This takes the directory made above
        // if that is still there, and `remove_dir` takes only an empty one.
        if made.is_none() && found_dir == Some(false) {
            let _ = std::fs::remove_dir(target);
        }
        return Err(error);
    }
    if propagate_claude_account_marker(&repo, target) {
        if let Some(made) = made {
            made.place(CLAUDE_ACCOUNT_FILE, crate::engine::worktree_undo::now_ns());
        }
    }
    Ok(target_path.to_string())
}

const CLAUDE_ACCOUNT_FILE: &str = ".claude-account";
const CLAUDE_ACCOUNT_EXCLUDE_MARKER: &str =
    "# GitPulse: Claude seat marker (local per-checkout, never committed)";
const MAX_CLAUDE_ACCOUNT_BYTES: u64 = 256;
const MAX_CLAUDE_SEAT_LEN: usize = 128;

fn read_validated_claude_account(path: &Path) -> Option<Vec<u8>> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    if meta.len() == 0 || meta.len() > MAX_CLAUDE_ACCOUNT_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() as u64 > MAX_CLAUDE_ACCOUNT_BYTES {
        return None;
    }
    let text = std::str::from_utf8(&bytes).ok()?;
    let trimmed = text.trim_ascii();
    if trimmed.is_empty()
        || trimmed.len() > MAX_CLAUDE_SEAT_LEN
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return None;
    }
    Some(bytes)
}

/// Propagates a regular, non-symlink `.claude-account` seat file into a newly
/// created linked worktree after confirming `$GIT_COMMON_DIR/info/exclude`
/// hides `/.claude-account`, so `git status --porcelain` stays clean in both
/// main and linked checkouts without ever touching tracked `.gitignore`.
fn propagate_claude_account_marker(source_repo: &Path, new_worktree: &Path) -> bool {
    use std::io::Write;

    let common_anchor_file = crate::engine::git_cli::resolve_git_common_dir(source_repo)
        .ok()
        .filter(|common| common.file_name().is_some_and(|n| n == ".git"))
        .and_then(|common| common.parent().map(|root| root.join(CLAUDE_ACCOUNT_FILE)));
    let direct = source_repo.join(CLAUDE_ACCOUNT_FILE);
    let source_is_linked_worktree = source_repo.join(".git").is_file();

    let raw = if source_is_linked_worktree {
        common_anchor_file
            .as_deref()
            .and_then(read_validated_claude_account)
            .or_else(|| read_validated_claude_account(&direct))
    } else {
        read_validated_claude_account(&direct).or_else(|| {
            common_anchor_file
                .as_deref()
                .and_then(read_validated_claude_account)
        })
    };
    let Some(bytes) = raw else {
        return false;
    };

    let dst = new_worktree.join(CLAUDE_ACCOUNT_FILE);
    match std::fs::symlink_metadata(&dst) {
        Ok(_) => return false,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return false,
    }

    let exclude = crate::devmap::init::ensure_file_excluded(
        new_worktree,
        CLAUDE_ACCOUNT_FILE,
        CLAUDE_ACCOUNT_EXCLUDE_MARKER,
    );
    if !exclude.is_clean() {
        return false;
    }

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    if let Ok(mut file) = opts.open(&dst) {
        let _ = file.write_all(&bytes);
        let _ = file.flush();
        return true;
    }
    false
}

#[cfg(target_os = "macos")]
fn parse_ls_files_stage0(raw: &[u8]) -> Vec<(String, String, String)> {
    let mut entries = Vec::new();
    for rec in raw.split(|&b| b == 0) {
        if rec.is_empty() {
            continue;
        }
        let Ok(rec_str) = std::str::from_utf8(rec) else {
            continue;
        };
        let Some((meta, rel_path)) = rec_str.split_once('\t') else {
            continue;
        };
        let mut parts = meta.split_whitespace();
        let (Some(mode), Some(oid), Some(stage)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if stage == "0" && !rel_path.is_empty() {
            entries.push((mode.to_string(), oid.to_string(), rel_path.to_string()));
        }
    }
    entries
}

#[cfg(target_os = "macos")]
fn parse_porcelain_dirty_paths_z(raw: &[u8]) -> std::collections::HashSet<String> {
    let mut dirty = std::collections::HashSet::new();
    let fields: Vec<&[u8]> = raw.split(|&b| b == 0).collect();
    let mut i = 0usize;
    while i < fields.len() {
        let rec = fields[i];
        if rec.len() < 4 {
            i += 1;
            continue;
        }
        let x = rec[0];
        if let Ok(path) = std::str::from_utf8(&rec[3..]) {
            dirty.insert(path.to_string());
        }
        if matches!(x, b'R' | b'C') && i + 1 < fields.len() {
            if let Ok(orig) = std::str::from_utf8(fields[i + 1]) {
                if !orig.is_empty() {
                    dirty.insert(orig.to_string());
                }
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    dirty
}

#[cfg(target_os = "macos")]
fn try_apfs_clone_regular_file(src: &Path, dst: &Path) -> bool {
    let (Some(src_s), Some(dst_s)) = (src.to_str(), dst.to_str()) else {
        return false;
    };
    let (Ok(src_c), Ok(dst_c)) = (std::ffi::CString::new(src_s), std::ffi::CString::new(dst_s))
    else {
        return false;
    };
    // SAFETY: `src_c` and `dst_c` are valid NUL-terminated C strings.
    if unsafe { libc::clonefile(src_c.as_ptr(), dst_c.as_ptr(), 0) } == 0 {
        true
    } else {
        let _ = std::fs::remove_file(dst);
        false
    }
}

/// The attributes that decide whether checkout writes the blob's bytes.
#[cfg(target_os = "macos")]
const CONVERSION_ATTRS: [&str; 6] = [
    "text",
    "eol",
    "crlf",
    "filter",
    "working-tree-encoding",
    "ident",
];

/// One path's value for each of [`CONVERSION_ATTRS`], as `git check-attr`
/// prints them: `set`, `unset`, `unspecified` or a string.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, PartialEq, Eq)]
struct ConversionAttrs {
    text: String,
    eol: String,
    crlf: String,
    filter: String,
    encoding: String,
    ident: String,
}

#[cfg(target_os = "macos")]
impl ConversionAttrs {
    /// Whether `git checkout` may write bytes other than the blob's for this
    /// path (`git help attributes`: `text`/`eol` with `core.autocrlf` and
    /// `core.eol`, `filter` smudge, `ident`, `working-tree-encoding`, and the
    /// legacy `crlf`). Answers "yes" for any value it cannot place, so a new
    /// attribute value costs a checkout and never a wrong clone.
    ///
    /// `default_crlf` is true when `core.autocrlf` or `core.eol` could make
    /// the default line ending CRLF, or are set to something unrecognised.
    /// Only macOS runs this, where the native line ending is LF; output that
    /// is LF (or no conversion) writes the blob's bytes unchanged.
    fn converted_on_checkout(&self, default_crlf: bool) -> bool {
        let inert = |value: &str| matches!(value, "unspecified" | "unset");
        if self.crlf != "unspecified"
            || !inert(&self.filter)
            || !inert(&self.encoding)
            || !inert(&self.ident)
        {
            return true;
        }
        // `-text` turns every end-of-line conversion off, `eol` included.
        if self.text == "unset" {
            return false;
        }
        match self.eol.as_str() {
            "lf" => false,
            "unspecified" | "unset" => default_crlf,
            _ => true,
        }
    }
}

/// `core.autocrlf` / `core.eol` that could make checkout write CRLF. Only an
/// unset key, `false`/`input` and `lf`/`native` rule it out.
#[cfg(target_os = "macos")]
fn default_eol_may_be_crlf(repo: &Path) -> Result<bool, CommandError> {
    let read = |key: &str| -> Result<Option<String>, CommandError> {
        let out = crate::engine::git_cli::git_captured(repo, &["config", "--get", key])?;
        match out.status_code {
            0 => Ok(Some(
                String::from_utf8_lossy(&out.stdout)
                    .trim()
                    .to_ascii_lowercase(),
            )),
            1 => Ok(None),
            code => Err(format!("git config --get {key} exited {code}").into()),
        }
    };
    let autocrlf_crlf = read("core.autocrlf")?
        .is_some_and(|v| !matches!(v.as_str(), "false" | "no" | "off" | "0" | "input"));
    let eol_crlf = read("core.eol")?.is_some_and(|v| !matches!(v.as_str(), "lf" | "native"));
    Ok(autocrlf_crlf || eol_crlf)
}

/// Parses `git check-attr -z` output (`path NUL attr NUL value NUL`, repeated)
/// into one [`ConversionAttrs`] per path. A path that does not come back with
/// every attribute is an error, never a path with nothing to convert.
#[cfg(target_os = "macos")]
fn parse_conversion_attrs(raw: &[u8]) -> Result<HashMap<String, ConversionAttrs>, CommandError> {
    let mut fields = raw.split(|&b| b == 0).collect::<Vec<_>>();
    if fields.last().is_some_and(|last| last.is_empty()) {
        fields.pop();
    }
    if fields.len() % 3 != 0 {
        return Err("git check-attr output is not path/attribute/value triples"
            .to_string()
            .into());
    }
    let mut seen: HashMap<String, [Option<String>; 6]> = HashMap::new();
    for triple in fields.as_chunks::<3>().0 {
        let (Ok(path), Ok(attr), Ok(value)) = (
            std::str::from_utf8(triple[0]),
            std::str::from_utf8(triple[1]),
            std::str::from_utf8(triple[2]),
        ) else {
            return Err("git check-attr output is not UTF-8".to_string().into());
        };
        let Some(index) = CONVERSION_ATTRS.iter().position(|name| *name == attr) else {
            return Err(format!("git check-attr returned unrequested attribute '{attr}'").into());
        };
        seen.entry(path.to_string()).or_default()[index] = Some(value.to_string());
    }
    seen.into_iter()
        .map(|(path, values)| {
            let [text, eol, crlf, filter, encoding, ident] = values;
            match (text, eol, crlf, filter, encoding, ident) {
                (Some(text), Some(eol), Some(crlf), Some(filter), Some(encoding), Some(ident)) => {
                    Ok((
                        path,
                        ConversionAttrs {
                            text,
                            eol,
                            crlf,
                            filter,
                            encoding,
                            ident,
                        },
                    ))
                }
                _ => Err(format!("git check-attr omitted an attribute for '{path}'").into()),
            }
        })
        .collect()
}

/// The paths among `paths` that `git checkout` would not write as their blob's
/// bytes, judged against the attributes of the new worktree's own index (what
/// checkout reads) and the repository's end-of-line configuration. These are
/// left to `git checkout-index`; everything else may be cloned.
#[cfg(target_os = "macos")]
fn paths_converted_on_checkout(
    target: &Path,
    paths: &[&str],
) -> Result<std::collections::HashSet<String>, CommandError> {
    if paths.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    let default_crlf = default_eol_may_be_crlf(target)?;
    let mut args: Vec<&str> = vec!["check-attr", "--cached", "-z", "--stdin"];
    args.extend(CONVERSION_ATTRS);
    let mut stdin = Vec::with_capacity(paths.iter().map(|p| p.len() + 1).sum());
    for path in paths {
        stdin.extend_from_slice(path.as_bytes());
        stdin.push(0);
    }
    let attrs = parse_conversion_attrs(&crate::engine::git_cli::git_with_stdin(
        target, &args, &stdin,
    )?)?;
    Ok(paths
        .iter()
        .filter(|path| {
            attrs
                .get(**path)
                .is_none_or(|a| a.converted_on_checkout(default_crlf))
        })
        .map(|path| (*path).to_string())
        .collect())
}

/// Whether git would run a `post-checkout` hook in `repo`: `Some(true)` or
/// `Some(false)` when it could be told, `None` when it could not, which
/// callers treat as "has one".
///
/// Git itself is asked first: `git hook list post-checkout` exits 0 when any
/// hook would run (a file, or one defined in config with `hook.<name>.command`
/// and `.event`, which no file check can see) and 1 when none would, a hook
/// file without the execute bit included. Git older than the subcommand exits
/// 129 (usage), and it predates config-defined hooks too, so there the hook
/// file is the whole answer ([`post_checkout_hook_file_is_executable`]).
#[cfg(target_os = "macos")]
fn post_checkout_hook_runs(repo: &Path) -> Option<bool> {
    let listed = crate::engine::git_cli::git_captured(repo, &["hook", "list", "post-checkout"])
        .ok()
        .map(|out| out.status_code);
    post_checkout_hook_decision(listed, || post_checkout_hook_file_is_executable(repo))
}

/// The decision [`post_checkout_hook_runs`] makes from `git hook list`'s exit
/// status (`None` when git could not be run) and, for a git without the
/// subcommand, the hook-file check. Any other status is git failing, which is
/// not an answer.
#[cfg(target_os = "macos")]
fn post_checkout_hook_decision(
    list_status: Option<i32>,
    hook_file: impl FnOnce() -> Option<bool>,
) -> Option<bool> {
    match list_status {
        Some(0) => Some(true),
        Some(1) => Some(false),
        Some(129) => hook_file(),
        _ => None,
    }
}

/// The file `git rev-parse --git-path hooks/post-checkout` names (which
/// honours `core.hooksPath` and a linked worktree's shared hooks directory), if
/// it is a regular file with an execute bit.
#[cfg(target_os = "macos")]
fn post_checkout_hook_file_is_executable(repo: &Path) -> Option<bool> {
    use std::os::unix::fs::PermissionsExt;

    let out = crate::engine::git_cli::git_captured(
        repo,
        &["rev-parse", "--git-path", "hooks/post-checkout"],
    )
    .ok()?;
    if out.status_code != 0 {
        return None;
    }
    let printed = String::from_utf8(out.stdout).ok()?;
    let hook = repo.join(printed.trim_end_matches('\n'));
    match std::fs::metadata(&hook) {
        Ok(meta) => Some(meta.is_file() && meta.permissions().mode() & 0o111 != 0),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(false),
        Err(_) => None,
    }
}

/// Whether `git hash-object --stdin-paths` opens exactly the file `rel` names.
/// It reads one path per line, so a path with a newline is two paths; it
/// unquotes a line that starts with `"` (C-style), so `"x"` opens `x`; and it
/// drops a CR before the newline, so `y\r` opens `y`. Such a path cannot be
/// verified by hashing, and is therefore never cloned.
#[cfg(target_os = "macos")]
fn named_exactly_by_stdin_paths(rel: &str) -> bool {
    !rel.is_empty() && !rel.starts_with('"') && !rel.contains(['\n', '\r'])
}

/// The clones whose bytes, hashed as stored with no filter, are not their
/// index blob. `cloned` is `(path, blob oid)` pairs. A path
/// [`named_exactly_by_stdin_paths`] says cannot be named is reported as not
/// matching, never hashed: the hash would be of some other file.
#[cfg(target_os = "macos")]
fn clones_that_are_not_their_blob(
    target: &Path,
    cloned: &[(String, String)],
) -> Result<Vec<String>, CommandError> {
    let mut hashable = Vec::with_capacity(cloned.len());
    let mut wrong: Vec<String> = Vec::new();
    for clone in cloned {
        if named_exactly_by_stdin_paths(&clone.0) {
            hashable.push(clone);
        } else {
            wrong.push(clone.0.clone());
        }
    }
    if hashable.is_empty() {
        return Ok(wrong);
    }
    let mut stdin = Vec::new();
    for (rel, _) in &hashable {
        stdin.extend_from_slice(rel.as_bytes());
        stdin.push(b'\n');
    }
    let out = crate::engine::git_cli::git_with_stdin(
        target,
        &["hash-object", "--no-filters", "--stdin-paths"],
        &stdin,
    )?;
    let hashed = String::from_utf8_lossy(&out);
    let oids: Vec<&str> = hashed.lines().collect();
    if oids.len() != hashable.len() {
        return Err(format!(
            "git hash-object returned {} oids for {} clones",
            oids.len(),
            hashable.len()
        )
        .into());
    }
    wrong.extend(
        hashable
            .iter()
            .zip(oids)
            .filter(|((_, expected), actual)| expected != actual)
            .map(|((rel, _), _)| rel.clone()),
    );
    Ok(wrong)
}

/// Zero-copy APFS tracked source materialization (`F15` / `P3.2`):
/// creates the linked worktree with `--no-checkout`, `clonefile(2)`s clean tracked
/// regular files whose `(mode, blob_oid)` matches `HEAD`, materializes only dirty,
/// diverged, or symlink entries via `git checkout-index`, refreshes the index stat
/// cache, and verifies zero working-tree drift via `git diff-files`.
///
/// A clone must be the bytes `git checkout` would write here, which is not what
/// `git status` calling the donor clean proves. So a path is cloned only when
/// `git check-attr --cached` and the end-of-line config say checkout writes its
/// blob unchanged ([`ConversionAttrs::converted_on_checkout`]), and every clone
/// is then hashed against its blob ([`clones_that_are_not_their_blob`]). The
/// rest, and any clone that fails the hash, go through `git checkout-index`.
#[cfg(target_os = "macos")]
fn try_add_worktree_cow_macos(
    repo: &Path,
    target_path: &str,
    new_branch: Option<&str>,
    start_point: Option<&str>,
    detach: bool,
    target_is_ours: bool,
    git_made_it: &mut dyn FnMut(),
) -> Result<Option<String>, CommandError> {
    use std::os::unix::fs::MetadataExt;

    if !repo.join(".git").exists() || (new_branch.is_none() && !detach) {
        return Ok(None);
    }
    // `git worktree add --no-checkout` does not run `post-checkout`; the plain
    // `git worktree add` does. A repository that has the hook (Git LFS installs
    // one) must keep getting it run, and running it from here would be
    // GitPulse executing repository code on its own, so it takes the plain path.
    if post_checkout_hook_runs(repo) != Some(false) {
        return Ok(None);
    }
    let target = Path::new(target_path);
    if !target_is_ours && target.symlink_metadata().is_ok() {
        return Ok(None);
    }
    let Some(mut ancestor) = target.parent() else {
        return Ok(None);
    };
    while !ancestor.exists() {
        let Some(p) = ancestor.parent() else {
            return Ok(None);
        };
        ancestor = p;
    }
    let (Ok(repo_meta), Ok(anc_meta)) = (std::fs::metadata(repo), std::fs::metadata(ancestor))
    else {
        return Ok(None);
    };
    if repo_meta.dev() != anc_meta.dev() {
        return Ok(None);
    }

    let Ok(ls_donor) = crate::engine::git_cli::git_captured(repo, &["ls-files", "-s", "-z"]) else {
        return Ok(None);
    };
    if ls_donor.status_code != 0 {
        return Ok(None);
    }
    let donor_entries = parse_ls_files_stage0(&ls_donor.stdout);
    if donor_entries.is_empty() {
        return Ok(None);
    }

    for (_, _, rel) in &donor_entries {
        if rel == ".gitmodules" || rel.ends_with("/.gitmodules") {
            return Ok(None);
        }
    }

    let Ok(status_donor) = crate::engine::git_cli::git_captured(
        repo,
        &["status", "--porcelain=v1", "-z", "--untracked-files=no"],
    ) else {
        return Ok(None);
    };
    if status_donor.status_code != 0 {
        return Ok(None);
    }
    let dirty_paths = parse_porcelain_dirty_paths_z(&status_donor.stdout);

    let mut donor_clean: HashMap<String, (String, String)> =
        HashMap::with_capacity(donor_entries.len());
    let mut probe_src: Option<PathBuf> = None;
    for (mode, oid, rel) in donor_entries {
        if dirty_paths.contains(&rel) || !matches!(mode.as_str(), "100644" | "100755") {
            continue;
        }
        if probe_src.is_none() {
            let cand = repo.join(&rel);
            if cand.is_file() {
                probe_src = Some(cand);
            }
        }
        donor_clean.insert(rel, (mode, oid));
    }
    let Some(probe_file) = probe_src else {
        return Ok(None);
    };

    // Probe APFS `clonefile(2)` once in `ancestor` before running any git write.
    let probe_dst = ancestor.join(format!(
        ".gp-cow-probe-{}-{}",
        std::process::id(),
        donor_clean.len()
    ));
    if !try_apfs_clone_regular_file(&probe_file, &probe_dst) {
        return Ok(None);
    }
    let _ = std::fs::remove_file(&probe_dst);

    // Not judged exactly as run: Manvi was asked about the plain `worktree add`.
    // This makes the same worktree in steps, in the folder this call makes, and
    // Manvi has no form for the steps that fill it.
    let mut no_checkout_args: Vec<&str> = vec!["worktree", "add"];
    if worktree_relative_paths_supported() {
        no_checkout_args.push("--relative-paths");
    }
    no_checkout_args.push("--no-checkout");
    if let Some(branch) = new_branch {
        no_checkout_args.push("-b");
        no_checkout_args.push(branch);
    } else if detach {
        no_checkout_args.push("--detach");
    }
    no_checkout_args.push(target_path);
    if let Some(start) = start_point {
        no_checkout_args.push(start);
    }
    git_text(repo, &no_checkout_args)?;
    git_made_it();

    let materialize = (|| -> Result<(), CommandError> {
        git_text(target, &["read-tree", "HEAD"])?;
        let ls_target = crate::engine::git_cli::git_captured(target, &["ls-files", "-s", "-z"])?;
        if ls_target.status_code != 0 {
            return Err("git ls-files failed in new worktree".to_string().into());
        }
        let target_entries = parse_ls_files_stage0(&ls_target.stdout);

        let mut created_dirs: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
        created_dirs.insert(target.to_path_buf());
        let mut need_checkout: Vec<String> = Vec::new();

        // Paths whose donor copy is clean and matches HEAD, minus the ones git
        // must write because checkout would not write the blob's bytes.
        let candidates: Vec<&str> = target_entries
            .iter()
            .filter(|(mode, oid, rel)| {
                matches!(mode.as_str(), "100644" | "100755")
                    && named_exactly_by_stdin_paths(rel)
                    && donor_clean
                        .get(rel)
                        .is_some_and(|(d_mode, d_oid)| d_mode == mode && d_oid == oid)
            })
            .map(|(_, _, rel)| rel.as_str())
            .collect();
        let converted = paths_converted_on_checkout(target, &candidates)?;
        let mut cloned: Vec<(String, String)> = Vec::with_capacity(candidates.len());

        for (mode, oid, rel) in target_entries {
            let can_clone = matches!(mode.as_str(), "100644" | "100755")
                && named_exactly_by_stdin_paths(&rel)
                && !converted.contains(&rel)
                && donor_clean
                    .get(&rel)
                    .is_some_and(|(d_mode, d_oid)| d_mode == &mode && d_oid == &oid);
            if !can_clone {
                need_checkout.push(rel);
                continue;
            }
            let dst = target.join(&rel);
            if let Some(parent) = dst.parent() {
                if !created_dirs.contains(parent) {
                    std::fs::create_dir_all(parent).map_err(|e| {
                        CommandError::from(format!("Cannot create '{}': {e}", parent.display()))
                    })?;
                    created_dirs.insert(parent.to_path_buf());
                }
            }
            let src = repo.join(&rel);
            if try_apfs_clone_regular_file(&src, &dst) {
                cloned.push((rel, oid));
            } else {
                need_checkout.push(rel);
            }
        }

        // `git status` calling the donor clean says its content converts back
        // to the blob, not that it is the bytes checkout writes here (a stat
        // cache can hide a copy written under older attributes). Hash each
        // clone as stored; any that is not the blob goes to git.
        for rel in clones_that_are_not_their_blob(target, &cloned)? {
            let _ = std::fs::remove_file(target.join(&rel));
            need_checkout.push(rel);
        }

        if need_checkout.len() > 512 {
            git_text(target, &["checkout", "-f", "-q", "HEAD"])?;
            return Ok(());
        }
        for chunk in need_checkout.chunks(128) {
            let mut args = Vec::with_capacity(4 + chunk.len());
            args.extend_from_slice(&["checkout-index", "-f", "-q", "--"]);
            for rel in chunk {
                args.push(rel.as_str());
            }
            git_text(target, &args)?;
        }

        let _ = crate::engine::git_cli::git_captured(target, &["update-index", "-q", "--refresh"]);
        let drifted =
            crate::engine::git_cli::git_captured(target, &["diff-files", "--name-only", "-z"])?;
        if drifted.status_code == 0 && !drifted.stdout.is_empty() {
            let mut heal_paths = Vec::new();
            for raw in drifted.stdout.split(|&b| b == 0) {
                if !raw.is_empty() {
                    if let Ok(rel) = std::str::from_utf8(raw) {
                        heal_paths.push(rel.to_string());
                    }
                }
            }
            if !heal_paths.is_empty() {
                for chunk in heal_paths.chunks(128) {
                    let mut args = Vec::with_capacity(4 + chunk.len());
                    args.extend_from_slice(&["checkout-index", "-f", "-q", "--"]);
                    for rel in chunk {
                        args.push(rel.as_str());
                    }
                    git_text(target, &args)?;
                }
                let _ = crate::engine::git_cli::git_captured(
                    target,
                    &["update-index", "-q", "--refresh"],
                );
            }
        }
        Ok(())
    })();

    if materialize.is_err() {
        // Self-heal in place via full checkout so a partial CoW materialization never fails worktree creation.
        git_text(target, &["checkout", "-f", "-q", "HEAD"])?;
    }

    Ok(Some(target_path.to_string()))
}

#[cfg(all(test, target_os = "macos"))]
#[path = "worktree_cow_tests.rs"]
mod cow_attribute_tests;

/// A worktree that exists, and what of its optional setup did not happen.
///
/// The worktree itself is the result: once `git worktree add` succeeded it is
/// on disk, so a later step failing must not read as "not created". But it
/// must not read as "fully set up" either — both errors were discarded, so a
/// `post_create` hook that failed (dependencies never installed) left a tree
/// that looked ready and was not.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorktreeCreated {
    pub path: String,
    /// Some build cache could not be copied from the main checkout, or could
    /// not be checked: each one named, with what was copied. A cache that
    /// failed is absent from the worktree, never half there.
    pub cache_error: Option<String>,
    /// Caches skipped for want of disk (free space below the floor, or a copy
    /// over the byte cap). Advice, not a failure: the worktree was made.
    #[serde(default)]
    pub low_disk: Option<crate::sysload::LowDisk>,
    /// The volume's free space could not be read, so nothing was skipped on
    /// its account and nothing is known to be plentiful.
    #[serde(default)]
    pub disk_unknown: bool,
    /// A Cargo `target` was not cloned because the build-cache clone budget
    /// was reached. Advice, not a failure: the worktree was made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clone_budget: Option<String>,
    /// A `post_create` hook failed, timed out, or was refused.
    pub hook_error: Option<String>,
    /// Hooks were asked for and the repository's file lists some that were not
    /// approved, so none ran. Not a failure: the worktree is as plain as one
    /// made without hooks, and this says why.
    #[serde(default)]
    pub hook_notice: Option<String>,
    /// What provisioning the DevMap store did: `not_requested` unless the
    /// caller asked for it, and never `provisioned` for a store that is not there.
    #[serde(default)]
    pub devmap: DevmapOutcome,
    /// Branch checked out in the created worktree, when known (`fork_worktree_extended`).
    #[serde(default)]
    pub branch: Option<String>,
    /// Commit OID at `HEAD` in the created worktree when provisioned (`fork_worktree_extended`).
    #[serde(default)]
    pub head_oid: Option<String>,
    /// True when uncommitted edits (tracked or untracked) were carried from a forked source lane.
    #[serde(default)]
    pub carried_uncommitted: bool,
    /// Most recent verified Claude Code session id found for the forked source checkout, if any.
    #[serde(default)]
    pub source_session_id: Option<String>,
}

/// Whether, and how, creating a worktree also seeds its DevMap store. Seeding
/// copies a database and syncs an overlay, so it is opt-in: [`Self::None`] is
/// what every caller that did not ask for it gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevmapMode {
    None,
    /// Copy (or CoW-clone) the anchor's store into the worktree.
    Copy,
    /// Publish an immutable `0444` shared base snapshot + `stack_lease.json`.
    Stacked,
    /// Point at the anchor's store (`base_store_ref.json`) instead of copying it.
    ZeroCopy,
}

/// What seeding a worktree's DevMap store actually did.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DevmapOutcome {
    #[default]
    NotRequested,
    Provisioned {
        zero_copy: bool,
    },
    Skipped {
        reason: String,
    },
    Failed {
        error: String,
    },
}

impl DevmapOutcome {
    fn from_provision(
        result: Result<crate::codeintel::DevmapWorktreeProvision, CommandError>,
    ) -> Self {
        match result {
            Ok(p) if p.seeded => Self::Provisioned {
                zero_copy: p.zero_copy_base_ref,
            },
            Ok(p) => Self::Skipped {
                reason: p.reason.unwrap_or_else(|| "not seeded".to_string()),
            },
            Err(error) => Self::Failed {
                error: error.into_message(),
            },
        }
    }

    /// A seeding that was asked for and did not leave a store.
    pub fn error(&self) -> Option<&str> {
        match self {
            Self::Failed { error } => Some(error),
            _ => None,
        }
    }
}

/// Creates a linked worktree with optional Copy-on-Write cache cloning and,
/// when `run_hooks` is set, the repository's approved `post_create` hooks.
pub fn add_worktree_extended(
    repo_path: &str,
    target_path: &str,
    new_branch: Option<&str>,
    start_point: Option<&str>,
    detach: bool,
    cow_caches: bool,
    run_hooks: bool,
) -> Result<WorktreeCreated, CommandError> {
    let selection = crate::engine::cow_clone::CacheSelection::for_new_worktree();
    add_worktree_cached(
        repo_path,
        target_path,
        new_branch,
        start_point,
        detach,
        cow_caches.then_some(&selection),
        run_hooks,
    )
}

/// A git write inside a multi-step worktree setup, handed to the command gate
/// before it runs. The arguments exclude the program (`git`). A refusal stops
/// the sequence; the engine never runs a git write nobody judged.
pub type GitWriteGate<'a> = &'a mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>;

/// Creates a linked worktree with optional Copy-on-Write cache cloning, its
/// DevMap state as `devmap` asks (a CoW-cloned store, the zero-copy pointer
/// `base_store_ref.json`, or none), optional DevMap-guided `--cone` sparse
/// checkout paths, and approved `post_create` hooks.
/// `gate` judges every git write of the sparse sequence (the plain add is
/// judged by the caller before this is called).
#[allow(clippy::too_many_arguments)]
pub fn add_worktree_configured(
    repo_path: &str,
    target_path: &str,
    new_branch: Option<&str>,
    start_point: Option<&str>,
    detach: bool,
    cow_caches: bool,
    run_hooks: bool,
    devmap: DevmapMode,
    sparse_paths: Option<&[String]>,
    gate: GitWriteGate<'_>,
) -> Result<WorktreeCreated, CommandError> {
    // A sparse cone gets DevMap state either way: the pointer when asked for
    // it, otherwise a local CoW store (see `add_sparse_worktree_zero_copy`).
    let zero_copy_devmap = matches!(devmap, DevmapMode::ZeroCopy | DevmapMode::Stacked);
    let cleaned_sparse: Vec<String> = sparse_paths
        .unwrap_or(&[])
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if !cleaned_sparse.is_empty() {
        let sparse = add_sparse_worktree_zero_copy_optional_branch(
            repo_path,
            target_path,
            new_branch,
            start_point,
            detach,
            &cleaned_sparse,
            cow_caches,
            zero_copy_devmap,
            false,
            gate,
        )?;
        let mut created = WorktreeCreated {
            path: sparse.path,
            cache_error: sparse.cache_error,
            low_disk: None,
            disk_unknown: false,
            clone_budget: None,
            hook_error: None,
            hook_notice: None,
            devmap: sparse.devmap,
            branch: None,
            head_oid: None,
            carried_uncommitted: false,
            source_session_id: None,
        };
        if run_hooks {
            let repo = validate_repo(repo_path)?;
            let branch_name = new_branch.unwrap_or("");
            match run_repo_hooks(
                &repo,
                Path::new(&created.path),
                "post_create",
                &[
                    ("WAYLODE_BRANCH", branch_name),
                    ("WAYLODE_WORKTREE_PATH", &created.path),
                    ("GITPULSE_BRANCH", branch_name),
                    ("GITPULSE_WORKTREE_PATH", &created.path),
                ],
            ) {
                Ok(outcome) => created.hook_notice = outcome.skipped,
                Err(e) => created.hook_error = Some(e.into_message()),
            }
        }
        return Ok(created);
    }

    let selection = crate::engine::cow_clone::CacheSelection::for_new_worktree();
    add_worktree_with_devmap(
        repo_path,
        target_path,
        new_branch,
        start_point,
        detach,
        cow_caches.then_some(&selection),
        run_hooks,
        devmap,
    )
}

/// [`add_worktree_extended`] with the cache copy's selection (bounds and
/// free-space reader) given, or `None` for no caches. It seeds no DevMap store:
/// use [`add_worktree_with_devmap`] to ask for one.
pub fn add_worktree_cached(
    repo_path: &str,
    target_path: &str,
    new_branch: Option<&str>,
    start_point: Option<&str>,
    detach: bool,
    caches: Option<&crate::engine::cow_clone::CacheSelection>,
    run_hooks: bool,
) -> Result<WorktreeCreated, CommandError> {
    add_worktree_with_devmap(
        repo_path,
        target_path,
        new_branch,
        start_point,
        detach,
        caches,
        run_hooks,
        DevmapMode::None,
    )
}

/// [`add_worktree_cached`] that also seeds the new worktree's DevMap store as
/// `devmap` says, in parallel with the cache copy, and reports what that did in
/// [`WorktreeCreated::devmap`]: a seeding that failed is `failed` with its
/// error, never a silent success.
#[allow(clippy::too_many_arguments)]
pub fn add_worktree_with_devmap(
    repo_path: &str,
    target_path: &str,
    new_branch: Option<&str>,
    start_point: Option<&str>,
    detach: bool,
    caches: Option<&crate::engine::cow_clone::CacheSelection>,
    run_hooks: bool,
    devmap: DevmapMode,
) -> Result<WorktreeCreated, CommandError> {
    make_worktree(
        repo_path,
        target_path,
        new_branch,
        start_point,
        detach,
        caches,
        run_hooks,
        devmap,
        TargetDir::Any,
        &mut None,
    )
}

/// [`add_worktree_with_devmap`] for a caller that may have to undo it with
/// [`undo_new_worktree`]. `made` is `Some` exactly when git made the worktree,
/// whatever this returns, and lists what was put in it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn make_worktree(
    repo_path: &str,
    target_path: &str,
    new_branch: Option<&str>,
    start_point: Option<&str>,
    detach: bool,
    caches: Option<&crate::engine::cow_clone::CacheSelection>,
    run_hooks: bool,
    devmap: DevmapMode,
    dir: TargetDir,
    made: &mut Option<MadeWorktree>,
) -> Result<WorktreeCreated, CommandError> {
    let result = make_worktree_steps(
        repo_path,
        target_path,
        new_branch,
        start_point,
        detach,
        caches,
        run_hooks,
        devmap,
        dir,
        made,
    );
    if let Some(made) = made {
        made.note_tip();
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn make_worktree_steps(
    repo_path: &str,
    target_path: &str,
    new_branch: Option<&str>,
    start_point: Option<&str>,
    detach: bool,
    caches: Option<&crate::engine::cow_clone::CacheSelection>,
    run_hooks: bool,
    devmap: DevmapMode,
    dir: TargetDir,
    made: &mut Option<MadeWorktree>,
) -> Result<WorktreeCreated, CommandError> {
    let path = add_worktree_noting(
        repo_path,
        target_path,
        new_branch,
        start_point,
        detach,
        dir,
        made,
    )?;
    let mut created = WorktreeCreated {
        path,
        cache_error: None,
        low_disk: None,
        disk_unknown: false,
        clone_budget: None,
        hook_error: None,
        hook_notice: None,
        devmap: DevmapOutcome::NotRequested,
        branch: None,
        head_oid: None,
        carried_uncommitted: false,
        source_session_id: None,
    };
    let target = Path::new(&created.path);
    let anchor = resolve_worktree_family(repo_path, &created.path)
        .ok()
        .map(|f| f.anchor)
        .unwrap_or_else(|| Path::new(repo_path).to_path_buf());
    let free_space = caches.map_or(
        crate::sysload::free_bytes as crate::sysload::FreeSpace,
        |s| s.free_space,
    );
    let low_space = matches!(devmap, DevmapMode::Copy | DevmapMode::Stacked)
        && matches!(
            crate::engine::cow_clone::read_free(free_space, target),
            crate::sysload::Reading::Value(left) if left < crate::sysload::LOW_DISK_FLOOR
        );
    let provision = || match devmap {
        DevmapMode::None => DevmapOutcome::NotRequested,
        DevmapMode::Stacked => {
            let stacked = DevmapOutcome::from_provision(
                crate::codeintel::provision_worktree_devmap_stacked(&anchor, target),
            );
            match stacked {
                outcome @ DevmapOutcome::Provisioned { .. } => outcome,
                DevmapOutcome::Skipped { reason } | DevmapOutcome::Failed { error: reason } => {
                    log::info!(
                        target: "worktree",
                        "stacked DevMap lease unavailable for {} ({reason}); falling back to Copy",
                        target.display()
                    );
                    if low_space {
                        DevmapOutcome::Skipped {
                            reason: "skipped local devmap clone fallback under low disk"
                                .to_string(),
                        }
                    } else {
                        DevmapOutcome::from_provision(crate::codeintel::provision_worktree_devmap(
                            &anchor, target,
                        ))
                    }
                }
                DevmapOutcome::NotRequested => DevmapOutcome::NotRequested,
            }
        }
        DevmapMode::ZeroCopy => DevmapOutcome::from_provision(
            crate::codeintel::provision_worktree_devmap_zero_copy(&anchor, target),
        ),
        DevmapMode::Copy if low_space => DevmapOutcome::Skipped {
            reason: "skipped local devmap clone under low disk".to_string(),
        },
        DevmapMode::Copy => DevmapOutcome::from_provision(
            crate::codeintel::provision_worktree_devmap(&anchor, target),
        ),
    };
    let mut placed = Vec::new();
    if let Some(selection) = caches {
        let repo = validate_repo(repo_path)?;
        let (cache_outcome, devmap_outcome) = std::thread::scope(|scope| {
            // A new thread starts in the process default class; both tasks are
            // part of the creation that asked for them.
            let cache_task = scope.spawn(crate::engine::process::carry_admission(|| {
                clone_ignored_caches(&repo, target, selection)
            }));
            let devmap_task = scope.spawn(crate::engine::process::carry_admission(provision));
            let devmap_outcome = devmap_task
                .join()
                .unwrap_or_else(|_| DevmapOutcome::Failed {
                    error: "devmap provisioning worker panicked".to_string(),
                });
            let cache_outcome = cache_task
                .join()
                .unwrap_or_else(|_| Err(CommandError::plain("cache clone worker panicked")));
            (cache_outcome, devmap_outcome)
        });
        created.devmap = devmap_outcome;
        match cache_outcome {
            Ok(report) => {
                created.cache_error = report.error();
                created.low_disk = report.low_disk;
                created.disk_unknown = report.disk_unknown;
                created.clone_budget = report.clone_budget;
                placed = report.placed;
            }
            Err(error) => created.cache_error = Some(error.into_message()),
        }
    } else {
        created.devmap = provision();
        // No caches were asked for, but `.worktreeinclude` is the repository's
        // own list of local files, which every worktree gets.
        let repo = validate_repo(repo_path)?;
        let report = crate::engine::cow_clone::copy_worktree_include(
            &repo,
            target,
            &crate::engine::cow_clone::CacheSelection::for_new_worktree(),
        );
        created.cache_error = report.error();
        created.low_disk = report.low_disk;
        placed = report.placed;
    }
    if let Some(made) = made {
        for (path, until) in placed {
            made.place(path, until);
        }
        if devmap != DevmapMode::None {
            made.place_devmap();
        }
    }
    if run_hooks {
        let repo = validate_repo(repo_path)?;
        let branch_name = new_branch.unwrap_or("");
        match run_repo_hooks(
            &repo,
            target,
            "post_create",
            &[
                ("WAYLODE_BRANCH", branch_name),
                ("WAYLODE_WORKTREE_PATH", &created.path),
                ("GITPULSE_BRANCH", branch_name),
                ("GITPULSE_WORKTREE_PATH", &created.path),
            ],
        ) {
            Ok(outcome) => created.hook_notice = outcome.skipped,
            Err(e) => created.hook_error = Some(e.into_message()),
        }
    }
    Ok(created)
}

const MAX_FORK_UNTRACKED_FILES: usize = 2_000;
const MAX_FORK_UNTRACKED_BYTES: usize = 64 * 1024 * 1024;

struct CapturedUntrackedFile {
    rel: PathBuf,
    bytes: Vec<u8>,
    #[cfg(unix)]
    mode: u32,
}

fn is_machine_owned_untracked_path(rel: &Path) -> bool {
    let mut comps = rel.components();
    let Some(std::path::Component::Normal(first)) = comps.next() else {
        return false;
    };
    if first == ".devmap" {
        return true;
    }
    if first == ".gitpulse" {
        return matches!(
            comps.next(),
            Some(std::path::Component::Normal(second)) if second == "worktrees"
        );
    }
    if first == ".devcouncil" {
        let is_user_config = matches!(
            (comps.next(), comps.next()),
            (Some(std::path::Component::Normal(file)), None)
                if file == "config.yaml" || file == "config.yml"
        );
        return !is_user_config;
    }
    false
}

fn capture_untracked_files(source: &Path) -> Result<Vec<CapturedUntrackedFile>, CommandError> {
    let raw = git_text(
        source,
        &["ls-files", "--others", "--exclude-standard", "-z"],
    )?;
    let mut out = Vec::new();
    let mut total_bytes: usize = 0;

    for rel_str in raw.split('\0').filter(|s| !s.is_empty()) {
        let rel = Path::new(rel_str);
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(part) if part != ".git"))
        {
            return Err(format!("Cannot fork worktree: unsafe untracked path {rel_str:?}.").into());
        }
        if is_machine_owned_untracked_path(rel) {
            continue;
        }
        if out.len() >= MAX_FORK_UNTRACKED_FILES {
            return Err(format!(
                "Cannot fork worktree: source lane has more than {MAX_FORK_UNTRACKED_FILES} untracked files."
            )
            .into());
        }
        let abs = source.join(rel);
        let meta = std::fs::symlink_metadata(&abs).map_err(|e| {
            CommandError::from(format!(
                "Cannot fork worktree: failed to inspect untracked file {rel_str:?}: {e}"
            ))
        })?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let size = usize::try_from(meta.len()).unwrap_or(usize::MAX);
        if total_bytes.saturating_add(size) > MAX_FORK_UNTRACKED_BYTES {
            return Err(format!(
                "Cannot fork worktree: untracked files exceed {} MiB.",
                MAX_FORK_UNTRACKED_BYTES / (1024 * 1024)
            )
            .into());
        }
        let bytes = std::fs::read(&abs).map_err(|e| {
            CommandError::from(format!(
                "Cannot fork worktree: failed to read untracked file {rel_str:?}: {e}"
            ))
        })?;
        total_bytes = total_bytes.saturating_add(bytes.len());
        #[cfg(unix)]
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            meta.permissions().mode()
        };
        out.push(CapturedUntrackedFile {
            rel: rel.to_path_buf(),
            bytes,
            #[cfg(unix)]
            mode,
        });
    }
    Ok(out)
}

fn restore_untracked_files(
    target: &Path,
    files: &[CapturedUntrackedFile],
) -> Result<(), CommandError> {
    for file in files {
        let dest = target.join(&file.rel);
        if let Ok(meta) = std::fs::symlink_metadata(&dest) {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(format!(
                    "Untracked path '{}' already exists as a non-regular entry in the fork worktree.",
                    file.rel.display()
                )
                .into());
            }
            let existing = std::fs::read(&dest).map_err(|e| {
                CommandError::from(format!(
                    "Failed to inspect existing path '{}' in fork worktree: {e}",
                    file.rel.display()
                ))
            })?;
            if existing == file.bytes {
                continue;
            }
            return Err(format!(
                "Copying untracked file '{}' conflicted with existing content in the fork worktree.",
                file.rel.display()
            )
            .into());
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                CommandError::from(format!(
                    "Failed to create directory '{}' for forked file '{}': {e}",
                    parent.display(),
                    file.rel.display()
                ))
            })?;
        }
        std::fs::write(&dest, &file.bytes).map_err(|e| {
            CommandError::from(format!(
                "Failed to copy untracked file '{}' into fork worktree: {e}",
                file.rel.display()
            ))
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = std::fs::Permissions::from_mode(file.mode);
            let _ = std::fs::set_permissions(&dest, perms);
        }
    }
    Ok(())
}

fn resolve_fork_base_record(
    anchor: &Path,
    source_wt: &Path,
    source_head_oid: &str,
) -> Result<Option<(String, String)>, CommandError> {
    if let Some(existing) = read_base_record(source_wt)? {
        return Ok(Some(existing));
    }
    if let Ok(default) = crate::engine::git_reader::compute_default_base(anchor).checked() {
        if let Some((default_branch, default_ref)) = default.base {
            let head_ref = format!("refs/heads/{default_branch}");
            if let Ok(raw_oid) = git_text(anchor, &["merge-base", &head_ref, source_head_oid])
                .or_else(|_| git_text(anchor, &["merge-base", &default_ref, source_head_oid]))
            {
                let oid = raw_oid.trim();
                if is_full_oid(oid) && validate_ref_name(&default_branch).is_ok() {
                    return Ok(Some((default_branch, oid.to_ascii_lowercase())));
                }
            }
        }
    }
    if let Ok(Some(source_branch)) = crate::engine::git_reader::head_branch(source_wt) {
        if validate_ref_name(&source_branch).is_ok() {
            return Ok(Some((source_branch, source_head_oid.to_ascii_lowercase())));
        }
    }
    Ok(None)
}

/// Undoes a fork that failed after git made it, and says what is still there.
/// The branch goes only with the worktree, and only while nobody has committed
/// on it.
fn teardown_failed_fork(
    repo_path: &str,
    made: &MadeWorktree,
    new_branch: Option<&str>,
    gate: GitWriteGate<'_>,
) -> Option<String> {
    let mut judge =
        |command: &HostCommand| gate(&command.args()).map_err(CommandError::into_message);
    if let Err(why) = undo_new_worktree(repo_path, made, new_branch, &mut judge) {
        return Some(format!(
            "worktree {} was kept: {}",
            made.path,
            why.message()
        ));
    }
    let branch = new_branch?;
    made.branch_unmoved(Path::new(repo_path), branch)
        .and_then(|()| {
            gate(&GateArgv::plain_args(&["branch", "-D", branch]))
                .and_then(|()| GitWriter::delete_branch(repo_path, branch, true).map(drop))
                .map_err(CommandError::into_message)
        })
        .err()
        .map(|why| format!("the worktree was removed, but branch {branch} was kept: {why}"))
}

/// Forks an existing checkout/lane (`source_worktree_path`) into a new linked
/// worktree at `target_path` at the source lane's exact `HEAD`, carrying
/// tracked staged+unstaged edits via `git stash create` + `git stash apply --index`
/// (leaving the source working tree and `refs/stash` untouched) and copying
/// bounded non-ignored untracked files.
///
/// Stated rollback rule: if carrying uncommitted changes conflicts or setup
/// fails after creation, the fork worktree is reset clean (`stash::apply_oid_with_gate`)
/// and removed along with its newly created branch, reporting the conflict reason.
/// It is kept, and the error says so, when it holds files this call did not
/// put there, or edits already carried into it ([`undo_new_worktree`]).
#[allow(clippy::too_many_arguments)]
pub fn fork_worktree_extended(
    repo_path: &str,
    source_worktree_path: &str,
    target_path: &str,
    new_branch: Option<&str>,
    cow_caches: bool,
    run_hooks: bool,
    devmap: DevmapMode,
    gate: GitWriteGate<'_>,
) -> Result<WorktreeCreated, CommandError> {
    // Do NOT hold `repo_mutation_lock` across this function: `stash_create_with_gate`,
    // `add_worktree_configured`, `apply_oid_with_gate`, `remove_worktree`, and
    // `delete_branch` each acquire the shared per-repo mutex internally.
    let family = resolve_worktree_family(repo_path, source_worktree_path)?;
    let source_wt = family.worktree;
    let source_head_oid = git_text(&source_wt, &["rev-parse", "--verify", "HEAD"])
        .map_err(|e| {
            e.wrap(|msg| format!("Cannot fork worktree without a valid HEAD commit: {msg}"))
        })?
        .trim()
        .to_ascii_lowercase();
    if !is_full_oid(&source_head_oid) {
        return Err(format!("Unexpected HEAD commit id {source_head_oid:?}.").into());
    }

    let base_record = resolve_fork_base_record(&family.anchor, &source_wt, &source_head_oid)?;
    let source_wt_str = source_wt.to_string_lossy().into_owned();
    let stash_oid = crate::engine::stash::stash_create_with_gate(&source_wt_str, gate)?;
    let untracked = capture_untracked_files(&source_wt)?;

    let detach = new_branch.is_none();
    let add_argv = add_worktree_argv_configured(
        target_path,
        new_branch,
        Some(&source_head_oid),
        detach,
        false,
    );
    gate(&add_argv.args())?;

    let selection = crate::engine::cow_clone::CacheSelection::for_new_worktree();
    let mut made = None;
    let result = make_worktree(
        repo_path,
        target_path,
        new_branch,
        Some(&source_head_oid),
        detach,
        cow_caches.then_some(&selection),
        run_hooks,
        devmap,
        TargetDir::NewOrEmpty,
        &mut made,
    );
    let Some(made) = made else {
        // Git made nothing, so there is nothing to undo.
        return result;
    };
    let fail_with_teardown = |reason: CommandError, gate: GitWriteGate<'_>| -> CommandError {
        match teardown_failed_fork(repo_path, &made, new_branch, gate) {
            None => reason.wrap(|reason| format!("{reason} The fork worktree was removed.")),
            Some(kept) => reason.wrap(|reason| format!("{reason} ({kept})")),
        }
    };
    let mut created = match result {
        Ok(created) => created,
        Err(error) => return Err(fail_with_teardown(error, gate)),
    };

    if let Some(hook_err) = created.hook_error.take() {
        return Err(fail_with_teardown(
            CommandError::plain(format!("Fork post_create hook failed: {hook_err}")),
            gate,
        ));
    }

    if let Some((ref base_branch, ref base_oid)) = base_record {
        if let Err(err) = write_base_record(Path::new(&created.path), base_branch, base_oid) {
            return Err(fail_with_teardown(err, gate));
        }
    }

    if let Some(ref oid) = stash_oid {
        if let Err(err) = crate::engine::stash::apply_oid_with_gate(&created.path, oid, gate) {
            return Err(fail_with_teardown(
                CommandError::plain(err.to_string()),
                gate,
            ));
        }
    }

    if !untracked.is_empty() {
        if let Err(err) = restore_untracked_files(Path::new(&created.path), &untracked) {
            return Err(fail_with_teardown(err, gate));
        }
    }

    created.branch = new_branch.map(str::to_string);
    created.head_oid = Some(source_head_oid);
    created.carried_uncommitted = stash_oid.is_some() || !untracked.is_empty();
    Ok(created)
}

/// Outcome of merging a worktree branch and tearing down the worktree directory.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MergeTeardownResult {
    /// The merge landed on the target. An `Ok` result is only ever one that
    /// did; a merge that did not land is a [`MergeTeardownError`].
    pub merged: bool,
    pub merged_branch: String,
    pub target_branch: String,
    pub commits_merged: usize,
    /// The target's tip before the merge.
    pub before_oid: String,
    /// The target's tip after the merge, as read back. `None` only when git
    /// could not answer after a merge that had landed; the worktree is then
    /// kept and `removal_error` says so.
    pub after_oid: Option<String>,
    /// Where the lane was cut from, when [`write_base_record`] recorded it.
    pub base_oid: Option<String>,
    /// False when the merge landed but the worktree is still there; the
    /// reason is `removal_error`. This is a cleanup left to do, not a failed
    /// merge.
    pub worktree_removed: bool,
    pub removal_error: Option<String>,
    pub branch_deleted: bool,
    /// Why the branch is still there. Always set when `branch_deleted` is
    /// false.
    pub branch_error: Option<String>,
    /// A `post_merge` hook failed, timed out, or was refused. The merge and
    /// the teardown had already happened; this says the cleanup after them
    /// did not, where it used to be discarded.
    pub hook_error: Option<String>,
    /// Hooks the repository lists that were not approved, so did not run.
    #[serde(default)]
    pub hook_notice: Option<String>,
    /// The worktree is gone as far as git is concerned (`worktree_removed` is
    /// true), but the files moved aside for deletion could not all be deleted,
    /// or a leftover from an earlier teardown could not be cleared. Names the
    /// path. The next teardown retries it.
    #[serde(default)]
    pub cleanup_error: Option<String>,
    /// Leftovers of earlier teardowns the sweep before this one could not
    /// clear (a symlink, a directory held back, one that would not delete),
    /// and a cap that was hit. About the repository, not about this removal,
    /// so they are not in `cleanup_error`. Bounded: at most 17 short notes.
    #[serde(default)]
    pub sweep_problems: Vec<String>,
    /// The commit the target ref points at after this call, when the merge
    /// was computed in the object database. Absent for the in-checkout fallback.
    #[serde(default)]
    pub candidate_oid: Option<String>,
    /// The main checkout's files were moved to that commit.
    #[serde(default)]
    pub checkout_advanced: bool,
    /// This git has no `merge-tree` write, so the lane was merged in the checkout.
    #[serde(default)]
    pub checkout_fallback: bool,
    /// Why the checkout was left where it was, or that the fallback ran.
    /// Shown to the person. Contains `checkout not advanced` when the ref
    /// moved and the files did not.
    #[serde(default)]
    pub checkout_note: Option<String>,
}

/// Why a merge and teardown did not merge. It crosses the IPC boundary as
/// `{code, message, ...}`: every variant carries a `message` fit to show, and
/// the code is what a caller (the wave) branches on.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum MergeTeardownError {
    /// The merge conflicted. `rolled_back` says the main checkout is as it
    /// was; when false, `rollback_error` names what was left parked there.
    Conflict {
        message: String,
        paths: Vec<String>,
        total: usize,
        rolled_back: bool,
        rollback_error: Option<String>,
        /// The merge-tree tree, when the conflict was found in the object
        /// database and no worktree was touched. Absent for the in-checkout path.
        #[serde(default)]
        candidate: Option<String>,
    },
    /// The branch is not at the commit the caller checked. Nothing was merged.
    Moved {
        message: String,
        branch: String,
        expected: String,
        actual: String,
    },
    /// The worktree was cut from a branch or a base the target no longer is.
    BaseMismatch {
        message: String,
        base_branch: String,
        target_branch: String,
        base_oid: String,
    },
    /// A squash is staged in the main checkout and not committed: this
    /// merge's own commit step failed, or an earlier one's did.
    SquashParked { message: String },
    /// Refused or failed before anything was merged.
    Refused { message: String },
    /// The candidate commit was built and rejected before the target moved.
    CandidateFailed { message: String, candidate: String },
    /// Nothing was merged or moved because a checkout with the target, or a
    /// hook the object-database commit would skip, makes it unsafe. `path`
    /// names the checkout when one is the cause. The wave holds the task.
    Held {
        reason: crate::engine::merge_tree::HeldReason,
        message: String,
        path: Option<String>,
    },
    /// The wave needs `merge-tree --write-tree` (git 2.38+) and this git
    /// lacks it. Nothing was merged.
    WriteTreeUnavailable { message: String },
}

impl MergeTeardownError {
    pub fn message(&self) -> &str {
        match self {
            Self::Conflict { message, .. }
            | Self::Moved { message, .. }
            | Self::BaseMismatch { message, .. }
            | Self::SquashParked { message }
            | Self::Refused { message }
            | Self::CandidateFailed { message, .. }
            | Self::Held { message, .. }
            | Self::WriteTreeUnavailable { message } => message,
        }
    }
}

impl std::fmt::Display for MergeTeardownError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for MergeTeardownError {}

impl From<String> for MergeTeardownError {
    fn from(message: String) -> Self {
        Self::Refused { message }
    }
}

/// This error is its own wire type (`{code, message, ...}`), never an
/// `IpcError`, so a kind has nowhere to go: the text is what it carries.
impl From<CommandError> for MergeTeardownError {
    fn from(error: CommandError) -> Self {
        Self::Refused {
            message: error.into_message(),
        }
    }
}

/// Written into a lane's private Git directory when it is provisioned: the
/// branch it was cut from and that branch's tip then, as `<branch>\n<oid>\n`.
pub const BASE_RECORD: &str = "gitpulse-base";

/// In a worktree's private git directory: Waylode created it, on this branch.
/// `git worktree remove` takes it with the rest of that directory.
const CREATED_RECORD: &str = "waylode-created";

/// Records that Waylode created `worktree`. Best effort: without it the
/// worktree is only never taken back on a timer.
fn record_created(worktree: &Path, branch: Option<&str>) {
    let Some(branch) = branch else { return };
    let written = resolve_git_dir(worktree).and_then(|dir| {
        std::fs::write(dir.join(CREATED_RECORD), format!("{branch}\n"))
            .map_err(|e| CommandError::from(e.to_string()))
    });
    if let Err(error) = written {
        log::warn!(
            "{} was created but could not be recorded as Waylode's: {}",
            worktree.display(),
            error.message()
        );
    }
}

/// The branch [`record_created`] wrote, when the worktree is still on it.
pub(crate) fn created_record(worktree: &Path) -> Option<String> {
    let dir = resolve_git_dir(worktree).ok()?;
    let text = std::fs::read_to_string(dir.join(CREATED_RECORD)).ok()?;
    let branch = text.trim();
    let on = crate::engine::git_reader::head_branch(worktree).ok()??;
    (!branch.is_empty() && on == branch).then(|| branch.to_string())
}

/// Records where `worktree` was cut from, next to the other per-worktree
/// state, never in its files where `git status` would show it.
pub fn write_base_record(worktree: &Path, branch: &str, oid: &str) -> Result<(), CommandError> {
    validate_ref_name(branch)?;
    if !is_full_oid(oid) {
        return Err(
            format!("{oid} is not a full commit id, so it is not recorded as a base").into(),
        );
    }
    let dir = resolve_git_dir(worktree)?;
    std::fs::write(dir.join(BASE_RECORD), format!("{branch}\n{oid}\n"))
        .map_err(|e| {
            format!(
                "could not write {BASE_RECORD} for {}: {e}",
                worktree.display()
            )
        })
        .map_err(CommandError::from)
}

/// The `(branch, oid)` [`write_base_record`] recorded. `None` when there is
/// no record (a lane made before it existed, or by the Worktrees panel). A
/// record that is there and cannot be read is an error, not "no record": a
/// check that could not run must not pass as one that did.
#[doc(hidden)]
pub fn read_base_record(worktree: &Path) -> Result<Option<(String, String)>, CommandError> {
    let path = resolve_git_dir(worktree)?.join(BASE_RECORD);
    let raw = match std::fs::read(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("could not read {}: {e}", path.display()).into()),
    };
    let corrupt = |why: &str| format!("{} is not a branch and a commit id: {why}", path.display());
    if raw.len() > 4096 {
        return Err(corrupt("it is far larger than it should be").into());
    }
    let text = String::from_utf8(raw).map_err(|_| corrupt("it is not text"))?;
    let mut lines = text.lines().map(str::trim);
    let (Some(branch), Some(oid), None) = (lines.next(), lines.next(), lines.next()) else {
        return Err(corrupt("it does not have exactly two lines").into());
    };
    validate_ref_name(branch).map_err(|e| corrupt(e.message()))?;
    // A full id only: an abbreviation is whatever git resolves it to today.
    if !is_full_oid(oid) {
        return Err(corrupt("the commit id is not a full 40 or 64 character hex id").into());
    }
    Ok(Some((branch.to_string(), oid.to_ascii_lowercase())))
}

/// How many times the removal of a merged worktree is tried. A scanner or an
/// indexer holding a file open (Windows) fails the first try and lets go.
const MAX_REMOVE_ATTEMPTS: usize = 3;
/// Waits before the second and third try.
const REMOVE_BACKOFF: [Duration; MAX_REMOVE_ATTEMPTS - 1] =
    [Duration::from_millis(100), Duration::from_millis(300)];

/// Merges a worktree branch into target_branch (defaulting to the repository's default branch),
/// tears down the worktree, and prunes the merged branch.
///
/// The merge is computed in the object database (`merge-tree`, then
/// `commit-tree` when a new commit is needed, then a compare-and-swap
/// `update-ref`). The main checkout is moved to that commit only when it is
/// clean and already on the target. Below git 2.38 the same call merges in
/// the checkout instead, through [`merge_teardown_argv`], and restores that
/// checkout when the merge fails. The wave passes `require_write_tree` and
/// refuses rather than taking that fallback.
///
/// `gate` is asked about each git command before it runs, with git's
/// arguments as they actually run (no leading `git`): the object-database
/// steps, or on the fallback the merge of *this worktree's* branch, the
/// squash commit, and in either case the forced worktree removal and the
/// branch deletion. The caller used to ask once, up front, about
/// `merge --ff-only <target>` — a command this never ran, and spelled without
/// the program, so it was judged as a program named `merge` — and the three
/// later mutations were not asked about at all. Restoring an in-checkout
/// merge that conflicted is asked about too (`merge --abort`, or
/// `reset --merge` for a squash). A refusal is honoured: nothing is run, and
/// the error is a `Conflict` with `rolled_back: false` carrying the gate's
/// reason, leaving the checkout parked for a person. A conflict found by
/// `merge-tree` never starts that merge, so there is nothing to roll back.
///
/// `expected_tip` is the commit the caller verified the branch at. When it is
/// given and the branch is anywhere else under the lock, nothing is merged.
///
/// The removal holds the repository lock across a rename, not a recursive
/// delete: the worktree directory is moved aside and its record removed under
/// the lock, and the files are deleted after it is released (see
/// [`remove_worktree_split`]). The gate is still asked about
/// `worktree remove --force <wt>`: the effect is the same and no new git verb
/// runs. A delete that fails leaves `worktree_removed: true` and a
/// `cleanup_error` naming the path; the next teardown's sweep retries it.
///
/// The result is `Err` only while nothing has landed. A merge that did land
/// is `Ok` whatever happens to the cleanup after it: a worktree or branch
/// that could not be removed is `worktree_removed: false` / `branch_deleted:
/// false` with the reason, never a "not merged".
pub fn merge_and_teardown_worktree(
    repo_path: &str,
    worktree_path: &str,
    target_branch: Option<&str>,
    squash: bool,
    expected_tip: Option<&str>,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<MergeTeardownResult, MergeTeardownError> {
    merge_and_teardown_requiring(
        repo_path,
        worktree_path,
        target_branch,
        squash,
        expected_tip,
        false,
        gate,
    )
}

/// [`merge_and_teardown_worktree`] for the wave, which refuses below git 2.38
/// instead of merging in the checkout. `require_write_tree` false is the panel.
pub fn merge_and_teardown_requiring(
    repo_path: &str,
    worktree_path: &str,
    target_branch: Option<&str>,
    squash: bool,
    expected_tip: Option<&str>,
    require_write_tree: bool,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<MergeTeardownResult, MergeTeardownError> {
    merge_and_teardown_verified(
        repo_path,
        worktree_path,
        target_branch,
        squash,
        expected_tip,
        require_write_tree,
        None,
        gate,
    )
}

/// [`merge_and_teardown_requiring`] with a candidate check. `verify`, when
/// set, sees a detached scratch of the candidate and may reject it before
/// the target ref moves. The wait is not held under the repository lock.
#[allow(clippy::too_many_arguments)]
pub(crate) fn merge_and_teardown_verified(
    repo_path: &str,
    worktree_path: &str,
    target_branch: Option<&str>,
    squash: bool,
    expected_tip: Option<&str>,
    require_write_tree: bool,
    verify: Option<&mut crate::engine::merge_tree::CandidateVerifier<'_>>,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<MergeTeardownResult, MergeTeardownError> {
    merge_and_teardown_configured(
        repo_path,
        worktree_path,
        target_branch,
        squash,
        expected_tip,
        crate::engine::merge_tree::IntegrateConfig {
            require_write_tree,
            write_tree: crate::engine::merge_tree::WriteTreeMode::Detect,
        },
        verify,
        gate,
        &mut std::thread::sleep,
        &mut delete_dir_tree,
    )
}

/// [`merge_and_teardown_worktree`] with the wait between removal attempts
/// passed in, so a test does not sleep through the backoff.
#[cfg(test)]
fn merge_and_teardown_with(
    repo_path: &str,
    worktree_path: &str,
    target_branch: Option<&str>,
    squash: bool,
    expected_tip: Option<&str>,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
    sleep: &mut dyn FnMut(Duration),
) -> Result<MergeTeardownResult, MergeTeardownError> {
    merge_and_teardown_with_seams(
        repo_path,
        worktree_path,
        target_branch,
        squash,
        expected_tip,
        gate,
        sleep,
        &mut delete_dir_tree,
    )
}

/// [`merge_and_teardown_with`] with the deletion of the moved-aside worktree
/// passed in as well (`delete_aside`), so a test can hold it open and look at
/// what else can run meanwhile.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn merge_and_teardown_with_seams(
    repo_path: &str,
    worktree_path: &str,
    target_branch: Option<&str>,
    squash: bool,
    expected_tip: Option<&str>,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
    sleep: &mut dyn FnMut(Duration),
    delete_aside: &mut dyn FnMut(&Path) -> std::io::Result<()>,
) -> Result<MergeTeardownResult, MergeTeardownError> {
    merge_and_teardown_configured(
        repo_path,
        worktree_path,
        target_branch,
        squash,
        expected_tip,
        crate::engine::merge_tree::IntegrateConfig::default(),
        None,
        gate,
        sleep,
        delete_aside,
    )
}

/// [`merge_and_teardown_with_seams`] with the integrator and an optional
/// candidate check. `verify` sees a detached scratch worktree of the candidate
/// commit and may reject it before the target ref moves.
#[allow(clippy::too_many_arguments)]
pub(crate) fn merge_and_teardown_configured(
    repo_path: &str,
    worktree_path: &str,
    target_branch: Option<&str>,
    squash: bool,
    expected_tip: Option<&str>,
    config: crate::engine::merge_tree::IntegrateConfig,
    verify: Option<&mut crate::engine::merge_tree::CandidateVerifier<'_>>,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
    sleep: &mut dyn FnMut(Duration),
    delete_aside: &mut dyn FnMut(&Path) -> std::io::Result<()>,
) -> Result<MergeTeardownResult, MergeTeardownError> {
    // The tip comes from the webview; it is a commit id or it is refused.
    let expected_tip = match expected_tip.map(str::trim) {
        None => None,
        Some(tip) if is_full_oid(tip) => Some(tip.to_ascii_lowercase()),
        Some(tip) => {
            return Err(format!(
                "The expected branch tip '{tip}' is not a full commit id; nothing was merged."
            )
            .into())
        }
    };
    let family = resolve_worktree_family(repo_path, worktree_path)?;
    if family.worktree == family.anchor {
        return Err(
            "Cannot merge and teardown the repository's primary checkout"
                .to_string()
                .into(),
        );
    }

    let repo = family.anchor.clone();
    let worktree = family.worktree.clone();

    // Files an earlier teardown moved aside and did not finish deleting: the
    // sweep is their retry. It takes no lock; it is outside the merge's own.
    let sweep_problems = sweep_teardown_asides(&repo).notes();

    // 1. Resolve branch name
    let branch_raw = git_text(&worktree, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    let branch = branch_raw.trim().to_string();
    if branch.is_empty() || branch == "HEAD" {
        return Err(
            "Worktree has a detached HEAD; cannot merge an unbranched checkout"
                .to_string()
                .into(),
        );
    }

    // The lane's branch comes back from HEAD, so it is checked like the target:
    // it goes into `merge --ff-only` and `branch -d` as an argument, and a
    // checkout whose HEAD names `-evil` would otherwise be parsed as an option.
    validate_ref_name(&branch)?;

    // No target means the repository's default branch. This action destroys
    // the lane, so the default is read uncached: a memoized answer from before
    // the read started failing, or before the default moved, must not decide
    // where the merge lands. An unreadable or absent default refuses; nothing
    // here guesses a branch name. Every check below still runs on the result.
    let resolved_default;
    let target = match target_branch {
        Some(target) => target,
        None => {
            let default = crate::engine::git_reader::compute_default_base(&repo)
                .checked()
                .map_err(|reason| {
                    format!(
                        "The default branch could not be read: {reason}. Nothing was merged.",
                        reason = reason.message()
                    )
                })?;
            let (name, _) = default.base.ok_or_else(|| {
                "No default branch could be resolved; name a target branch. Nothing was merged."
                    .to_string()
            })?;
            resolved_default = name;
            resolved_default.as_str()
        }
    };
    validate_ref_name(target)?;
    if branch == target {
        return Err(format!("Cannot merge {branch} into itself. Nothing was merged.").into());
    }

    // The in-checkout fallback merges onto whatever the main checkout has
    // checked out. It used to run there regardless and then report `target`:
    // a main checkout on another branch took the merge, and the panel said
    // "main". The object-database path moves the target ref wherever the
    // checkout is, and only fast-forwards a clean checkout that is on it.
    let object_db = crate::engine::merge_tree::write_tree_available(config.write_tree);
    if !object_db && config.require_write_tree {
        return Err(MergeTeardownError::WriteTreeUnavailable {
            message: crate::engine::merge_tree::wave_unsupported_message(),
        });
    }
    if !object_db {
        ensure_main_is_on_target(&repo, target)?;
    }

    // 2. Pre-merge hooks
    let mut hook_notices: Vec<String> = Vec::new();
    hook_notices.extend(
        run_repo_hooks(
            &repo,
            &worktree,
            "pre_merge",
            &[
                ("WAYLODE_BRANCH", &branch),
                ("WAYLODE_WORKTREE_PATH", &worktree.to_string_lossy()),
                ("GITPULSE_BRANCH", &branch),
                ("GITPULSE_WORKTREE_PATH", &worktree.to_string_lossy()),
            ],
        )?
        .skipped,
    );

    // A seeded background index refresh may still be writing into the lane.
    // Held after the pre-merge hooks, which run in the lane and may themselves
    // run `devmap build`, `seed --sync-delta` or `dev verify`: holding the
    // index's writer lock across them would make those children wait on their
    // own parent. Held before the repository lock and the merge, the first
    // irreversible step, so a refusal leaves the lane unmerged and intact and a
    // refresh that needs the lock cannot deadlock with the wait.
    let mut no_refresh = Some(crate::devmap::live::quiesce_for_removal(&plain_path_text(
        &worktree.to_string_lossy(),
    ))?);

    // Steps 3-6 hold one lock: the checks that the worktree is clean and that
    // the branch is what will be merged, the merge, and the removal and branch
    // deletion that destroy the worktree. They used to run in separate scopes,
    // so anything written between the check and the removal was destroyed with
    // it. The lock fences GitPulse's own writers; an outside process takes no
    // lock, so each destructive step re-reads the state it is about to destroy
    // and refuses, keeping the worktree and branch, when it moved. A candidate
    // check drops the lock for its wait and takes it again before the ref moves.
    let repo_lock = repo_mutation_lock(&repo);
    let guard = repo_lock.lock()?;

    let (integrated, guard) = integrate_branch_locked(
        IntegrateBranchRequest {
            repo: &repo,
            source_wt: Some(&worktree),
            branch: &branch,
            target,
            squash,
            commit_message: None,
            expected_tip: expected_tip.as_deref(),
            config,
            check_six_point: false,
            filter_runtime_artifacts_on_source: false,
            allow_dirty_main_hooks_fallback: true,
        },
        &repo_lock,
        guard,
        verify,
        gate,
    )?;
    let before_oid = integrated.before_oid;
    let base_oid = integrated.base_oid;
    let merged_tip = integrated.merged_tip;
    let commits_merged = integrated.commits_merged;
    let candidate_oid = integrated.candidate_oid;
    let checkout_note = integrated.checkout_note;
    let checkout_advanced = integrated.checkout_advanced;
    let checkout_fallback = integrated.checkout_fallback;
    let branch_ref = format!("refs/heads/{branch}");
    let target_ref = format!("refs/heads/{target}");
    let worktree_text = worktree.to_string_lossy().to_string();

    // From here the merge has landed. Nothing below returns `Err`: what it
    // cannot finish is reported on the result.
    let (after_oid, after_error) =
        match git_text(&repo, &["rev-parse", "--verify", target_ref.as_str()]) {
            Ok(tip) => (Some(tip.trim().to_string()), None),
            Err(e) => (
                None,
                Some(format!(
                    "the new tip of {target} could not be read ({}), so the worktree and the branch were kept",
                    e.message()
                )),
            ),
        };

    // What the destructive steps below may destroy is what was merged.
    let unchanged_since_merge = |repo: &Path, worktree_present: bool| -> Result<(), CommandError> {
        let kept = format!(
            "The merge of {branch} into {target} is done; the worktree and the branch were kept"
        );
        if worktree_present {
            let (changed, _) = changed_paths_before_removal(&worktree_text).map_err(|e| {
                e.wrap(|e| format!("{kept}, because the worktree could not be re-checked: {e}"))
            })?;
            if !changed.is_empty() {
                return Err(format!(
                    "{kept}: {} file change(s) in the worktree are not in the merge.",
                    changed.len()
                )
                .into());
            }
            refuse_submodule_work(repo, &worktree_text)
                .map_err(|e| e.wrap(|e| format!("{kept}: {e}")))?;
        }
        let tip = git_text(repo, &["rev-parse", "--verify", branch_ref.as_str()]).map_err(|e| {
            e.wrap(|e| format!("{kept}, because the branch could not be re-read: {e}"))
        })?;
        if tip.trim() != merged_tip {
            return Err(format!(
                "{kept}: {branch} moved from {merged_tip} to {} after the merge was checked.",
                tip.trim()
            )
            .into());
        }
        Ok(())
    };

    // 5. Remove worktree, unless its branch may not be deleted: the lane stays
    // whole then.
    let mut after_error =
        after_error.or_else(|| crate::harness::branch_protection::lane_hold(&repo, &branch));
    // A `pre_remove` hook runs in the lane and may take minutes, so neither the
    // repository's lock nor the lane's index lock is held meanwhile, as for the
    // pre-merge hooks. The removal below checks again that the lane is what was
    // merged. The gate is asked first, so that a removal it refuses runs no hook.
    let mut guard = Some(guard);
    if after_error.is_none() && !matches!(lists_hook(&repo, "pre_remove"), Ok(false)) {
        drop(guard.take());
        drop(no_refresh.take());
        let mut prepare = || -> Result<PreRemoveNotes, CommandError> {
            gate(&remove_worktree_argv(&worktree_text, true).args())?;
            let notes = run_pre_remove_hook(&repo, &worktree_text, false, &mut |_| {
                unchanged_since_merge(&repo, true)
            })?;
            no_refresh = Some(crate::devmap::live::quiesce_for_removal(&plain_path_text(
                &worktree_text,
            ))?);
            guard = Some(repo_lock.lock()?);
            Ok(notes)
        };
        match prepare() {
            Ok(notes) => hook_notices.extend(notes.error.into_iter().chain(notes.notice)),
            Err(kept) => after_error = Some(kept.into_message()),
        }
    }
    // The gate is asked about `worktree remove --force <wt>` and not about the
    // rename: the effect is the same (the lane is gone from the checkout and
    // from git's list) and no new git verb runs.
    let removal = match after_error {
        Some(kept) => Err(CommandError::from(kept)),
        None => remove_unchanged(
            &worktree_text,
            gate,
            &|| unchanged_since_merge(&repo, true),
            || {
                let mut nothing_came = |at: &Path| refuse_changes_at(&repo, &worktree_text, at);
                remove_worktree_split(&repo, &worktree_text, true, &mut nothing_came, &mut || {
                    remove_with_retry(&repo, &worktree_text, sleep)
                })
            },
        ),
    };
    let (worktree_removed, removal_error, aside) = match removal {
        Ok(aside) => (true, None, aside),
        Err(e) => (false, Some(e.into_message()), None),
    };

    // 6. Delete merged branch. A branch checked out in a worktree that is
    // still there cannot be deleted, and is not wanted deleted.
    // `branch -d` judges HEAD. The object-database path can leave HEAD on
    // another branch, or detached at the previous commit, while
    // refs/heads/<target> already contains this branch. Forcing the delete
    // is then the same check `-d` would have made against the target.
    let force_delete = squash
        || matches!(
            (
                commit_is_ancestor(&repo, &merged_tip, "HEAD"),
                commit_is_ancestor(&repo, &merged_tip, &format!("refs/heads/{target}")),
            ),
            (Ok(false), Ok(true))
        );
    let delete = [
        "branch",
        if force_delete { "-D" } else { "-d" },
        branch.as_str(),
    ];
    let branch_result = if worktree_removed {
        gate(&GateArgv::plain_args(&delete))
            .and_then(|()| unchanged_since_merge(&repo, false))
            .and_then(|()| git_text(&repo, &delete).map(drop))
    } else {
        Err(CommandError::from(format!(
            "{branch} was kept because its worktree is still there"
        )))
    };
    let (branch_deleted, branch_error) = match branch_result {
        Ok(()) => (true, None),
        Err(e) => (false, Some(e.into_message())),
    };
    drop(guard);

    // The lane's files, moved aside under the lock, are deleted without it.
    let cleanup_error = finish_teardown(aside, delete_aside);

    // 7. Post-merge hooks
    let mut hook_error = None;
    match run_repo_hooks(
        &repo,
        &repo,
        "post_merge",
        &[
            ("WAYLODE_BRANCH", &branch),
            ("WAYLODE_TARGET_BRANCH", target),
            ("GITPULSE_BRANCH", &branch),
            ("GITPULSE_TARGET_BRANCH", target),
        ],
    ) {
        Ok(outcome) => hook_notices.extend(outcome.skipped),
        Err(e) => hook_error = Some(e.into_message()),
    }

    Ok(MergeTeardownResult {
        merged: true,
        merged_branch: branch,
        target_branch: target.to_string(),
        commits_merged,
        before_oid,
        after_oid,
        base_oid,
        worktree_removed,
        removal_error,
        branch_deleted,
        branch_error,
        hook_error,
        hook_notice: if hook_notices.is_empty() {
            None
        } else {
            Some(hook_notices.join(" "))
        },
        cleanup_error,
        sweep_problems,
        candidate_oid,
        checkout_advanced,
        checkout_fallback,
        checkout_note,
    })
}

fn ensure_main_is_on_target(repo: &Path, target: &str) -> Result<(), CommandError> {
    // A refused read is an error, not "a detached HEAD": naming the wrong
    // reason would send the user to fix the wrong thing.
    let current = crate::engine::git_reader::head_branch(repo)?.unwrap_or_default();
    if current != target {
        return Err(format!(
            "The main checkout is on {}, not {target}. Switch it to {target} first; nothing was merged.",
            if current.is_empty() { "a detached HEAD".to_string() } else { current }
        )
        .into());
    }
    Ok(())
}

struct IntegrateBranchRequest<'a> {
    repo: &'a Path,
    source_wt: Option<&'a Path>,
    branch: &'a str,
    target: &'a str,
    squash: bool,
    commit_message: Option<&'a str>,
    expected_tip: Option<&'a str>,
    config: crate::engine::merge_tree::IntegrateConfig,
    check_six_point: bool,
    filter_runtime_artifacts_on_source: bool,
    allow_dirty_main_hooks_fallback: bool,
}

struct IntegrateBranchOutcome {
    before_oid: String,
    base_oid: Option<String>,
    merged_tip: String,
    commits_merged: usize,
    candidate_oid: Option<String>,
    squashed_commit: Option<String>,
    checkout_advanced: bool,
    checkout_fallback: bool,
    checkout_note: Option<String>,
}

/// Canonical locked branch integration path backed by `merge_tree`
/// (`prepare_with_message`, `verify_in_scratch`, `land`) and multi-holder
/// `checkout_holders`, falling back to `in_checkout_merge` only when allowed.
/// A landing that finds itself done is done only when the checkouts of `target`
/// came along; see [`crate::engine::left_behind`].
fn refuse_checkout_left_behind(
    repo: &Path,
    target: &str,
    tip: &str,
) -> Result<(), MergeTeardownError> {
    match crate::engine::left_behind::checkout_left_behind(repo, target, tip)? {
        None => Ok(()),
        Some(behind) => Err(MergeTeardownError::Held {
            reason: crate::engine::merge_tree::HeldReason::CheckoutDirty,
            message: behind.message,
            path: Some(behind.path.display().to_string()),
        }),
    }
}

fn integrate_branch_locked<'a>(
    req: IntegrateBranchRequest<'_>,
    repo_lock: &'a crate::engine::git_writer::RepoMutationLock,
    mut guard: crate::engine::git_writer::RepoMutationGuard<'a>,
    verify: Option<&mut crate::engine::merge_tree::CandidateVerifier<'_>>,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<
    (
        IntegrateBranchOutcome,
        crate::engine::git_writer::RepoMutationGuard<'a>,
    ),
    MergeTeardownError,
> {
    let repo = req.repo;
    let branch = req.branch;
    let target = req.target;
    let object_db = crate::engine::merge_tree::write_tree_available(req.config.write_tree);
    if !object_db && req.config.require_write_tree {
        return Err(MergeTeardownError::WriteTreeUnavailable {
            message: crate::engine::merge_tree::wave_unsupported_message(),
        });
    }

    // The pre-merge hooks above may have switched the main checkout. The
    // object-database path does not merge into that checkout, so it does not
    // refuse here.
    if !object_db {
        ensure_main_is_on_target(repo, target)?;
    }

    // A merge, rebase or squash parked in the main checkout is somebody's
    // unfinished work. Merging over it would tangle the two, and rolling a
    // failure back would undo theirs.
    if let Some(kind) = crate::engine::repo_op::detect_kind(repo)? {
        // A squash probe that could not read the index says so; that is a
        // read failure to report, not a squash known to be parked.
        if kind == crate::engine::repo_op::OperationKind::SquashMerge {
            let unread = crate::engine::repo_op::detect(repo)?.and_then(|op| {
                op.warnings
                    .into_iter()
                    .find(|w| w.starts_with(crate::engine::repo_op::SQUASH_READ_FAILURE))
            });
            if let Some(why) = unread {
                return Err(format!(
                    "The main checkout's index could not be read ({why}), so it cannot be shown free of a parked squash; nothing was merged."
                )
                .into());
            }
        }
        return Err(
            if kind == crate::engine::repo_op::OperationKind::SquashMerge {
                MergeTeardownError::SquashParked {
                    message: format!(
                        "A squash merge is parked in the main checkout: its changes are staged and not \
                         committed. Commit them, or undo them with `git reset --merge`, before merging \
                         {branch}. Nothing was merged."
                    ),
                }
            } else {
                MergeTeardownError::Refused {
                    message: format!(
                        "A {} is in progress in the main checkout. Finish or abort it before merging {branch}; nothing was merged.",
                        kind.label()
                    ),
                }
            },
        );
    }

    // Unmerged index entries with no merge in progress are the user's own (a
    // conflicted stash pop they are resolving). Git would refuse to merge over
    // them, and a rollback of that refusal would reset their resolution away,
    // so none of that is started. What a rollback later undoes is then
    // provably this call's: the checkout had none before it.
    let (unmerged, unmerged_total) =
        crate::engine::repo_op::conflicted_paths(repo).map_err(|e| {
            format!(
                "The main checkout's unmerged files could not be checked: {e}. Nothing was merged.",
                e = e.message()
            )
        })?;
    if unmerged_total > 0 {
        let shown: Vec<&str> = unmerged.iter().take(5).map(String::as_str).collect();
        return Err(format!(
            "The main checkout has {unmerged_total} unmerged file(s) with no merge in progress ({}{}). Resolve and commit them, or restore them, before merging {branch}; nothing was merged and nothing was reset.",
            shown.join(", "),
            if unmerged_total > shown.len() { ", ..." } else { "" }
        )
        .into());
    }

    // Check source worktree cleanliness when a worktree holds `branch`.
    if let Some(wt) = req.source_wt {
        let wt_text = wt.to_str().ok_or_else(|| {
            CommandError::plain("The worktree path is not UTF-8, so it could not be checked.")
        })?;
        let (changed, _) = if req.filter_runtime_artifacts_on_source {
            user_changed_paths(wt_text)?
        } else {
            changed_paths(wt_text)?
        };
        if !changed.is_empty() {
            return Err(format!(
                "Worktree has {} uncommitted file changes; commit or stash them before merging",
                changed.len()
            )
            .into());
        }
    }

    // The branch tip being merged. Anything that lands on the branch after
    // this is not in the merge and must not be deleted with it.
    let branch_ref = format!("refs/heads/{branch}");
    let merged_tip = git_text(repo, &["rev-parse", "--verify", branch_ref.as_str()])?
        .trim()
        .to_string();
    if let Some(expected) = req.expected_tip {
        if expected != merged_tip {
            return Err(MergeTeardownError::Moved {
                message: format!(
                    "{branch} is at {merged_tip}, not the {expected} that was checked. \
                     It moved after the check, so nothing was merged and the worktree was kept."
                ),
                branch: branch.to_string(),
                expected: expected.to_string(),
                actual: merged_tip,
            });
        }
    }

    // The target the merge lands on. An unborn one has no tip to merge onto.
    let target_ref = format!("refs/heads/{target}");
    let before_oid = git_text(repo, &["rev-parse", "--verify", target_ref.as_str()])
        .map_err(|e| {
            e.wrap(|e| format!("{target} has no commits to merge onto ({e}); nothing was merged."))
        })?
        .trim()
        .to_string();

    // The lane is merged into the branch it was cut from when a base record exists.
    let base_oid = match req.source_wt {
        None => None,
        Some(wt) => match read_base_record(wt)? {
            None => None,
            Some((base_branch, base_oid)) => {
                let mismatch = |message: String| MergeTeardownError::BaseMismatch {
                    message,
                    base_branch: base_branch.clone(),
                    target_branch: target.to_string(),
                    base_oid: base_oid.clone(),
                };
                if base_oid.len() != before_oid.len() {
                    return Err(format!(
                        "{branch}'s recorded base {base_oid} is not in this repository's object format ({}-character ids); nothing was merged.",
                        before_oid.len()
                    )
                    .into());
                }
                if base_branch != target {
                    return Err(mismatch(format!(
                        "{branch} was cut from {base_branch}, but the merge target is {target}. Nothing was merged."
                    )));
                }
                let ancestor = crate::engine::git_cli::git_captured(
                    repo,
                    &[
                        "merge-base",
                        "--is-ancestor",
                        base_oid.as_str(),
                        target_ref.as_str(),
                    ],
                )?;
                match ancestor.status_code {
                    0 => {}
                    1 => {
                        return Err(mismatch(format!(
                            "{branch} was cut from {base_oid} on {base_branch}, which {target} no longer contains: \
                             incompatible merge-base. Nothing was merged."
                        )))
                    }
                    code => {
                        return Err(format!(
                            "Could not check whether {target} still contains {base_oid} (git exit {code}): {}. Nothing was merged.",
                            String::from_utf8_lossy(&ancestor.stderr).trim()
                        )
                        .into())
                    }
                }
                Some(base_oid)
            }
        },
    };

    let commits_merged: usize = git_text(
        repo,
        &["rev-list", "--count", &format!("{target}..{branch}")],
    )?
    .trim()
    .parse()
    .map_err(|_| format!("git did not report how many commits {branch} adds to {target}"))?;

    if let Some(matched) = crate::ledger::land_identity::check_already_landed(
        repo,
        &target_ref,
        &merged_tip,
        &before_oid,
    )? {
        if let Some(reverted_by) = matched.reverted_by {
            return Err(MergeTeardownError::Refused {
                message: format!(
                    "{branch} ({merged_tip}) already landed on {target} as {} (AlreadyLanded), \
                     but that landing was reverted by {reverted_by} (reverted_by={reverted_by}); \
                     nothing was merged.",
                    matched.landed_oid
                ),
            });
        }
        refuse_checkout_left_behind(repo, target, &before_oid)?;
        if let Err(err) = crate::engine::land_proposals::drop_proposal(repo, target, &merged_tip) {
            log::warn!(
                target: "worktree",
                "failed to drop proposal ref for already-landed {target}/{merged_tip}: {}",
                err.message()
            );
        }
        return Ok((
            IntegrateBranchOutcome {
                before_oid,
                base_oid,
                merged_tip,
                commits_merged,
                candidate_oid: Some(matched.landed_oid.clone()),
                squashed_commit: req.squash.then_some(matched.landed_oid.clone()),
                checkout_advanced: false,
                checkout_fallback: false,
                checkout_note: Some(format!(
                    "AlreadyLanded: {branch} already landed on {target} as {}",
                    matched.landed_oid
                )),
            },
            guard,
        ));
    }

    if req.check_six_point {
        let check = verify_branch_integration(repo, branch, target)?;
        if check.is_integrated {
            refuse_checkout_left_behind(repo, target, &before_oid)?;
            return Ok((
                IntegrateBranchOutcome {
                    before_oid,
                    base_oid,
                    merged_tip,
                    commits_merged,
                    candidate_oid: None,
                    squashed_commit: None,
                    checkout_advanced: false,
                    checkout_fallback: false,
                    checkout_note: None,
                },
                guard,
            ));
        }
    }

    let mut candidate_oid = None;
    let checkout_note: Option<String>;
    let checkout_advanced: bool;
    let mut checkout_fallback = false;
    if object_db {
        let integrate_result = if verify.is_none() && req.commit_message.is_none() {
            let touch = checkout_holders(repo, target)?;
            crate::engine::merge_tree::integrate(
                repo,
                branch,
                target,
                &before_oid,
                &merged_tip,
                req.squash,
                &touch,
                None,
                gate,
            )
        } else {
            let prepared = if req.commit_message.is_some() {
                crate::engine::merge_tree::prepare_with_message(
                    repo,
                    branch,
                    target,
                    &before_oid,
                    &merged_tip,
                    req.squash,
                    req.commit_message,
                    gate,
                )
            } else {
                crate::engine::merge_tree::prepare(
                    repo,
                    branch,
                    target,
                    &before_oid,
                    &merged_tip,
                    req.squash,
                    gate,
                )
            };
            match prepared {
                Ok(candidate) => {
                    if let Some(verify) = verify {
                        let covered = crate::engine::merge_tree::already_covered(
                            repo,
                            &candidate,
                            &before_oid,
                            req.expected_tip,
                        )
                        .map_err(map_integrate_failure)?;
                        if !covered {
                            drop(guard);
                            let verdict = crate::engine::merge_tree::verify_in_scratch(
                                repo, &candidate, verify, gate,
                            );
                            // The check's own answer comes before a lock that
                            // could not be taken again.
                            let relocked = repo_lock.lock();
                            verdict.map_err(map_integrate_failure)?;
                            guard = relocked?;
                            recheck_after_verify(
                                repo,
                                req.source_wt,
                                branch,
                                target,
                                &before_oid,
                                &merged_tip,
                            )?;
                        }
                    }
                    let touch = checkout_holders(repo, target)?;
                    crate::engine::merge_tree::land(
                        repo,
                        branch,
                        target,
                        &before_oid,
                        &candidate,
                        &touch,
                        gate,
                    )
                }
                Err(failure) => Err(failure),
            }
        };
        match integrate_result {
            Ok(landed) => {
                candidate_oid = Some(landed.candidate_oid);
                checkout_note = landed.checkout_note;
                checkout_advanced = landed.checkout_advanced;
            }
            Err(crate::engine::merge_tree::IntegrateFailure::Unsupported { .. })
                if !req.config.require_write_tree =>
            {
                ensure_main_is_on_target(repo, target)?;
                in_checkout_merge(
                    gate,
                    repo,
                    branch,
                    target,
                    &merged_tip,
                    req.squash,
                    req.commit_message,
                )?;
                checkout_fallback = true;
                checkout_advanced = true;
                checkout_note = Some(crate::engine::merge_tree::fallback_note());
            }
            // The hooks the object-database commit would skip run in the
            // in-checkout merge when the primary checkout is cleanly on target.
            Err(crate::engine::merge_tree::IntegrateFailure::CommitHooks { hooks })
                if !req.config.require_write_tree =>
            {
                ensure_main_is_on_target(repo, target)?;
                if !req.allow_dirty_main_hooks_fallback {
                    let repo_str = repo
                        .to_str()
                        .ok_or_else(|| CommandError::plain("repository path is not valid UTF-8"))?;
                    let clean_main = user_changed_paths(repo_str)
                        .map(|(dirty, truncated)| dirty.is_empty() && !truncated)
                        .unwrap_or(false);
                    if !clean_main {
                        return Err(MergeTeardownError::Held {
                            reason: crate::engine::merge_tree::HeldReason::CommitHooks,
                            message: crate::engine::merge_tree::hooks_refusal_message(&hooks),
                            path: Some(repo.display().to_string()),
                        });
                    }
                }
                in_checkout_merge(
                    gate,
                    repo,
                    branch,
                    target,
                    &merged_tip,
                    req.squash,
                    req.commit_message,
                )?;
                checkout_fallback = true;
                checkout_advanced = true;
                checkout_note = Some(crate::engine::merge_tree::hooks_fallback_note(&hooks));
            }
            Err(failure) => return Err(map_integrate_failure(failure)),
        }
    } else {
        in_checkout_merge(
            gate,
            repo,
            branch,
            target,
            &merged_tip,
            req.squash,
            req.commit_message,
        )?;
        checkout_fallback = true;
        checkout_advanced = true;
        checkout_note = Some(crate::engine::merge_tree::fallback_note());
    }

    let landed_oid = candidate_oid.clone().or_else(|| {
        git_text(repo, &["rev-parse", "--verify", target_ref.as_str()])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|tip| !tip.is_empty())
    });

    if let Some(ref oid) = landed_oid {
        let _ = crate::devmap::init::ensure_dir_excluded(
            repo,
            ".devcouncil",
            "# Added by Waylode ledger",
        );
        if let Err(err) =
            crate::ledger::land_identity::record_land_identity(repo, &target_ref, &merged_tip, oid)
        {
            log::warn!(
                target: "worktree",
                "merged {branch} into {target}, but failed to record land identity in ledger: {err}"
            );
        }
    }
    if let Err(err) = crate::engine::land_proposals::drop_proposal(repo, target, &merged_tip) {
        log::warn!(
            target: "worktree",
            "merged {branch} into {target}, but failed to drop proposal ref: {}",
            err.message()
        );
    }

    let squashed_commit = if req.squash {
        landed_oid.filter(|tip| tip != &before_oid)
    } else {
        None
    };

    Ok((
        IntegrateBranchOutcome {
            before_oid,
            base_oid,
            merged_tip,
            commits_merged,
            candidate_oid,
            squashed_commit,
            checkout_advanced,
            checkout_fallback,
            checkout_note,
        },
        guard,
    ))
}

/// The repository can change while a candidate is verified, because that wait
/// does not hold the mutation lock. Land only when the tips and the lane are
/// still what the candidate was built from.
fn recheck_after_verify(
    repo: &Path,
    worktree: Option<&Path>,
    branch: &str,
    target: &str,
    before_oid: &str,
    merged_tip: &str,
) -> Result<(), MergeTeardownError> {
    if let Some(kind) = crate::engine::repo_op::detect_kind(repo)? {
        return Err(MergeTeardownError::Refused {
            message: format!(
                "The main checkout picked up a {} while the candidate was being verified, so nothing was merged.",
                kind.label()
            ),
        });
    }
    let target_now = git_text(
        repo,
        &["rev-parse", "--verify", &format!("refs/heads/{target}")],
    )?
    .trim()
    .to_string();
    if target_now != before_oid {
        return Err(MergeTeardownError::Moved {
            message: format!(
                "{target} moved from {before_oid} to {target_now} while the candidate was being verified, so nothing was merged."
            ),
            branch: branch.to_string(),
            expected: before_oid.to_string(),
            actual: target_now,
        });
    }
    let branch_now = git_text(
        repo,
        &["rev-parse", "--verify", &format!("refs/heads/{branch}")],
    )?
    .trim()
    .to_string();
    if branch_now != merged_tip {
        return Err(MergeTeardownError::Moved {
            message: format!(
                "{branch} moved from {merged_tip} to {branch_now} while the candidate was being verified, so nothing was merged."
            ),
            branch: branch.to_string(),
            expected: merged_tip.to_string(),
            actual: branch_now,
        });
    }
    if let Some(worktree) = worktree {
        let text = worktree
            .to_str()
            .ok_or_else(|| MergeTeardownError::Refused {
                message:
                    "The worktree path is not UTF-8, so it could not be re-checked. Nothing was merged."
                        .into(),
            })?;
        let (changed, _) = changed_paths(text)?;
        if !changed.is_empty() {
            return Err(MergeTeardownError::Refused {
                message: format!(
                    "The worktree gained {} uncommitted change(s) while the candidate was being verified, so nothing was merged.",
                    changed.len()
                ),
            });
        }
    }
    Ok(())
}

/// Whether `ancestor` is contained in `descendant` (`merge-base --is-ancestor`).
/// Exit 0 and 1 are the answer. Any other exit is a failed read.
fn commit_is_ancestor(repo: &Path, ancestor: &str, descendant: &str) -> Result<bool, CommandError> {
    if let Some(result) = crate::engine::gix_pool::is_ancestor(repo, ancestor, descendant)? {
        return Ok(result);
    }
    let run = crate::engine::git_cli::git_captured(
        repo,
        &["merge-base", "--is-ancestor", ancestor, descendant],
    )?;
    match run.status_code {
        0 => Ok(true),
        1 => Ok(false),
        code => Err(format!(
            "Could not tell whether {descendant} contains {ancestor} (git exit {code}): {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into()),
    }
}

/// Every checkout that has `target` checked out (the main checkout or a linked
/// worktree), as the object-database path needs them, under the lock. Moving
/// the target ref moves each one's HEAD, so each is read for what would stop
/// it being moved: uncommitted files, a held `index.lock`, or being unreadable.
fn checkout_holders(
    repo: &Path,
    target: &str,
) -> Result<crate::engine::merge_tree::CheckoutTouch, MergeTeardownError> {
    use crate::engine::merge_tree::{CheckoutHolder, CheckoutTouch};
    let entries = read_worktree_entries(repo).map_err(|e| MergeTeardownError::Refused {
        message: format!(
            "The worktrees that have {target} checked out could not be listed ({}), so nothing was merged.",
            e.message()
        ),
    })?;
    let mut holders = Vec::new();
    for entry in entries
        .iter()
        .filter(|entry| entry.branch.as_deref() == Some(target))
    {
        let path = PathBuf::from(&entry.path);
        let problem = checkout_problem(&path, entry.is_prunable);
        holders.push(CheckoutHolder { path, problem });
    }
    Ok(CheckoutTouch { holders })
}

fn checkout_problem(
    path: &Path,
    prunable: bool,
) -> Option<crate::engine::merge_tree::HolderProblem> {
    use crate::engine::merge_tree::HolderProblem;
    if prunable || !path.is_dir() {
        return Some(HolderProblem::Unreadable(
            "its directory is missing; `git worktree prune` removes the stale entry".into(),
        ));
    }
    match resolve_git_dir(path) {
        Ok(git_dir) => {
            if std::fs::symlink_metadata(git_dir.join("index.lock")).is_ok() {
                return Some(HolderProblem::IndexLocked);
            }
        }
        Err(error) => return Some(HolderProblem::Unreadable(error.into_message())),
    }
    let Some(text) = path.to_str() else {
        return Some(HolderProblem::Unreadable("its path is not UTF-8".into()));
    };
    match user_changed_paths(text) {
        Ok((paths, _)) if paths.is_empty() => None,
        Ok(_) => Some(HolderProblem::Dirty),
        Err(error) => Some(HolderProblem::Unreadable(error.into_message())),
    }
}

fn map_integrate_failure(
    failure: crate::engine::merge_tree::IntegrateFailure,
) -> MergeTeardownError {
    use crate::engine::merge_tree::IntegrateFailure;
    match failure {
        IntegrateFailure::Conflict {
            message,
            paths,
            total,
            candidate,
        } => MergeTeardownError::Conflict {
            message,
            paths,
            total,
            rolled_back: true,
            rollback_error: None,
            candidate: Some(candidate),
        },
        IntegrateFailure::CandidateFailed { message, candidate } => {
            MergeTeardownError::CandidateFailed { message, candidate }
        }
        IntegrateFailure::Refused { message } => MergeTeardownError::Refused { message },
        IntegrateFailure::Unsupported { message } => MergeTeardownError::WriteTreeUnavailable {
            message: format!(
                "{} (git said: {message})",
                crate::engine::merge_tree::wave_unsupported_message()
            ),
        },
        IntegrateFailure::Held {
            reason,
            message,
            path,
        } => MergeTeardownError::Held {
            reason,
            message,
            path,
        },
        IntegrateFailure::CommitHooks { hooks } => MergeTeardownError::Held {
            reason: crate::engine::merge_tree::HeldReason::CommitHooks,
            message: crate::engine::merge_tree::hooks_refusal_message(&hooks),
            path: None,
        },
    }
}

/// The merge that runs in the main checkout when `merge-tree` cannot write a
/// tree or active commit hooks require an in-checkout commit.
fn in_checkout_merge(
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
    repo: &Path,
    branch: &str,
    target: &str,
    merged_tip: &str,
    squash: bool,
    commit_message: Option<&str>,
) -> Result<(), MergeTeardownError> {
    let custom_msg = commit_message.map(str::trim).filter(|m| !m.is_empty());
    if squash {
        let squash_res = if let Some(custom) = custom_msg {
            squash_merge_with_message_locked(repo, branch, custom, gate)
        } else {
            GitWriter::squash_merge_locked(repo, branch, gate).map(drop)
        };
        // Nothing staged means the branch's changes are already on the
        // target and there is nothing to commit — not a failure. A failed
        // commit fails closed before anything is torn down: it used to be
        // discarded, and the next steps removed the worktree and
        // force-deleted the branch whose work was never committed.
        squash_res.map_err(|failure| match failure {
            SquashFailure::Merge(e) => MergeTeardownError::Refused {
                message: e.into_message(),
            },
            SquashFailure::Conflict(e) => {
                failed_merge_error(gate, repo, branch, target, merged_tip, e.into_message())
            }
            // Staged, not rolled back: `git reset --merge` is the user's call.
            SquashFailure::Commit(e) => MergeTeardownError::SquashParked {
                message: format!(
                    "{} The worktree and the branch {branch} were kept on {target}.",
                    e.message()
                ),
            },
        })?;
    } else {
        GitWriter::refuse_autostash_loss(repo, Autostash::Merge, "Nothing was merged")?;
        let fast_forward = merge_teardown_argv(branch, false);
        let fast_forward: Vec<&str> = fast_forward.iter().map(String::as_str).collect();
        gate(&GateArgv::plain_args(&fast_forward))?;
        if let Err(ff_err) = git_text(repo, &fast_forward) {
            // The same two guards the squash runs, before the commit a merge
            // commit is.
            GitWriter::require_commit_identity(repo)?;
            let commit_msg = custom_msg
                .map(str::to_string)
                .unwrap_or_else(|| format!("Merge branch '{branch}' into {target}"));
            let merge = ["merge", "--no-edit", branch, "-m", commit_msg.as_str()];
            gate(&GateArgv::plain_args(&merge))?;
            if let Err(e) = git_text(repo, &merge) {
                return Err(failed_merge_error(
                    gate,
                    repo,
                    branch,
                    target,
                    merged_tip,
                    format!(
                        "Merge failed (ff error: {}): {}",
                        ff_err.message(),
                        e.message()
                    ),
                ));
            }
        }
    }
    Ok(())
}

fn squash_merge_with_message_locked(
    repo: &Path,
    branch: &str,
    message: &str,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<(), SquashFailure> {
    GitWriter::require_commit_identity(repo).map_err(SquashFailure::Merge)?;
    GitWriter::refuse_autostash_loss(repo, Autostash::Merge, "Nothing was merged")
        .map_err(SquashFailure::Merge)?;
    let merge = GitWriter::merge_argv(branch, MergeMode::Squash);
    gate(&GateArgv::plain_args(&merge)).map_err(SquashFailure::Merge)?;
    git_text(repo, &merge).map_err(SquashFailure::Conflict)?;
    let staged_note = |e: CommandError| {
        SquashFailure::Commit(e.wrap(|e| {
            format!(
                "The squashed changes of {branch} are staged but could not be committed: {e}. \
                 Commit the staged changes, or undo them with `git reset --merge`."
            )
        }))
    };
    let staged = git_text(
        repo,
        &[
            "diff",
            "--cached",
            "--name-only",
            "--ignore-submodules=none",
        ],
    )
    .map_err(staged_note)?;
    if staged.trim().is_empty() {
        let squash_msg = resolve_git_dir(repo)
            .map_err(SquashFailure::Commit)?
            .join("SQUASH_MSG");
        match std::fs::remove_file(&squash_msg) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(SquashFailure::Commit(
                    format!(
                        "The squash of {branch} staged nothing, but {} could not be removed: {e}",
                        squash_msg.display()
                    )
                    .into(),
                ))
            }
        }
        return Ok(());
    }
    let commit = ["commit", "-m", message];
    gate(&GateArgv::plain_args(&commit)).map_err(staged_note)?;
    git_text(repo, &commit).map_err(staged_note)?;
    Ok(())
}

/// What a merge that failed after it started leaves the caller: a conflict,
/// with the checkout restored, or, when git failed for a reason that changed
/// nothing, a plain refusal. Runs under the repository lock.
fn failed_merge_error(
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
    repo: &Path,
    branch: &str,
    target: &str,
    merged_tip: &str,
    cause: String,
) -> MergeTeardownError {
    let (paths, total, listing_error) = match crate::engine::repo_op::conflicted_paths(repo) {
        Ok((paths, total)) => (paths, total, None),
        Err(e) => (Vec::new(), 0, Some(e)),
    };
    // A failure that left no operation and no unmerged entry changed
    // nothing (a dirty file the merge would overwrite, a refused hook). One
    // that could not be read is assumed to have.
    let started = listing_error.is_some()
        || total > 0
        || !matches!(crate::engine::repo_op::detect_kind(repo), Ok(None));
    let rollback = GitWriter::rollback_failed_merge_gated(repo, merged_tip, gate);
    if !started && rollback.is_ok() {
        return MergeTeardownError::Refused {
            message: format!("Merging {branch} into {target} failed; nothing was changed: {cause}"),
        };
    }
    let what = if total > 0 {
        let shown: Vec<&str> = paths.iter().take(5).map(String::as_str).collect();
        let more = if total > shown.len() {
            format!(" and {} more", total - shown.len())
        } else {
            String::new()
        };
        format!("conflicted in {total} file(s): {}{more}", shown.join(", "))
    } else {
        format!("failed part-way: {cause}")
    };
    let (rolled_back, rollback_error) = match rollback {
        Ok(()) => (true, None),
        Err(e) => (false, Some(e.into_message())),
    };
    let outcome = match &rollback_error {
        None => "It was rolled back; nothing was merged and the worktree and the branch were kept."
            .to_string(),
        Some(e) => format!(
            "It could not be rolled back ({e}): the main checkout is left in the middle of it. \
             Abort the merge there before merging anything else."
        ),
    };
    let listing_note = listing_error
        .map(|e| {
            format!(
                " The conflicted files could not be listed: {}.",
                e.message()
            )
        })
        .unwrap_or_default();
    MergeTeardownError::Conflict {
        message: format!("Merging {branch} into {target} {what}. {outcome}{listing_note}"),
        paths,
        total,
        rolled_back,
        rollback_error,
        candidate: None,
    }
}

/// A worktree path as git compares it: the directory it is in resolved (a
/// symlinked temp or home directory is written by git in its real form), and
/// its own name kept, so it can be told apart after the directory is gone. When
/// that directory cannot be resolved, the nearest one above it that can is: a
/// record may name its worktree relative to itself, and that path is only the
/// same as any other once its `..` are resolved.
pub(super) fn lane_identity(path: &Path) -> PathBuf {
    let mut missing = Vec::new();
    let mut at = path;
    while let (Some(parent), Some(name)) = (at.parent(), at.file_name()) {
        missing.push(name);
        if let Ok(mut known) = parent.canonicalize() {
            known.extend(missing.iter().rev());
            return known;
        }
        at = parent;
    }
    path.to_path_buf()
}

/// Whether git still lists `worktree_text` as a worktree of `repo`.
pub(crate) fn still_listed(repo: &Path, worktree_text: &str) -> Result<bool, CommandError> {
    let wanted = lane_identity(Path::new(worktree_text));
    Ok(read_worktree_entries(repo)?
        .iter()
        .any(|entry| lane_identity(Path::new(&entry.path)) == wanted))
}

/// Finishes the removal of a worktree whose directory is already gone (a
/// partial delete) by removing its own record, `<common>/worktrees/<id>`,
/// and nothing else. `worktree prune` does this for every stale record in the
/// repository, including a lane on a volume that is unmounted right now. The
/// record is found by its `gitdir` file pointing at this worktree, and a
/// locked one is left, since a lock is somebody's statement that it stays.
pub(crate) fn remove_own_worktree_record(
    repo: &Path,
    worktree_text: &str,
) -> Result<(), CommandError> {
    let Some(record) = find_own_worktree_record(repo, worktree_text)? else {
        return Ok(());
    };
    if record.join("locked").exists() {
        return Err(format!("its record {} is locked, so it was left", record.display()).into());
    }
    std::fs::remove_dir_all(&record)
        .map_err(|e| format!("could not remove its record {}: {e}", record.display()).into())
}

/// The directories of `<common>/worktrees` (one record per linked worktree)
/// with the path each one's `gitdir` file points at, which is `<worktree>/.git`.
pub(super) fn worktree_records(repo: &Path) -> Result<Vec<(PathBuf, PathBuf)>, CommandError> {
    let records = resolve_git_common_dir(repo)?.join("worktrees");
    let listing = std::fs::read_dir(&records)
        .map_err(|e| format!("could not read {}: {e}", records.display()))?;
    let mut found = Vec::new();
    for entry in listing {
        let record = entry
            .map_err(|e| format!("could not read {}: {e}", records.display()))?
            .path();
        // A record with no `gitdir` yet is one being made. One that cannot be
        // read is not skipped: a caller would then read it as pointing nowhere.
        let pointer = match std::fs::read(record.join("gitdir")) {
            Ok(pointer) => pointer,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(
                    format!("could not read {}: {e}", record.join("gitdir").display()).into(),
                )
            }
        };
        if pointer.len() > 4096 {
            continue;
        }
        let pointer = String::from_utf8_lossy(&pointer);
        // Relative (`worktree add --relative-paths`, which Waylode passes) means
        // relative to the record itself; joining an absolute one leaves it alone.
        let pointer = record.join(pointer.trim());
        found.push((record, pointer));
    }
    Ok(found)
}

/// The record `<common>/worktrees/<id>` of the linked worktree at
/// `worktree_text`, found by its `gitdir` file pointing there. `None` for a
/// path no record names (the main checkout, a stranger).
pub(crate) fn find_own_worktree_record(
    repo: &Path,
    worktree_text: &str,
) -> Result<Option<PathBuf>, CommandError> {
    let wanted = lane_identity(Path::new(worktree_text));
    Ok(worktree_records(repo)?
        .into_iter()
        .find(|(_, gitdir)| {
            gitdir
                .parent()
                .is_some_and(|dir| lane_identity(dir) == wanted)
        })
        .map(|(record, _)| record))
}

/// Directory under the git common directory that holds worktrees moved aside
/// for deletion, and the markers of the ones moved beside their old place.
pub(crate) const TEARDOWN_DIR: &str = "gitpulse-teardown";
/// Leftovers one sweep deletes at most, so a pile of them cannot hold up the
/// teardown that happened to find them. The rest wait for the next one.
const SWEEP_CAP: usize = 16;
/// How old another process's aside must be before a sweep takes it: that
/// process may still be deleting it.
const FOREIGN_ASIDE_MIN_AGE: Duration = Duration::from_secs(30);

/// Written inside a sibling aside (one beside the old place, which a marker
/// under the git directory names): the git common directory, then the token
/// the marker holds. The sweep deletes a marker's target only when both match,
/// so a marker alone, planted or corrupt, cannot point it at a person's folder.
const SENTINEL_FILE: &str = ".gitpulse-teardown-sentinel";
/// Written inside an aside that holds a worktree's files whose record is gone
/// and that could not be put back: the sweep refuses it and says so.
const HOLD_FILE: &str = ".gitpulse-teardown-hold";
/// Ends the name of the file in [`TEARDOWN_DIR`] that says, for as long as it is
/// there, that the aside of the same name may still go back: its worktree was
/// moved, and whether it is removed is not decided. It is written before the
/// move, so an aside without one is decided. No sweep deletes an aside with one.
const UNDECIDED: &str = ".undecided";
/// A name dated further ahead than this is a bad clock or a bad name, not
/// another process still working: the age rule stops holding it off.
const FUTURE_SLACK: Duration = Duration::from_secs(3600);
/// Longest note kept per sweep problem.
const SWEEP_NOTE_LEN: usize = 400;

/// Asides this process is deleting right now; a sweep leaves them alone.
static ASIDES_IN_FLIGHT: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static ASIDE_SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A worktree's files after the rename that took them out of the checkout:
/// the directory to delete, and the marker that names it when it was put
/// beside the old place instead of under [`TEARDOWN_DIR`]. Registered as in
/// flight for as long as it lives.
struct TeardownAside {
    path: PathBuf,
    marker: Option<PathBuf>,
}

impl TeardownAside {
    fn register(path: PathBuf, marker: Option<PathBuf>) -> Self {
        ASIDES_IN_FLIGHT
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(path.clone());
        Self { path, marker }
    }
}

impl Drop for TeardownAside {
    fn drop(&mut self) {
        let mut flight = ASIDES_IN_FLIGHT
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(at) = flight.iter().position(|path| path == &self.path) {
            flight.swap_remove(at);
        }
    }
}

#[cfg(unix)]
fn same_device(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev(),
        _ => false,
    }
}

/// Without a device number to compare, the aside goes beside the old place,
/// which is always the same volume.
#[cfg(not(unix))]
fn same_device(_a: &Path, _b: &Path) -> bool {
    false
}

/// A random token (the standard library's hasher is seeded randomly per
/// process) for the marker and sentinel of a sibling aside.
fn new_aside_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(ASIDE_SERIAL.load(std::sync::atomic::Ordering::Relaxed));
    hasher.write_u32(std::process::id());
    format!("{:016x}", hasher.finish())
}

/// `<pid>-<nanos>-<serial>`, the name of an aside and of its marker.
fn new_aside_name() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let serial = ASIDE_SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{}-{nanos}-{serial}", std::process::id())
}

/// The pid and the time (nanoseconds since the epoch) in an aside name, or
/// `None` when the name is not one of ours.
fn parse_aside_name(name: &str) -> Option<(u32, u128)> {
    let mut parts = name.split('-');
    let pid = parts.next()?.parse().ok()?;
    let nanos = parts.next()?.parse().ok()?;
    parts.next()?.parse::<u64>().ok()?;
    parts.next().is_none().then_some((pid, nanos))
}

/// What became of a try to move a worktree aside ([`try_rename_aside`]).
enum Taken {
    /// Its files are in the aside and Git no longer lists it.
    Aside(TeardownAside),
    /// Nothing was touched, and the removal is Git's.
    ByGit(LeftToGit),
}

/// The cases in which a worktree is not moved aside but left to Git. Whatever else
/// stands in the way keeps the worktree: a check that could not be made, or a folder
/// that could not be moved, is no reason to delete it another way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeftToGit {
    /// Not a folder, or one that Git has no record of. Git says so.
    NoWorktree,
    /// Its record is locked. Git refuses.
    Locked,
    /// Not forced, and it has changes or repositories inside. Git refuses, or the
    /// check before it does.
    Unsaved,
    /// Not forced, and it has a `.gitmodules` but no repository inside. Git removes it.
    NoRepositoryInside,
    /// Forced, and it has submodules, whose repositories are in the record. Git knows
    /// what goes with them.
    Submodules,
    /// Forced, and Git cannot say what is in it: its index is broken, or it holds more
    /// than Git may list, or can list in time. A person has to be able to get rid of
    /// such a worktree.
    Unlisted,
    /// The repository's own folder for what is moved aside cannot be written.
    NoHolding,
    /// The folder is on another disk than its parent folder.
    OtherDisk,
    /// It is on another disk than the repository, and its name is too long to put
    /// another folder with that name and a bit more beside it.
    LongName,
}

impl LeftToGit {
    /// Whether Git deletes the files. It refuses the others and touches nothing.
    fn deletes(self) -> bool {
        matches!(
            self,
            Self::NoRepositoryInside
                | Self::Submodules
                | Self::Unlisted
                | Self::NoHolding
                | Self::OtherDisk
                | Self::LongName
        )
    }
}

/// How long to wait before each further try to move a folder that Windows will not
/// let go of. A virus scanner or an indexer is done within that; a program that
/// somebody works with is not. It is short, because the repository is locked.
const HELD_BACKOFF: [Duration; 5] = [
    Duration::from_millis(10),
    Duration::from_millis(20),
    Duration::from_millis(40),
    Duration::from_millis(80),
    Duration::from_millis(160),
];

/// Whether this is how Windows answers while a program has the folder, or something in
/// it, open: access denied, a sharing violation or a lock violation.
fn is_held_open(error: &std::io::Error) -> bool {
    cfg!(windows) && matches!(error.raw_os_error(), Some(5 | 32 | 33))
}

/// Moves a folder, and on Windows tries again for a moment while something holds it.
fn move_folder(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut waits = HELD_BACKOFF.iter();
    loop {
        match std::fs::rename(from, to) {
            Err(e) if is_held_open(&e) => match waits.next() {
                Some(wait) => std::thread::sleep(*wait),
                None => return Err(e),
            },
            other => return other,
        }
    }
}

/// What to say of a worktree whose folder could not be moved. A program is named
/// only when it was found working in the folder; one that has just a file open
/// cannot be found. "Access denied" can also mean that the person has no right to
/// move the folder, so then the program is only the likely reason.
fn kept_in_place(target: &Path, error: &std::io::Error) -> CommandError {
    let folder = target.display();
    if !is_held_open(error) {
        return CommandError::plain(format!(
            "The worktree was kept as it is, because its folder {folder} could not be moved: {error}"
        ));
    }
    let at = target
        .canonicalize()
        .unwrap_or_else(|_| target.to_path_buf());
    let found = crate::sysload::procscan::working_in(&at).unwrap_or_default();
    let why = if !found.is_empty() {
        let who = crate::terminal::foreground::describe_pids(&found);
        format!("a program still has its folder {folder} or a file in it open ({who})")
    } else if error.raw_os_error() == Some(5) {
        format!(
            "Windows does not let its folder {folder} be moved. \
             Most likely a program still has it or a file in it open"
        )
    } else {
        format!("a program still has its folder {folder} or a file in it open")
    };
    CommandError::plain(format!(
        "The worktree was kept as it is, because {why}. \
         Close that program and try again. Windows says: {error}"
    ))
}

/// Takes the linked worktree at `target_text` out of the checkout by renaming
/// its directory, then removes its record, so git no longer lists it. Caller
/// holds the repository lock; the rename and the record removal are all that
/// the lock is held for.
///
/// [`Taken::ByGit`] is one of the named cases ([`LeftToGit`]), and nothing was
/// touched. `Err` keeps the worktree: nothing was touched either, or what was
/// begun was undone, or the message says where the files are.
fn try_rename_aside(
    repo: &Path,
    target_text: &str,
    force: bool,
    last_look: &mut LastLook<'_>,
) -> Result<Taken, CommandError> {
    try_rename_aside_with(
        repo,
        target_text,
        force,
        last_look,
        &mut remove_own_worktree_record,
        &mut move_folder,
    )
}

/// Where a worktree is moved to that cannot be moved into [`TEARDOWN_DIR`]:
/// next to its own place, which is on the same disk.
fn beside(target: &Path, name: &str) -> Option<PathBuf> {
    let base = target.file_name()?.to_string_lossy();
    Some(
        target
            .parent()?
            .join(format!(".{base}.gitpulse-teardown-{name}")),
    )
}

/// One [`UNDECIDED`] file.
struct Undecided {
    marker: PathBuf,
    /// The process that moved the worktree, by the marker's name, and when it
    /// had started, if the system said.
    pid: u32,
    started_us: Option<u64>,
    /// Where the worktree was, and where it is now.
    target: PathBuf,
    aside: PathBuf,
}

/// Writes the marker and has it on the disk before the caller moves anything.
/// `started_us` is the start of the process the marker is named after.
fn write_undecided(
    marker: &Path,
    target: &Path,
    aside: &Path,
    started_us: Option<u64>,
) -> std::io::Result<()> {
    use std::io::Write;
    // As the system knows them, so that they are found again also when the
    // folder they are in is missing.
    let known = |path: &Path| {
        lane_identity(path)
            .to_str()
            .map(plain_path_text)
            .ok_or_else(|| std::io::Error::other("the path is not UTF-8"))
    };
    let text = serde_json::to_vec(&(known(target)?, known(aside)?, started_us))
        .map_err(std::io::Error::other)?;
    let mut file = std::fs::File::create_new(marker)?;
    file.write_all(&text)?;
    file.sync_all()
}

/// The undecided moves of this repository. One whose text is cut short was never
/// followed by a move, so it is left out; one that cannot be read is an error.
/// So is one that names a folder no removal of ours would have moved to.
fn undecided_in(holding: &Path) -> std::io::Result<Vec<Undecided>> {
    let listing = match std::fs::read_dir(holding) {
        Ok(listing) => listing,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut found = Vec::new();
    for entry in listing {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str().and_then(|name| name.strip_suffix(UNDECIDED)) else {
            continue;
        };
        let Some((pid, _)) = parse_aside_name(name) else {
            continue;
        };
        let text = match std::fs::read(entry.path()) {
            Ok(text) => text,
            // Decided since it was listed.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let Ok((target, aside, started_us)) =
            serde_json::from_slice::<(PathBuf, PathBuf, Option<u64>)>(&text)
        else {
            continue;
        };
        let aside = if aside.file_name().is_some_and(|last| last == name) {
            // Here, also when the repository itself was moved since.
            holding.join(name)
        } else if beside(&target, name).as_ref() == Some(&aside) {
            aside
        } else {
            return Err(std::io::Error::other(format!(
                "{} does not name a folder that a removal uses",
                entry.path().display()
            )));
        };
        found.push(Undecided {
            marker: entry.path(),
            pid,
            started_us,
            target,
            aside,
        });
    }
    Ok(found)
}

/// What became of one undecided move.
#[derive(Debug, PartialEq, Eq)]
enum Settled {
    /// There is nothing set aside (any more).
    Nothing,
    /// The process that moves it is still at it.
    InUse,
    PutBack,
    /// It cannot go back by itself, and why.
    Held(String),
    /// Git has no record of the worktree any more, so there is no worktree that
    /// the files could go back to be.
    Forgotten,
}

impl Settled {
    /// Why the files are still set aside, or `None` when they are not.
    fn why_aside(&self) -> Option<&str> {
        match self {
            Settled::Nothing | Settled::PutBack => None,
            Settled::InUse => Some("another removal is still at work on it"),
            Settled::Held(why) => Some(why),
            Settled::Forgotten => Some("Git has no record of it any more"),
        }
    }
}

/// How far a start time in a marker may differ from the one read now: Linux
/// works it out from the clock, which may have been set since.
const MOVER_START_SLACK_US: u64 = 2_000_000;

/// Whether another process that began this move still runs. One that has its id
/// but started at another time is not it.
fn mover_lives(move_: &Undecided) -> bool {
    move_.pid != std::process::id()
        && crate::sysload::procscan::process_start_us(move_.pid).is_some_and(|now| {
            move_
                .started_us
                .is_none_or(|then| now.abs_diff(then) <= MOVER_START_SLACK_US)
        })
}

/// Puts a worktree back that was moved aside by a removal which never decided:
/// the process ended in between, or could not put it back then.
fn settle_undecided(repo: &Path, move_: &Undecided) -> Settled {
    if ASIDES_IN_FLIGHT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .any(|busy| lane_identity(busy) == lane_identity(&move_.aside))
        || mover_lives(move_)
    {
        return Settled::InUse;
    }
    if path_is_gone(&move_.aside) {
        // Not while the folder it would be in is gone as well: that may be a
        // disk that is not connected.
        if move_
            .aside
            .parent()
            .is_some_and(|folder| !path_is_gone(folder))
        {
            let _ = std::fs::remove_file(&move_.marker);
        }
        return Settled::Nothing;
    }
    let target = move_.target.display();
    match move_.target.to_str() {
        None => return Settled::Held("its path is not UTF-8".into()),
        Some(text) => match find_own_worktree_record(repo, text) {
            Ok(Some(_)) => {}
            Ok(None) => return Settled::Forgotten,
            Err(e) => {
                return Settled::Held(format!(
                    "its record could not be read: {e}",
                    e = e.message()
                ))
            }
        },
    }
    if let Some(parent) = move_.target.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            return Settled::Held(format!(
                "the folder {} could not be made: {e}",
                parent.display()
            ));
        }
    }
    // Unix `rename` replaces an empty directory, so look first.
    if !path_is_gone(&move_.target) {
        return Settled::Held(format!("something else is at {target} now"));
    }
    if let Err(e) = std::fs::rename(&move_.aside, &move_.target) {
        // Another process may have put it back first.
        return if path_is_gone(&move_.aside) {
            Settled::Nothing
        } else {
            Settled::Held(format!("it could not be moved to {target}: {e}"))
        };
    }
    for ours in [HOLD_FILE, SENTINEL_FILE] {
        let _ = std::fs::remove_file(move_.target.join(ours));
    }
    let _ = std::fs::remove_file(move_.marker.with_extension("sibling"));
    let _ = std::fs::remove_file(&move_.marker);
    Settled::PutBack
}

/// [`settle_undecided`] for every undecided move of the repository. A move that
/// this process is making now is in flight, so it is left alone also without the
/// repository lock.
fn settle_all(repo: &Path) -> Result<Vec<(Undecided, Settled)>, CommandError> {
    let holding = resolve_git_common_dir(repo)?.join(TEARDOWN_DIR);
    let moves = undecided_in(&holding).map_err(|e| {
        format!(
            "could not read what is set aside in {}: {e}",
            holding.display()
        )
    })?;
    Ok(moves
        .into_iter()
        .map(|move_| {
            let settled = settle_undecided(repo, &move_);
            (move_, settled)
        })
        .collect())
}

/// The files of a worktree that are not at its place.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SetAside {
    pub at: PathBuf,
    /// Why they are not back.
    pub why: String,
}

/// Where the files of the worktree at `target_text` are, when a removal moved
/// them aside and they are not back. This puts them back first if it can, so
/// `None` means that what is at `target_text`, or that nothing is there, is all
/// there is to know.
pub(crate) fn files_set_aside(
    repo: &Path,
    target_text: &str,
) -> Result<Option<SetAside>, CommandError> {
    let settled = settle_all(repo)?;
    // Only now: a folder that was missing may have been made again.
    let wanted = lane_identity(Path::new(target_text));
    Ok(settled
        .into_iter()
        .filter(|(move_, _)| lane_identity(&move_.target) == wanted)
        .find_map(|(move_, settled)| {
            let why = settled.why_aside()?.to_string();
            Some(SetAside {
                at: move_.aside,
                why,
            })
        }))
}

/// Puts back what removals that never finished left aside, for a repository that
/// was just opened, on a thread of its own: nobody waits for it, and it may wait
/// for the repository lock.
pub fn settle_removals_in_background(repo_path: &str) {
    let repo_path = repo_path.to_string();
    let _ = crate::supervisor::spawn_one_of_many(
        "settle-removals",
        "unfinished worktree removals",
        move || {
            for note in settle_removals(&repo_path) {
                log::warn!(target: "worktree", "{note}");
            }
        },
    );
}

/// What [`settle_removals_in_background`] does. Returns what to say about it. A
/// repository that is not trusted is left as it is.
fn settle_removals(repo_path: &str) -> Vec<String> {
    let Ok(repo) = validate_repo(repo_path) else {
        return Vec::new();
    };
    let _repo_lock = repo_mutation_lock(&repo);
    let _guard = match _repo_lock.lock() {
        Ok(guard) => guard,
        Err(e) => return vec![e.into_message()],
    };
    match settle_all(&repo) {
        Ok(settled) => settled
            .iter()
            .filter_map(|(move_, settled)| settled_note(move_, settled))
            .collect(),
        Err(e) => vec![e.into_message()],
    }
}

/// What a person should hear about a move that was looked at, if anything.
fn settled_note(move_: &Undecided, settled: &Settled) -> Option<String> {
    match settled {
        Settled::Nothing | Settled::InUse => None,
        Settled::PutBack => Some(format!(
            "{} had been moved aside by a removal that did not finish, and was put back",
            move_.target.display()
        )),
        Settled::Held(_) | Settled::Forgotten => Some(format!(
            "{} holds the files of {}, which could not be put back, so it was left: {}",
            move_.aside.display(),
            move_.target.display(),
            settled.why_aside().unwrap_or_default()
        )),
    }
}

/// A line of `git status`, and the size and age of the file it names.
type Listed = (String, u64, Option<std::time::SystemTime>);

/// What a worktree holds beside its commit, without what Waylode keeps there.
#[derive(PartialEq)]
struct Contents {
    /// Changed and new files.
    changed: Vec<Listed>,
    /// Files git ignores, such as `.env`. An ignored directory is one entry,
    /// and what goes on in it (a build, say) is not looked at.
    ignored: Vec<Listed>,
}

/// The [`Contents`] of the worktree with `record`, whose directory is at `at`.
fn contents_at(repo: &Path, record: &Path, at: &Path) -> Result<Option<Contents>, CommandError> {
    let text = |path: &Path| {
        path.to_str()
            .map(str::to_string)
            .ok_or_else(|| CommandError::plain(format!("{} is not UTF-8", path.display())))
    };
    let (record, tree) = (text(record)?, text(at)?);
    // Named outright: its `.git` file may be relative, and nothing may start a
    // file watcher on a directory that is on its way out.
    let (listed, cut) = git_text_capped(
        repo,
        &[
            "--no-optional-locks",
            "--git-dir",
            &record,
            "--work-tree",
            &tree,
            "-c",
            "core.quotepath=off",
            "-c",
            "core.fsmonitor=false",
            "status",
            "--porcelain=v1",
            "-u",
            "-z",
            "--no-renames",
            "--ignore-submodules=none",
            "--ignored=matching",
        ],
        MAX_OUTPUT_BYTES,
    )?;
    if cut.is_some() {
        return Ok(None);
    }
    let (ignored, changed) = listed
        .split('\0')
        .filter_map(|line| Some((line, line.get(3..)?)))
        .filter(|(_, path)| !path.is_empty() && !is_runtime_state_artifact_path(path))
        .map(|(line, path)| {
            let found = std::fs::symlink_metadata(at.join(path))
                .ok()
                .filter(|found| !found.is_dir());
            (
                line.to_string(),
                found.as_ref().map_or(0, std::fs::Metadata::len),
                found.and_then(|found| found.modified().ok()),
            )
        })
        .partition(|(line, ..)| line.starts_with("!!"));
    Ok(Some(Contents { changed, ignored }))
}

/// Whether the reason why a worktree's files could not be listed will be there next
/// time too: Git ran out of time over them, or cannot read the index. One that never
/// got its turn is not such a reason.
fn never_to_be_listed(why: &str, record: &Path) -> bool {
    (is_timed_out(why) && !is_slot_wait_timeout(why)) || index_is_broken(record)
}

/// Whether the index of a worktree is there and cannot be read, by its record.
fn index_is_broken(record: &Path) -> bool {
    let index = record.join("index");
    let options = || gix::index::decode::Options::default();
    index.is_file()
        && [gix::hash::Kind::Sha1, gix::hash::Kind::Sha256]
            .into_iter()
            .all(|hash| gix::index::File::at(&index, hash, false, options()).is_err())
}

/// Keeps a worktree that was clean and has something in it now. `at` is where
/// its directory is, moved aside or not.
fn refuse_changes_at(repo: &Path, worktree_text: &str, at: &Path) -> Result<(), CommandError> {
    let changed = if at == Path::new(worktree_text) {
        changed_paths_before_removal(worktree_text)?.0.len()
    } else {
        let record = find_own_worktree_record(repo, worktree_text)?
            .ok_or_else(|| CommandError::plain("git no longer lists the worktree"))?;
        contents_at(repo, &record, at)?
            .ok_or_else(|| CommandError::plain("it holds more files than can be listed"))?
            .changed
            .len()
    };
    if changed == 0 {
        return Ok(());
    }
    Err(CommandError::plain(format!(
        "{changed} file change(s) came into the worktree after the merge"
    )))
}

/// Asked once, as late as a worktree can still be put back: with the directory
/// its files are in now, which is no longer the worktree's own path once they
/// were moved aside, and so no place to run Git in. `Err` keeps the worktree.
/// It runs under the repository lock, so it must not take that lock or wait.
pub(crate) type LastLook<'a> = dyn FnMut(&Path) -> Result<(), CommandError> + 'a;

/// [`try_rename_aside`] with the removal of the record and the rename that
/// puts the directory back passed in, so a test can make the second one fail
/// after the first has happened.
fn try_rename_aside_with(
    repo: &Path,
    target_text: &str,
    force: bool,
    last_look: &mut LastLook<'_>,
    remove_record: &mut dyn FnMut(&Path, &str) -> Result<(), CommandError>,
    rename_back: &mut dyn FnMut(&Path, &Path) -> std::io::Result<()>,
) -> Result<Taken, CommandError> {
    let left = |to_git: LeftToGit| Ok(Taken::ByGit(to_git));
    let kept = |why: String| format!("The worktree was kept, because {why}");
    let target = Path::new(target_text);
    // A relative path would resolve against the working directory, here and
    // wherever a sweep later reads it back.
    if !target.is_absolute() || !std::fs::symlink_metadata(target).is_ok_and(|meta| meta.is_dir()) {
        return left(LeftToGit::NoWorktree);
    }
    let record = find_own_worktree_record(repo, target_text)
        .map_err(|e| e.wrap(|e| kept(format!("its record could not be looked up: {e}"))))?;
    let Some(record) = record else {
        return left(LeftToGit::NoWorktree);
    };
    if record.join("locked").exists() {
        return left(LeftToGit::Locked);
    }
    if !force {
        let (changed, _) = changed_paths_before_removal(target_text)
            .map_err(|e| e.wrap(|e| kept(format!("it could not be checked for changes: {e}"))))?;
        if !changed.is_empty() {
            return left(LeftToGit::Unsaved);
        }
        // A repository in the worktree that was committed as a link shows no change
        // and has none of the traces below. In place, the removal says why it stays.
        let may = submodules_may_hold_work(target, &record)
            .map_err(|e| kept(format!("it could not be checked for submodules: {e}")))?;
        if may {
            return left(LeftToGit::Unsaved);
        }
    }
    if record.join("modules").exists() || target.join(".gitmodules").exists() {
        return left(if force {
            LeftToGit::Submodules
        } else {
            LeftToGit::NoRepositoryInside
        });
    }
    // What is there now is all that may be there once it was moved.
    let before = match contents_at(repo, &record, target) {
        Ok(Some(before)) => before,
        Ok(None) if force => return left(LeftToGit::Unlisted),
        Ok(None) => return Err(kept("it holds more files than can be listed".into()).into()),
        Err(e) if force && never_to_be_listed(e.message(), &record) => {
            return left(LeftToGit::Unlisted)
        }
        Err(e) => return Err(e.wrap(|e| kept(format!("its files could not be listed: {e}")))),
    };
    if !force && !before.changed.is_empty() {
        return left(LeftToGit::Unsaved);
    }
    let common = resolve_git_common_dir(repo)
        .map_err(|e| e.wrap(|e| kept(format!("the repository could not be read: {e}"))))?;
    let holding = common.join(TEARDOWN_DIR);
    if std::fs::create_dir_all(&holding).is_err() {
        return left(LeftToGit::NoHolding);
    }
    let name = new_aside_name();
    let token = new_aside_token();
    let (aside, marker) = if same_device(target, &holding) {
        (holding.join(&name), None)
    } else {
        let aside = beside(target, &name)
            .ok_or_else(|| kept("its folder has no folder above it".into()))?;
        let marker = holding.join(format!("{name}.sibling"));
        // The aside's path, then the token the sentinel inside it repeats:
        // the sweep deletes what a marker names only when both agree.
        let text = format!("{}\n{token}", aside.to_string_lossy());
        if std::fs::write(&marker, text.as_bytes()).is_err() {
            return left(LeftToGit::NoHolding);
        }
        (aside, Some(marker))
    };
    let undecided = holding.join(format!("{name}{UNDECIDED}"));
    let forget_markers = || {
        for marker in marker.iter().chain([&undecided]) {
            let _ = std::fs::remove_file(marker);
        }
    };
    // Unix `rename` replaces an empty directory, so a name already taken has
    // to be seen first.
    if std::fs::symlink_metadata(&aside).is_ok() {
        forget_markers();
        return Err(kept(format!("{} is taken already", aside.display())).into());
    }
    let started_us = crate::sysload::procscan::process_start_us(std::process::id());
    if write_undecided(&undecided, target, &aside, started_us).is_err() {
        forget_markers();
        return left(LeftToGit::NoHolding);
    }
    let held = TeardownAside::register(aside.clone(), marker.clone());
    if let Err(e) = move_folder(target, &held.path) {
        forget_markers();
        match e.kind() {
            std::io::ErrorKind::CrossesDevices => return left(LeftToGit::OtherDisk),
            std::io::ErrorKind::InvalidFilename => return left(LeftToGit::LongName),
            _ => {}
        }
        // A caller that knows more of what may be in the folder says it better.
        last_look(target)?;
        return Err(kept_in_place(target, &e));
    }
    let mut put_back = |why: String| -> String {
        match rename_back(&held.path, target) {
            Ok(()) => {
                if let Some(marker) = &held.marker {
                    let _ = std::fs::remove_file(target.join(SENTINEL_FILE));
                    let _ = std::fs::remove_file(marker);
                }
                let _ = std::fs::remove_file(&undecided);
                format!("{why}; the worktree was put back")
            }
            Err(e) => {
                // The files are the person's and may no longer have a record:
                // a sweep must not take them. The undecided marker stays, and
                // a hold file inside says so too, across restarts; failing that, this process keeps the aside
                // registered for as long as it lives.
                if std::fs::write(held.path.join(HOLD_FILE), why.as_bytes()).is_err() {
                    std::mem::forget(TeardownAside::register(held.path.clone(), None));
                }
                format!(
                    "{why}; and putting the worktree back from {} failed: {e}. \
                     Its files are kept there and are not swept",
                    held.path.display()
                )
            }
        }
    };
    // Before the sentinel, which would be a file the worktree did not have. What
    // still runs in the directory moved with it and can go on writing there.
    let looked = last_look(&held.path).and_then(|()| {
        if contents_at(repo, &record, &held.path)?.as_ref() == Some(&before) {
            Ok(())
        } else {
            Err("files in it changed while it was being removed".into())
        }
    });
    if let Err(e) = looked {
        return Err(e.wrap(|why| put_back(why.to_string())));
    }
    if held.marker.is_some() {
        let sentinel = format!("{}\n{token}", common.to_string_lossy());
        if let Err(e) = std::fs::write(held.path.join(SENTINEL_FILE), sentinel) {
            return Err(put_back(format!("could not mark the aside as ours: {e}")).into());
        }
    }
    if let Err(e) = remove_record(repo, target_text) {
        return Err(e.wrap(|why| put_back(why.to_string())));
    }
    match still_listed(repo, target_text) {
        Ok(false) => {
            // Decided. If this file stays, the aside is kept, not lost.
            let _ = std::fs::remove_file(&undecided);
            Ok(Taken::Aside(held))
        }
        Ok(true) => Err(put_back(format!("git still lists {target_text}")).into()),
        Err(e) => Err(e.wrap(|why| put_back(why.to_string()))),
    }
}

/// Removes a worktree with the repository lock held only across a rename: the
/// directory is moved aside and its record removed, and the (slow) deletion of
/// the files is left to [`finish_teardown`] once the caller has let the lock
/// go. In the cases that are Git's ([`LeftToGit`]), `fallback` removes it in place,
/// under the lock. One owner for both the merge-and-teardown and the Worktrees
/// panel's delete.
///
/// Not judged exactly as run: the gate is asked about `worktree remove`, whose
/// effect this has, and the rename itself is no git command.
///
/// `Ok(Some(aside))` is a worktree that is gone from git's point of view and
/// whose files are still to be deleted; `Ok(None)` one that is gone entirely.
/// `Err` keeps it. One that a program holds open on Windows is kept also when the
/// removal is forced: that gives up what is not saved, not half of the folder.
fn remove_worktree_split(
    repo: &Path,
    target_text: &str,
    force: bool,
    last_look: &mut LastLook<'_>,
    fallback: &mut dyn FnMut() -> Result<(), CommandError>,
) -> Result<Option<TeardownAside>, CommandError> {
    let left = match try_rename_aside(repo, target_text, force, last_look)? {
        Taken::Aside(aside) => return Ok(Some(aside)),
        Taken::ByGit(left) => left,
    };
    let target = Path::new(target_text);
    last_look(target)?;
    if cfg!(windows) && left.deletes() {
        refuse_held_folder(repo, target)?;
    }
    fallback().map_err(|e| say_what_git_left(repo, target_text, e))?;
    Ok(None)
}

/// Moves the folder of a worktree a step aside and back, which Windows does not allow
/// while a program has something in it open. Git would then delete all it can, fail, and
/// take the worktree off its list. Marked as undecided meanwhile, so that it also goes
/// back when this process ends in between.
fn refuse_held_folder(repo: &Path, target: &Path) -> Result<(), CommandError> {
    let holding = resolve_git_common_dir(repo)?.join(TEARDOWN_DIR);
    let name = new_aside_name();
    let undecided = holding.join(format!("{name}{UNDECIDED}"));
    let kept = |why: String| CommandError::plain(format!("The worktree was kept, because {why}"));
    let aside =
        beside(target, &name).ok_or_else(|| kept("its folder has no folder above it".into()))?;
    let started_us = crate::sysload::procscan::process_start_us(std::process::id());
    std::fs::create_dir_all(&holding)
        .and_then(|()| write_undecided(&undecided, target, &aside, started_us))
        .map_err(|e| kept(format!("{} could not be written: {e}", undecided.display())))?;
    let held = TeardownAside::register(aside, None);
    let moved = move_folder(target, &held.path);
    if moved.is_ok() {
        // The file stays when this fails, so the folder goes back as soon as it can.
        move_folder(&held.path, target).map_err(|e| {
            CommandError::plain(format!(
                "The worktree was not removed, and its files are in {} now: they could not be put back: {e}",
                held.path.display()
            ))
        })?;
    }
    let _ = std::fs::remove_file(&undecided);
    moved.map_err(|e| kept_in_place(target, &e))
}

/// Adds to Git's error that it stopped half-way, when it did.
fn say_what_git_left(repo: &Path, target_text: &str, error: CommandError) -> CommandError {
    if path_is_gone(Path::new(target_text)) || !matches!(still_listed(repo, target_text), Ok(false))
    {
        return error;
    }
    error.wrap(|e| {
        format!(
            "{e}. Git no longer lists the worktree, but could not delete all of its folder: \
             what is left is in {target_text}, and you can delete that folder yourself"
        )
    })
}

/// The production deleter for [`finish_teardown`]. A named function, not
/// `std::fs::remove_dir_all` itself, which does not satisfy the seam's
/// higher-ranked `&Path` signature.
fn delete_dir_tree(path: &Path) -> std::io::Result<()> {
    delete_dir_tree_with(path, &|path| std::fs::remove_dir_all(path))
}

/// How many times a recursive delete is retried after NotFound from inside
/// its walk before the NotFound is reported.
const VANISHED_WALK_RETRIES: usize = 8;

/// Whether `path` is confirmed absent (NotFound, not any other error and not
/// a symlink's target). The one check that lets a NotFound from a delete count
/// as "already removed".
pub(super) fn path_is_gone(path: &Path) -> bool {
    matches!(std::fs::symlink_metadata(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

/// Deletes a tree with `remove_once`, treating NotFound as the goal state. A
/// concurrent sweep can delete the tree, or children of it, while this walk is
/// reading it, so NotFound can come from the top or from inside the walk: if
/// the tree is gone it is done, and if it is not the walk is run again over
/// what is left. Every other error is returned as it came, and a NotFound
/// that persists past [`VANISHED_WALK_RETRIES`] with the tree still there is
/// returned too. On Windows an access denial counts as that too, since it is
/// how a tree another delete is finishing answers; a denial that outlasts the
/// retries is returned as it came.
fn delete_dir_tree_with(
    path: &Path,
    remove_once: &dyn Fn(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let mut attempt = 0;
    loop {
        match remove_once(path) {
            Err(e) if is_vanishing_walk(&e) => {
                if path_is_gone(path) {
                    return Ok(());
                }
                attempt += 1;
                if attempt > VANISHED_WALK_RETRIES {
                    return Err(e);
                }
                if e.kind() != std::io::ErrorKind::NotFound {
                    std::thread::sleep(DELETE_PENDING_BACKOFF);
                }
            }
            other => return other,
        }
    }
}

/// How long to wait before walking again a tree Windows refused access to
/// because another delete has not finished with it.
const DELETE_PENDING_BACKOFF: Duration = Duration::from_millis(50);

/// Looks at `path` the way [`delete_dir_tree_with`] deletes it: an answer
/// that may only be another delete finishing ([`is_vanishing_walk`] other than
/// NotFound, so on Windows a delete-pending entry's "Access is denied") is
/// asked again after [`DELETE_PENDING_BACKOFF`], up to
/// [`VANISHED_WALK_RETRIES`] times, and then returned as it came. NotFound and
/// every other answer are returned at once.
fn settled_metadata(path: &Path) -> std::io::Result<std::fs::Metadata> {
    settle_vanishing(|| std::fs::symlink_metadata(path), DELETE_PENDING_BACKOFF)
}

fn settle_vanishing<T>(
    mut look: impl FnMut() -> std::io::Result<T>,
    backoff: Duration,
) -> std::io::Result<T> {
    let mut attempt = 0;
    loop {
        match look() {
            Err(e)
                if e.kind() != std::io::ErrorKind::NotFound
                    && is_vanishing_walk(&e)
                    && attempt < VANISHED_WALK_RETRIES =>
            {
                attempt += 1;
                std::thread::sleep(backoff);
            }
            other => return other,
        }
    }
}

/// Whether a failed delete may only be another delete of the same tree
/// finishing. Unix says so with NotFound. Windows keeps a deleted entry in a
/// delete-pending state until its last handle closes, and says "Access is
/// denied" to anything that touches it meanwhile, "directory not empty" when
/// the other delete is still removing children, or a sharing violation
/// (resource busy) while it holds a handle; the tree is then gone a
/// moment later, which the caller confirms before calling it done.
fn is_vanishing_walk(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::NotFound
        || (cfg!(windows)
            && matches!(
                error.kind(),
                std::io::ErrorKind::PermissionDenied
                    | std::io::ErrorKind::DirectoryNotEmpty
                    | std::io::ErrorKind::ResourceBusy
            ))
}

/// Deletes the files [`remove_worktree_split`] moved aside, with the lock
/// released. A failure leaves the worktree removed (git no longer knows it)
/// and says where the files are; the next teardown's sweep retries them.
fn finish_teardown(
    aside: Option<TeardownAside>,
    delete_aside: &mut dyn FnMut(&Path) -> std::io::Result<()>,
) -> Option<String> {
    let aside = aside?;
    match delete_aside(&aside.path) {
        Ok(()) => {
            if let Some(marker) = &aside.marker {
                let _ = std::fs::remove_file(marker);
            }
            None
        }
        Err(e) => Some(format!(
            "The worktree is removed, but its files at {} could not be deleted: {e}. \
             The next teardown retries them.",
            aside.path.display()
        )),
    }
}

/// What one [`sweep_teardown_asides`] did.
#[derive(Debug, Default, PartialEq, Eq)]
struct SweepReport {
    removed: usize,
    /// A worktree record still points into it, so it is not leftover.
    kept: usize,
    /// Left alone, each with why: a symlink, one that could not be deleted,
    /// a marker that could not be read.
    problems: Vec<String>,
    /// Leftovers not deleted because the cap was reached.
    beyond_cap: usize,
}

impl SweepReport {
    /// What a person should hear about: each problem and the cap being hit,
    /// each bounded to [`SWEEP_NOTE_LEN`] characters. At most `SWEEP_CAP + 2`
    /// entries: past the cap, problems are counted. Empty for a sweep with
    /// nothing to say.
    fn notes(&self) -> Vec<String> {
        let mut parts: Vec<String> = self.problems.iter().take(SWEEP_CAP).cloned().collect();
        let unnamed = self.problems.len() - parts.len();
        if unnamed > 0 {
            parts.push(format!("{unnamed} more like these are not listed"));
        }
        if self.beyond_cap > 0 {
            parts.push(format!(
                "{} more leftover teardown director{} wait for the next teardown (the sweep deletes at most {SWEEP_CAP} at a time)",
                self.beyond_cap,
                if self.beyond_cap == 1 { "y" } else { "ies" }
            ));
        }
        parts
            .into_iter()
            .map(|note| match note.char_indices().nth(SWEEP_NOTE_LEN) {
                Some((at, _)) => format!("{}...", &note[..at]),
                None => note,
            })
            .collect()
    }

    /// [`SweepReport::notes`] as one line.
    #[cfg(test)]
    fn note(&self) -> Option<String> {
        let notes = self.notes();
        (!notes.is_empty()).then(|| notes.join("; "))
    }
}

/// Deletes what an earlier teardown moved aside and did not finish deleting
/// (a crash, or a delete that failed). This is the retry. It takes only
/// entries named like ours in `<common>/gitpulse-teardown` (and the
/// directories their `.sibling` markers name), at most [`SWEEP_CAP`] per call,
/// never one that a worktree record still points into or that this process is
/// deleting now or that another process made less than
/// [`FOREIGN_ASIDE_MIN_AGE`] ago, and never a symlink.
///
/// It runs at the start of every teardown, so a repository with nothing to
/// sweep pays one `read_dir` of a directory that usually does not exist. It
/// fails closed: when the worktree records cannot be read, so that "a record
/// points into it" cannot be checked, it deletes nothing and says so.
fn sweep_teardown_asides(repo: &Path) -> SweepReport {
    sweep_teardown_asides_from(
        repo,
        &|holding| {
            Ok(std::fs::read_dir(holding)?
                .map(|entry| {
                    entry.map(|entry| {
                        (
                            entry.file_name().to_string_lossy().into_owned(),
                            entry.path(),
                        )
                    })
                })
                .collect())
        },
        &delete_dir_tree,
    )
}

/// A listing of the holding directory: `(name, path)` per entry, or the error
/// reading that entry, or the error listing it at all.
type EntryListing = std::io::Result<Vec<std::io::Result<(String, PathBuf)>>>;

/// [`sweep_teardown_asides`] with the listing of the holding directory and the
/// deleter passed in, so a test can hand it an entry that failed to read or an
/// aside that another sweep deletes first.
fn sweep_teardown_asides_from(
    repo: &Path,
    list_entries: &dyn Fn(&Path) -> EntryListing,
    delete_tree: &dyn Fn(&Path) -> std::io::Result<()>,
) -> SweepReport {
    let mut report = SweepReport::default();
    let holding = match resolve_git_common_dir(repo) {
        Ok(common) => common.join(TEARDOWN_DIR),
        Err(e) => {
            report.problems.push(format!(
                "leftover teardown directories were not checked: {e}",
                e = e.message()
            ));
            return report;
        }
    };
    let listing = match list_entries(&holding) {
        Ok(listing) => listing,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return report,
        Err(e) => {
            report.problems.push(format!(
                "leftover teardown directories in {} were not checked: {e}",
                holding.display()
            ));
            return report;
        }
    };
    // Before anything is deleted: what a removal moved and never decided on.
    match settle_all(repo) {
        Ok(settled) => report.problems.extend(
            settled
                .iter()
                .filter_map(|(move_, settled)| settled_note(move_, settled)),
        ),
        Err(e) => {
            report.problems.push(format!(
                "unfinished removals were not looked at, so no leftover was deleted this time: {e}",
                e = e.message()
            ));
            return report;
        }
    }
    // (entry, the directory to delete, the marker to delete with it)
    let mut leftovers: Vec<(PathBuf, Option<PathBuf>, u32, u128)> = Vec::new();
    for entry in listing {
        let (name, path) = match entry {
            Ok(entry) => entry,
            Err(e) => {
                report.problems.push(format!(
                    "an entry of {} could not be read, so it was not looked at: {e}",
                    holding.display()
                ));
                continue;
            }
        };
        let (stem, is_marker) = match name.strip_suffix(".sibling") {
            Some(stem) => (stem, true),
            None => (name.as_str(), false),
        };
        let Some((pid, nanos)) = parse_aside_name(stem) else {
            continue;
        };
        if is_marker {
            leftovers.push((path.clone(), Some(path), pid, nanos));
        } else {
            leftovers.push((path, None, pid, nanos));
        }
    }
    leftovers.sort();
    // No `worktrees` directory is no linked worktrees. Any other failure to
    // read the records leaves "a record points into it" unchecked, and
    // nothing is deleted on a pass that cannot check it.
    let records = match worktree_records(repo) {
        Ok(records) => records,
        Err(e) => {
            let no_records = holding.parent().is_some_and(|common| {
                matches!(
                    std::fs::symlink_metadata(common.join("worktrees")),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound
                )
            });
            if !no_records {
                report.problems.push(format!(
                    "the worktree records could not be read, so no leftover was deleted this time: {e}", e = e.message()
                ));
                return report;
            }
            Vec::new()
        }
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let in_flight = ASIDES_IN_FLIGHT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    // Only what is deleted, or was to be, counts towards the cap: a folder that
    // stays would otherwise hold up the others for as long as it is there.
    let mut deletes = 0;
    for (entry, marker, pid, nanos) in leftovers {
        // Looked at now and not in the listing: the marker is written before
        // its aside, so an aside that was listed has it or is decided.
        let undecided = holding
            .join(entry.file_stem().unwrap_or_default())
            .with_extension(UNDECIDED.trim_start_matches('.'));
        if !path_is_gone(&undecided) {
            continue;
        }
        // The directory to delete: the entry itself, or what its marker names
        // (the marker's token is checked against the sentinel further down).
        let mut marker_token = None;
        let target = match &marker {
            None => entry.clone(),
            Some(marker) => {
                let text = std::fs::read(marker).ok().filter(|text| text.len() <= 4096);
                let text = text.map(|text| String::from_utf8_lossy(&text).into_owned());
                let Some((named, token)) = text.as_deref().and_then(|text| text.rsplit_once('\n'))
                else {
                    report.problems.push(format!(
                        "could not read the marker {}, so what it names was left",
                        marker.display()
                    ));
                    continue;
                };
                marker_token = Some(token.to_string());
                let named = PathBuf::from(named);
                // Never resolved against the working directory.
                if !named.is_absolute() {
                    report.problems.push(format!(
                        "the marker {} names a relative path, so it was left",
                        marker.display()
                    ));
                    continue;
                }
                let stem = marker
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| name.strip_suffix(".sibling"))
                    .unwrap_or_default();
                let ours = named
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        name.starts_with('.')
                            && name.ends_with(&format!(".gitpulse-teardown-{stem}"))
                    });
                if !ours {
                    report.problems.push(format!(
                        "the marker {} names {}, which is not a teardown directory, so it was left",
                        marker.display(),
                        named.display()
                    ));
                    continue;
                }
                named
            }
        };
        if in_flight.contains(&target) {
            continue;
        }
        // Another process's fresh aside may still be in use by it. One dated
        // far ahead is not fresh, it is wrong.
        let dated_ahead = nanos > now.saturating_add(FUTURE_SLACK.as_nanos());
        if pid != std::process::id()
            && !dated_ahead
            && now.saturating_sub(nanos) < FOREIGN_ASIDE_MIN_AGE.as_nanos()
        {
            continue;
        }
        // A concurrent sweep may be deleting this very aside: on Windows the
        // entry then answers "Access is denied" until that delete finishes.
        match settled_metadata(&target) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Some(marker) = &marker {
                    let _ = std::fs::remove_file(marker);
                }
                continue;
            }
            Err(e) => {
                report
                    .problems
                    .push(format!("could not look at {}: {e}", target.display()));
                continue;
            }
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                report.problems.push(format!(
                    "{} is not a plain directory, so it was left",
                    target.display()
                ));
                continue;
            }
            Ok(_) => {}
        }
        if target.join(HOLD_FILE).exists() {
            report.problems.push(format!(
                "{} holds a worktree's files that could not be put back, so it was left",
                target.display()
            ));
            continue;
        }
        if let Some(token) = &marker_token {
            let sentinel = std::fs::read(target.join(SENTINEL_FILE))
                .ok()
                .filter(|text| text.len() <= 4096)
                .map(|text| String::from_utf8_lossy(&text).into_owned());
            let common = holding
                .parent()
                .map(|dir| dir.to_string_lossy().into_owned());
            let ours = sentinel
                .as_deref()
                .and_then(|text| text.rsplit_once('\n'))
                .is_some_and(|(written, found)| {
                    found == token && Some(written) == common.as_deref()
                });
            if !ours {
                report.problems.push(format!(
                    "{} is named by a marker but was not marked as this repository's teardown, so it was left",
                    target.display()
                ));
                continue;
            }
        }
        let identity = lane_identity(&target);
        if records.iter().any(|(_, gitdir)| {
            gitdir.starts_with(&target)
                || lane_identity(gitdir.parent().unwrap_or(gitdir)) == identity
        }) {
            report.kept += 1;
            continue;
        }
        if deletes >= SWEEP_CAP {
            report.beyond_cap += 1;
            continue;
        }
        deletes += 1;
        match delete_tree(&target) {
            Ok(()) => {
                if let Some(marker) = &marker {
                    let _ = std::fs::remove_file(marker);
                }
                report.removed += 1;
            }
            // Gone already (another sweep deleted it between the listing and
            // this delete): the goal state, and that sweep reports it. Only
            // when the aside is confirmed gone: a NotFound with the tree still
            // there is a failure, and the marker is what finds a sibling aside.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && path_is_gone(&target) => {
                if let Some(marker) = &marker {
                    let _ = std::fs::remove_file(marker);
                }
            }
            Err(e) => report.problems.push(format!(
                "could not delete the leftover {}: {e}",
                target.display()
            )),
        }
    }
    report
}

/// Removes the merged worktree, trying up to [`MAX_REMOVE_ATTEMPTS`] times
/// with [`REMOVE_BACKOFF`] between. When a try fails after taking the
/// directory away (a partial delete), git still lists the worktree, and only
/// its own record is removed to finish it. Either way the removal is reported
/// as done only once git no longer lists the path. Caller holds the
/// repository lock.
fn remove_with_retry(
    repo: &Path,
    worktree_text: &str,
    sleep: &mut dyn FnMut(Duration),
) -> Result<(), CommandError> {
    let mut last = CommandError::plain(String::new());
    for attempt in 0..MAX_REMOVE_ATTEMPTS {
        if attempt > 0 {
            sleep(REMOVE_BACKOFF[attempt - 1]);
        }
        match remove_worktree_locked(repo, worktree_text, true) {
            Ok(()) => {
                return if still_listed(repo, worktree_text)? {
                    Err(format!("git removed {worktree_text} but still lists it").into())
                } else {
                    Ok(())
                };
            }
            Err(e) => last = e,
        }
        if !Path::new(worktree_text).exists() {
            remove_own_worktree_record(repo, worktree_text).map_err(|e| {
                last.clone()
                    .wrap(|last| format!("{last}; finishing the removal failed: {}", e.message()))
            })?;
            return if still_listed(repo, worktree_text)? {
                Err(last.wrap(|last| format!("{last}; git still lists {worktree_text}")))
            } else {
                Ok(())
            };
        }
    }
    Err(last.wrap(|last| {
        format!("The worktree could not be removed after {MAX_REMOVE_ATTEMPTS} attempts: {last}")
    }))
}

/// Git's arguments for the merge step of [`merge_and_teardown_worktree`].
/// A squash is the one [`GitWriter::merge_argv`] runs for every squash merge.
pub fn merge_teardown_argv(branch: &str, squash: bool) -> Vec<String> {
    if squash {
        GitWriter::merge_argv(branch, MergeMode::Squash)
            .into_iter()
            .map(String::from)
            .collect()
    } else {
        vec!["merge".into(), "--ff-only".into(), branch.into()]
    }
}

/// What a worktree removal left to say. The worktree itself is removed
/// whenever the call is `Ok`; this is only about the files after it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorktreeRemoval {
    /// The files moved aside for deletion could not all be deleted, or a
    /// leftover from an earlier removal could not be cleared. Names the path;
    /// the next removal retries it.
    #[serde(default)]
    pub cleanup_error: Option<String>,
    /// What the sweep before this removal could not clear; see
    /// [`MergeTeardownResult::sweep_problems`].
    #[serde(default)]
    pub sweep_problems: Vec<String>,
    /// The `pre_remove` hook of a forced removal failed, or the hooks file
    /// could not be read to tell whether there is one. What the hook takes
    /// down may still be there.
    #[serde(default)]
    pub hook_error: Option<String>,
    /// The repository lists a `pre_remove` hook that was not approved, so it
    /// did not run.
    #[serde(default)]
    pub hook_notice: Option<String>,
}

/// What a `pre_remove` hook left to say about a removal that goes on.
#[derive(Debug, Default)]
pub(crate) struct PreRemoveNotes {
    pub(crate) error: Option<String>,
    pub(crate) notice: Option<String>,
}

/// Runs the repository's approved `pre_remove` hook in the worktree at
/// `target_path`, which is about to be removed. Nothing runs for a removal that
/// is refused anyway (a locked worktree, one `check` keeps, and without `force`
/// one with changes), so a worktree that stays keeps what the hook would take
/// down. The checks of the removal itself come after it all the same.
///
/// A hook that fails keeps the worktree ([`IpcErrorKind::PreRemoveHookFailed`]),
/// since it cannot be tried again once the files are gone. With `force` the
/// removal goes on and the failure is reported. The caller holds no lock.
pub(crate) fn run_pre_remove_hook(
    repo: &Path,
    target_path: &str,
    force: bool,
    check: &mut dyn FnMut(&str) -> Result<(), CommandError>,
) -> Result<PreRemoveNotes, CommandError> {
    let mut notes = PreRemoveNotes::default();
    match lists_hook(repo, "pre_remove") {
        Ok(true) => {}
        Ok(false) => return Ok(notes),
        // A typo there does not make a worktree impossible to remove.
        Err(e) => {
            log::warn!("no pre_remove hook ran for {target_path}: {}", e.message());
            notes.error = Some(e.into_message());
            return Ok(notes);
        }
    }
    let identity = lane_identity(Path::new(&plain_path_text(target_path)));
    let Some(entry) = read_worktree_entries(repo)?
        .into_iter()
        .skip(1)
        .find(|entry| lane_identity(Path::new(&entry.path)) == identity)
    else {
        return Ok(notes);
    };
    let worktree = Path::new(&entry.path);
    if entry.is_locked || !worktree.is_dir() {
        return Ok(notes);
    }
    if !force {
        let (changed, _) = changed_paths_before_removal(&entry.path).map_err(|e| {
            e.wrap(|e| {
                format!("The worktree was kept, because it could not be checked for changes: {e}")
            })
        })?;
        if !changed.is_empty() || refuse_submodule_work(repo, &entry.path).is_err() {
            return Ok(notes);
        }
    }
    check(&entry.path)?;
    let branch = entry.branch.as_deref().unwrap_or("");
    let ran = run_repo_hooks(
        repo,
        worktree,
        "pre_remove",
        &[
            ("WAYLODE_BRANCH", branch),
            ("WAYLODE_WORKTREE_PATH", &entry.path),
            ("GITPULSE_BRANCH", branch),
            ("GITPULSE_WORKTREE_PATH", &entry.path),
        ],
    );
    match ran {
        Ok(outcome) => notes.notice = outcome.skipped,
        Err(e) if force => notes.error = Some(e.into_message()),
        Err(e) => {
            return Err(CommandError::typed(
                IpcErrorKind::PreRemoveHookFailed,
                format!(
                    "The worktree was kept, because its pre_remove hook failed: {}",
                    e.message()
                ),
            ))
        }
    }
    // Not every caller has somewhere to show it.
    for said in notes.error.iter().chain(&notes.notice) {
        log::warn!("{} is being removed, but: {said}", entry.path);
    }
    Ok(notes)
}

/// Removes a linked worktree. Git refuses the main worktree itself.
///
/// The repository lock is held across a rename, not the deletion: see
/// [`remove_worktree_split`].
pub fn remove_worktree(
    repo_path: &str,
    target_path: &str,
    force: bool,
) -> Result<WorktreeRemoval, CommandError> {
    remove_worktree_with(repo_path, target_path, force, &mut delete_dir_tree)
}

/// [`remove_worktree`] with the deletion of the moved-aside files passed in:
/// it is called once the lock is released, with the directory to delete (and
/// not at all when the removal was done in place), so a caller can tell the
/// lock-held time from the deletion's.
pub fn remove_worktree_with(
    repo_path: &str,
    target_path: &str,
    force: bool,
    delete_aside: &mut dyn FnMut(&Path) -> std::io::Result<()>,
) -> Result<WorktreeRemoval, CommandError> {
    remove_worktree_inner(
        repo_path,
        target_path,
        force,
        true,
        &mut |_| Ok(()),
        &mut |_| Ok(()),
        delete_aside,
    )
}

/// [`remove_worktree`] for a caller with something of its own to be sure of.
/// `check` is asked with the worktree's path, still in its place, under the
/// repository lock and as the last thing before the removal begins. Its error
/// keeps the worktree, forced or not. It is also asked before a `pre_remove`
/// hook runs, which can take minutes: what the caller found before is old then.
pub(crate) fn remove_worktree_after_check(
    repo_path: &str,
    target_path: &str,
    force: bool,
    check: &mut dyn FnMut(&str) -> Result<(), CommandError>,
) -> Result<WorktreeRemoval, CommandError> {
    remove_worktree_inner(
        repo_path,
        target_path,
        force,
        true,
        check,
        &mut |_| Ok(()),
        &mut delete_dir_tree,
    )
}

/// [`remove_worktree`] for a caller that has saved what is in the worktree and
/// has to know that nothing was added since: see [`LastLook`]. An error from
/// `last_look` is returned with the worktree still there, or, if it could not be
/// put back, saying where its files are. It runs no `pre_remove` hook: the caller
/// has, with [`run_pre_remove_hook`], since what the hook changes is saved too.
pub(crate) fn remove_worktree_after_look(
    repo_path: &str,
    target_path: &str,
    force: bool,
    last_look: &mut LastLook<'_>,
) -> Result<WorktreeRemoval, CommandError> {
    remove_worktree_inner(
        repo_path,
        target_path,
        force,
        false,
        &mut |_| Ok(()),
        last_look,
        &mut delete_dir_tree,
    )
}

fn remove_worktree_inner(
    repo_path: &str,
    target_path: &str,
    force: bool,
    pre_remove: bool,
    check: &mut dyn FnMut(&str) -> Result<(), CommandError>,
    last_look: &mut LastLook<'_>,
    delete_aside: &mut dyn FnMut(&Path) -> std::io::Result<()>,
) -> Result<WorktreeRemoval, CommandError> {
    let repo = validate_repo(repo_path)?;
    // A path the removal refuses outright is refused before anything is
    // quiesced: waiting on the primary checkout's index, then taking its slot
    // and lock, would only precede the same refusal. Both checks read nothing
    // that needs the repository lock, and the lock's own re-check stays.
    validate_target_path(target_path)?;
    let target_identity = lane_identity(Path::new(&plain_path_text(target_path)));
    if read_worktree_entries(&repo)?
        .first()
        .is_some_and(|primary| lane_identity(Path::new(&primary.path)) == target_identity)
    {
        return Err("Cannot remove the repository's primary checkout"
            .to_string()
            .into());
    }
    // Before the locks: a hook may take minutes, and may itself want them.
    let hook = if pre_remove {
        run_pre_remove_hook(&repo, target_path, force, check)?
    } else {
        PreRemoveNotes::default()
    };
    // A seeded background index refresh may still be writing into the target;
    // hold its writer slot, bounded, before anything is renamed or deleted.
    let _no_refresh = crate::devmap::live::quiesce_for_removal(&plain_path_text(target_path))?;
    let sweep_problems = sweep_teardown_asides(&repo).notes();
    let aside = {
        let _repo_lock = repo_mutation_lock(&repo);
        let _guard = _repo_lock.lock()?;
        validate_target_path(target_path)?;
        // The directory is gone but its record is not: a teardown that was
        // cut short after the rename. Finishing it is removing that record;
        // `validate_repo` below would refuse a path that is not there.
        if !force {
            refuse_vanished_submodules(&repo, target_path)?;
        }
        if finish_vanished_worktree(&repo, target_path, last_look)? {
            let _ = crate::engine::agent_bus::release_lanes_matching(
                repo_path,
                Some(Path::new(&plain_path_text(target_path))),
                None,
            );
            return Ok(WorktreeRemoval {
                cleanup_error: None,
                sweep_problems,
                hook_error: hook.error,
                hook_notice: hook.notice,
            });
        }
        let target = validate_repo(target_path)?;
        let target_text = plain_path_text(target.to_str().ok_or("Worktree path is not UTF-8")?);
        check(&target_text)?;
        remove_worktree_split(&repo, &target_text, force, last_look, &mut || {
            remove_worktree_locked(&repo, target_path, force)
        })?
    };
    let _ = crate::engine::agent_bus::release_lanes_matching(
        repo_path,
        Some(Path::new(&plain_path_text(target_path))),
        None,
    );
    Ok(WorktreeRemoval {
        cleanup_error: finish_teardown(aside, delete_aside),
        sweep_problems,
        hook_error: hook.error,
        hook_notice: hook.notice,
    })
}

/// Refuses while commits may exist only in the submodules of the worktree at
/// `worktree_text`: a removal deletes their repositories with it.
fn refuse_submodule_work(repo: &Path, worktree_text: &str) -> Result<(), CommandError> {
    let record = find_own_worktree_record(repo, worktree_text)?
        .ok_or_else(|| format!("Git has no record of {worktree_text}"))?;
    if submodules_may_hold_work(Path::new(worktree_text), &record)? {
        return Err(format!(
            "it has submodules, and commits made in them may be nowhere else. {}",
            submodule_advice(worktree_text)
        )
        .into());
    }
    Ok(())
}

/// The same for a worktree whose directory is gone: its record still holds the
/// repositories of its submodules.
fn refuse_vanished_submodules(repo: &Path, target_path: &str) -> Result<(), CommandError> {
    let text = plain_path_text(target_path);
    if !path_is_gone(Path::new(&text)) {
        return Ok(());
    }
    let Some(record) = find_own_worktree_record(repo, &text)? else {
        return Ok(());
    };
    if has_submodule_repositories(&record)? {
        return Err(format!(
            "The folder of this worktree is gone, but commits made in its submodules may be only in {}. \
             Copy what you need from there before you remove it",
            record.join("modules").display()
        )
        .into());
    }
    Ok(())
}

/// Refuses what Git deletes without a word also when it is not forced: changed
/// files that it was told not to compare. Ordinary changes it refuses itself.
fn refuse_unshown_changes(repo: &Path, worktree: &Path) -> Result<(), CommandError> {
    let notes = index_notes(worktree)
        .map_err(|why| format!("The worktree was kept, because it could not be checked: {why}"))?;
    if !notes.hidden.is_empty() {
        let files: Vec<&str> = notes.hidden.iter().map(String::as_str).collect();
        return Err(format!(
            "The worktree was kept, because Git does not show that these files are changed. They \
             are marked assume-unchanged or skip-worktree: {}",
            named(&files)
        )
        .into());
    }
    let text = plain_path_text(&worktree.to_string_lossy());
    refuse_submodule_work(repo, &text)
        .map_err(|e| e.wrap(|e| format!("The worktree was kept, because {e}")))
}

/// Whether `target_path` is a worktree whose directory is already gone, and
/// if so removes its record (and nothing else), under the lock the caller
/// holds. `false` for a path that exists, or that no record names, which the
/// removal then handles as it always did.
fn finish_vanished_worktree(
    repo: &Path,
    target_path: &str,
    last_look: &mut LastLook<'_>,
) -> Result<bool, CommandError> {
    let text = plain_path_text(target_path);
    let missing = matches!(
        std::fs::symlink_metadata(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound
    );
    if !missing || find_own_worktree_record(repo, &text)?.is_none() {
        return Ok(false);
    }
    if let Some(aside) = files_set_aside(repo, &text)? {
        return Err(format!(
            "the files of {text} were moved to {} by a removal that did not finish, and could not be put back: {}",
            aside.at.display(),
            aside.why
        )
        .into());
    }
    // They may just have been put back.
    if !path_is_gone(Path::new(&text)) {
        return Ok(false);
    }
    last_look(Path::new(&text))?;
    remove_own_worktree_record(repo, &text)?;
    if still_listed(repo, &text)? {
        return Err(format!("git still lists {text} after its record was removed").into());
    }
    Ok(true)
}

/// [`remove_worktree`] for a caller that already holds `repo`'s mutation lock
/// (the merge-and-teardown span, which checks and removes under one lock).
fn remove_worktree_locked(repo: &Path, target_path: &str, force: bool) -> Result<(), CommandError> {
    validate_target_path(target_path)?;
    // Git scans the target's status internally. Its config.worktree helpers
    // can execute even though the parent is the process's current directory.
    let target = validate_repo(target_path)?;
    let target_path = target.to_str().ok_or("Worktree path is not UTF-8")?;
    // `validate_repo` canonicalizes, which on Windows is the `\\?\` form git
    // does not take as an argument.
    let target_path = plain_path_text(target_path);
    let target_path = target_path.as_str();
    let mut args: Vec<&str> = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    } else {
        refuse_unshown_changes(repo, &target)?;
    }
    args.push(target_path);
    match git_text(repo, &args) {
        Ok(_) => Ok(()),
        Err(err) if force && err.message().contains("submodule") => {
            // Some Git versions (or nested submodule states) refuse `git worktree remove --force`
            // until submodules inside the linked worktree are deinitialized. Only do this on
            // forced teardown after cleanliness/hold checks have already succeeded.
            // Not judged exactly as run: it follows the forced removal a person
            // confirmed and the gate allowed, and Manvi has no form for it.
            let has_submodules = target.join(".gitmodules").exists()
                || find_own_worktree_record(repo, target_path)
                    .ok()
                    .flatten()
                    .is_some_and(|rec| rec.join("modules").exists());
            if has_submodules
                && git_text(&target, &["submodule", "deinit", "--all", "--force"]).is_ok()
            {
                git_text(repo, &args)?;
                return Ok(());
            }
            Err(err)
        }
        Err(err) => Err(err),
    }
}

/// Locks a linked worktree to prevent it from being automatically pruned or removed.
pub fn lock_worktree(
    repo_path: &str,
    target_path: &str,
    reason: Option<&str>,
) -> Result<(), CommandError> {
    let repo = validate_repo(repo_path)?;
    let _repo_lock = repo_mutation_lock(&repo);
    let _guard = _repo_lock.lock()?;

    validate_target_path(target_path)?;
    let mut args: Vec<&str> = vec!["worktree", "lock"];
    if let Some(r) = reason {
        if !r.trim().is_empty() {
            args.push("--reason");
            args.push(r);
        }
    }
    args.push(target_path);
    git_text(&repo, &args)?;
    Ok(())
}

/// Unlocks a locked linked worktree.
pub fn unlock_worktree(repo_path: &str, target_path: &str) -> Result<(), CommandError> {
    let repo = validate_repo(repo_path)?;
    let _repo_lock = repo_mutation_lock(&repo);
    let _guard = _repo_lock.lock()?;

    validate_target_path(target_path)?;
    git_text(&repo, &["worktree", "unlock", target_path])?;
    Ok(())
}

/// Prunes stale worktree administrative data where worktree directory no longer exists.
///
/// That deletes the record of every worktree whose directory is missing, and with
/// it what was staged there and any commit only its `HEAD` held. One that a
/// removal moved aside and never decided on is put back first; while that cannot
/// be done, nothing is pruned.
pub fn prune_worktree(repo_path: &str) -> Result<(), CommandError> {
    let repo = validate_repo(repo_path)?;
    let _repo_lock = repo_mutation_lock(&repo);
    let _guard = _repo_lock.lock()?;

    for (move_, settled) in settle_all(&repo)? {
        // Without a record there is nothing a prune could take from it.
        if settled == Settled::Forgotten {
            continue;
        }
        if let Some(why) = settled.why_aside() {
            return Err(format!(
                "Nothing was pruned, because the files of {} were moved to {} by a removal that did not finish, and could not be put back: {why}",
                move_.target.display(),
                move_.aside.display()
            )
            .into());
        }
    }
    git_text(&repo, &["worktree", "prune", "--expire", "now"])?;
    Ok(())
}

/// The exact argv [`add_worktree`] would run, built independently so the
/// command gate judges the same command line the writer executes.
pub fn add_worktree_argv(
    target_path: &str,
    new_branch: Option<&str>,
    start_point: Option<&str>,
    detach: bool,
) -> HostCommand {
    add_worktree_argv_configured(target_path, new_branch, start_point, detach, false)
}

/// Pure argv builder for [`add_worktree_argv_configured`], parameterized on
/// `relative_paths` so both `< 2.48` and `>= 2.48` command lines can be tested
/// deterministically.
pub(crate) fn add_worktree_argv_with_relative(
    target_path: &str,
    new_branch: Option<&str>,
    start_point: Option<&str>,
    detach: bool,
    sparse_no_checkout: bool,
    relative_paths: bool,
) -> HostCommand {
    let mut add = HostCommand::git(["worktree", "add"])
        .word_if(relative_paths, "--relative-paths")
        .word_if(sparse_no_checkout, "--no-checkout");
    if let Some(branch) = new_branch {
        add = add.word("-b").reference(branch);
    } else if detach {
        add = add.word("--detach");
    }
    add = add.path(&plain_path_text(target_path));
    match start_point {
        Some(start) => add.revision(start),
        None => add,
    }
}

/// Exact `git worktree add` argv for both full checkouts and `--no-checkout`
/// sparse-cone checkouts, so the policy gate judges the exact line executed.
pub fn add_worktree_argv_configured(
    target_path: &str,
    new_branch: Option<&str>,
    start_point: Option<&str>,
    detach: bool,
    sparse_no_checkout: bool,
) -> HostCommand {
    add_worktree_argv_with_relative(
        target_path,
        new_branch,
        start_point,
        detach,
        sparse_no_checkout,
        worktree_relative_paths_supported(),
    )
}

pub fn remove_worktree_argv(target_path: &str, force: bool) -> HostCommand {
    HostCommand::git(["worktree", "remove"])
        .word_if(force, "--force")
        .path(&plain_path_text(target_path))
}

pub fn lock_worktree_argv(target_path: &str, reason: Option<&str>) -> HostCommand {
    let lock = HostCommand::git(["worktree", "lock"]);
    match reason.filter(|reason| !reason.trim().is_empty()) {
        Some(reason) => lock.text_for("--reason", reason),
        None => lock,
    }
    .path(target_path)
}

pub fn unlock_worktree_argv(target_path: &str) -> HostCommand {
    HostCommand::git(["worktree", "unlock"]).path(target_path)
}

pub fn prune_worktree_argv() -> HostCommand {
    HostCommand::git(["worktree", "prune", "--expire", "now"])
}

pub fn move_worktree_argv(source_path: &str, destination_path: &str) -> HostCommand {
    HostCommand::git(["worktree", "move"])
        .path(&plain_path_text(source_path))
        .path(&plain_path_text(destination_path))
}

pub fn repair_worktree_argv(paths: &[String]) -> HostCommand {
    let mut cmd = HostCommand::git(["worktree", "repair"]);
    for path in paths {
        cmd = cmd.path(&plain_path_text(path));
    }
    cmd
}

/// `git worktree list --porcelain -z`, the exact line [`read_worktree_entries`]
/// runs, so a caller can judge it before reading the listing.
pub fn worktree_list_porcelain_argv() -> HostCommand {
    HostCommand::git(["worktree", "list", "--porcelain", "-z"])
}

/// Sanitizes a branch name for safe directory naming (replaces `/`, `\`, `:`, whitespace, etc. with `-`).
pub fn sanitize_branch_name(branch: &str) -> String {
    let sanitized: String = branch
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = sanitized.trim_matches(|c| c == '-' || c == '.');
    if trimmed.is_empty() {
        "worktree".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Renders a branch template safely, substituting variables:
/// `repo`, `branch`, `branch | sanitize`, `task_id`, `agent_id`, `short_sha`.
pub fn render_branch_template(
    template: &str,
    repo_name: &str,
    branch: &str,
    task_id: Option<&str>,
    agent_id: Option<&str>,
    short_sha: Option<&str>,
) -> Result<String, CommandError> {
    let sanitized_branch = sanitize_branch_name(branch);
    let mut rendered = template.to_string();
    rendered = rendered.replace("{{ repo }}", repo_name);
    rendered = rendered.replace("{{repo}}", repo_name);
    rendered = rendered.replace("{{ branch | sanitize }}", &sanitized_branch);
    rendered = rendered.replace("{{branch | sanitize}}", &sanitized_branch);
    rendered = rendered.replace("{{ branch }}", branch);
    rendered = rendered.replace("{{branch}}", branch);
    rendered = rendered.replace("{{ task_id }}", task_id.unwrap_or(""));
    rendered = rendered.replace("{{task_id}}", task_id.unwrap_or(""));
    rendered = rendered.replace("{{ agent_id }}", agent_id.unwrap_or(""));
    rendered = rendered.replace("{{agent_id}}", agent_id.unwrap_or(""));
    rendered = rendered.replace("{{ short_sha }}", short_sha.unwrap_or(""));
    rendered = rendered.replace("{{short_sha}}", short_sha.unwrap_or(""));

    if rendered.contains("{{") || rendered.contains("}}") {
        return Err(CommandError::plain(format!(
            "template contains unrendered tags: {rendered}"
        )));
    }
    if rendered.contains('\0') {
        return Err(CommandError::plain("rendered template contains null byte"));
    }
    Ok(rendered)
}

/// Resolves the main checkout anchor for `worktree_or_repo` (canonicalized,
/// never nested inside a linked worktree). Bare repositories and separate
/// gitdirs without a `.git` checkout parent return the canonicalized input.
pub fn resolve_main_checkout(worktree_or_repo: &Path) -> Result<PathBuf, CommandError> {
    let canon = worktree_or_repo.canonicalize().map_err(|e| {
        CommandError::plain(format!(
            "cannot resolve {}: {e}",
            worktree_or_repo.display()
        ))
    })?;
    let canon = PathBuf::from(plain_path_text(&canon.to_string_lossy()));
    if let Ok((_, common)) = crate::repository_trust::git_directories(&canon) {
        let common = common.canonicalize().unwrap_or(common);
        if common.file_name().and_then(|n| n.to_str()) == Some(".git") {
            if let Some(parent) = common.parent() {
                let parent = parent
                    .canonicalize()
                    .unwrap_or_else(|_| parent.to_path_buf());
                return Ok(PathBuf::from(plain_path_text(&parent.to_string_lossy())));
            }
        }
    }
    Ok(canon)
}

fn validate_worktree_slug(slug: &str) -> Result<(), CommandError> {
    if slug.is_empty()
        || matches!(slug, "." | "..")
        || slug.contains('/')
        || slug.contains('\\')
        || slug.contains('\0')
    {
        return Err(CommandError::plain(format!(
            "Invalid worktree directory slug: {slug:?}"
        )));
    }
    Ok(())
}

/// Canonical worktree path resolver shared across MCP worktree creation and
/// Claude Code's `WorktreeCreate` hook.
pub fn resolve_worktree_path(
    repo_or_worktree: &Path,
    slug: &str,
    layout: WorktreeLayout,
) -> Result<PathBuf, CommandError> {
    validate_worktree_slug(slug)?;
    let anchor = resolve_main_checkout(repo_or_worktree)?;
    match layout {
        WorktreeLayout::Lane => {
            let mut container = anchor;
            for segment in [
                format!(".{GITPULSE_LANE_KIND}"),
                WORKTREES_SEGMENT.to_string(),
            ] {
                container.push(segment);
                match container.symlink_metadata() {
                    Ok(meta) if meta.file_type().is_dir() => {}
                    Ok(_) => {
                        return Err(CommandError::plain(format!(
                            "{} is not a directory (Claude Code and Waylode refuse a worktree path through a link inside the repository)",
                            container.display()
                        )));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => {
                        return Err(CommandError::plain(format!(
                            "cannot read {}: {e}",
                            container.display()
                        )));
                    }
                }
            }
            Ok(container.join(slug))
        }
        WorktreeLayout::Sibling => {
            let parent = anchor.parent().ok_or_else(|| {
                CommandError::plain(format!(
                    "Repository {} has no parent directory for sibling worktree placement",
                    anchor.display()
                ))
            })?;
            let repo_name = anchor
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("repo");
            let target = parent.join(format!("{repo_name}.{slug}"));
            let target_s = target.to_string_lossy();
            validate_target_path(&target_s)?;
            refuse_gitpulse_lane_target(&target_s)?;
            Ok(target)
        }
    }
}

/// Resolves a deterministic target worktree path for a branch in a repository
/// using the specified placement layout.
pub fn resolve_worktree_path_for_branch_with_layout(
    repo_path: &str,
    branch: &str,
    layout: WorktreeLayout,
) -> Result<PathBuf, CommandError> {
    let repo = validate_repo(repo_path)?;
    let slug = sanitize_branch_name(branch);
    validate_worktree_slug(&slug)?;
    resolve_worktree_path(&repo, &slug, layout)
}

/// Resolves a deterministic target worktree path for a branch in a repository.
pub fn resolve_worktree_path_for_branch(
    repo_path: &str,
    branch: &str,
    base_target: Option<&str>,
) -> Result<PathBuf, CommandError> {
    if let Some(target) = base_target {
        validate_target_path(target)?;
        refuse_gitpulse_lane_target(target)?;
        return Ok(PathBuf::from(target));
    }
    resolve_worktree_path_for_branch_with_layout(repo_path, branch, WorktreeLayout::Sibling)
}

/// Results of the Six-Point Branch Integration Verification Algorithm.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SixPointCheckResult {
    pub branch: String,
    pub target: String,
    pub same_commit: bool,
    pub is_ancestor: bool,
    pub no_added_changes: bool,
    pub trees_match: bool,
    pub merge_adds_nothing: bool,
    pub patch_id_match: bool,
    pub is_integrated: bool,
}

/// Verifies whether a branch is fully integrated into a target branch via 6 distinct checks:
/// 1. SameCommit: branch SHA == target SHA
/// 2. Ancestor: git merge-base --is-ancestor branch target
/// 3. NoAddedChanges: git diff target...branch is empty, moved submodules included
/// 4. TreesMatch: branch tree == target tree
/// 5. MergeAddsNothing: quarantined `git merge-tree --write-tree` matches target tree (squash merges)
/// 6. PatchIdMatch: `git cherry` confirms every commit on branch has an equivalent patch-id in target (rebases/cherry-picks),
///    and none of them moves a submodule, which a patch-id can leave out
pub fn verify_branch_integration(
    repo: &Path,
    branch: &str,
    target: &str,
) -> Result<SixPointCheckResult, CommandError> {
    validate_ref_name(branch)?;
    validate_ref_name(target)?;

    let branch_sha =
        git_text(repo, &["rev-parse", "--verify", branch]).map(|s| s.trim().to_string())?;
    let target_sha =
        git_text(repo, &["rev-parse", "--verify", target]).map(|s| s.trim().to_string())?;

    // Check 1: SameCommit
    let same_commit = branch_sha == target_sha;

    // Check 2: Ancestor (merge-base --is-ancestor branch target)
    let is_ancestor = crate::engine::git_cli::git_captured(
        repo,
        &["merge-base", "--is-ancestor", &branch_sha, &target_sha],
    )
    .map(|run| run.status_code == 0)
    .unwrap_or(false);

    // Check 3: NoAddedChanges (git diff target...branch --quiet)
    let no_added_changes = crate::engine::git_cli::git_captured(
        repo,
        &[
            "diff",
            "--ignore-submodules=none",
            &format!("{target_sha}...{branch_sha}"),
            "--quiet",
        ],
    )
    .map(|run| run.status_code == 0)
    .unwrap_or(false);

    // Check 4: TreesMatch (rev-parse branch^{tree} == rev-parse target^{tree})
    let branch_tree = git_text(repo, &["rev-parse", &format!("{branch_sha}^{{tree}}")])
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let target_tree = git_text(repo, &["rev-parse", &format!("{target_sha}^{{tree}}")])
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let trees_match = !branch_tree.is_empty() && branch_tree == target_tree;

    // Check 5: MergeAddsNothing (quarantined 3-way merge-tree --write-tree produces target_tree)
    let merge_adds_nothing = if same_commit || is_ancestor || trees_match {
        true
    } else if !target_tree.is_empty() {
        match crate::engine::object_quarantine::ObjectQuarantine::new(repo) {
            Ok(quarantine) => match quarantine.merge_tree(
                repo,
                &target_sha,
                &branch_sha,
                Instant::now() + crate::engine::process::DEFAULT_TIMEOUT,
            ) {
                Ok(crate::engine::object_quarantine::MergeOutcome::Clean { tree }) => {
                    tree == target_tree
                }
                _ => false,
            },
            Err(_) => false,
        }
    } else {
        false
    };

    // Check 6: PatchIdMatch (`git cherry` confirms every non-ancestor commit has an equivalent patch-id in target)
    let patch_id_match = if same_commit || is_ancestor {
        true
    } else {
        match git_text(repo, &["cherry", &target_sha, &branch_sha]) {
            Ok(cherry) => {
                let mut saw_equivalent = false;
                let mut any_unmatched = false;
                for line in cherry.lines().map(str::trim).filter(|l| !l.is_empty()) {
                    if line.starts_with("- ") {
                        saw_equivalent = true;
                    } else {
                        any_unmatched = true;
                    }
                }
                saw_equivalent
                    && !any_unmatched
                    && matches!(moves_a_submodule(repo, &target_sha, &branch_sha), Ok(false))
            }
            Err(_) => false,
        }
    };

    let is_integrated = same_commit
        || is_ancestor
        || no_added_changes
        || trees_match
        || merge_adds_nothing
        || patch_id_match;

    Ok(SixPointCheckResult {
        branch: branch.to_string(),
        target: target.to_string(),
        same_commit,
        is_ancestor,
        no_added_changes,
        trees_match,
        merge_adds_nothing,
        patch_id_match,
        is_integrated,
    })
}

/// Whether a commit that is on `branch` and not on `target` records a submodule at
/// another commit. `git cherry` leaves that out of its comparison for a submodule whose
/// `ignore` setting hides it, and has no option against it.
fn moves_a_submodule(repo: &Path, target: &str, branch: &str) -> Result<bool, CommandError> {
    let listed = git_text(
        repo,
        &[
            "log",
            // A merge counts with what it has from neither side.
            "-c",
            "--format=",
            "--raw",
            "--no-abbrev",
            "--no-renames",
            "--ignore-submodules=none",
            &format!("{target}..{branch}"),
        ],
    )?;
    // `:<mode>... <oid>... <status>\t<path>`, with one more colon and mode per parent.
    Ok(listed
        .lines()
        .filter(|line| line.starts_with(':'))
        .any(|line| {
            line.trim_start_matches(':')
                .split(' ')
                .take_while(|word| word.len() == 6)
                .any(|mode| mode == "160000")
        }))
}

/// Report of process reaping operation in a worktree directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessReapReport {
    pub pids_examined: Vec<i32>,
    pub pids_terminated: Vec<i32>,
    pub pids_spared: Vec<i32>,
    pub dry_run: bool,
}

/// Reaps detached background processes working in `dir` through [`crate::procguard::signal`],
/// sparing interactive shells, live agent sessions, supervisor-owned launches, `memguard`,
/// and processes belonging to another user, while failing closed if the process table cannot be read.
pub fn reap_processes_in_dir(dir: &Path, dry_run: bool) -> Result<ProcessReapReport, CommandError> {
    let pids = crate::sysload::procscan::working_in(dir).map_err(CommandError::plain)?;

    // Only the unix arm of the loop terminates anything; elsewhere every pid is spared.
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut terminated = Vec::new();
    let mut spared = Vec::new();

    #[cfg(unix)]
    let me_uid = unsafe { libc::getuid() };
    #[cfg(unix)]
    let start_of = |p: i32| crate::sysload::procscan::probe_one(p).map(|facts| facts.start_us);

    for &pid in &pids {
        #[cfg(unix)]
        {
            if pid <= 1 || pid == std::process::id() as i32 {
                spared.push(pid);
                continue;
            }
            let Some(facts) = crate::sysload::procscan::probe_one(pid) else {
                // Exited between `working_in` and `probe_one`.
                continue;
            };
            let base_name = facts.ident.name.trim_start_matches('-');
            let is_interactive_shell = matches!(
                base_name,
                "sh" | "bash" | "zsh" | "fish" | "nu" | "tcsh" | "csh" | "ksh" | "tmux" | "screen"
            );
            if facts.start_us == 0
                || facts.uid != me_uid
                || facts.ident.memguard
                || facts.ident.launch.is_some()
                || facts.ident.kind.is_some()
                || is_interactive_shell
            {
                spared.push(pid);
                continue;
            }

            if dry_run {
                terminated.push(pid);
                continue;
            }

            let sigterm_res = crate::procguard::signal::signal_process(
                pid,
                facts.start_us,
                &start_of,
                libc::SIGTERM,
                "worktree reap",
            );
            match sigterm_res {
                Ok(()) => {
                    let mut exited = false;
                    for _ in 0..10 {
                        std::thread::sleep(Duration::from_millis(50));
                        let still_same = crate::sysload::procscan::probe_one(pid)
                            .is_some_and(|now| now.start_us == facts.start_us);
                        if !still_same {
                            exited = true;
                            break;
                        }
                    }
                    if !exited {
                        let _ = crate::procguard::signal::signal_process(
                            pid,
                            facts.start_us,
                            &start_of,
                            libc::SIGKILL,
                            "worktree reap escalate",
                        );
                    }
                    terminated.push(pid);
                }
                Err(_) => {
                    if crate::sysload::procscan::probe_one(pid)
                        .is_some_and(|now| now.start_us == facts.start_us)
                    {
                        spared.push(pid);
                    }
                }
            }
        }
        #[cfg(not(unix))]
        {
            spared.push(pid);
        }
    }

    Ok(ProcessReapReport {
        pids_examined: pids,
        pids_terminated: terminated,
        pids_spared: spared,
        dry_run,
    })
}

/// Why a worktree is not removed out from under a live process: one stands in
/// it, runs from it, or names it in its arguments or environment. A process
/// table that could not be read in full refuses too.
///
/// The same scan guards the app's remove button
/// (`WorkbenchState::refuse_if_in_use`); the MCP teardowns word the answer for
/// a caller that has no dialog to read.
pub(crate) fn live_process_refusal(path: &Path) -> Option<String> {
    match crate::sysload::procscan::processes_using(path) {
        Err(e) => Some(format!("could not check for live processes: {e}")),
        Ok(pids) if !pids.is_empty() => Some(format!(
            "{} live process(es) use it ({}; pids {pids:?}): their working directory, \
             executable, arguments or environment is inside or names it; stop them first",
            pids.len(),
            crate::terminal::foreground::describe_pids(&pids),
        )),
        Ok(_) => None,
    }
}

/// What [`reap_then_hold`] did to the processes in a worktree, and whether
/// anything still holds it.
pub(crate) struct ReapHold {
    /// Processes terminated (in a dry run, the ones that would be).
    pub terminated: Vec<i32>,
    /// The reaper's `pids_spared`: an agent session, an interactive shell, a
    /// supervisor-owned launch, `memguard`, another user's process. Never
    /// signalled, so each one still works in the worktree.
    pub spared: Vec<i32>,
    /// Why the worktree must stay, when it must.
    pub hold: Option<String>,
}

/// Terminates what may be terminated in `dir`, then says whether the worktree
/// can still be torn down. A spared process is a hold: the reaper leaves it
/// running on purpose, so removing the directory takes it from under its
/// owner. After a real reap, what was signalled gets a moment to exit, and
/// whatever still uses the directory holds it too. An `Err` is the process
/// table not being readable: never "nothing is there".
pub(crate) fn reap_then_hold(dir: &Path, dry_run: bool) -> Result<ReapHold, CommandError> {
    let report = reap_processes_in_dir(dir, dry_run)?;
    let mut out = ReapHold {
        terminated: report.pids_terminated,
        spared: report.pids_spared,
        hold: None,
    };
    if !out.spared.is_empty() {
        out.hold = Some(format!(
            "{} process(es) the reaper does not terminate still work in it ({}; pids {:?}): an \
             agent session, an interactive shell, a supervisor-owned launch or another user's \
             process",
            out.spared.len(),
            crate::terminal::foreground::describe_pids(&out.spared),
            out.spared,
        ));
        return Ok(out);
    }
    if dry_run {
        return Ok(out);
    }
    // Reaping signals only processes standing in the worktree. One that merely
    // names it (a build run from elsewhere) is not signalled, and one that was
    // is given a moment to exit: removal waits for neither.
    let mut reason = live_process_refusal(dir);
    for _ in 0..20 {
        if reason.is_none() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        reason = live_process_refusal(dir);
    }
    out.hold = reason.map(|r| format!("after terminating processes: {r}"));
    Ok(out)
}

/// Whether a lane claim names the worktree `path` (by directory) or, when it
/// names no directory, its `branch`.
fn claim_names_worktree(
    claim: &crate::engine::agent_bus::AgentLaneClaim,
    path: &Path,
    branch: Option<&str>,
) -> bool {
    match claim.worktree_path.as_deref() {
        Some(claimed) => {
            let claimed = Path::new(claimed);
            claimed == path
                || matches!(
                    (claimed.canonicalize(), path.canonicalize()),
                    (Ok(a), Ok(b)) if a == b
                )
        }
        None => branch.is_some_and(|b| claim.branch == b),
    }
}

/// The first lane claim naming the worktree, as a reason to keep it.
fn claim_hold(
    claims: &[crate::engine::agent_bus::AgentLaneClaim],
    path: &Path,
    branch: Option<&str>,
) -> Option<String> {
    claims
        .iter()
        .find(|c| claim_names_worktree(c, path, branch))
        .map(|c| {
            format!(
                "agent {} holds a lane claim on it (branch {}); the agent releases it with \
                 waylode_worktree_release, or the person removes the worktree in the app",
                c.agent_id, c.branch
            )
        })
}

/// A reason to keep a worktree because an agent session is attributed to it,
/// or because none could be ruled out. A detector that could not look, or an
/// entry that could not be judged, is not "no session here".
fn session_hold(facet: &crate::insights::LiveSessionFacet) -> Option<String> {
    let sessions: Vec<String> = facet
        .worktrees
        .iter()
        .flat_map(|w| w.sessions.iter())
        .map(|s| format!("{} pid {} ({})", s.kind, s.pid, s.status))
        .collect();
    if !sessions.is_empty() {
        return Some(format!(
            "{} live agent session(s) are attributed to it: {}",
            sessions.len(),
            sessions.join("; ")
        ));
    }
    if !facet.attribution_error.is_empty() {
        return Some(format!(
            "could not tell whether an agent session is attributed to it: {}",
            facet.attribution_error
        ));
    }
    let unjudged: Vec<String> = facet
        .kinds
        .iter()
        .filter(|k| !k.ok || k.unverified > 0 || k.truncated)
        .map(|k| {
            if k.error.is_empty() {
                format!("{} ({} unverified)", k.kind, k.unverified)
            } else {
                format!("{} ({})", k.kind, k.error)
            }
        })
        .collect();
    if unjudged.is_empty() {
        None
    } else {
        Some(format!(
            "could not rule out a live agent session in it: {}",
            unjudged.join("; ")
        ))
    }
}

/// Why `worktree_path` is not the lane of `branch` and has to stay: a landing
/// names both, and only the branch was checked to have landed. A checkout on
/// another branch, on none, or one that cannot be read is somebody else's.
pub(crate) fn not_the_lane_of(worktree_path: &str, branch: &str) -> Option<String> {
    match crate::engine::git_reader::head_branch_name(Path::new(worktree_path)) {
        Ok(Some(on)) if on == branch => None,
        Ok(Some(on)) => Some(format!(
            "the worktree and branch {branch} were kept: the worktree is on {on}"
        )),
        Ok(None) => Some(format!(
            "the worktree and branch {branch} were kept: the worktree is on no branch"
        )),
        Err(why) => Some(format!(
            "the worktree and branch {branch} were kept: which branch the worktree is on could not be read: {}",
            why.message()
        )),
    }
}

/// Why an MCP caller may not tear `worktree_path` down while an agent works in
/// it, checked before anything is signalled: a live session attributed to the
/// worktree and, when `honour_claims`, a lane claim naming it. Neither is
/// overridden by `force`. The app's remove button does not ask this: its
/// dialog is the person's confirmation, which an MCP call has no channel for.
///
/// A merge passes `honour_claims: false`. Its teardown releases the merged
/// lane's claims itself when it succeeds, so a claim is the lane's own record,
/// not a process that would lose its files.
///
/// A claim file or session scan that could not be read is a hold.
pub(crate) fn agent_hold(
    repo_path: &str,
    worktree_path: &str,
    branch: Option<&str>,
    honour_claims: bool,
) -> Option<String> {
    let path = Path::new(worktree_path);
    if honour_claims {
        match crate::engine::agent_bus::list_live_lanes(repo_path) {
            Err(e) => return Some(format!("could not read the lane claims: {}", e.message())),
            Ok(claims) => {
                if let Some(hold) = claim_hold(&claims, path, branch) {
                    return Some(hold);
                }
            }
        }
    }
    let observation = crate::insights::live_sessions::observe();
    let facet =
        crate::insights::live_sessions::attribute(&observation, &[worktree_path.to_string()]);
    session_hold(&facet)
}

/// Result of automated worktree merge pipeline execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeMergeResult {
    pub ok: bool,
    pub source_branch: String,
    pub target_branch: String,
    pub squashed_commit: Option<String>,
    pub merged_sha: Option<String>,
    pub worktree_removed: bool,
    /// Why the source worktree (and its branch) was left in place when
    /// removal was asked for. The merge itself still happened.
    #[serde(default)]
    pub worktree_kept_reason: Option<String>,
    pub error: Option<String>,
}

/// Returns `true` when `rel_path` names a machine-generated runtime state file
/// written by GitPulse or DevMap itself (`.devcouncil/ledger.sqlite*`,
/// `.devcouncil/codeintel/**`, `.devmap/codeintel/**`), rather than a user or
/// agent source edit. User-authored files such as `.devcouncil/config.yaml`
/// return `false` so uncommitted edits to them remain protected.
pub fn is_runtime_state_artifact_path(rel_path: &str) -> bool {
    let normalized = rel_path.trim_matches('/');
    if matches!(
        normalized,
        ".devcouncil/ledger.sqlite"
            | ".devcouncil/ledger.sqlite-wal"
            | ".devcouncil/ledger.sqlite-shm"
            | ".devcouncil/ledger.sqlite-journal"
            | ".devmap/ledger.sqlite"
            | ".devmap/ledger.sqlite-wal"
            | ".devmap/ledger.sqlite-shm"
            | ".devmap/ledger.sqlite-journal"
    ) {
        return true;
    }
    normalized.starts_with(".devcouncil/codeintel/") || normalized.starts_with(".devmap/codeintel/")
}

/// Repo-relative uncommitted user/agent paths in `worktree_path`, excluding
/// GitPulse/DevMap's own runtime SQLite and codeintel artifacts. Fails closed
/// if the underlying status scan was capped (`truncated`) with no visible user
/// path, so a capped status sample is never mistaken for a clean checkout.
pub fn user_changed_paths(worktree_path: &str) -> Result<(Vec<String>, bool), CommandError> {
    without_runtime_state(worktree_path, changed_paths(worktree_path)?)
}

/// What removing this worktree would lose, as Git itself sees it: the question to ask
/// right before a directory is deleted.
///
/// [`changed_paths`] may be answered in-process from a repository that was opened
/// earlier, which can miss a file that only an ignore rule changed since then was hiding.
/// A list that is briefly out of date is fine to show and not to delete by.
///
/// It also has what `git status` leaves out: changes in submodules that a setting hides,
/// and changed files marked assume-unchanged or skip-worktree.
pub fn changed_paths_before_removal(
    worktree_path: &str,
) -> Result<(Vec<String>, bool), CommandError> {
    let repo = validate_repo_git_safe(worktree_path)?;
    let mut args = crate::engine::git_cli::STATUS_ARGV.to_vec();
    args.push("--ignore-submodules=none");
    let raw = git_text(&repo, &args)?;
    let (mut paths, mut truncated) = bounded_status_paths(raw.as_bytes());
    let hidden = index_notes(&repo)?.hidden;
    let known: std::collections::HashSet<String> = paths.iter().cloned().collect();
    paths.extend(hidden.into_iter().filter(|path| !known.contains(path)));
    if paths.len() > MAX_CHANGED_PATHS {
        paths.truncate(MAX_CHANGED_PATHS);
        truncated = true;
    }
    Ok((paths, truncated))
}

/// [`changed_paths_before_removal`] without the files Waylode and DevMap keep there.
pub fn user_changed_paths_before_removal(
    worktree_path: &str,
) -> Result<(Vec<String>, bool), CommandError> {
    without_runtime_state(worktree_path, changed_paths_before_removal(worktree_path)?)
}

fn without_runtime_state(
    worktree_path: &str,
    (raw, truncated): (Vec<String>, bool),
) -> Result<(Vec<String>, bool), CommandError> {
    let filtered: Vec<String> = raw
        .into_iter()
        .filter(|p| !is_runtime_state_artifact_path(p))
        .collect();
    if filtered.is_empty() && truncated {
        return Err(CommandError::plain(format!(
            "Worktree status for {worktree_path} exceeded scan cap; refusing to treat capped status as clean"
        )));
    }
    Ok((filtered, truncated))
}

/// Executes the automated worktree merge pipeline safely across checked-out and
/// headless target branches:
/// 1. Repository trust, policy & agent-review gate (`harness::guard_command`)
/// 2. Canonical locked ODB integration (`integrate_branch_locked`: dirty/parked-op
///    guards, `gitpulse-base` validation, 6-point idempotency, `merge_tree`,
///    active commit hook enforcement, and multi-holder CAS landing/rollback)
/// 3. Process reaping, split worktree removal, source branch cleanup, and lane release
pub fn merge_worktree_pipeline(
    repo_path: &str,
    source_branch: &str,
    target_branch: Option<&str>,
    squash: bool,
    commit_message: Option<&str>,
    remove_wt: bool,
) -> Result<WorktreeMergeResult, CommandError> {
    // The command line tool: only `git merge` and what follows the landing are
    // judged, as before. It has no route to mark the landing's own commands on.
    merge_worktree_pipeline_verified(
        repo_path,
        source_branch,
        target_branch,
        squash,
        commit_message,
        remove_wt,
        None,
        HostRoute::Unmarked,
        &mut |_| Ok(()),
    )
}

/// [`merge_worktree_pipeline`] for a caller with a route: every command the
/// landing runs is judged on it, as it runs.
pub(crate) fn merge_worktree_pipeline_on(
    route: HostRoute,
    repo_path: &str,
    source_branch: &str,
    target_branch: Option<&str>,
    squash: bool,
    commit_message: Option<&str>,
    remove_wt: bool,
) -> Result<WorktreeMergeResult, CommandError> {
    // Where the landing runs, whichever of its worktrees was named.
    let anchor = resolve_worktree_family(repo_path, repo_path)?.anchor;
    let anchor = anchor
        .to_str()
        .ok_or_else(|| CommandError::plain("repository anchor path is not valid UTF-8"))?;
    merge_worktree_pipeline_verified(
        repo_path,
        source_branch,
        target_branch,
        squash,
        commit_message,
        remove_wt,
        None,
        route,
        &mut |argv| {
            route
                .guard(anchor, argv)
                .map(drop)
                .map_err(CommandError::plain)
        },
    )
}

/// Checks whether `branch` is protected by `waylode.lockedBranch`, legacy
/// `gitpulse.lockedBranch`, or `archive/`.
/// Returns `Ok(Some(reason))` if locked-in (never delete/remove), `Ok(None)` if
/// unlocked, or `Err` when locked-in configuration could not be read (fail closed).
pub fn check_branch_locked_in(repo: &Path, branch: &str) -> Result<Option<String>, CommandError> {
    let locked_reason = || {
        format!(
            "branch {branch} is locked-in ({} or archive/), so its worktree and branch were kept",
            crate::engine::deadbranch::LOCKED_BRANCH_CONFIG_KEY
        )
    };
    let ignore_case = crate::engine::land_queue::branch_names_ignore_case(repo);
    let fold = |name: &str| {
        if ignore_case {
            name.to_lowercase()
        } else {
            name.to_string()
        }
    };
    let folded = fold(branch);
    if folded == "archive" || folded.starts_with("archive/") {
        return Ok(Some(locked_reason()));
    }
    let configured = crate::engine::deadbranch::locked_branch_config_values(repo)?;
    if configured.is_empty() {
        return Ok(None);
    }
    let patterns: Vec<String> = configured
        .into_iter()
        .map(|value| format!("refs/heads/{value}"))
        .collect();
    let mut args = vec!["for-each-ref", "--format=%(refname)"];
    if ignore_case {
        args.push("--ignore-case");
    }
    args.extend(patterns.iter().map(String::as_str));
    let full_ref = format!("refs/heads/{folded}");
    if git_text(repo, &args)?
        .lines()
        .any(|line| fold(line) == full_ref)
    {
        return Ok(Some(locked_reason()));
    }
    Ok(None)
}

/// Creates a safety backup ref (`refs/gitpulse/backups/<branch>-<ts>`) pointing at
/// `commit_oid` before a destructive branch deletion (`git branch -D`).
pub fn create_branch_backup_ref(
    repo: &Path,
    branch: &str,
    commit_oid: &str,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<String, CommandError> {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let backup_ref = format!("refs/gitpulse/backups/{}-{ts}", backup_label(branch));
    validate_ref_name(&backup_ref)?;
    let create = HostCommand::git(["update-ref"])
        .reference(&backup_ref)
        .oid(commit_oid);
    gate(&create.args())?;
    git_text(repo, &create.args())?;
    Ok(backup_ref)
}

/// `branch` as one component of a backup ref's name.
pub(crate) fn backup_label(branch: &str) -> String {
    let safe_branch: String = branch
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = safe_branch.trim_matches(['-', '.']);
    if trimmed.is_empty() {
        "branch"
    } else {
        trimmed
    }
    .to_string()
}

fn map_pipeline_integrate_error(
    source_branch: &str,
    target: &str,
    err: MergeTeardownError,
) -> CommandError {
    match err {
        MergeTeardownError::Conflict { paths, total, .. } => {
            let preview: Vec<&str> = paths.iter().take(5).map(String::as_str).collect();
            CommandError::plain(format!(
                "Merge of {source_branch} into {target} has {total} conflicting file(s): {}",
                preview.join(", ")
            ))
        }
        other => CommandError::plain(other.message()),
    }
}

fn pipeline_policy_requires_verify(anchor: &Path) -> bool {
    for key in ["waylode.verifyOnMerge", "gitpulse.verifyOnMerge"] {
        if let Ok(run) =
            crate::engine::git_cli::git_captured(anchor, &["config", "--bool", "--get", key])
        {
            if run.success && String::from_utf8_lossy(&run.stdout).trim() == "true" {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
fn merge_worktree_pipeline_with_gate(
    repo_path: &str,
    source_branch: &str,
    target_branch: Option<&str>,
    squash: bool,
    commit_message: Option<&str>,
    remove_wt: bool,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<WorktreeMergeResult, CommandError> {
    merge_worktree_pipeline_verified(
        repo_path,
        source_branch,
        target_branch,
        squash,
        commit_message,
        remove_wt,
        None,
        HostRoute::Unmarked,
        gate,
    )
}

const DIRTY_OR_UNREADABLE: &str = "it has uncommitted changes, or its status could not be read";

/// How [`WorktreeMergeResult::worktree_kept_reason`] begins when the command gate
/// did not allow the removal, and only then.
pub const REMOVAL_REFUSED: &str = "refused by the command gate: ";

/// Removes a merged branch's worktree, never by force: what is written there
/// after the last check, or a submodule in it, keeps it. `to_keep` says why it
/// has to stay, if it has to. It is asked after the gate has answered and `hold`
/// has stopped what was running there, and once more under the repository's lock
/// before the removal: what was just stopped may have written something on its
/// way out. `Err` is why the worktree was kept.
fn remove_merged_worktree(
    anchor: &str,
    wt_path: &str,
    route: HostRoute,
    hold: &dyn Fn() -> Option<String>,
    to_keep: &dyn Fn(&str) -> Option<String>,
) -> Result<(), String> {
    route
        .guard(anchor, &remove_worktree_argv(wt_path, false).line())
        .map_err(|e| format!("{REMOVAL_REFUSED}{e}"))?;
    if let Some(why) = hold().or_else(|| to_keep(wt_path)) {
        return Err(why);
    }
    let mut late = None;
    let removed =
        remove_worktree_after_check(anchor, wt_path, false, &mut |at| match to_keep(at) {
            None => Ok(()),
            Some(why) => {
                late = Some(why.clone());
                Err(CommandError::plain(why))
            }
        });
    let removal = removed
        .map_err(|e| late.unwrap_or_else(|| format!("git did not remove it: {}", e.message())))?;
    if let Some(left) = removal.cleanup_error {
        log::warn!("{wt_path} was removed, but its files were not all deleted: {left}");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn merge_worktree_pipeline_verified(
    repo_path: &str,
    source_branch: &str,
    target_branch: Option<&str>,
    squash: bool,
    commit_message: Option<&str>,
    remove_wt: bool,
    verify: Option<&mut crate::engine::merge_tree::CandidateVerifier<'_>>,
    route: HostRoute,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<WorktreeMergeResult, CommandError> {
    let family = resolve_worktree_family(repo_path, repo_path)?;
    let anchor = family.anchor;
    let anchor_str = anchor
        .to_str()
        .ok_or_else(|| CommandError::plain("repository anchor path is not valid UTF-8"))?;
    crate::repository_trust::require(&anchor)?;
    validate_ref_name(source_branch)?;

    let target = match target_branch {
        Some(t) => {
            validate_ref_name(t)?;
            t.to_string()
        }
        None => {
            if let Ok(default) = crate::engine::git_reader::compute_default_base(&anchor).checked()
            {
                if let Some((name, _)) = default.base {
                    name
                } else if git_text(&anchor, &["rev-parse", "--verify", "refs/heads/main"]).is_ok() {
                    "main".to_string()
                } else if git_text(&anchor, &["rev-parse", "--verify", "refs/heads/master"]).is_ok()
                {
                    "master".to_string()
                } else {
                    return Err(CommandError::plain("cannot determine target branch"));
                }
            } else if git_text(&anchor, &["rev-parse", "--verify", "refs/heads/main"]).is_ok() {
                "main".to_string()
            } else if git_text(&anchor, &["rev-parse", "--verify", "refs/heads/master"]).is_ok() {
                "master".to_string()
            } else {
                return Err(CommandError::plain("cannot determine target branch"));
            }
        }
    };

    if source_branch == target {
        return Err(CommandError::plain(format!(
            "cannot merge branch {source_branch:?} into itself"
        )));
    }

    let merge_flag = if squash { "--squash" } else { "--no-edit" };
    crate::harness::guard_command(anchor_str, &["git", "merge", merge_flag, source_branch])
        .map_err(CommandError::from)?;

    let (source_sha, source_wt_path, squashed_sha, final_sha) = {
        let repo_lock = repo_mutation_lock(&anchor);
        let guard = repo_lock.lock()?;

        let entries = read_worktree_entries(&anchor)?;
        let anchor_id = lane_identity(&anchor);
        let source_entry = entries
            .iter()
            .find(|e| e.branch.as_deref() == Some(source_branch));
        let source_wt_for_integration = source_entry.map(|e| PathBuf::from(&e.path));
        let swt_path = source_entry
            .filter(|e| lane_identity(Path::new(&e.path)) != anchor_id)
            .map(|e| e.path.clone());

        let mut policy_verifier = |scratch: &Path, candidate: &str| {
            crate::engine::land_queue::run_ci_local_verifier(scratch, candidate)
        };
        let effective_verify = match verify {
            Some(v) => Some(v),
            None if pipeline_policy_requires_verify(&anchor) => {
                Some(&mut policy_verifier as &mut crate::engine::merge_tree::CandidateVerifier<'_>)
            }
            None => None,
        };

        let (integrated, guard) = integrate_branch_locked(
            IntegrateBranchRequest {
                repo: &anchor,
                source_wt: source_wt_for_integration.as_deref(),
                branch: source_branch,
                target: &target,
                squash,
                commit_message,
                expected_tip: None,
                config: crate::engine::merge_tree::IntegrateConfig::default(),
                check_six_point: true,
                filter_runtime_artifacts_on_source: true,
                allow_dirty_main_hooks_fallback: false,
            },
            &repo_lock,
            guard,
            effective_verify,
            gate,
        )
        .map_err(|err| map_pipeline_integrate_error(source_branch, &target, err))?;

        let target_ref = format!("refs/heads/{target}");
        let final_sha = git_text(&anchor, &["rev-parse", "--verify", &target_ref])
            .map(|s| s.trim().to_string())
            .ok();
        drop(guard);

        (
            integrated.merged_tip,
            swt_path,
            integrated.squashed_commit,
            final_sha,
        )
    };

    let mut wt_removed = false;
    let mut kept_reason: Option<String> = None;
    if remove_wt {
        let current_source_sha = git_text(
            &anchor,
            &[
                "rev-parse",
                "--verify",
                &format!("refs/heads/{source_branch}"),
            ],
        )
        .map(|s| s.trim().to_string())
        .unwrap_or_default();

        if current_source_sha == source_sha {
            let mut safe_to_delete_branch = true;
            // A branch that may not be deleted keeps its worktree as well.
            if let Some(reason) =
                crate::harness::branch_protection::lane_hold(&anchor, source_branch)
            {
                kept_reason = Some(reason);
                safe_to_delete_branch = false;
            }
            // Why the lane has to stay, if it has to. The merge is done either way.
            let to_keep = |wt_path: &str| -> Option<String> {
                let clean = user_changed_paths_before_removal(wt_path)
                    .is_ok_and(|(dirty, _)| dirty.is_empty());
                if !clean {
                    return Some(DIRTY_OR_UNREADABLE.to_string());
                }
                if let Err(e) = refuse_submodule_work(&anchor, wt_path) {
                    return Some(e.into_message());
                }
                let source_ref = format!("refs/heads/{source_branch}");
                let tip = git_text(&anchor, &["rev-parse", "--verify", &source_ref]);
                if !tip.is_ok_and(|tip| tip.trim() == source_sha) {
                    return Some(format!("{source_branch} has moved since it was merged"));
                }
                None
            };
            if safe_to_delete_branch {
                if let Some(ref wt_path) = source_wt_path {
                    // The merge is done and stays done. Whatever is still
                    // working in the lane keeps its worktree and its branch;
                    // nothing is signalled before the gate has answered and an
                    // agent attributed to the lane has been ruled out.
                    let hold = || {
                        agent_hold(anchor_str, wt_path, Some(source_branch), false).or_else(|| {
                            match reap_then_hold(Path::new(wt_path), false) {
                                Ok(reaped) => reaped.hold,
                                Err(e) => Some(format!(
                                    "could not check or reap its processes: {}",
                                    e.message()
                                )),
                            }
                        })
                    };
                    let removed = match to_keep(wt_path) {
                        Some(why) => Err(why),
                        None => remove_merged_worktree(anchor_str, wt_path, route, &hold, &to_keep),
                    };
                    match removed {
                        Ok(()) => wt_removed = true,
                        Err(why) => {
                            kept_reason = Some(why);
                            safe_to_delete_branch = false;
                        }
                    }
                }
            }
            if safe_to_delete_branch {
                let del_flag = if squash { "-D" } else { "-d" };
                let backup_ok = if squash {
                    match create_branch_backup_ref(
                        &anchor,
                        source_branch,
                        &current_source_sha,
                        gate,
                    ) {
                        Ok(_) => true,
                        Err(err) => {
                            kept_reason = Some(format!(
                                "could not create safety backup ref before git branch -D, so branch was kept: {}",
                                err.message()
                            ));
                            false
                        }
                    }
                } else {
                    true
                };
                if backup_ok
                    && crate::harness::guard_command(
                        anchor_str,
                        &["git", "branch", del_flag, source_branch],
                    )
                    .is_ok()
                {
                    if let Ok(Some(later)) = GitWriter::delete_landed_branch(
                        anchor_str,
                        source_branch,
                        squash,
                        &source_sha,
                    ) {
                        kept_reason = Some(later);
                    }
                }
            }
            if wt_removed || safe_to_delete_branch {
                let _ = crate::engine::agent_bus::release_lanes_matching(
                    anchor_str,
                    source_wt_path.as_deref().map(Path::new),
                    Some(source_branch),
                );
            }
        }
    }

    Ok(WorktreeMergeResult {
        ok: true,
        source_branch: source_branch.to_string(),
        target_branch: target,
        squashed_commit: squashed_sha,
        merged_sha: final_sha,
        worktree_removed: wt_removed,
        worktree_kept_reason: kept_reason,
        error: None,
    })
}

const MAX_SPARSE_SCOPE_INPUTS: usize = 64;
const MAX_SPARSE_GRAPH_DEPTH: usize = 3;
const MAX_SPARSE_GRAPH_FILES: usize = 256;

/// Receipt for a DevMap-guided sparse, zero-copy worktree checkout.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SparseWorktreeCreated {
    pub path: String,
    pub branch: String,
    pub head_sha: String,
    pub requested_paths: Vec<String>,
    pub materialized_cone_dirs: Vec<String>,
    pub caches_cloned: Vec<String>,
    pub cache_error: Option<String>,
    pub zero_copy_devmap: bool,
    pub overlay_path: Option<String>,
    /// What seeding the DevMap store did (see [`DevmapOutcome`]); `zero_copy_devmap`
    /// is true only when this is `provisioned` with `zero_copy`.
    pub devmap: DevmapOutcome,
}

fn normalize_sparse_rel_path(raw: &str) -> Result<String, CommandError> {
    let trimmed = raw.trim().replace('\\', "/");
    if trimmed.starts_with('/')
        || Path::new(&trimmed).is_absolute()
        || (trimmed.len() >= 2
            && trimmed.as_bytes()[0].is_ascii_alphabetic()
            && trimmed.as_bytes()[1] == b':')
    {
        return Err(CommandError::plain(format!(
            "sparse scope path {raw:?} must be repository-relative"
        )));
    }
    let stripped = trimmed.trim_end_matches('/');
    if stripped.is_empty() || stripped.contains('\0') || stripped.starts_with('-') {
        return Err(CommandError::plain(format!(
            "invalid sparse scope path {raw:?}"
        )));
    }
    let path = Path::new(stripped);
    let mut parts = Vec::new();
    for comp in path.components() {
        match comp {
            std::path::Component::Normal(os) => {
                let s = os.to_str().ok_or_else(|| {
                    CommandError::plain(format!("sparse scope path {raw:?} is not valid UTF-8"))
                })?;
                if s.is_empty() || s == "." || s == ".." {
                    return Err(CommandError::plain(format!(
                        "sparse scope path {raw:?} contains disallowed segment"
                    )));
                }
                parts.push(s);
            }
            _ => {
                return Err(CommandError::plain(format!(
                    "sparse scope path {raw:?} contains disallowed component"
                )));
            }
        }
    }
    Ok(parts.join("/"))
}

fn cone_dir_for_rel_path(anchor: &Path, rev: Option<&str>, rel: &str) -> Option<String> {
    let tree_rev = rev
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("HEAD");
    let spec = format!("{tree_rev}:{rel}");
    if let Ok(run) = crate::engine::git_cli::git_captured(anchor, &["cat-file", "-t", &spec]) {
        if run.status_code == 0 {
            match String::from_utf8_lossy(&run.stdout).trim() {
                "tree" | "commit" => return Some(rel.to_string()),
                "blob" => {
                    return rel
                        .rsplit_once('/')
                        .and_then(|(parent, _)| (!parent.is_empty()).then(|| parent.to_string()));
                }
                _ => {}
            }
        }
    }

    let candidate = anchor.join(rel);
    if candidate.is_dir() {
        return Some(rel.to_string());
    }
    if candidate.is_file() {
        return rel
            .rsplit_once('/')
            .and_then(|(parent, _)| (!parent.is_empty()).then(|| parent.to_string()));
    }
    match rel.rsplit_once('/') {
        Some((parent, leaf)) if !parent.is_empty() => {
            if leaf.contains('.') && !leaf.starts_with('.') {
                Some(parent.to_string())
            } else {
                Some(rel.to_string())
            }
        }
        _ => {
            // Root-level files are always checked out by `git sparse-checkout --cone`;
            // a single non-existent directory name (including leading-dot dirs like `.github`)
            // is treated as a directory cone.
            if !rel.contains('.') || rel.starts_with('.') {
                Some(rel.to_string())
            } else {
                None
            }
        }
    }
}

fn collapse_redundant_cone_dirs(dirs: std::collections::BTreeSet<String>) -> Vec<String> {
    let mut minimal: Vec<String> = Vec::new();
    for dir in dirs {
        if dir.is_empty() {
            continue;
        }
        let covered = minimal
            .iter()
            .any(|existing| dir == *existing || dir.starts_with(&format!("{existing}/")));
        if !covered {
            minimal.push(dir);
        }
    }
    minimal
}

/// Expands `scope_paths` into a minimal sorted set of Git `--cone` directories by
/// walking outbound file dependencies in `anchor`'s DevMap store (bounded to
/// `MAX_SPARSE_GRAPH_DEPTH` hops and `MAX_SPARSE_GRAPH_FILES` files).
///
/// When `anchor` has no indexed DevMap store yet, falls back deterministically
/// to the normalized cone directories of `scope_paths`.
pub fn expand_sparse_cone_with_devmap(
    anchor: &Path,
    scope_paths: &[String],
) -> Result<Vec<String>, CommandError> {
    expand_sparse_cone_with_devmap_at(anchor, None, scope_paths)
}

fn expand_sparse_cone_with_devmap_at(
    anchor: &Path,
    base: Option<&str>,
    scope_paths: &[String],
) -> Result<Vec<String>, CommandError> {
    if scope_paths.is_empty() {
        return Err(CommandError::plain(
            "sparse scope_paths must contain at least one path",
        ));
    }
    if scope_paths.len() > MAX_SPARSE_SCOPE_INPUTS {
        return Err(CommandError::plain(format!(
            "sparse scope_paths exceeds maximum of {MAX_SPARSE_SCOPE_INPUTS} entries"
        )));
    }

    let mut normalized = Vec::with_capacity(scope_paths.len());
    let mut cone_dirs = std::collections::BTreeSet::new();
    for raw in scope_paths {
        let rel = normalize_sparse_rel_path(raw)?;
        if let Some(cone) = cone_dir_for_rel_path(anchor, base, &rel) {
            cone_dirs.insert(cone);
        }
        normalized.push(rel);
    }

    if let Some(anchor_str) = anchor.to_str() {
        if let Ok(store) = crate::codeintel::open_repo_map(anchor_str) {
            let indexed_files: Vec<String> = store
                .latest_file_hashes()
                .map(|m| m.into_keys().collect())
                .unwrap_or_default();

            let mut visited = std::collections::HashSet::new();
            let mut queue = std::collections::VecDeque::new();

            for req in &normalized {
                let prefix = format!("{req}/");
                for file in &indexed_files {
                    if (file == req || file.starts_with(&prefix))
                        && visited.len() < MAX_SPARSE_GRAPH_FILES
                        && visited.insert(file.clone())
                    {
                        queue.push_back((file.clone(), 0usize));
                    }
                }
            }

            while let Some((curr_file, depth)) = queue.pop_front() {
                if depth >= MAX_SPARSE_GRAPH_DEPTH || visited.len() >= MAX_SPARSE_GRAPH_FILES {
                    continue;
                }
                if let Ok(Some(file_edges)) = store.file_edges(&curr_file, 0.5) {
                    for edge in file_edges.edges {
                        if let Some((parent, _)) = edge.target_file.rsplit_once('/') {
                            if !parent.is_empty() {
                                cone_dirs.insert(parent.to_string());
                            }
                        }
                        if visited.len() < MAX_SPARSE_GRAPH_FILES
                            && visited.insert(edge.target_file.clone())
                        {
                            queue.push_back((edge.target_file, depth + 1));
                        }
                    }
                }
            }
        }
    }

    Ok(collapse_redundant_cone_dirs(cone_dirs))
}

fn clone_scoped_caches_for_cone(
    anchor: &Path,
    worktree: &Path,
    cone_dirs: &[String],
) -> (Vec<String>, Option<String>) {
    let selection = crate::engine::cow_clone::CacheSelection::for_new_worktree();
    let mut cloned_names = Vec::new();
    let mut errors = Vec::new();

    match clone_ignored_caches(anchor, worktree, &selection) {
        Ok(report) => {
            for item in &report.copied {
                if let Some(name) = Path::new(&item.destination)
                    .strip_prefix(worktree)
                    .ok()
                    .and_then(|p| p.to_str())
                {
                    cloned_names.push(name.replace('\\', "/"));
                }
            }
            if let Some(err) = report.error() {
                errors.push(err);
            }
        }
        Err(e) => errors.push(e.into_message()),
    }

    // Also CoW-clone nested `node_modules` inside materialized cone directories
    // (never touching unmaterialized sibling packages).
    for cone in cone_dirs {
        let nested_rel = format!("{cone}/node_modules");
        let src_nm = anchor.join(&nested_rel);
        let dst_nm = worktree.join(&nested_rel);
        if !src_nm.is_dir() || dst_nm.symlink_metadata().is_ok() {
            continue;
        }
        let check_arg = format!("{nested_rel}/");
        let is_ignored = crate::engine::git_cli::git_captured(
            worktree,
            &["check-ignore", "-q", "--", check_arg.as_str()],
        )
        .map(|run| run.status_code == 0)
        .unwrap_or(false);
        if !is_ignored {
            continue;
        }
        if let Some(parent) = dst_nm.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match crate::engine::cow_clone::reflink_copy_dir(&src_nm, &dst_nm) {
            Ok(_) => cloned_names.push(nested_rel),
            Err(e) => errors.push(format!("{nested_rel}: {}", e.message())),
        }
    }

    cloned_names.sort();
    cloned_names.dedup();
    let err_out = (!errors.is_empty()).then(|| errors.join("; "));
    (cloned_names, err_out)
}

/// Creates a zero-copy, DevMap-graph-scoped sparse Git worktree that materializes
/// ONLY root files plus the requested directories and their transitive DevMap
/// code dependencies (`--no-checkout` + per-worktree `sparse-checkout --cone`),
/// paired with a `<512B` zero-copy shared DevMap base pointer (`base_store_ref.json`).
pub fn add_sparse_worktree_zero_copy(
    repo_path: &str,
    target_path: &str,
    branch: &str,
    base: Option<&str>,
    scope_paths: &[String],
    selective_cache: bool,
    gate: GitWriteGate<'_>,
) -> Result<SparseWorktreeCreated, CommandError> {
    add_sparse_worktree_zero_copy_optional_branch(
        repo_path,
        target_path,
        Some(branch),
        base,
        false,
        scope_paths,
        selective_cache,
        true,
        false,
        gate,
    )
}

/// Authorized sparse zero-copy creation inside `<main_checkout>/.gitpulse/worktrees/`,
/// used only by GitPulse's own managed lane creators after policy admission and
/// `info/exclude` setup.
#[allow(clippy::too_many_arguments)]
pub(crate) fn add_sparse_worktree_zero_copy_for_lane(
    repo_path: &str,
    target_path: &str,
    branch: &str,
    base: Option<&str>,
    scope_paths: &[String],
    selective_cache: bool,
    gate: GitWriteGate<'_>,
) -> Result<SparseWorktreeCreated, CommandError> {
    add_sparse_worktree_zero_copy_optional_branch(
        repo_path,
        target_path,
        Some(branch),
        base,
        false,
        scope_paths,
        selective_cache,
        true,
        true,
        gate,
    )
}

#[allow(clippy::too_many_arguments)]
fn add_sparse_worktree_zero_copy_optional_branch(
    repo_path: &str,
    target_path: &str,
    new_branch: Option<&str>,
    base: Option<&str>,
    detach: bool,
    scope_paths: &[String],
    selective_cache: bool,
    zero_copy_devmap: bool,
    allow_lane_target: bool,
    gate: GitWriteGate<'_>,
) -> Result<SparseWorktreeCreated, CommandError> {
    let repo = validate_repo(repo_path)?;
    validate_target_path(target_path)?;
    refuse_misplaced_worktree(target_path)?;
    if let Some(branch) = new_branch {
        validate_ref_name(branch)?;
    }
    if let Some(start) = base {
        validate_oid_or_revision(start)?;
        if new_branch.is_none() && !detach {
            refuse_branch_in_use(&repo, start)?;
        }
    }
    if allow_lane_target {
        ensure_gitpulse_lane_excluded(&repo)?;
    } else {
        refuse_gitpulse_lane_target(target_path)?;
    }

    let anchor = resolve_worktree_family(repo_path, repo_path)
        .ok()
        .and_then(|f| f.anchor.to_str().and_then(|s| validate_repo(s).ok()))
        .unwrap_or_else(|| repo.clone());

    let mut normalized_inputs = Vec::with_capacity(scope_paths.len());
    for raw in scope_paths {
        normalized_inputs.push(normalize_sparse_rel_path(raw)?);
    }
    let cone_dirs = expand_sparse_cone_with_devmap_at(&anchor, base, scope_paths)?;
    let target_plain = plain_path_text(target_path);
    let target = Path::new(&target_plain);

    let head_sha = {
        let _repo_lock = repo_mutation_lock(&anchor);
        let _guard = _repo_lock.lock()?;

        let add = add_worktree_argv_configured(&target_plain, new_branch, base, detach, true);
        gate(&add.args())?;
        let absent = Absent::at(&target_plain);
        git_text(&repo, &add.args())?;
        let made = absent.and_then(Absent::created);
        record_created(target, new_branch);

        // `git sparse-checkout init` enables `extensions.worktreeConfig` itself
        // when it must keep the cone per worktree: GitPulse writes no repository
        // config of its own here (owner decision ft-7450105d), so there is no
        // `git config` here. (`--relative-paths` above makes git set
        // `extensions.relativeWorktrees` too: owner decision, 2026-12-21.) When `extensions.worktreeConfig` is already enabled
        // and `cone_dirs` is non-empty, `sparse-checkout set --cone -- <dirs>`
        // initializes the per-worktree cone without invoking `sparse-checkout init`
        // or rewriting shared repo config. Every write below is judged before it runs.
        let worktree_config_already_enabled = crate::engine::git_cli::git_captured(
            &anchor,
            &["config", "--bool", "--get", "extensions.worktreeConfig"],
        )
        .is_ok_and(|run| run.success && String::from_utf8_lossy(&run.stdout).trim() == "true");
        let setup = (|| -> Result<String, CommandError> {
            if !worktree_config_already_enabled || cone_dirs.is_empty() {
                let init = HostCommand::git(["sparse-checkout", "init", "--cone"]);
                init.args().judged_in(target, gate)?.run(git_text)?;
            }
            if !cone_dirs.is_empty() {
                let set = cone_dirs.iter().fold(
                    HostCommand::git(["sparse-checkout", "set", "--cone", "--"]),
                    |set, dir| set.path(dir),
                );
                set.args().judged_in(target, gate)?.run(git_text)?;
            }
            let checkout: &[&str] = &["checkout", "-q", "HEAD"];
            GateArgv::plain_args(checkout)
                .judged_in(target, gate)?
                .run(git_text)?;
            git_text(target, &["rev-parse", "--verify", "HEAD"]).map(|s| s.trim().to_string())
        })();

        match setup {
            Ok(sha) => {
                propagate_claude_account_marker(&repo, target);
                sha
            }
            Err(err) => {
                // Roll back, judging each undo like any other write, and say
                // what is still there when an undo is refused or fails.
                let mut left_behind = Vec::new();
                // Forced, because git counts every file the checkout had not
                // reached yet as a deletion and would refuse; so what somebody
                // has put there meanwhile is looked for here.
                let removed = match &made {
                    Some(made) => made.remove(
                        gate,
                        || refuse_if_worked_in(target),
                        |remove| git_text(&repo, &remove.args()),
                    ),
                    None => Err(CommandError::plain(
                        "whether it is the folder that was made here could not be told",
                    )),
                };
                if let Err(e) = removed {
                    left_behind.push(format!(
                        "worktree {target_plain} was not removed: {}",
                        e.message()
                    ));
                } else if let Some(branch) = new_branch {
                    let delete: Vec<&str> = vec!["branch", "-D", branch];
                    if let Err(e) = gate(&GateArgv::plain_args(&delete))
                        .and_then(|()| git_text(&repo, &delete).map(drop))
                    {
                        left_behind
                            .push(format!("branch {branch} was not deleted: {}", e.message()));
                    }
                }
                if left_behind.is_empty() {
                    return Err(err);
                }
                return Err(CommandError::plain(format!(
                    "{}; rollback incomplete: {}",
                    err.message(),
                    left_behind.join("; ")
                )));
            }
        }
    };

    let low_space = !zero_copy_devmap
        && matches!(
            crate::engine::cow_clone::read_free(crate::sysload::free_bytes, target),
            crate::sysload::Reading::Value(left) if left < crate::sysload::LOW_DISK_FLOOR
        );

    let ((caches_cloned, cache_error), devmap_outcome, overlay_path) =
        std::thread::scope(|scope| {
            // A new thread starts in the process default class; both tasks are
            // part of the creation that asked for them.
            let cache_task = scope.spawn(crate::engine::process::carry_admission(|| {
                if selective_cache {
                    clone_scoped_caches_for_cone(&anchor, target, &cone_dirs)
                } else {
                    (Vec::new(), None)
                }
            }));
            let devmap_task = scope.spawn(crate::engine::process::carry_admission(|| {
                if zero_copy_devmap {
                    Some(crate::codeintel::provision_worktree_devmap_zero_copy(
                        &anchor, target,
                    ))
                } else if !low_space {
                    Some(crate::codeintel::provision_worktree_devmap(&anchor, target))
                } else {
                    None
                }
            }));
            let c = cache_task
                .join()
                .unwrap_or_else(|_| (Vec::new(), Some("selective cache worker panicked".into())));
            let (outcome, overlay) = match devmap_task.join() {
                Ok(Some(res)) => {
                    let overlay = res.as_ref().ok().and_then(|p| p.overlay_path.clone());
                    (DevmapOutcome::from_provision(res), overlay)
                }
                Ok(None) => (
                    DevmapOutcome::Skipped {
                        reason: "skipped local devmap clone under low disk".to_string(),
                    },
                    None,
                ),
                Err(_) => (
                    DevmapOutcome::Failed {
                        error: "devmap provisioning worker panicked".to_string(),
                    },
                    None,
                ),
            };
            (c, outcome, overlay)
        });

    let provisioned_zero_copy = matches!(
        devmap_outcome,
        DevmapOutcome::Provisioned { zero_copy: true }
    );

    Ok(SparseWorktreeCreated {
        path: target_plain,
        branch: new_branch.unwrap_or_default().to_string(),
        head_sha,
        requested_paths: normalized_inputs,
        materialized_cone_dirs: cone_dirs,
        caches_cloned,
        cache_error,
        zero_copy_devmap: provisioned_zero_copy,
        overlay_path,
        devmap: devmap_outcome,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use std::path::PathBuf;

    /// The teardown's merges run in the main checkout, and refuse under
    /// autostash where a file and a folder changed places.
    #[test]
    fn the_teardown_merges_refuse_an_autostash_over_swapped_places() {
        use crate::test_support::{git_in, git_repo};
        let dir = git_repo();
        let root = dir.path();
        std::fs::write(root.join("p"), "base\n").unwrap();
        git_in(root, &["add", "p"]);
        git_in(root, &["commit", "-q", "-m", "base"]);
        git_in(root, &["branch", "side"]);
        git_in(root, &["config", "merge.autostash", "true"]);
        std::fs::remove_file(root.join("p")).unwrap();
        std::fs::create_dir(root.join("p")).unwrap();
        std::fs::write(root.join("p/kept"), "nowhere else\n").unwrap();

        // The merge, the squash, and the squash with a message of its own.
        for (squash, message) in [(false, None), (true, None), (true, Some("msg"))] {
            let mut asked = 0;
            let error = in_checkout_merge(
                &mut |_| {
                    asked += 1;
                    Ok(())
                },
                root,
                "side",
                "main",
                "unused",
                squash,
                message,
            )
            .unwrap_err();
            let MergeTeardownError::Refused { message: why } = error else {
                panic!("squash={squash} {message:?}: not a refusal");
            };
            assert!(
                why.starts_with("Nothing was merged. With autostash on, p is now a folder"),
                "{why}"
            );
            assert_eq!(asked, 0, "refused before any git command was proposed");
            assert_eq!(
                std::fs::read_to_string(root.join("p/kept")).unwrap(),
                "nowhere else\n"
            );
        }
    }

    fn lane(
        agent: &str,
        branch: &str,
        path: Option<&str>,
    ) -> crate::engine::agent_bus::AgentLaneClaim {
        crate::engine::agent_bus::AgentLaneClaim {
            agent_id: agent.to_string(),
            branch: branch.to_string(),
            worktree_path: path.map(str::to_string),
            sparse_cone: Vec::new(),
            claimed_files: Vec::new(),
            claimed_symbols: Vec::new(),
            file_symbols: std::collections::BTreeMap::new(),
            updated_at_ms: 0,
            expires_at_ms: None,
            owner_pid: None,
            owner_proc_identity: None,
            owner_proc_start_ns: None,
            session_id: None,
        }
    }

    #[test]
    fn a_lane_claim_holds_its_worktree_by_directory_or_by_branch_when_it_names_no_directory() {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path().join("lane");
        std::fs::create_dir_all(&wt).unwrap();
        let by_path = [lane("a1", "feat/x", wt.to_str())];
        let hold = claim_hold(&by_path, &wt, Some("other")).expect("the directory is claimed");
        assert!(
            hold.contains("a1") && hold.contains("waylode_worktree_release"),
            "{hold}"
        );
        // The same directory through a symlink is the same worktree.
        #[cfg(unix)]
        {
            let link = dir.path().join("alias");
            std::os::unix::fs::symlink(&wt, &link).unwrap();
            assert!(claim_hold(&by_path, &link, None).is_some());
        }
        // A claim on another directory does not hold this one, even on the same branch name.
        let elsewhere = [lane("a2", "feat/x", Some("/nowhere/else"))];
        assert!(claim_hold(&elsewhere, &wt, Some("feat/x")).is_none());
        // A claim with no directory holds the worktree on that branch only.
        let by_branch = [lane("a3", "feat/x", None)];
        assert!(claim_hold(&by_branch, &wt, Some("feat/x")).is_some());
        assert!(claim_hold(&by_branch, &wt, Some("feat/y")).is_none());
        assert!(claim_hold(&by_branch, &wt, None).is_none());
        assert!(claim_hold(&[], &wt, Some("feat/x")).is_none());
    }

    fn facet(
        kinds: Vec<crate::insights::LiveKindStatus>,
        sessions: Vec<crate::insights::LiveSession>,
    ) -> crate::insights::LiveSessionFacet {
        let worktrees = if sessions.is_empty() {
            Vec::new()
        } else {
            vec![crate::insights::LiveWorktree {
                path: "/w".to_string(),
                sessions,
                children: Vec::new(),
                children_truncated: false,
            }]
        };
        crate::insights::LiveSessionFacet {
            ok: true,
            sessions: worktrees.iter().map(|w| w.sessions.len() as u32).sum(),
            kinds,
            worktrees,
            attribution_error: String::new(),
        }
    }

    fn kind(ok: bool, unverified: u32, truncated: bool) -> crate::insights::LiveKindStatus {
        crate::insights::LiveKindStatus {
            kind: "claude".to_string(),
            ok,
            error: String::new(),
            sessions: 0,
            unverified,
            truncated,
        }
    }

    #[test]
    fn an_attributed_session_or_one_that_cannot_be_ruled_out_holds_the_worktree() {
        let session = crate::insights::LiveSession {
            kind: "claude".to_string(),
            pid: 4242,
            entrypoint: "cli".to_string(),
            status: "busy".to_string(),
            cwd: "/w".to_string(),
            tree: None,
            run_id: None,
            parent_pid: None,
            session_id: None,
            proc_start: None,
            registry_cwd: None,
            start_us: None,
            is_caller: false,
            ide_hosted: false,
            terminal_session_id: None,
        };
        let held = session_hold(&facet(vec![kind(true, 0, false)], vec![session]))
            .expect("an attributed session holds it");
        assert!(held.contains("4242") && held.contains("busy"), "{held}");
        assert!(session_hold(&facet(vec![kind(true, 0, false)], Vec::new())).is_none());
        for (label, k) in [
            ("a detector that could not look", kind(false, 0, false)),
            ("an unverified entry", kind(true, 1, false)),
            ("a truncated registry", kind(true, 0, true)),
        ] {
            assert!(
                session_hold(&facet(vec![k], Vec::new())).is_some(),
                "{label} is not \"no session here\""
            );
        }
        let mut unread = facet(vec![kind(true, 0, false)], Vec::new());
        unread.attribution_error = "hook claims not read".to_string();
        assert!(session_hold(&unread).is_some());
    }

    #[test]
    fn test_branch_template_rendering_and_sanitization() {
        assert_eq!(
            sanitize_branch_name("feature/add-sync:v1"),
            "feature-add-sync-v1"
        );
        assert_eq!(sanitize_branch_name("---test/foo---"), "test-foo");
        let template = "../{{ repo }}.{{ branch | sanitize }}";
        let rendered =
            render_branch_template(template, "my-repo", "feature/my-work", None, None, None)
                .unwrap();
        assert_eq!(rendered, "../my-repo.feature-my-work");

        let custom = "{{ repo }}/{{ task_id }}/{{ branch | sanitize }}";
        let res = render_branch_template(custom, "my-repo", "feat/123", Some("TASK-1"), None, None)
            .unwrap();
        assert_eq!(res, "my-repo/TASK-1/feat-123");

        assert!(render_branch_template("{{ unknown }}", "r", "b", None, None, None).is_err());
    }

    #[test]
    fn test_six_point_branch_verification_algorithm() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-b", "main"]);
        crate::test_support::git_in(repo, &["config", "user.name", "test"]);
        crate::test_support::git_in(repo, &["config", "user.email", "test@test.com"]);
        std::fs::write(repo.join("file1.txt"), "hello").unwrap();
        crate::test_support::git_in(repo, &["add", "."]);
        crate::test_support::git_in(repo, &["commit", "-m", "initial"]);

        // Same commit branch
        crate::test_support::git_in(repo, &["branch", "feat-same"]);
        let res = verify_branch_integration(repo, "feat-same", "main").unwrap();
        assert!(res.same_commit);
        assert!(res.is_ancestor);
        assert!(res.is_integrated);

        // Advance feat-different
        crate::test_support::git_in(repo, &["checkout", "-b", "feat-diff"]);
        std::fs::write(repo.join("file2.txt"), "world").unwrap();
        crate::test_support::git_in(repo, &["add", "."]);
        crate::test_support::git_in(repo, &["commit", "-m", "add file2"]);
        crate::test_support::git_in(repo, &["checkout", "main"]);

        let res_diff = verify_branch_integration(repo, "feat-diff", "main").unwrap();
        assert!(!res_diff.same_commit);
        assert!(!res_diff.is_ancestor);
        assert!(!res_diff.merge_adds_nothing);
        assert!(!res_diff.patch_id_match);
        assert!(!res_diff.is_integrated);

        // Cherry-pick feat-diff onto main PLUS another commit on main so trees differ!
        std::fs::write(repo.join("main_only.txt"), "diverged").unwrap();
        crate::test_support::git_in(repo, &["add", "."]);
        crate::test_support::git_in(repo, &["commit", "-m", "main diverged"]);
        crate::test_support::git_in(repo, &["cherry-pick", "feat-diff"]);

        let res_cherry = verify_branch_integration(repo, "feat-diff", "main").unwrap();
        assert!(!res_cherry.same_commit);
        assert!(!res_cherry.is_ancestor);
        assert!(!res_cherry.trees_match);
        assert!(res_cherry.patch_id_match);
        assert!(res_cherry.merge_adds_nothing);
        assert!(res_cherry.is_integrated);
    }

    /// How a submodule's moves are kept out of `git diff` and `git status`.
    #[derive(Debug, Clone, Copy)]
    enum Hides {
        /// `ignore = all` in `.gitmodules`.
        InTheFile,
        /// The same in the repository's own settings.
        InTheSettings(&'static str),
    }

    const HIDES: [Hides; 3] = [
        Hides::InTheFile,
        Hides::InTheSettings("submodule.lib.ignore"),
        Hides::InTheSettings("diff.ignoreSubmodules"),
    ];

    fn move_the_submodule(repo: &Path, to: &str) {
        let entry = format!("160000,{},lib", to.repeat(40));
        crate::test_support::git_in(repo, &["update-index", "--add", "--cacheinfo", &entry]);
    }

    /// `main` has a submodule at one commit and a change to a file. `moves` has the
    /// submodule at another commit; `moves-and-edits` has that and the same change.
    fn hidden_submodule_fixture(hides: Hides) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let git = crate::test_support::git_in;
        git(repo, &["init", "-q", "-b", "main"]);
        git(repo, &["config", "user.name", "Test User"]);
        git(repo, &["config", "user.email", "user@example.com"]);
        let ignore = match hides {
            Hides::InTheFile => "\tignore = all\n",
            Hides::InTheSettings(setting) => {
                git(repo, &["config", setting, "all"]);
                ""
            }
        };
        std::fs::write(
            repo.join(".gitmodules"),
            format!("[submodule \"lib\"]\n\tpath = lib\n\turl = ../lib\n{ignore}"),
        )
        .unwrap();
        std::fs::write(repo.join("edited.txt"), "before\n").unwrap();
        std::fs::create_dir(repo.join("lib")).unwrap();
        git(repo, &["add", ".gitmodules", "edited.txt"]);
        move_the_submodule(repo, "1");
        git(repo, &["commit", "-qm", "a submodule"]);
        git(repo, &["switch", "-qc", "moves"]);
        move_the_submodule(repo, "2");
        git(repo, &["commit", "-qm", "move it"]);
        git(repo, &["switch", "-q", "main"]);
        git(repo, &["switch", "-qc", "moves-and-edits"]);
        std::fs::write(repo.join("edited.txt"), "after\n").unwrap();
        git(repo, &["add", "edited.txt"]);
        move_the_submodule(repo, "2");
        git(repo, &["commit", "-qm", "move it and edit"]);
        git(repo, &["switch", "-q", "main"]);
        std::fs::write(repo.join("edited.txt"), "after\n").unwrap();
        git(repo, &["add", "edited.txt"]);
        git(repo, &["commit", "-qm", "the edit alone"]);
        crate::test_support::trust_repo(repo);
        dir
    }

    #[test]
    fn a_branch_that_moves_a_hidden_submodule_is_integrated_only_once_it_landed() {
        for hides in HIDES {
            let dir = hidden_submodule_fixture(hides);
            let repo = dir.path();
            let shown = git_text(repo, &["diff", "--name-only", "main...moves"]).unwrap();
            assert_eq!(shown, "", "{hides:?}: the setting hides the move");
            for branch in ["moves", "moves-and-edits"] {
                let found = verify_branch_integration(repo, branch, "main").unwrap();
                assert!(!found.is_integrated, "{hides:?}: {found:?}");
            }

            move_the_submodule(repo, "2");
            crate::test_support::git_in(repo, &["commit", "-qm", "land the move"]);
            for branch in ["moves", "moves-and-edits"] {
                let found = verify_branch_integration(repo, branch, "main").unwrap();
                assert!(found.is_integrated, "{hides:?}: {found:?}");
            }
        }
    }

    #[test]
    fn a_squash_that_only_moves_a_hidden_submodule_is_committed() {
        for hides in HIDES {
            let dir = hidden_submodule_fixture(hides);
            let repo = dir.path();
            squash_merge_with_message_locked(repo, "moves", "move it", &mut |_| Ok(()))
                .unwrap_or_else(|_| panic!("{hides:?}: the squash failed"));
            let on_main = git_text(repo, &["rev-parse", "main:lib"]).unwrap();
            assert_eq!(on_main.trim(), "2".repeat(40), "{hides:?}");
        }
    }

    /// A lane `feat/lane` with one commit, beside its repository.
    #[cfg(unix)]
    fn merged_lane_fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (repo, lane) = (root.join("repo"), root.join("lane"));
        std::fs::create_dir(&repo).unwrap();
        crate::test_support::git_in(&repo, &["init", "-q", "-b", "main"]);
        crate::test_support::git_in(&repo, &["config", "user.name", "Test User"]);
        crate::test_support::git_in(&repo, &["config", "user.email", "user@example.com"]);
        std::fs::write(repo.join("base.txt"), "base\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "."]);
        crate::test_support::git_in(&repo, &["commit", "-q", "-m", "base"]);
        crate::test_support::trust_repo(&repo);
        add_worktree(
            repo.to_str().unwrap(),
            lane.to_str().unwrap(),
            Some("feat/lane"),
            Some("main"),
            false,
        )
        .unwrap();
        crate::test_support::trust_repo(&lane);
        std::fs::write(lane.join("work.txt"), "work\n").unwrap();
        crate::test_support::git_in(&lane, &["add", "."]);
        crate::test_support::git_in(&lane, &["commit", "-q", "-m", "work"]);
        (dir, repo, lane)
    }

    /// The landing's own commands used to run without being asked about. Now
    /// each is judged as it runs, Waylode's are marked, and what deletes the
    /// branch goes to Manvi as plain words.
    #[cfg(unix)]
    #[test]
    fn a_merge_over_mcp_runs_only_what_was_judged_and_forces_nothing() {
        use crate::harness::host_route::tests::sent::{recorder, requests, HOST_ACTION};
        let serial = crate::harness::sidecar::test_serial();
        let (_dir, repo, lane) = merged_lane_fixture();
        let harness = tempfile::tempdir().unwrap();
        let _binary = crate::harness::sidecar::bind_test_binary(
            &serial,
            recorder(harness.path(), HOST_ACTION),
        );

        let (merged, seen) = crate::harness::same_folder::during(|| {
            merge_worktree_pipeline_on(
                merge_tool(),
                repo.to_str().unwrap(),
                "feat/lane",
                Some("main"),
                true,
                Some("feat: lane"),
                true,
            )
        });
        let merged = merged.unwrap();
        assert!(merged.worktree_removed, "{merged:?}");
        assert!(!lane.exists() && !branch_exists(&repo, "feat/lane"));

        let asked = requests(harness.path());
        let find = |start: &str| {
            asked
                .iter()
                .find(|r| r["command"].as_str().is_some_and(|c| c.starts_with(start)))
                .unwrap_or_else(|| panic!("{start}: {asked:?}"))
        };
        for marked in [
            "git update-ref refs/heads/main ",
            "git update-ref refs/gitpulse/backups/feat-lane-",
            "git worktree remove ",
        ] {
            assert!(find(marked).get("host_argv").is_some(), "{marked}");
        }
        assert!(find("git branch -D feat/lane").get("host_argv").is_none());
        assert!(
            !asked
                .iter()
                .any(|r| r["command"].as_str().unwrap().contains("--force")),
            "{asked:?}"
        );
        // Deleting the branch is asked for with its own words and done by the
        // branch writer, which adds nothing that discards more.
        let landing = crate::harness::same_folder::Seen {
            started: seen
                .started
                .iter()
                .filter(|line| !line.starts_with("branch ") && !line.contains(" refs/gitpulse/"))
                .cloned()
                .collect(),
            allowed: seen.allowed,
        };
        landing.assert_only_what_was_allowed_ran();
    }

    /// A file written after the last look: git finds it itself, because the
    /// removal is not forced.
    #[cfg(unix)]
    #[test]
    fn a_file_written_after_the_last_check_keeps_the_merged_lane() {
        let (_dir, repo, lane) = merged_lane_fixture();
        let looked = std::cell::Cell::new(0);
        let kept = remove_merged_worktree(
            repo.to_str().unwrap(),
            lane.to_str().unwrap(),
            merge_tool(),
            &|| None,
            &|at| {
                looked.set(looked.get() + 1);
                if looked.get() == 2 {
                    std::fs::write(Path::new(at).join("late.txt"), "late\n").unwrap();
                }
                None
            },
        );
        assert_eq!(looked.get(), 2);
        assert!(kept.is_err(), "the late file was removed with the lane");
        assert_eq!(
            std::fs::read_to_string(lane.join("late.txt")).unwrap(),
            "late\n"
        );
        assert!(branch_exists(&repo, "feat/lane"));
    }

    /// The route `waylode_worktree_merge` runs on.
    fn merge_tool() -> HostRoute {
        HostRoute::tool(crate::harness::host_route::McpTool::WorktreeMerge, false)
    }

    #[test]
    fn test_merge_worktree_pipeline_preserves_divergent_target_and_refuses_dirty_or_conflicting_lanes(
    ) {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-b", "main"]);
        crate::test_support::git_in(repo, &["config", "user.name", "Test User"]);
        crate::test_support::git_in(repo, &["config", "user.email", "user@example.com"]);
        std::fs::write(repo.join("shared.txt"), "base\n").unwrap();
        crate::test_support::git_in(repo, &["add", "."]);
        crate::test_support::git_in(repo, &["commit", "-m", "base"]);
        crate::test_support::trust_repo(repo);

        let repo_str = repo.to_str().unwrap();
        let wt_parent = tempfile::tempdir().unwrap();
        let wt_clean = wt_parent.path().join("wt-clean");
        let wt_clean_str = wt_clean.to_str().unwrap();
        add_worktree(
            repo_str,
            wt_clean_str,
            Some("feat/clean"),
            Some("main"),
            false,
        )
        .unwrap();
        crate::test_support::trust_repo(&wt_clean);

        std::fs::write(wt_clean.join("agent_feature.txt"), "agent work\n").unwrap();
        crate::test_support::git_in(&wt_clean, &["add", "."]);
        crate::test_support::git_in(&wt_clean, &["commit", "-m", "agent commit"]);

        // Advance `main` in the primary checkout so `main` diverges from `feat/clean`!
        std::fs::write(repo.join("main_progress.txt"), "concurrent main commit\n").unwrap();
        crate::test_support::git_in(repo, &["add", "."]);
        crate::test_support::git_in(repo, &["commit", "-m", "main commit"]);

        // Uncommitted file in `wt_clean` must block merge_worktree_pipeline.
        std::fs::write(wt_clean.join("uncommitted.txt"), "wip").unwrap();
        let dirty_err = merge_worktree_pipeline_on(
            merge_tool(),
            repo_str,
            "feat/clean",
            Some("main"),
            true,
            None,
            true,
        )
        .expect_err("dirty worktree must be refused");
        assert!(
            dirty_err.message().contains("uncommitted"),
            "{}",
            dirty_err.message()
        );
        std::fs::remove_file(wt_clean.join("uncommitted.txt")).unwrap();

        // Clean squash merge preserves BOTH `main_progress.txt` and `agent_feature.txt`
        // AND keeps `main`'s working tree/index clean!
        let merged = merge_worktree_pipeline_on(
            merge_tool(),
            repo_str,
            "feat/clean",
            Some("main"),
            true,
            Some("feat: squashed agent work"),
            true,
        )
        .unwrap();
        assert!(merged.ok);
        // Every platform removes the merged lane: on Windows the process scan
        // reads every same-user process (32-bit ones through their PEB32), so
        // the live-process check can rule one out. That Windows expectation is
        // not run locally; the Windows CI shards prove it.
        assert!(merged.worktree_removed, "{merged:?}");
        assert!(merged.squashed_commit.is_some());
        assert_eq!(
            std::fs::read_to_string(repo.join("main_progress.txt")).unwrap(),
            "concurrent main commit\n"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("agent_feature.txt")).unwrap(),
            "agent work\n"
        );
        let (main_dirty, _) = user_changed_paths(repo_str).unwrap();
        assert!(
            main_dirty.is_empty(),
            "main working tree must stay clean: {main_dirty:?}"
        );

        // Conflicting branch must fail closed without polluting `main`.
        let wt_conflict = wt_parent.path().join("wt-conflict");
        let wt_conflict_str = wt_conflict.to_str().unwrap();
        add_worktree(
            repo_str,
            wt_conflict_str,
            Some("feat/conflict"),
            Some("main"),
            false,
        )
        .unwrap();
        crate::test_support::trust_repo(&wt_conflict);
        std::fs::write(wt_conflict.join("shared.txt"), "agent side\n").unwrap();
        crate::test_support::git_in(&wt_conflict, &["add", "shared.txt"]);
        crate::test_support::git_in(&wt_conflict, &["commit", "-m", "conflict side A"]);

        std::fs::write(repo.join("shared.txt"), "main side\n").unwrap();
        crate::test_support::git_in(repo, &["add", "shared.txt"]);
        crate::test_support::git_in(repo, &["commit", "-m", "conflict side B"]);

        let conflict_err = merge_worktree_pipeline_on(
            merge_tool(),
            repo_str,
            "feat/conflict",
            Some("main"),
            true,
            None,
            true,
        )
        .expect_err("conflicting merge must fail closed");
        assert!(
            conflict_err.message().contains("conflicting"),
            "{}",
            conflict_err.message()
        );
        let (main_dirty_after, _) = user_changed_paths(repo_str).unwrap();
        assert!(main_dirty_after.is_empty());
        assert!(
            wt_conflict.exists(),
            "conflicting worktree must be preserved"
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_merge_worktree_pipeline_enforces_active_pre_commit_hooks() {
        let setup_repo = || {
            let dir = tempfile::tempdir().unwrap();
            let repo = dir.path().to_path_buf();
            crate::test_support::git_in(&repo, &["init", "-b", "main"]);
            crate::test_support::git_in(&repo, &["config", "user.name", "Test User"]);
            crate::test_support::git_in(&repo, &["config", "user.email", "user@example.com"]);
            std::fs::write(repo.join("shared.txt"), "base\n").unwrap();
            crate::test_support::git_in(&repo, &["add", "."]);
            crate::test_support::git_in(&repo, &["commit", "-m", "base"]);
            crate::test_support::trust_repo(&repo);

            let wt_parent = tempfile::tempdir().unwrap();
            let wt = wt_parent.path().join("wt-hook");
            add_worktree(
                repo.to_str().unwrap(),
                wt.to_str().unwrap(),
                Some("feat/hook"),
                Some("main"),
                false,
            )
            .unwrap();
            crate::test_support::trust_repo(&wt);
            std::fs::write(wt.join("lane.txt"), "lane change\n").unwrap();
            crate::test_support::git_in(&wt, &["add", "."]);
            crate::test_support::git_in(&wt, &["commit", "-m", "lane commit"]);

            // Diverge `main` so integration creates a new commit (non-FF).
            std::fs::write(repo.join("main.txt"), "main change\n").unwrap();
            crate::test_support::git_in(&repo, &["add", "."]);
            crate::test_support::git_in(&repo, &["commit", "-m", "main commit"]);
            (dir, wt_parent, wt)
        };

        // Case 1: Active failing pre-commit hook when `main` is cleanly on `main`
        // must refuse (never bypass the hook and never advance `main`).
        {
            let (dir, _wt_parent, wt) = setup_repo();
            let repo = dir.path();
            crate::test_support::write_git_script(
                &repo.join(".git/hooks/pre-commit"),
                "#!/bin/sh\necho blocked by pre-commit >&2\nexit 1\n",
                true,
            );
            let before = rev(repo, "refs/heads/main");
            let err = merge_worktree_pipeline_on(
                merge_tool(),
                repo.to_str().unwrap(),
                "feat/hook",
                Some("main"),
                true,
                Some("custom squash msg"),
                true,
            )
            .expect_err("failing pre-commit hook must refuse");
            assert!(
                err.message().contains("could not be committed")
                    || err.message().contains("pre-commit"),
                "{err:?}"
            );
            assert_eq!(rev(repo, "refs/heads/main"), before);
            assert!(wt.exists() && branch_exists(repo, "feat/hook"));
        }

        // Case 2: Active pre-commit hook when `main` is on another branch or dirty
        // must refuse cleanly without touching `refs/heads/main` or bypassing hooks.
        {
            let (dir, _wt_parent, wt) = setup_repo();
            let repo = dir.path();
            crate::test_support::write_git_script(
                &repo.join(".git/hooks/pre-commit"),
                "#!/bin/sh\nexit 0\n",
                true,
            );
            std::fs::write(repo.join("dirty.txt"), "staged\n").unwrap();
            crate::test_support::git_in(repo, &["add", "dirty.txt"]);
            let before = rev(repo, "refs/heads/main");
            let err = merge_worktree_pipeline_on(
                merge_tool(),
                repo.to_str().unwrap(),
                "feat/hook",
                Some("main"),
                true,
                None,
                true,
            )
            .expect_err("dirty main with active pre-commit hook must refuse");
            assert!(err.message().contains("pre-commit"), "{err:?}");
            assert_eq!(rev(repo, "refs/heads/main"), before);
            assert!(wt.exists() && branch_exists(repo, "feat/hook"));
        }

        // Case 3: Active passing pre-commit hook when `main` is cleanly on `main`
        // runs the hook via clean in-checkout fallback and preserves custom commit_message.
        {
            let (dir, _wt_parent, wt) = setup_repo();
            let repo = dir.path();
            let marker = dir.path().join("hook-ran.marker");
            crate::test_support::write_git_script(
                &repo.join(".git/hooks/pre-commit"),
                &format!(
                    "#!/bin/sh\necho ran > {}\nexit 0\n",
                    crate::test_support::sh_quote(&marker)
                ),
                true,
            );
            let res = merge_worktree_pipeline_on(
                merge_tool(),
                repo.to_str().unwrap(),
                "feat/hook",
                Some("main"),
                true,
                Some("feat: hooked squash"),
                true,
            )
            .unwrap();
            assert!(res.ok);
            assert!(marker.exists(), "pre-commit hook was bypassed!");
            assert!(!wt.exists() && !branch_exists(repo, "feat/hook"));
            let subject = git_text(repo, &["log", "-1", "--format=%s"]).unwrap();
            assert_eq!(subject.trim(), "feat: hooked squash");
        }
    }

    #[test]
    fn test_merge_worktree_pipeline_rolls_back_atomically_on_second_holder_failure() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-b", "main"]);
        crate::test_support::git_in(repo, &["config", "user.name", "Test User"]);
        crate::test_support::git_in(repo, &["config", "user.email", "user@example.com"]);
        std::fs::write(repo.join("base.txt"), "base\n").unwrap();
        crate::test_support::git_in(repo, &["add", "."]);
        crate::test_support::git_in(repo, &["commit", "-m", "base"]);
        crate::test_support::trust_repo(repo);

        let wt_parent = tempfile::tempdir().unwrap();
        let wt_lane = wt_parent.path().join("wt-lane");
        add_worktree(
            repo.to_str().unwrap(),
            wt_lane.to_str().unwrap(),
            Some("feat/two-holder"),
            Some("main"),
            false,
        )
        .unwrap();
        crate::test_support::trust_repo(&wt_lane);
        std::fs::write(wt_lane.join("lane.txt"), "lane work\n").unwrap();
        crate::test_support::git_in(&wt_lane, &["add", "."]);
        crate::test_support::git_in(&wt_lane, &["commit", "-m", "lane work"]);

        // Second checkout holding `main`.
        let wt_second = wt_parent.path().join("wt-second-main");
        crate::test_support::git_in(
            repo,
            &[
                "worktree",
                "add",
                "-q",
                "-f",
                wt_second.to_str().unwrap(),
                "main",
            ],
        );
        crate::test_support::trust_repo(&wt_second);

        let before = rev(repo, "refs/heads/main");
        let _injected = crate::engine::merge_tree::following::fail_at(
            1,
            "injected failure on second target holder",
        );
        let err = merge_worktree_pipeline_with_gate(
            repo.to_str().unwrap(),
            "feat/two-holder",
            Some("main"),
            false,
            None,
            true,
            &mut |_| Ok(()),
        )
        .expect_err("2nd holder failure must roll back atomically");
        assert!(
            err.message().contains("put back at")
                && err
                    .message()
                    .contains("injected failure on second target holder"),
            "{err:?}"
        );
        assert_eq!(rev(repo, "refs/heads/main"), before);
        assert_eq!(rev(repo, "HEAD"), before);
        assert_eq!(rev(&wt_second, "HEAD"), before);
        assert!(!repo.join("lane.txt").exists());
        assert!(!wt_second.join("lane.txt").exists());
        assert!(user_changed_paths(repo.to_str().unwrap())
            .unwrap()
            .0
            .is_empty());
        assert!(user_changed_paths(wt_second.to_str().unwrap())
            .unwrap()
            .0
            .is_empty());
        assert!(wt_lane.exists() && branch_exists(repo, "feat/two-holder"));
    }

    #[test]
    fn test_merge_worktree_pipeline_headless_branch_no_remove_and_base_validation() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-b", "main"]);
        crate::test_support::git_in(repo, &["config", "user.name", "Test User"]);
        crate::test_support::git_in(repo, &["config", "user.email", "user@example.com"]);
        std::fs::write(repo.join("base.txt"), "base\n").unwrap();
        crate::test_support::git_in(repo, &["add", "."]);
        crate::test_support::git_in(repo, &["commit", "-m", "base"]);
        crate::test_support::trust_repo(repo);

        // Create a worktree-less branch `feat/headless` with one commit.
        crate::test_support::git_in(repo, &["checkout", "-qb", "feat/headless"]);
        std::fs::write(repo.join("headless.txt"), "headless\n").unwrap();
        crate::test_support::git_in(repo, &["add", "."]);
        crate::test_support::git_in(repo, &["commit", "-m", "headless commit"]);
        crate::test_support::git_in(repo, &["checkout", "-q", "main"]);
        std::fs::write(repo.join("main2.txt"), "main2\n").unwrap();
        crate::test_support::git_in(repo, &["add", "."]);
        crate::test_support::git_in(repo, &["commit", "-m", "main2"]);

        // Merge with remove_wt = false and custom commit_message: branch is kept.
        let kept = merge_worktree_pipeline_on(
            merge_tool(),
            repo.to_str().unwrap(),
            "feat/headless",
            Some("main"),
            true,
            Some("feat: headless custom msg"),
            false,
        )
        .unwrap();
        assert!(kept.ok && !kept.worktree_removed);
        assert!(kept.squashed_commit.is_some());
        assert!(branch_exists(repo, "feat/headless"));
        let msg = git_text(repo, &["log", "-1", "--format=%s"]).unwrap();
        assert_eq!(msg.trim(), "feat: headless custom msg");
        assert_eq!(
            std::fs::read_to_string(repo.join("headless.txt")).unwrap(),
            "headless\n"
        );

        // Second worktree-less branch with remove_wt = true deletes the branch cleanly.
        crate::test_support::git_in(repo, &["checkout", "-qb", "feat/headless-rm"]);
        std::fs::write(repo.join("headless_rm.txt"), "rm\n").unwrap();
        crate::test_support::git_in(repo, &["add", "headless_rm.txt"]);
        crate::test_support::git_in(repo, &["commit", "-m", "headless rm"]);
        crate::test_support::git_in(repo, &["checkout", "-q", "main"]);
        std::fs::write(repo.join("main3.txt"), "main3\n").unwrap();
        crate::test_support::git_in(repo, &["add", "main3.txt"]);
        crate::test_support::git_in(repo, &["commit", "-m", "main3"]);
        let deleted = merge_worktree_pipeline_on(
            merge_tool(),
            repo.to_str().unwrap(),
            "feat/headless-rm",
            Some("main"),
            false,
            Some("merge: headless rm"),
            true,
        )
        .unwrap();
        assert!(deleted.ok && !deleted.worktree_removed);
        assert!(!branch_exists(repo, "feat/headless-rm"));

        // Worktree with mismatched `gitpulse-base` must refuse.
        let wt_parent = tempfile::tempdir().unwrap();
        let wt_bad_base = wt_parent.path().join("wt-bad-base");
        add_worktree(
            repo.to_str().unwrap(),
            wt_bad_base.to_str().unwrap(),
            Some("feat/bad-base"),
            Some("main"),
            false,
        )
        .unwrap();
        crate::test_support::trust_repo(&wt_bad_base);
        write_base_record(&wt_bad_base, "other-branch", &rev(repo, "refs/heads/main")).unwrap();
        let base_err = merge_worktree_pipeline_on(
            merge_tool(),
            repo.to_str().unwrap(),
            "feat/bad-base",
            Some("main"),
            true,
            None,
            true,
        )
        .expect_err("mismatched gitpulse-base must refuse");
        assert!(base_err.message().contains("other-branch"), "{base_err:?}");
        assert!(wt_bad_base.exists());
    }

    #[test]
    fn test_merge_worktree_pipeline_verified_blocks_on_failing_check_and_advances_green_ref_on_pass(
    ) {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-b", "main"]);
        crate::test_support::git_in(repo, &["config", "user.name", "Test User"]);
        crate::test_support::git_in(repo, &["config", "user.email", "user@example.com"]);
        std::fs::write(repo.join("base.txt"), "base\n").unwrap();
        crate::test_support::git_in(repo, &["add", "."]);
        crate::test_support::git_in(repo, &["commit", "-m", "base"]);
        crate::test_support::trust_repo(repo);

        let repo_str = repo.to_str().unwrap();
        let wt_parent = tempfile::tempdir().unwrap();
        let wt_path = wt_parent.path().join("wt-verify");
        add_worktree(
            repo_str,
            wt_path.to_str().unwrap(),
            Some("feat/verified-pipe"),
            Some("main"),
            false,
        )
        .unwrap();
        crate::test_support::trust_repo(&wt_path);
        std::fs::write(wt_path.join("feat.txt"), "work\n").unwrap();
        crate::test_support::git_in(&wt_path, &["add", "feat.txt"]);
        crate::test_support::git_in(&wt_path, &["commit", "-m", "feat work"]);

        let main_before = rev(repo, "refs/heads/main");

        // 1. Failing verifier must block landing and keep worktree/branch intact.
        let mut fail_verify = |_scratch: &Path, candidate: &str| {
            Err(format!("pipeline check failed for {candidate}"))
        };
        let fail_err = merge_worktree_pipeline_verified(
            repo_str,
            "feat/verified-pipe",
            Some("main"),
            true,
            Some("feat: verified"),
            true,
            Some(&mut fail_verify),
            merge_tool(),
            &mut |_| Ok(()),
        )
        .expect_err("failing verifier must abort merge_worktree_pipeline_verified");
        assert!(
            fail_err.message().contains("failed verification"),
            "{}",
            fail_err.message()
        );
        assert_eq!(rev(repo, "refs/heads/main"), main_before);
        assert!(wt_path.exists(), "worktree must remain on failed verify");
        assert!(branch_exists(repo, "feat/verified-pipe"));
        assert!(
            git_text(repo, &["rev-parse", "--verify", "refs/gitpulse/green/main"]).is_err(),
            "green ref must not advance on verification failure"
        );

        // 2. Policy-gated verifyOnMerge without CI manifests must fail closed via default pipeline.
        crate::test_support::git_in(repo, &["config", "waylode.verifyOnMerge", "true"]);
        let policy_err = merge_worktree_pipeline_on(
            merge_tool(),
            repo_str,
            "feat/verified-pipe",
            Some("main"),
            true,
            Some("feat: policy"),
            true,
        )
        .expect_err("waylode.verifyOnMerge must fail closed when no CI manifests exist");
        assert!(
            policy_err.message().contains("failed verification"),
            "{}",
            policy_err.message()
        );
        assert_eq!(rev(repo, "refs/heads/main"), main_before);
        crate::test_support::git_in(repo, &["config", "--unset", "waylode.verifyOnMerge"]);

        // 3. Passing verifier must land and advance refs/gitpulse/green/main.
        let mut pass_verify = |scratch: &Path, candidate: &str| {
            assert!(scratch.join("feat.txt").is_file());
            assert_eq!(
                git_text(scratch, &["rev-parse", "HEAD"]).unwrap().trim(),
                candidate
            );
            Ok(())
        };
        let ok = merge_worktree_pipeline_verified(
            repo_str,
            "feat/verified-pipe",
            Some("main"),
            true,
            Some("feat: verified"),
            true,
            Some(&mut pass_verify),
            merge_tool(),
            &mut |_| Ok(()),
        )
        .expect("passing verifier must land cleanly");
        assert!(ok.ok && ok.worktree_removed);
        let landed_sha = ok.merged_sha.expect("merged_sha");
        assert_eq!(rev(repo, "refs/heads/main"), landed_sha);
        assert_eq!(rev(repo, "refs/gitpulse/green/main"), landed_sha);
    }

    #[test]
    fn test_merge_worktree_pipeline_and_remove_worktree_with_initialized_submodule() {
        let sandbox = tempfile::tempdir().unwrap();
        let sub = sandbox.path().join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        crate::test_support::git_in(&sub, &["init", "-b", "main"]);
        crate::test_support::git_in(&sub, &["config", "user.name", "Test User"]);
        crate::test_support::git_in(&sub, &["config", "user.email", "user@example.com"]);
        std::fs::write(sub.join("lib.txt"), "lib\n").unwrap();
        crate::test_support::git_in(&sub, &["add", "."]);
        crate::test_support::git_in(&sub, &["commit", "-m", "sub init"]);

        let repo = sandbox.path().join("super");
        std::fs::create_dir_all(&repo).unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::git_in(&repo, &["config", "user.name", "Test User"]);
        crate::test_support::git_in(&repo, &["config", "user.email", "user@example.com"]);
        std::fs::write(repo.join("root.txt"), "root\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "."]);
        crate::test_support::git_in(&repo, &["commit", "-m", "root init"]);
        crate::test_support::git_in(
            &repo,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                sub.to_str().unwrap(),
                "libs/sub",
            ],
        );
        crate::test_support::git_in(&repo, &["commit", "-m", "add submodule"]);
        crate::test_support::trust_repo(&repo);

        // Non-forced remove_worktree refuses initialized submodule worktree cleanly.
        let wt_unforced = sandbox.path().join("wt-sub-unforced");
        add_worktree(
            repo.to_str().unwrap(),
            wt_unforced.to_str().unwrap(),
            Some("feat/sub-unforced"),
            Some("main"),
            false,
        )
        .unwrap();
        crate::test_support::trust_repo(&wt_unforced);
        crate::test_support::git_in(
            &wt_unforced,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "update",
                "--init",
            ],
        );
        assert!(
            remove_worktree(repo.to_str().unwrap(), wt_unforced.to_str().unwrap(), false).is_err(),
            "non-forced removal must still refuse initialized submodule worktree"
        );
        // The lane of a merge is not forced away either, though the check before
        // finds nothing to keep it for, and the answer says what kept it.
        let kept = remove_merged_worktree(
            repo.to_str().unwrap(),
            wt_unforced.to_str().unwrap(),
            merge_tool(),
            &|| None,
            &|_| None,
        )
        .unwrap_err();
        assert!(kept.contains("submodules"), "{kept}");
        assert!(wt_unforced.join("libs/sub/lib.txt").exists());
        remove_worktree(repo.to_str().unwrap(), wt_unforced.to_str().unwrap(), true)
            .expect("forced removal must tear down initialized submodule worktree");
        assert!(!wt_unforced.exists());

        // merge_worktree_pipeline with remove_wt = true merges, and keeps a lane whose
        // submodules may hold the only copy of a commit.
        let wt_merge = sandbox.path().join("wt-sub-merge");
        add_worktree(
            repo.to_str().unwrap(),
            wt_merge.to_str().unwrap(),
            Some("feat/sub-merge"),
            Some("main"),
            false,
        )
        .unwrap();
        crate::test_support::trust_repo(&wt_merge);
        crate::test_support::git_in(
            &wt_merge,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "update",
                "--init",
            ],
        );
        std::fs::write(wt_merge.join("feature.txt"), "sub lane work\n").unwrap();
        crate::test_support::git_in(&wt_merge, &["add", "feature.txt"]);
        crate::test_support::git_in(&wt_merge, &["commit", "-m", "sub lane commit"]);

        let merged = merge_worktree_pipeline_on(
            merge_tool(),
            repo.to_str().unwrap(),
            "feat/sub-merge",
            Some("main"),
            true,
            Some("feat: sub lane"),
            true,
        )
        .expect("merge_worktree_pipeline with initialized submodule");
        assert!(merged.ok);
        assert!(!merged.worktree_removed, "{merged:?}");
        let why = merged.worktree_kept_reason.unwrap();
        assert!(why.contains("submodules"), "{why}");
        assert!(wt_merge.join("libs/sub/lib.txt").exists());
        assert!(branch_exists(&repo, "feat/sub-merge"));
        assert_eq!(
            std::fs::read_to_string(repo.join("feature.txt")).unwrap(),
            "sub lane work\n"
        );
    }

    #[test]
    fn test_agent_hold_ignores_expired_legacy_claims_and_fails_closed_on_corrupt_claims() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-b", "main"]);
        crate::test_support::git_in(repo, &["config", "user.name", "Test User"]);
        crate::test_support::git_in(repo, &["config", "user.email", "user@example.com"]);
        std::fs::write(repo.join("base.txt"), "base\n").unwrap();
        crate::test_support::git_in(repo, &["add", "."]);
        crate::test_support::git_in(repo, &["commit", "-m", "base"]);
        crate::test_support::trust_repo(repo);

        let wt_parent = tempfile::tempdir().unwrap();
        let wt = wt_parent.path().join("wt-legacy");
        add_worktree(
            repo.to_str().unwrap(),
            wt.to_str().unwrap(),
            Some("feat/legacy"),
            Some("main"),
            false,
        )
        .unwrap();
        crate::test_support::trust_repo(&wt);

        let repo_str = repo.to_str().unwrap();
        let wt_str = wt.to_str().unwrap();
        let lanes_dir = repo.join(".git/gitpulse/lanes");
        std::fs::create_dir_all(&lanes_dir).unwrap();

        // Expired legacy claim (expires_at_ms = None, updated_at_ms older than 4h TTL):
        // must NOT trigger agent_hold.
        let expired_legacy = serde_json::json!({
            "lanes": [{
                "agent_id": "legacy-zombie",
                "branch": "feat/legacy",
                "worktree_path": wt_str,
                "sparse_cone": [],
                "claimed_files": [],
                "claimed_symbols": [],
                "updated_at_ms": 1_000_u64
            }]
        });
        std::fs::write(
            lanes_dir.join("claims.json"),
            serde_json::to_string_pretty(&expired_legacy).unwrap(),
        )
        .unwrap();
        assert_eq!(
            agent_hold(repo_str, wt_str, Some("feat/legacy"), true),
            None,
            "expired legacy lane claim must not hold worktree"
        );

        // Live lane claim must still hold the worktree.
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let live_claim = serde_json::json!({
            "lanes": [{
                "agent_id": "active-agent",
                "branch": "feat/legacy",
                "worktree_path": wt_str,
                "sparse_cone": [],
                "claimed_files": [],
                "claimed_symbols": [],
                "updated_at_ms": now_ms,
                "expires_at_ms": now_ms + 600_000
            }]
        });
        std::fs::write(
            lanes_dir.join("claims.json"),
            serde_json::to_string_pretty(&live_claim).unwrap(),
        )
        .unwrap();
        let held = agent_hold(repo_str, wt_str, Some("feat/legacy"), true)
            .expect("live lane claim must still hold");
        assert!(held.contains("active-agent"), "{held}");

        // Corrupt claims.json must still fail closed.
        std::fs::write(lanes_dir.join("claims.json"), "{not valid json").unwrap();
        let corrupt = agent_hold(repo_str, wt_str, Some("feat/legacy"), true)
            .expect("corrupt claims.json must fail closed");
        assert!(
            corrupt.contains("could not read the lane claims"),
            "{corrupt}"
        );
    }

    /// A full family memory used to empty itself: the first family past the
    /// cap forgot every other one, so a session with more repositories than the
    /// cap asked Git again for all of them, and a parallel test's insert wiped
    /// a sibling test's warm entry between its cold and warm read. Only the
    /// least recently used family may go, and a hit is a use.
    #[test]
    fn a_full_family_memory_forgets_only_what_has_gone_unused() {
        fn family(root: &Path) -> (Vec<PathBuf>, WorktreeFamily) {
            let anchor = root.join("anchor");
            let members = vec![anchor.clone(), root.join("linked")];
            let family = WorktreeFamily {
                anchor,
                worktree: members[1].clone(),
                members: members.clone(),
            };
            (members, family)
        }
        let root = Path::new("/gp-family-lru-test");
        let (hot_members, hot_family) = family(&root.join("hot"));
        let hot_common = root.join("hot").join(".git");
        remember_family(hot_common.clone(), hot_members.clone(), &hot_family);

        for i in 0..MAX_REMEMBERED_FAMILIES * 3 {
            let (members, fam) = family(&root.join(format!("filler-{i}")));
            remember_family(root.join(format!("filler-{i}")).join(".git"), members, &fam);
            if i % 16 == 0 {
                assert_eq!(
                    remembered_family(&hot_common, &hot_members, &hot_members[0], &hot_members[1]),
                    Some(hot_family.clone()),
                    "the family in use was forgotten after {i} others arrived"
                );
            }
        }
        let (old_members, _) = family(&root.join("filler-0"));
        assert_eq!(
            remembered_family(
                &root.join("filler-0").join(".git"),
                &old_members,
                &old_members[0],
                &old_members[1]
            ),
            None,
            "the cap no longer bounds the memory"
        );
    }

    /// `path.canonicalize()` in the spelling git reports its worktrees in. The
    /// spawn log is keyed by the directory a child ran in, and git lists a
    /// worktree as `C:/...`, never `\\?\C:\...`, so a verbatim key matches
    /// nothing on Windows and a "spawned zero" assertion passes or fails for
    /// the wrong reason. Plain `canonicalize` off Windows.
    fn plain(path: impl AsRef<Path>) -> PathBuf {
        crate::engine::process::canonicalize_plain(path.as_ref()).unwrap()
    }

    /// The fixtures below are written in `--porcelain`'s newline layout for
    /// readability; the parser reads the `-z` layout, whose NUL is that
    /// layout's newline and whose empty field is its blank line.
    fn parse_worktree_porcelain(raw: &str) -> Vec<ParsedWorktree> {
        parse_worktree_porcelain_z(&raw.replace('\n', "\0"))
    }

    /// A worktree path may hold a newline or end in a space. Without `-z` the
    /// first split into two fields and the second was trimmed into a
    /// different directory, so the listing named worktrees that do not exist.
    #[cfg(unix)]
    #[test]
    fn worktree_paths_with_a_newline_or_trailing_space_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("main");
        std::fs::create_dir(&main).unwrap();
        crate::test_support::git_in(&main, &["init", "-q", "-b", "main"]);
        crate::test_support::git_in(&main, &["commit", "-q", "--allow-empty", "-m", "init"]);
        let main = main.canonicalize().unwrap();
        let odd = [dir.path().join("trail "), dir.path().join("new\nline")];
        for (n, path) in odd.iter().enumerate() {
            crate::test_support::git_in(
                &main,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    &format!("b{n}"),
                    path.to_str().unwrap(),
                ],
            );
        }

        let entries = read_worktree_entries(&main).expect("entries");
        let paths: Vec<String> = entries.iter().map(|entry| entry.path.clone()).collect();
        assert_eq!(entries.len(), 3, "{paths:?}");
        for path in &odd {
            let canonical = path.canonicalize().unwrap();
            assert!(
                paths.iter().any(|listed| Path::new(listed) == canonical),
                "{canonical:?} did not round-trip through {paths:?}"
            );
        }
        let listed = list_worktrees(main.to_str().unwrap()).expect("listing");
        assert_eq!(listed.len(), 3);
        assert!(
            crate::engine::git_writer::checked_out_branches(&main)
                .unwrap()
                .contains("b1"),
            "the branch of the newline-path worktree was lost"
        );
    }

    #[cfg(unix)]
    #[test]
    fn in_process_read_worktree_entries_matches_cli_across_all_states_with_zero_spawns() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();

        // 1. Unborn repository (no commits yet).
        let unborn = root.join("unborn");
        std::fs::create_dir(&unborn).unwrap();
        crate::test_support::git_in(&unborn, &["init", "-q", "-b", "main"]);
        let cli_unborn = read_worktree_entries_cli(&unborn).expect("cli unborn");
        let inproc_unborn = read_worktree_entries_in_process(&unborn)
            .expect("inproc unborn")
            .expect("should use in-process path");
        assert_eq!(inproc_unborn, cli_unborn, "unborn parity");

        // 2. Full matrix: main, detached, locked (present), locked (missing),
        // prunable (missing), relative gitdir, trailing space, embedded newline.
        let main = root.join("main");
        std::fs::create_dir(&main).unwrap();
        crate::test_support::git_in(&main, &["init", "-q", "-b", "main"]);
        crate::test_support::git_in(&main, &["commit", "-q", "--allow-empty", "-m", "init"]);

        let detached = root.join("det");
        let locked_ok = root.join("lock-ok");
        let locked_gone = root.join("lock-gone");
        let prunable_gone = root.join("gone");
        let relative = root.join("rel");
        let trailing_space = root.join("trail ");
        let embedded_newline = root.join("new\nline");

        crate::test_support::git_in(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                detached.to_str().unwrap(),
            ],
        );
        crate::test_support::git_in(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "lock-ok",
                locked_ok.to_str().unwrap(),
            ],
        );
        let reason = "  held by\nan agent\u{202e} ";
        let lock_ok = locked_ok.to_str().unwrap();
        crate::test_support::git_in(&main, &["worktree", "lock", "--reason", reason, lock_ok]);
        crate::test_support::git_in(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "lock-gone",
                locked_gone.to_str().unwrap(),
            ],
        );
        crate::test_support::git_in(&main, &["worktree", "lock", locked_gone.to_str().unwrap()]);
        std::fs::remove_dir_all(&locked_gone).unwrap();
        crate::test_support::git_in(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "gone",
                prunable_gone.to_str().unwrap(),
            ],
        );
        std::fs::remove_dir_all(&prunable_gone).unwrap();
        crate::test_support::git_in(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "--relative-paths",
                "-b",
                "rel",
                relative.to_str().unwrap(),
            ],
        );
        crate::test_support::git_in(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "sp",
                trailing_space.to_str().unwrap(),
            ],
        );
        crate::test_support::git_in(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "nl",
                embedded_newline.to_str().unwrap(),
            ],
        );

        let cli_entries = read_worktree_entries_cli(&main).expect("cli entries");
        let inproc_entries = read_worktree_entries_in_process(&main)
            .expect("inproc entries")
            .expect("should use in-process path");
        assert_eq!(inproc_entries, cli_entries, "full matrix parity from main");
        let reasons = |branch: &str| {
            let entry = inproc_entries
                .iter()
                .find(|entry| entry.branch.as_deref() == Some(branch))
                .expect(branch);
            (
                entry.lock_reason.as_deref(),
                entry.prunable_reason.as_deref(),
            )
        };
        assert_eq!(reasons("lock-ok"), (Some("held by an agent"), None));
        assert_eq!(reasons("lock-gone"), (None, None));
        assert_eq!(reasons("gone"), (None, Some(PRUNABLE_GITDIR_GONE)));

        // Also query from a linked worktree.
        let cli_from_linked = read_worktree_entries_cli(&detached).expect("cli linked");
        let inproc_from_linked = read_worktree_entries_in_process(&detached)
            .expect("inproc linked")
            .expect("should use in-process path from linked");
        assert_eq!(
            inproc_from_linked, cli_from_linked,
            "parity from linked worktree"
        );

        // Verify read_worktree_entries spawns zero git subprocesses when in-process succeeds.
        let (via_public, labels) =
            crate::engine::process::spawn_labels_during(|| read_worktree_entries(&main));
        let via_public = via_public.expect("public read");
        assert_eq!(via_public, cli_entries);
        assert!(
            labels.is_empty(),
            "read_worktree_entries should spawn 0 git processes on the in-process path, got {labels:?}"
        );

        // 3. Bare repository + linked worktree, queried from both bare and linked.
        let bare = root.join("bare.git");
        std::fs::create_dir(&bare).unwrap();
        crate::test_support::git_in(&bare, &["init", "-q", "--bare", "-b", "main"]);
        crate::test_support::git_in(&main, &["push", "-q", bare.to_str().unwrap(), "main"]);
        let bare_wt = root.join("bw1");
        crate::test_support::git_in(
            &bare,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "bw1",
                bare_wt.to_str().unwrap(),
            ],
        );

        let cli_bare = read_worktree_entries_cli(&bare).expect("cli bare");
        let inproc_bare = read_worktree_entries_in_process(&bare)
            .expect("inproc bare")
            .expect("should use in-process path for bare");
        assert_eq!(inproc_bare, cli_bare, "bare parity from bare");

        let cli_bare_linked = read_worktree_entries_cli(&bare_wt).expect("cli bare linked");
        let inproc_bare_linked = read_worktree_entries_in_process(&bare_wt)
            .expect("inproc bare linked")
            .expect("should use in-process path for bare linked");
        assert_eq!(
            inproc_bare_linked, cli_bare_linked,
            "bare parity from linked"
        );
    }

    /// The command gate and the writer take the same spelling, and it is one
    /// git accepts: a canonicalized checkout is `\\?\C:\...` on Windows, which
    /// `git worktree add` and `remove` refuse as an argument.
    #[cfg(windows)]
    #[test]
    fn worktree_argv_never_carries_a_verbatim_path() {
        let verbatim = r"\\?\C:\repo\.gitpulse\worktrees\lane";
        let plain = r"C:\repo\.gitpulse\worktrees\lane";
        let mut expected = vec!["git", "worktree", "add"];
        if worktree_relative_paths_supported() {
            expected.push("--relative-paths");
        }
        expected.extend(["-b", "b", plain]);
        assert_eq!(
            add_worktree_argv(verbatim, Some("b"), None, false),
            expected
        );
        assert_eq!(
            remove_worktree_argv(verbatim, true),
            ["git", "worktree", "remove", "--force", plain]
        );
    }

    /// A target that is already in canonical form still creates and removes a
    /// worktree: the case every managed attempt is in, since its checkout came
    /// from `validate_repo`.
    #[test]
    fn a_canonicalized_target_creates_and_removes_a_worktree() {
        let main = tempfile::TempDir::new().unwrap();
        git_in(main.path(), &["init", "-b", "main"]);
        git_in(
            main.path(),
            &["commit", "--allow-empty", "-q", "-m", "init"],
        );
        crate::test_support::trust_repo(main.path());
        let holder = tempfile::TempDir::new().unwrap();
        let target = holder.path().canonicalize().unwrap().join("lane");
        let target_text = target.to_str().unwrap();
        let repo = main.path().to_str().unwrap();
        add_worktree(repo, target_text, Some("lane"), None, false).expect("add");
        assert!(target.join(".git").exists(), "{target:?} was not created");
        remove_worktree(repo, target_text, false).expect("remove");
        assert!(!target.exists(), "{target:?} was not removed");
    }

    #[test]
    fn test_parse_porcelain_full_blocks() {
        let raw = "\
worktree /repos/main
HEAD abc123
branch refs/heads/main

worktree /repos/task-a
HEAD def456
detached

";
        let parsed = parse_worktree_porcelain(raw);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].path, "/repos/main");
        assert_eq!(parsed[0].head, "abc123");
        assert_eq!(parsed[0].branch.as_deref(), Some("main"));
        assert!(!parsed[0].is_detached);
        assert_eq!(parsed[1].path, "/repos/task-a");
        assert!(parsed[1].is_detached);
        assert!(parsed[1].branch.is_none());
    }

    #[test]
    fn test_parse_porcelain_bare_locked_prunable_and_unknown_fields() {
        let raw = "\
worktree /srv/bare.git
bare

worktree /repos/locked-one
HEAD abc
branch refs/heads/wip
locked reason why
prunable
some-future-field whatever

";
        let parsed = parse_worktree_porcelain(raw);
        assert_eq!(parsed.len(), 2);
        assert!(parsed[0].is_bare);
        assert!(!parsed[0].is_detached);
        assert!(parsed[1].is_locked);
        assert_eq!(parsed[1].lock_reason.as_deref(), Some("reason why"));
        assert!(parsed[1].is_prunable);
        assert_eq!(parsed[1].prunable_reason, None, "git gave none");
        assert_eq!(parsed[1].branch.as_deref(), Some("wip"));
    }

    #[test]
    fn test_parse_porcelain_empty_input_yields_nothing() {
        assert!(parse_worktree_porcelain("").is_empty());
        assert!(parse_worktree_porcelain("\n\n").is_empty());
    }

    #[test]
    fn test_count_status_entries_counts_renames_once() {
        // M + R (two NUL fields) + untracked
        let mut bytes: Vec<u8> = Vec::new();
        bytes.extend_from_slice(b"M  src/a.rs\0");
        bytes.extend_from_slice(b"R  new-name.rs\0old-name.rs\0");
        bytes.extend_from_slice(b"?? notes.txt\0");
        assert_eq!(count_status_entries(&bytes), 3);
    }

    #[test]
    fn test_count_status_entries_empty_and_truncated() {
        assert_eq!(count_status_entries(b""), 0);
        assert_eq!(count_status_entries(b"M"), 0);
        // A record with a structurally valid but empty path still counts:
        // git never emits one, so the parser stays simple rather than
        // second-guessing its own input.
        assert_eq!(count_status_entries(b"M  \0"), 1);
    }

    #[test]
    fn test_parse_porcelain_bare_without_payload() {
        let parsed = parse_worktree_porcelain("worktree /srv/bare.git\nbare\n");
        assert_eq!(parsed.len(), 1);
        assert!(parsed[0].is_bare);
    }

    #[test]
    fn test_validate_target_path_rejects_flags_and_relative() {
        // Absolute in the platform's own spelling. `/tmp/wt` is absolute on
        // Unix and merely rooted on Windows, where a worktree path with no
        // drive is genuinely ambiguous and the refusal is correct.
        let absolute = if cfg!(windows) {
            "C:\\tmp\\wt"
        } else {
            "/tmp/wt"
        };
        assert!(validate_target_path(absolute).is_ok());
        assert!(validate_target_path("--force").is_err());
        assert!(validate_target_path("relative/path").is_err());
        for (path, ok) in [
            ("a/../b", false),
            ("a/./b", false),
            ("a/..", false),
            ("a/.", false),
            ("v1..v2", true),
            (".hidden/b", true),
        ] {
            let path = std::env::temp_dir().join("x").display().to_string()
                + std::path::MAIN_SEPARATOR_STR
                + path;
            assert_eq!(validate_target_path(&path).is_ok(), ok, "{path}");
        }
        assert!(validate_target_path("").is_err());
    }

    #[test]
    fn test_add_worktree_argv_matches_writer_shape() {
        let with_rel = |tail: &[&'static str]| -> Vec<&'static str> {
            let mut v = vec!["git", "worktree", "add"];
            if worktree_relative_paths_supported() {
                v.push("--relative-paths");
            }
            v.extend_from_slice(tail);
            v
        };
        let argv = add_worktree_argv("/tmp/wt", Some("agent/task"), Some("main"), false);
        assert_eq!(argv, with_rel(&["-b", "agent/task", "/tmp/wt", "main"]));
        let detached = add_worktree_argv("/tmp/wt2", None, None, true);
        assert_eq!(detached, with_rel(&["--detach", "/tmp/wt2"]));
        let plain = add_worktree_argv("/tmp/wt3", None, None, false);
        assert_eq!(plain, with_rel(&["/tmp/wt3"]));
    }

    #[test]
    fn test_display_name_handles_root_paths() {
        assert_eq!(display_name("/repos/main"), "main");
        assert_eq!(display_name("/"), "/");
    }

    #[cfg(test)]
    use crate::test_support::git_in;

    #[test]
    fn test_list_add_remove_roundtrip() {
        let main = tempfile::TempDir::new().unwrap();
        git_in(main.path(), &["init", "-b", "main"]);
        std::fs::write(main.path().join("seed.txt"), "seed").unwrap();
        git_in(main.path(), &["add", "."]);
        git_in(main.path(), &["commit", "-m", "init"]);

        let listed = list_worktrees(main.path().to_str().unwrap()).expect("list main only");
        assert_eq!(listed.len(), 1);
        assert!(listed[0].is_main);
        assert_eq!(listed[0].dirty_files, Some(0));

        let parent = tempfile::TempDir::new().unwrap();
        let wt_path = parent.path().join("agent-task");
        let created = add_worktree(
            main.path().to_str().unwrap(),
            wt_path.to_str().unwrap(),
            Some("agent/task"),
            Some("main"),
            false,
        )
        .expect("add worktree");
        assert_eq!(created, wt_path.to_str().unwrap());
        crate::test_support::trust_repo(&wt_path);

        let listed = list_worktrees(main.path().to_str().unwrap()).expect("list two");
        assert_eq!(listed.len(), 2);
        assert!(!listed[1].is_main);
        assert_eq!(listed[1].branch.as_deref(), Some("agent/task"));
        assert_eq!(listed[1].dirty_files, Some(0));

        remove_worktree(main.path().to_str().unwrap(), created.as_str(), false)
            .expect("remove worktree");
        let listed = list_worktrees(main.path().to_str().unwrap()).expect("list back to one");
        assert_eq!(listed.len(), 1);
    }

    /// Whoever can lock a worktree writes the reason, so what is shown of it is
    /// short, and a file that is not one is not read.
    #[test]
    fn a_lock_reason_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let locked = dir.path().join("locked");
        std::fs::write(&locked, "x".repeat(100_000)).unwrap();
        let shown = read_lock_reason(&locked).expect("a reason");
        assert!(shown.chars().count() < 300, "{}", shown.len());
        std::fs::write(&locked, "\n").unwrap();
        assert_eq!(read_lock_reason(&locked), None, "locked without a reason");
        assert_eq!(read_lock_reason(dir.path()), None, "not a file");
    }

    /// Git says "already used by worktree at", which named neither the main
    /// checkout nor what to do about a folder that is gone.
    #[test]
    fn an_existing_branch_is_checked_out_unless_another_worktree_has_it() {
        let main = crate::test_support::git_repo();
        let repo = main.path().to_str().unwrap();
        git_in(main.path(), &["commit", "--allow-empty", "-m", "init"]);
        git_in(main.path(), &["branch", "feature"]);
        let current = read_worktree_entries(main.path()).unwrap()[0]
            .branch
            .clone()
            .expect("a branch is checked out");
        let holder = tempfile::TempDir::new().unwrap();
        let (first, second) = (holder.path().join("one"), holder.path().join("two"));
        let refusal = |branch: &str| {
            let target = second.to_str().unwrap();
            let plain_add = add_worktree(repo, target, None, Some(branch), false)
                .expect_err("in use")
                .into_message();
            let sparse_add = add_worktree_configured(
                repo,
                target,
                None,
                Some(branch),
                false,
                false,
                false,
                DevmapMode::None,
                Some(&["src".to_string()]),
                &mut |_| Ok(()),
            )
            .expect_err("in use")
            .into_message();
            assert_eq!(plain_add, sparse_add);
            assert!(!second.exists());
            plain_add
        };

        add_worktree(repo, first.to_str().unwrap(), None, Some("feature"), false).expect("add");
        let listed = read_worktree_entries(main.path()).unwrap();
        assert_eq!(listed[1].branch.as_deref(), Some("feature"));

        let said = refusal(&current);
        assert!(
            said.contains("already checked out in the main checkout"),
            "{said}"
        );
        let said = refusal("feature");
        assert!(
            said.contains("already checked out in the worktree at")
                && said.contains(&listed[1].path),
            "{said}"
        );
        std::fs::remove_dir_all(&first).unwrap();
        let said = refusal("feature");
        assert!(said.contains("Prune stale worktrees"), "{said}");
    }

    #[test]
    fn test_lock_unlock_and_prune_roundtrip() {
        let main = tempfile::TempDir::new().unwrap();
        git_in(main.path(), &["init", "-b", "main"]);
        std::fs::write(main.path().join("seed.txt"), "seed").unwrap();
        git_in(main.path(), &["add", "."]);
        git_in(main.path(), &["commit", "-m", "init"]);

        let parent = tempfile::TempDir::new().unwrap();
        let wt_path = parent.path().join("locked-task");
        let created = add_worktree(
            main.path().to_str().unwrap(),
            wt_path.to_str().unwrap(),
            Some("agent/locked"),
            Some("main"),
            false,
        )
        .expect("add worktree");

        lock_worktree(
            main.path().to_str().unwrap(),
            created.as_str(),
            Some("agent hold"),
        )
        .expect("lock");
        let listed = list_worktrees(main.path().to_str().unwrap()).expect("list locked");
        let created_canon = Path::new(&created)
            .canonicalize()
            .unwrap_or_else(|_| PathBuf::from(&created));
        assert!(
            listed.iter().any(|w| {
                let listed_canon = Path::new(&w.path)
                    .canonicalize()
                    .unwrap_or_else(|_| PathBuf::from(&w.path));
                listed_canon == created_canon
                    && w.is_locked
                    && w.lock_reason.as_deref() == Some("agent hold")
            }),
            "locked worktree missing: created={created}, listed={listed:?}"
        );

        unlock_worktree(main.path().to_str().unwrap(), created.as_str()).expect("unlock");
        let listed = list_worktrees(main.path().to_str().unwrap()).expect("list unlocked");
        assert!(
            listed.iter().any(|w| {
                let listed_canon = Path::new(&w.path)
                    .canonicalize()
                    .unwrap_or_else(|_| PathBuf::from(&w.path));
                listed_canon == created_canon && !w.is_locked
            }),
            "unlocked worktree missing: created={created}, listed={listed:?}"
        );

        // Delete the worktree directory out of band; prune must drop the stale
        // administrative entry.
        std::fs::remove_dir_all(&wt_path).unwrap();
        prune_worktree(main.path().to_str().unwrap()).expect("prune");
        let listed = list_worktrees(main.path().to_str().unwrap()).expect("list after prune");
        assert_eq!(listed.len(), 1);
        assert!(listed[0].is_main);
    }

    #[test]
    fn test_lock_unlock_prune_argv_matches_writer_shape() {
        assert_eq!(
            lock_worktree_argv("/tmp/wt", Some("hold")),
            vec!["git", "worktree", "lock", "--reason", "hold", "/tmp/wt"]
        );
        assert_eq!(
            unlock_worktree_argv("/tmp/wt"),
            vec!["git", "worktree", "unlock", "/tmp/wt"]
        );
        assert_eq!(
            prune_worktree_argv(),
            vec!["git", "worktree", "prune", "--expire", "now"]
        );
    }

    #[test]
    fn test_list_worktrees_rejects_non_repo() {
        let dir = tempfile::TempDir::new().unwrap();
        assert!(list_worktrees(dir.path().to_str().unwrap()).is_err());
    }

    use crate::test_support::repo_with_worktrees;

    /// `diff` children a listing started in `dir`.
    fn diff_spawns_in(dir: &Path) -> usize {
        crate::engine::process::spawn_log::spawns_in(dir)
            .iter()
            .filter(|argv| argv.iter().any(|arg| arg == "diff"))
            .count()
    }

    /// A full scan of a worktree whose `git status` came back empty does not
    /// start a second child to be told the diff against HEAD is empty, and a
    /// worktree with changes is still measured.
    #[test]
    fn a_full_scan_diffs_only_the_worktrees_status_found_changed() {
        let (main, _parent, linked) = repo_with_worktrees(2);
        std::fs::write(linked[1].join("seed.txt"), "seed\nand\nmore\n").unwrap();
        let listed = list_worktrees(main.path().to_str().unwrap()).expect("list");
        let of = |dir: &Path| {
            listed
                .iter()
                .find(|w| Path::new(&w.path) == dir)
                .expect("listed")
                .clone()
        };
        let clean = of(&linked[0]);
        assert_eq!(clean.dirty_files, Some(0));
        assert_eq!(clean.diff_stat, Some(WorktreeDiffStat::default()));
        assert_eq!(clean.scan_note, None);
        assert_eq!(diff_spawns_in(&linked[0]), 0, "a clean worktree was diffed");

        let changed = of(&linked[1]);
        assert_eq!(changed.dirty_files, Some(1));
        assert_eq!(
            diff_spawns_in(&linked[1]),
            0,
            "a changed worktree is diffed in-process via gix without spawning git diff"
        );
        let stat = changed.diff_stat.expect("measured");
        assert_eq!((stat.files_changed, stat.insertions), (1, 3), "{stat:?}");
    }

    /// The skipped diff is only ever the empty one: whenever status reports
    /// nothing, the listing's answer equals an unconditional `git diff HEAD`,
    /// across the states that change one without the other's knowledge.
    #[test]
    fn a_clean_status_and_a_measured_diff_always_agree() {
        let (main, _parent, linked) = repo_with_worktrees(1);
        let dir = linked[0].clone();
        type Step = (&'static str, Box<dyn Fn()>);
        let steps: Vec<Step> = vec![
            ("untouched", Box::new(|| {})),
            ("mtime moved, content not", {
                let dir = dir.clone();
                Box::new(move || {
                    let file = std::fs::File::options()
                        .write(true)
                        .open(dir.join("seed.txt"))
                        .unwrap();
                    file.set_modified(std::time::SystemTime::now() - Duration::from_secs(120))
                        .unwrap();
                })
            }),
            ("only an untracked file", {
                let dir = dir.clone();
                Box::new(move || std::fs::write(dir.join("loose.txt"), "x").unwrap())
            }),
            ("a staged change", {
                let dir = dir.clone();
                Box::new(move || {
                    std::fs::remove_file(dir.join("loose.txt")).unwrap();
                    std::fs::write(dir.join("seed.txt"), "staged").unwrap();
                    git_in(&dir, &["add", "seed.txt"]);
                })
            }),
            ("that change committed", {
                let dir = dir.clone();
                Box::new(move || git_in(&dir, &["commit", "-q", "-m", "next"]))
            }),
            ("reset back past it", {
                let dir = dir.clone();
                Box::new(move || git_in(&dir, &["reset", "-q", "--hard", "HEAD~1"]))
            }),
        ];
        let mut clean_states = 0;
        for (label, step) in steps {
            step();
            let listed = list_worktrees(main.path().to_str().unwrap()).expect("list");
            let wt = listed
                .iter()
                .find(|w| Path::new(&w.path) == dir)
                .expect("listed");
            assert_eq!(wt.scan_note, None, "{label}");
            if wt.dirty_files == Some(0) {
                clean_states += 1;
            }
            assert_eq!(wt.diff_stat, measure_diff_stat(&dir), "{label}");
        }
        assert!(clean_states >= 3, "the fixture never reached a clean state");
    }

    /// An unborn HEAD has nothing to diff against, so a clean status there
    /// is not taken as an empty diff; it is measured, as before.
    #[test]
    fn an_unborn_head_is_never_assumed_clean() {
        let (main, _parent, _linked) = repo_with_worktrees(0);
        let repo = plain(main.path());
        let entry = ParsedWorktree {
            path: repo.to_str().unwrap().to_string(),
            head: "0".repeat(40),
            branch: Some("main".into()),
            ..ParsedWorktree::default()
        };
        let before = diff_spawns_in(&repo);
        let scan = scan_worktree(
            &repo,
            &entry,
            ScanDepth::Full,
            &Base::none(),
            None,
            &ScanPass::now(),
        );
        assert_eq!(scan.dirty, Some(0));
        assert_eq!(scan.diff_stat, Some(WorktreeDiffStat::default()));
        assert_eq!(
            diff_spawns_in(&repo),
            before,
            "diff stat is measured in-process without spawning git diff"
        );
    }

    /// Every absent count says why, and a scanned one says nothing.
    #[test]
    fn every_unmeasured_worktree_names_its_reason() {
        let (main, _parent, linked) = repo_with_worktrees(3);
        // One directory gone, one whose `.git` link points nowhere.
        std::fs::remove_dir_all(&linked[1]).unwrap();
        std::fs::write(linked[2].join(".git"), "gitdir: /nonexistent/worktree\n").unwrap();
        let listed = list_worktrees(main.path().to_str().unwrap()).expect("list");
        assert_eq!(listed.len(), 4);
        let named = |name: &str| listed.iter().find(|w| w.name == name).expect(name);
        assert_eq!(listed[0].dirty_files, Some(0));
        assert_eq!(listed[0].scan_note, None, "a full scan carries no note");
        assert_eq!(named("wt-00").dirty_files, Some(0));
        assert_eq!(named("wt-00").scan_note, None);
        assert_eq!(named("wt-01").dirty_files, None);
        assert_eq!(
            named("wt-01").scan_note.as_deref(),
            Some("the worktree directory is missing")
        );
        assert_eq!(named("wt-02").dirty_files, None);
        let note = named("wt-02").scan_note.as_deref().unwrap_or_default();
        assert!(note.starts_with("status could not be read: "), "{note}");
        // On the wire an absent note is absent, so older readers see no change.
        let wire = serde_json::to_value(&listed[0]).unwrap();
        assert!(wire.get("scan_note").is_none(), "{wire}");
    }

    /// A status that answered with a diff stat that did not: the count is
    /// kept, and the note says what is missing instead of the stat silently
    /// reading as absent.
    #[test]
    fn a_partly_refused_scan_keeps_what_it_measured_and_names_the_rest() {
        let (main, _parent, _linked) = repo_with_worktrees(0);
        let entry = ParsedWorktree {
            path: main.path().to_str().unwrap().to_string(),
            branch: Some("main".into()),
            ..ParsedWorktree::default()
        };
        let repo = plain(main.path());
        let scan = crate::engine::process::with_forced_spawn_failure_of("diff", || {
            scan_worktree(
                &repo,
                &entry,
                ScanDepth::Full,
                &Base::none(),
                None,
                &ScanPass::now(),
            )
        });
        assert_eq!(scan.dirty, Some(0));
        assert_eq!(scan.diff_stat, None);
        let note = scan.note.unwrap_or_default();
        assert!(
            note.starts_with("some measurements were not taken: "),
            "{note}"
        );
        assert!(note.contains("forced by test"), "{note}");
        let whole = scan_worktree(
            &repo,
            &entry,
            ScanDepth::Full,
            &Base::none(),
            None,
            &ScanPass::now(),
        );
        assert_eq!(whole.note, None);
        assert!(whole.diff_stat.is_some());
    }

    #[test]
    fn a_worktree_past_the_scan_limit_says_so() {
        let (main, _parent, _linked) = repo_with_worktrees(MAX_DIRTY_SCANS);
        let listed = list_worktrees(main.path().to_str().unwrap()).expect("list");
        assert_eq!(listed.len(), MAX_DIRTY_SCANS + 1);
        let measured = listed.iter().filter(|w| w.dirty_files.is_some()).count();
        assert_eq!(measured, MAX_DIRTY_SCANS);
        let last = listed.last().unwrap();
        assert_eq!(last.dirty_files, None);
        assert_eq!(
            last.scan_note.as_deref(),
            Some(format!("not scanned: past the {MAX_DIRTY_SCANS}-worktree scan limit").as_str())
        );
    }

    #[test]
    fn hundred_worktrees_are_not_skipped_by_dirty_scan_cap() {
        const { assert!(MAX_DIRTY_SCANS >= 100) };
        let main = crate::test_support::git_repo();
        let root = main.path().canonicalize().unwrap();
        let root_str = root.to_string_lossy().into_owned();
        let mut list: Vec<WorktreeInfo> = (0..100)
            .map(|i| WorktreeInfo {
                path: root_str.clone(),
                name: format!("wt-{i:03}"),
                head: String::new(),
                branch: Some(format!("feat/lane-{i:03}")),
                is_bare: false,
                is_detached: false,
                is_main: i == 0,
                is_locked: false,
                lock_reason: None,
                is_prunable: false,
                prunable_reason: None,
                dirty_files: None,
                diff_stat: None,
                main_divergence: None,
                active_routes: Vec::new(),
                scan_note: None,
                status_read: StatusRead::NotRead,
            })
            .collect();
        let deadline = ScanDeadline::after(Instant::now(), Duration::from_secs(30));
        let cut = read_dirty(&mut list, &deadline);
        assert_eq!(cut, 0);
        let skipped = list
            .iter()
            .filter(|w| {
                w.scan_note
                    .as_deref()
                    .is_some_and(|n| n.contains("scan limit"))
            })
            .count();
        assert_eq!(skipped, 0, "all 100 worktrees must fit within 128 cap");
        assert_eq!(list.iter().filter(|w| w.dirty_files.is_some()).count(), 100);
    }

    /// The scans run in the class the listing was asked for. Under rayon they
    /// ran on pool threads, which start `Reactive`, so a listing asked for as
    /// background work competed as refresh traffic.
    #[test]
    fn worktree_scans_keep_the_callers_admission_class() {
        use crate::engine::process::{spawn_log, with_admission, Admission};
        let (main, _parent, linked) = repo_with_worktrees(6);
        // Changed, so each scan starts both its children (status and diff):
        // a clean worktree's diff is not asked for.
        for dir in &linked {
            std::fs::write(dir.join("seed.txt"), "changed").unwrap();
        }
        let listed = with_admission(Admission::Background, || {
            list_worktrees(main.path().to_str().unwrap()).expect("list")
        });
        // The directories exactly as the listing spelled them, which is what
        // each scan's children ran in, plus their canonical form.
        let mut dirs: Vec<PathBuf> = listed
            .iter()
            .skip(1)
            .map(|w| PathBuf::from(&w.path))
            .collect();
        dirs.extend(linked.iter().cloned());
        dirs.sort();
        dirs.dedup();
        let mut checked = 0;
        let mut status_subprocesses = 0;
        for dir in &dirs {
            for (argv, class) in spawn_log::classed_spawns_in(dir) {
                assert_eq!(
                    class,
                    Admission::Background,
                    "{argv:?} in {}",
                    dir.display()
                );
                if argv.iter().any(|arg| arg == "status") {
                    status_subprocesses += 1;
                }
                checked += 1;
            }
        }
        assert_eq!(
            status_subprocesses, 0,
            "happy path must use in-process gix status instead of spawning git status"
        );
        let mut gix_reads = 0;
        for dir in &linked {
            let reads = status_reads::in_dir(dir);
            for (backend, class) in &reads {
                assert_eq!(
                    *class,
                    Admission::Background,
                    "status read in {} left background class",
                    dir.display()
                );
                assert_eq!(*backend, status_reads::StatusBackend::Gix);
                gix_reads += 1;
            }
        }
        assert!(
            gix_reads >= linked.len(),
            "only {gix_reads} in-process status reads recorded"
        );
        assert_eq!(
            checked, 0,
            "happy path must use in-process gix shortstat instead of spawning git diff"
        );
    }

    #[test]
    fn agent_kind_matches_the_layout_agents_actually_create() {
        assert_eq!(
            agent_kind("/repo/.claude/worktrees/add-parser-8540d4").as_deref(),
            Some("claude")
        );
        assert_eq!(
            agent_kind("/repo/.cursor/worktrees/fix-auth").as_deref(),
            Some("cursor")
        );
        assert_eq!(
            agent_kind("/repo/.codex/worktrees/session-1").as_deref(),
            Some("codex")
        );
        assert_eq!(
            agent_kind("C:\\Users\\me\\app\\.claude\\worktrees\\slug").as_deref(),
            Some("claude")
        );
    }

    #[test]
    fn agent_kind_never_labels_git_metadata_or_a_branch_name() {
        // `.git/worktrees/` is the same shape and is the one false positive
        // that would put an "agent" chip on every linked worktree git creates.
        assert_eq!(agent_kind("/repo/.git/worktrees/feature"), None);
        assert_eq!(agent_kind("C:\\repo\\.git\\worktrees\\feature"), None);
        assert_eq!(agent_kind("/repo"), None);
        assert_eq!(agent_kind("/repo/worktrees/feature"), None);
        assert_eq!(agent_kind("/repo/wt/claude/my-own-branch"), None);
        assert_eq!(agent_kind("/home/claude/projects/app"), None);
        assert_eq!(agent_kind(""), None);
    }

    #[test]
    fn agent_session_slug_keeps_the_whole_segment() {
        assert_eq!(
            agent_session_slug("/repo/.claude/worktrees/agentic-git-repo-8540d4").as_deref(),
            Some("agentic-git-repo-8540d4")
        );
        assert_eq!(
            agent_session_slug("/repo/.claude/worktrees/slug/src/lib/x.ts").as_deref(),
            Some("slug")
        );
        assert_eq!(
            agent_session_slug("C:\\app\\.claude\\worktrees\\slug\\src").as_deref(),
            Some("slug")
        );
        assert_eq!(agent_session_slug("/repo"), None);
        assert_eq!(agent_session_slug("/repo/.git/worktrees/feature"), None);
        assert_eq!(agent_session_slug("/repo/.claude/worktrees/"), None);
    }

    #[test]
    fn agent_session_slug_is_read_from_the_match_that_named_the_kind() {
        // An ancestor directory called `worktrees` is an ordinary thing for a
        // person to have, and deriving the slug by searching the whole path
        // for `/worktrees/` found that one first: every session under such a
        // parent came back with the same slug, which is exactly the merging
        // the slug exists to prevent.
        assert_eq!(
            agent_session_slug("/Users/me/worktrees/myrepo/.claude/worktrees/session-abc")
                .as_deref(),
            Some("session-abc")
        );
        assert_eq!(
            agent_session_slug("/work/worktrees/.claude/worktrees/a").as_deref(),
            Some("a")
        );
        // A `worktrees` directory BELOW the session must not redirect it either.
        assert_eq!(
            agent_session_slug("/repo/.claude/worktrees/slug/worktrees/other").as_deref(),
            Some("slug")
        );
    }

    #[test]
    fn agent_kind_rejects_git_in_any_case_and_dotted_traversal() {
        // `.GIT` and `.git` are the same directory on the case-insensitive
        // volumes macOS and Windows ship by default. The container spelling
        // (no trailing separator) escaped the old guard and was reported as
        // an agent of kind `GIT`.
        assert_eq!(agent_kind("/repo/.GIT/worktrees"), None);
        assert_eq!(agent_kind("/repo/.GIT/worktrees/feature"), None);
        assert_eq!(agent_kind("/repo/.Git/worktrees/feature"), None);
        assert_eq!(agent_kind("/repo/.gIt/worktrees/x"), None);
        // `.` and `..` are traversal, not directory names. Stripping the
        // leading dot from `..` left `.`, which was accepted as an agent.
        assert_eq!(agent_kind("/repo/../worktrees/x"), None);
        assert_eq!(agent_kind("/repo/..foo/worktrees/x"), None);
        assert_eq!(agent_kind("/repo/.../worktrees/x"), None);
        assert_eq!(agent_kind("/repo/./worktrees/x"), None);
    }

    /// Deterministic LCG: a fuzz run nobody can reproduce is not evidence.
    fn lcg(seed: u32) -> impl FnMut() -> u32 {
        let mut state = seed;
        move || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            state
        }
    }

    /// Segments chosen to collide with every branch of the rule.
    const FUZZ_ALPHABET: [&str; 15] = [
        "a",
        "z",
        ".",
        "..",
        ".git",
        ".GIT",
        ".claude",
        "worktrees",
        "Worktrees",
        "",
        " ",
        "-",
        "é",
        "0",
        "..foo",
    ];

    fn fuzz_path(next: &mut impl FnMut() -> u32) -> String {
        let depth = 1 + (next() % 12) as usize;
        let separator = if next().is_multiple_of(2) { '/' } else { '\\' };
        let mut parts: Vec<&str> = Vec::with_capacity(depth);
        for _ in 0..depth {
            parts.push(FUZZ_ALPHABET[(next() as usize) % FUZZ_ALPHABET.len()]);
        }
        let mut path = String::new();
        if next().is_multiple_of(2) {
            path.push(separator);
        }
        path.push_str(&parts.join(&separator.to_string()));
        path
    }

    fn swap_separators(path: &str) -> String {
        if path.contains('\\') {
            path.replace('\\', "/")
        } else {
            path.replace('/', "\\")
        }
    }

    #[test]
    fn agent_layout_holds_its_invariants_under_fuzzing() {
        // The corpus pins the cases we decided about. This attacks the space
        // nobody decided about, and asserts what has to be true of any answer
        // at all: a wrong label here puts an agent chip on a person's own
        // checkout, and a panic takes the whole snapshot with it.
        let mut next = lcg(0x5eed);
        let mut matched = 0usize;
        let mut rejected = 0usize;
        for _ in 0..20_000 {
            let path = fuzz_path(&mut next);
            let layout = agent_layout(&path);
            // The accessors are views of one scan; if they can disagree, a
            // snapshot and the row rendered from it describe different worlds.
            assert_eq!(
                agent_kind(&path),
                layout.as_ref().map(|l| l.kind.clone()),
                "{path:?}"
            );
            assert_eq!(
                agent_session_slug(&path),
                layout
                    .as_ref()
                    .map(|l| l.slug.clone())
                    .filter(|s| !s.is_empty()),
                "{path:?}"
            );
            // Windows and POSIX spellings of one path are one path.
            assert_eq!(agent_layout(&swap_separators(&path)), layout, "{path:?}");
            // Redundant separators are not information.
            let padded = path.replace('/', "///").replace('\\', "\\\\\\");
            assert_eq!(agent_layout(&padded), layout, "{path:?}");

            match layout {
                None => rejected += 1,
                Some(found) => {
                    matched += 1;
                    assert!(!found.kind.is_empty(), "{path:?}");
                    assert!(!found.kind.starts_with('.'), "{path:?}");
                    assert!(!found.kind.eq_ignore_ascii_case("git"), "{path:?}");
                    if found.slug.is_empty() {
                        // The path stopped at the container. Appending to it
                        // NAMES a session, so suffix-independence does not
                        // apply — it only holds once a session exists. The
                        // fuzzer found this by handing over
                        // `-\worktrees\.GIT\.claude\worktrees`, where the
                        // suffix supplies the slug rather than hiding it.
                        assert_eq!(
                            agent_layout(&format!("{path}/named")).map(|l| l.slug),
                            Some("named".to_string()),
                            "{path:?} must take its session name from the suffix"
                        );
                    } else {
                        // A slug is a segment of the path it came from, never
                        // a fragment and never a name borrowed from elsewhere.
                        assert!(
                            path.split(['/', '\\']).any(|s| s == found.slug),
                            "{path:?} produced a slug that is not one of its segments: {:?}",
                            found.slug
                        );
                        // Anything below a session still reports that session.
                        for suffix in ["/src/lib.rs", "/worktrees/other", "/.git/worktrees/z"] {
                            assert_eq!(
                                agent_layout(&format!("{path}{suffix}")),
                                Some(found.clone()),
                                "{path:?} changed its mind because of {suffix:?}"
                            );
                        }
                    }
                }
            }
        }
        // A generator that stopped producing matches would satisfy every
        // assertion above while checking nothing — a check that did not run,
        // reporting the same green as one that did.
        assert!(matched > 100, "the fuzz corpus produced {matched} layouts");
        assert!(rejected > 100, "the fuzz corpus rejected only {rejected}");
    }

    #[test]
    fn agent_layout_stays_linear_on_hostile_input() {
        // A tripwire, not a benchmark. The budget is loose on purpose: a
        // machine under load must not fail this for being slow, but anything
        // that reintroduces quadratic normalisation blows past it by orders
        // of magnitude long before a user's Work view would.
        let hostile = [
            format!("/{}worktrees/slug", ".claude/".repeat(20_000)),
            format!("/{}.claude/worktrees/slug", "a/".repeat(50_000)),
            format!("/repo/{}/worktrees/x", ".".repeat(100_000)),
            format!("/repo/.claude/worktrees/{}", "x".repeat(200_000)),
            format!("/{}.claude/worktrees/s", "/".repeat(200_000)),
        ];
        // Thread CPU time, not wall time: this took 31 s of wall clock against
        // a scaled 5 s budget at load 30-60 (1.15 s alone) while the thread
        // did the same work. The wall clock measures the machine's load; the
        // thread's CPU time measures the normalisation.
        // The work runs with or without a clock, so a panic on hostile input
        // is still seen; only the CPU bound is skipped.
        let started = crate::sysload::try_thread_cpu();
        for _ in 0..20 {
            for path in &hostile {
                let _ = agent_layout(path);
            }
        }
        crate::sysload::if_clock(
            "agent_layout_stays_linear_on_hostile_input",
            started.map(crate::sysload::cpu_since),
            |elapsed| {
                assert!(
                    elapsed
                        < crate::test_support::coverage_relaxed(std::time::Duration::from_secs(5)),
                    "hostile paths took {elapsed:?} of CPU"
                );
            },
        );
    }

    #[test]
    fn agent_layout_skips_its_cpu_bound_where_there_is_no_thread_cpu_clock() {
        crate::sysload::no_clock::assert_skips(
            "agent_layout_stays_linear_on_hostile_input",
            agent_layout_stays_linear_on_hostile_input,
        );
    }

    #[derive(Deserialize)]
    struct LayoutCorpus {
        cases: Vec<LayoutCase>,
    }

    #[derive(Deserialize)]
    struct LayoutCase {
        path: String,
        kind: String,
        slug: String,
        why: String,
        /// Absent means false: only a GitPulse task worktree sets it.
        #[serde(default)]
        gitpulse_lane: bool,
    }

    #[test]
    fn agent_layout_matches_the_shared_corpus() {
        // The frontend carries a second implementation of this same rule, for
        // labelling paths the Work view already holds without another IPC
        // round trip. `src/lib/work/agentWorktree.cases.json` is the one
        // corpus both are held to; the TypeScript half runs in
        // `src/lib/work/agentWorktree.contract.test.ts`. Changing either
        // implementation on its own turns one of the two red, which is the
        // whole point of keeping the corpus outside both.
        let raw = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../src/lib/work/agentWorktree.cases.json"
        ))
        .expect("reading src/lib/work/agentWorktree.cases.json");
        let corpus: LayoutCorpus =
            serde_json::from_str(&raw).expect("parsing agentWorktree.cases.json");
        assert!(
            corpus.cases.len() >= 40,
            "the shared corpus shrank to {} cases; it is meant to keep growing",
            corpus.cases.len()
        );
        for case in &corpus.cases {
            let (kind, slug) = match agent_layout(&case.path) {
                Some(layout) => (layout.kind, layout.slug),
                None => (String::new(), String::new()),
            };
            assert_eq!(
                (kind.as_str(), slug.as_str()),
                (case.kind.as_str(), case.slug.as_str()),
                "{:?} — {}",
                case.path,
                case.why
            );
            // The two public accessors must agree with the scan they wrap;
            // an accessor that answered differently would put one label on a
            // snapshot and another on the row rendered from it.
            assert_eq!(
                agent_kind(&case.path).unwrap_or_default(),
                case.kind,
                "agent_kind {:?}",
                case.path
            );
            assert_eq!(
                agent_session_slug(&case.path).unwrap_or_default(),
                case.slug,
                "agent_session_slug {:?}",
                case.path
            );
            // Whether the kind names GitPulse's own task worktree is a
            // decision both implementations make from the same kind.
            assert_eq!(
                is_gitpulse_lane(&kind),
                case.gitpulse_lane,
                "is_gitpulse_lane {:?} — {}",
                case.path,
                case.why
            );
        }
        assert!(
            corpus.cases.iter().any(|case| case.gitpulse_lane),
            "the corpus must keep a GitPulse task worktree case"
        );
    }

    #[test]
    fn the_gitpulse_lane_location_is_the_one_the_layout_rule_recognises() {
        // The exclude pattern, the directory the provisioner joins, and the
        // kind the detector reports are one fact spelled three ways.
        assert_eq!(
            GITPULSE_LANE_DIR,
            format!(".{GITPULSE_LANE_KIND}/{WORKTREES_SEGMENT}")
        );
        let container = gitpulse_lane_container(Path::new("/repo"));
        let inside = container.join("fix-x-1a2b3c4d");
        let layout = agent_layout(inside.to_str().unwrap()).expect("a lane is an agent layout");
        assert!(is_gitpulse_lane(&layout.kind), "{layout:?}");
        assert_eq!(layout.slug, "fix-x-1a2b3c4d");
    }

    #[test]
    fn a_hand_made_worktree_is_refused_inside_the_gitpulse_lane_container() {
        for target in [
            "/repo/.gitpulse/worktrees/agent-lr3k2",
            "/repo/.gitpulse/worktrees",
            ".gitpulse/worktrees/x",
            "/repo/.GitPulse/worktrees/x",
            "C:\\repo\\.gitpulse\\worktrees\\x",
            "/repo/sub/../.gitpulse/worktrees/x",
        ] {
            let refused = refuse_gitpulse_lane_target(target)
                .expect_err(&format!("{target} must be refused"));
            assert!(
                refused.contains(GITPULSE_LANE_DIR),
                "{refused}",
                refused = refused.message()
            );
        }
        for target in [
            "/repo-feature",
            "/repo/.claude/worktrees/session",
            "/repo/.gitpulse/hooks",
            "/repo/.gitpulsex/worktrees/x",
            "/repo/gitpulse/worktrees/x",
        ] {
            assert_eq!(refuse_gitpulse_lane_target(target), Ok(()), "{target}");
        }
    }

    #[test]
    fn resolve_worktree_path_supports_lane_default_and_explicit_sibling() {
        assert_eq!(WorktreeLayout::parse(None).unwrap(), WorktreeLayout::Lane);
        assert_eq!(
            WorktreeLayout::parse(Some("lane")).unwrap(),
            WorktreeLayout::Lane
        );
        assert_eq!(
            WorktreeLayout::parse(Some("sibling")).unwrap(),
            WorktreeLayout::Sibling
        );
        assert!(WorktreeLayout::parse(Some("elsewhere")).is_err());

        let repo = dirty_repo();
        let canon = plain(repo.path());
        let canon_str = canon.to_str().unwrap();

        for bad in ["", ".", "..", "a/b", "a\\b", "a\0b"] {
            assert!(
                resolve_worktree_path(&canon, bad, WorktreeLayout::Lane).is_err(),
                "{bad:?} must be refused"
            );
        }

        let lane_path = resolve_worktree_path(&canon, "feat-a", WorktreeLayout::Lane).unwrap();
        assert_eq!(lane_path, canon.join(".gitpulse/worktrees/feat-a"));

        let sibling_path =
            resolve_worktree_path(&canon, "feat-a", WorktreeLayout::Sibling).unwrap();
        let name = canon.file_name().unwrap().to_str().unwrap();
        assert_eq!(
            sibling_path,
            canon.parent().unwrap().join(format!("{name}.feat-a"))
        );

        assert_eq!(
            resolve_worktree_path_for_branch(canon_str, "feat/a", None).unwrap(),
            sibling_path
        );
        assert_eq!(
            resolve_worktree_path_for_branch_with_layout(canon_str, "feat/a", WorktreeLayout::Lane)
                .unwrap(),
            lane_path
        );
    }

    fn dirty_repo() -> tempfile::TempDir {
        use crate::test_support::git_in;
        let dir = tempfile::tempdir().expect("repo");
        git_in(dir.path(), &["init", "-q", "-b", "main"]);
        std::fs::write(dir.path().join("tracked.txt"), "t").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-q", "-m", "init"]);
        dir
    }

    /// S3-08. A new directory is listed by its files, whatever the user's
    /// config says: `status.showUntrackedFiles=no` hid them, and the default
    /// collapsed them to `new/`, which no exact-path match can find.
    #[test]
    fn untracked_files_are_listed_individually_whatever_the_users_config_says() {
        let repo = dirty_repo();
        crate::test_support::git_in(repo.path(), &["config", "status.showUntrackedFiles", "no"]);
        std::fs::create_dir_all(repo.path().join("new/dir")).unwrap();
        std::fs::write(repo.path().join("new/dir/x.rs"), "x").unwrap();
        std::fs::write(repo.path().join("new/y.rs"), "y").unwrap();
        let (paths, truncated) = changed_paths_within(repo.path().to_str().unwrap(), None).unwrap();
        assert!(!truncated);
        let mut paths = paths;
        paths.sort();
        assert_eq!(paths, ["new/dir/x.rs", "new/y.rs"]);
    }

    /// S3-08. A 100k-file untracked tree stays within the path cap, reports
    /// `truncated: true`, and still lets a path-scoped check past the cap find
    /// a late path without truncation.
    #[test]
    fn a_huge_untracked_tree_stays_within_the_path_cap_and_says_it_was_cut() {
        let repo = dirty_repo();
        let root = repo.path().join("gen");
        for d in 0..1_000usize {
            let sub = root.join(format!("d{d:04}"));
            std::fs::create_dir_all(&sub).unwrap();
            let first = sub.join("f000.txt");
            std::fs::write(&first, "").unwrap();
            for f in 1..100usize {
                std::fs::hard_link(&first, sub.join(format!("f{f:03}.txt"))).unwrap();
            }
        }
        let repo_str = repo.path().to_str().unwrap();
        let (paths, truncated) = changed_paths_within(repo_str, None).unwrap();
        assert_eq!(paths.len(), MAX_CHANGED_PATHS);
        assert!(truncated);
        assert_eq!(
            changed_paths_only(repo_str, "gen/d0999/f099.txt", None).unwrap(),
            (vec!["gen/d0999/f099.txt".to_string()], false)
        );
    }

    /// The path-limited read is limited to exactly that path: glob characters
    /// in a name never widen it, and another dirty file is not reported.
    #[test]
    fn a_path_limited_status_names_only_that_literal_path() {
        let repo = dirty_repo();
        for name in ["a[1].txt", "a1.txt", "other.txt"] {
            std::fs::write(repo.path().join(name), "x").unwrap();
        }
        std::fs::write(repo.path().join("tracked.txt"), "changed").unwrap();
        let dir = repo.path().to_str().unwrap();
        for (ask, expect) in [
            ("a[1].txt", vec!["a[1].txt"]),
            ("a1.txt", vec!["a1.txt"]),
            ("tracked.txt", vec!["tracked.txt"]),
            ("clean-and-absent.txt", vec![]),
        ] {
            let (paths, truncated) = changed_paths_only(dir, ask, None).unwrap();
            assert_eq!(
                (paths, truncated),
                (expect.iter().map(|s| s.to_string()).collect(), false),
                "{ask}"
            );
        }
        // A deadline already passed reads nothing and says why, never "clean".
        let expired = ScanDeadline::after(Instant::now(), Duration::ZERO);
        let error = changed_paths_only(dir, "tracked.txt", Some(&expired)).unwrap_err();
        assert_eq!(error, DEADLINE_PASSED);
    }

    #[test]
    fn status_paths_reads_porcelain_and_rename_pairs() {
        assert!(status_paths_up_to(b"", usize::MAX).is_empty());
        assert_eq!(
            status_paths_up_to(b" M src/lib.rs\0", usize::MAX),
            vec!["src/lib.rs"]
        );
        assert_eq!(
            status_paths_up_to(b"R  new.rs\0old.rs\0", usize::MAX),
            vec!["new.rs", "old.rs"]
        );
    }

    #[test]
    fn test_parse_shortstat_cases() {
        let empty = parse_shortstat("");
        assert_eq!(empty, Some(WorktreeDiffStat::default()));

        let text = " 3 files changed, 25 insertions(+), 4 deletions(-)";
        let stat = parse_shortstat(text).expect("parsed shortstat");
        assert_eq!(stat.files_changed, 3);
        assert_eq!(stat.insertions, 25);
        assert_eq!(stat.deletions, 4);

        let insertions_only = " 1 file changed, 10 insertions(+)";
        let stat2 = parse_shortstat(insertions_only).expect("parsed shortstat");
        assert_eq!(stat2.files_changed, 1);
        assert_eq!(stat2.insertions, 10);
        assert_eq!(stat2.deletions, 0);
    }

    #[test]
    fn test_merge_teardown_argv_shape() {
        let normal = merge_teardown_argv("feature-1", false);
        assert_eq!(normal, vec!["merge", "--ff-only", "feature-1"]);

        let squash = merge_teardown_argv("feature-1", true);
        assert_eq!(squash, vec!["merge", "--squash", "feature-1"]);
    }

    /// Both callers share `merge_tree::integrate`. The checkout merge argv is
    /// built in one place, and the object-database owner does not build one.
    #[test]
    fn lane_integration_has_one_merge_argv_builder() {
        let needle = format!("--{}-{}", "ff", "only");
        let owner = include_str!("merge_tree.rs");
        assert!(
            !owner.contains(&needle),
            "the object-database owner builds a checkout merge"
        );
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("the crate lives in src-tauri");
        for rel in [
            "src/lib/workbench/waveLaunch.ts",
            "src/lib/workbench/attemptWorktree.ts",
            "src/lib/components/WorktreesPanel.svelte",
            "src-tauri/src/commands/worktrees.rs",
        ] {
            let text = std::fs::read_to_string(root.join(rel))
                .unwrap_or_else(|error| panic!("{rel}: {error}"));
            assert!(!text.contains(&needle), "{rel} builds a checkout merge");
        }
    }

    /// A trusted repository on `main` with one commit, and a linked worktree
    /// on `feature-x` holding one more commit. Returns (repo dir, worktree
    /// dir); both are trusted.
    pub(super) fn teardown_fixture(hooks: Option<&str>) -> (tempfile::TempDir, tempfile::TempDir) {
        teardown_fixture_on(hooks, "main")
    }

    /// [`teardown_fixture`] on a repository whose only branch is `default`.
    fn teardown_fixture_on(
        hooks: Option<&str>,
        default: &str,
    ) -> (tempfile::TempDir, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        let git = |cwd: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(cwd)
                .output_locked()
                .expect("git");
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git(repo, &["init", "-b", default, "."]);
        git(repo, &["config", "user.email", "test@gitpulse.local"]);
        git(repo, &["config", "user.name", "GitPulse Tester"]);
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        if let Some(hooks) = hooks {
            std::fs::create_dir_all(repo.join(".gitpulse")).unwrap();
            std::fs::write(repo.join(".gitpulse/hooks.json"), hooks).unwrap();
        }
        git(repo, &["add", "."]);
        git(repo, &["commit", "-m", "initial commit"]);
        crate::test_support::trust_repo(repo);
        if let Some(hooks) = hooks {
            // These tests exercise what approved hooks do; consent itself is
            // tested in worktree_hooks.
            crate::engine::approve_worktree_hooks(repo, hooks).expect("approve fixture hooks");
        }
        let wt = tempfile::tempdir().expect("wt tempdir");
        let created = add_worktree_extended(
            repo.to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("feature-x"),
            None,
            false,
            false,
            false,
        )
        .expect("created worktree");
        assert_eq!(created.path, wt.path().to_str().unwrap());
        crate::test_support::trust_repo(wt.path());
        std::fs::write(wt.path().join("feature.txt"), "lane work\n").unwrap();
        git(wt.path(), &["add", "."]);
        git(wt.path(), &["commit", "-m", "feature commit"]);
        (dir, wt)
    }

    fn allow_all(_: &GateArgv<'_>) -> Result<(), CommandError> {
        Ok(())
    }

    pub(super) fn branch_exists(repo: &Path, branch: &str) -> bool {
        git_text(
            repo,
            &["rev-parse", "--verify", &format!("refs/heads/{branch}")],
        )
        .is_ok()
    }

    /// The worktree exists once `git worktree add` succeeded, so a failed
    /// setup step must not read as "not created" — nor, as it did when both
    /// errors were discarded, as "fully set up".
    #[cfg(unix)]
    #[test]
    fn a_failed_post_create_hook_is_reported_with_the_worktree_it_left() {
        let (dir, _) = teardown_fixture(Some(
            r#"{"worktree":{"post_create":["echo setup broke >&2; exit 3"]}}"#,
        ));
        let wt = tempfile::tempdir().unwrap();
        let created = add_worktree_extended(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("feature-y"),
            None,
            false,
            true,
            true,
        )
        .expect("the worktree itself was created");
        let hook = created.hook_error.expect("the failed hook was reported");
        assert!(
            hook.contains("post_create") && hook.contains("setup broke"),
            "{hook}"
        );
        assert!(wt.path().join("README.md").exists());
        // Without cow_caches nothing optional runs, and nothing is reported.
        let plain = tempfile::tempdir().unwrap();
        let created = add_worktree_extended(
            dir.path().to_str().unwrap(),
            plain.path().to_str().unwrap(),
            Some("feature-z"),
            None,
            false,
            false,
            false,
        )
        .unwrap();
        assert_eq!((created.cache_error, created.hook_error), (None, None));
    }

    /// Agent provisioning and the worktree dialog both ask for hooks; a
    /// repository's file that nobody approved is reported, never run.
    #[cfg(unix)]
    #[test]
    fn unapproved_post_create_hooks_do_not_run_from_provisioning() {
        let (dir, _) = teardown_fixture(None);
        let hooks = r#"{"worktree":{"post_create":["touch ran.marker"]}}"#;
        std::fs::create_dir_all(dir.path().join(".gitpulse")).unwrap();
        std::fs::write(dir.path().join(".gitpulse/hooks.json"), hooks).unwrap();
        let wt = tempfile::tempdir().unwrap();
        let created = add_worktree_extended(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("feature-q"),
            None,
            false,
            true,
            true,
        )
        .expect("the worktree itself was created");
        assert_eq!(created.hook_error, None);
        let notice = created.hook_notice.expect("the skip is reported");
        assert!(notice.contains("not been approved"), "{notice}");
        assert!(!wt.path().join("ran.marker").exists());

        // The same file, approved, runs; edited afterwards, it does not.
        crate::engine::approve_worktree_hooks(dir.path(), hooks).unwrap();
        let ok = tempfile::tempdir().unwrap();
        let created = add_worktree_extended(
            dir.path().to_str().unwrap(),
            ok.path().to_str().unwrap(),
            Some("feature-r"),
            None,
            false,
            false,
            true,
        )
        .unwrap();
        assert_eq!((created.hook_error, created.hook_notice), (None, None));
        assert!(ok.path().join("ran.marker").exists());

        std::fs::write(
            dir.path().join(".gitpulse/hooks.json"),
            r#"{"worktree":{"post_create":["touch ran.marker","touch extra.marker"]}}"#,
        )
        .unwrap();
        let changed = tempfile::tempdir().unwrap();
        let created = add_worktree_extended(
            dir.path().to_str().unwrap(),
            changed.path().to_str().unwrap(),
            Some("feature-s"),
            None,
            false,
            false,
            true,
        )
        .unwrap();
        assert!(created.hook_notice.is_some());
        assert!(!changed.path().join("extra.marker").exists());
    }

    /// The target ref moves even when the main checkout is on another branch.
    /// That checkout's files stay, and the result says so. It used to refuse
    /// unless the checkout was already on the target, because the merge ran there.
    #[test]
    fn teardown_moves_the_target_when_the_main_checkout_is_not_on_it() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        git_text(repo, &["switch", "-c", "elsewhere"]).unwrap();
        let head = rev(repo, "HEAD");
        let mut asked = Vec::new();
        let result = merge_and_teardown_worktree(
            repo.to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut |args: &GateArgv<'_>| {
                asked.push(args.join(" "));
                Ok(())
            },
        )
        .expect("the target ref moves without the checkout");
        assert!(
            asked
                .iter()
                .any(|a| a.starts_with("update-ref refs/heads/main ")),
            "the compare-and-swap was not asked about: {asked:?}"
        );
        assert!(!result.checkout_advanced);
        let note = result.checkout_note.expect("the checkout was left");
        assert!(note.contains("checkout not advanced"), "{note}");
        assert!(
            !repo.join("feature.txt").exists(),
            "the other branch gained the file"
        );
        assert_eq!(rev(repo, "HEAD"), head);
        assert_eq!(
            git_text(repo, &["rev-parse", "--abbrev-ref", "HEAD"])
                .unwrap()
                .trim(),
            "elsewhere"
        );
        let landed = git_text(repo, &["ls-tree", "-r", "--name-only", "refs/heads/main"]).unwrap();
        assert!(landed.lines().any(|line| line == "feature.txt"), "{landed}");
        assert!(!wt.path().exists() && !branch_exists(repo, "feature-x"));
    }

    /// Older git (no `merge-tree --write-tree`): the squash is committed in the
    /// checkout, where a pre-commit hook can refuse it. The commit's failure
    /// stops before anything is torn down and the squash stays staged to finish
    /// or undo.
    #[cfg(unix)]
    #[test]
    fn an_older_git_squash_whose_commit_fails_keeps_the_worktree_and_the_branch() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        let hook = repo.join(".git/hooks/pre-commit");
        std::fs::write(&hook, "#!/bin/sh\necho refusing this commit >&2\nexit 1\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let refused = merge_and_teardown_configured(
            repo.to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            true,
            None,
            object_config(false, false),
            None,
            &mut allow_all,
            &mut |_| {},
            &mut delete_dir_tree,
        )
        .unwrap_err()
        .to_string();
        assert!(
            refused.contains("could not be committed") && refused.contains("git reset --merge"),
            "{refused}"
        );
        assert!(
            wt.path().join("feature.txt").exists(),
            "the worktree was removed"
        );
        assert!(
            branch_exists(repo, "feature-x"),
            "the unmerged branch was deleted"
        );
        let staged = git_text(repo, &["diff", "--cached", "--name-only"]).unwrap();
        assert_eq!(
            staged.trim(),
            "feature.txt",
            "the squash should be left staged to finish or undo"
        );
    }

    /// The lines of one landing with one checkout: the branch, its way back, and
    /// the same for the checkout, each asked about before the first one runs.
    fn assert_there_and_back(asked: &[String]) {
        let swapped = |line: &str| {
            let mut words: Vec<&str> = line.split(' ').collect();
            let last = words.len() - 1;
            words.swap(last - 1, last);
            words.join(" ")
        };
        let [ahead, back, refresh, read, refresh_back, read_back] = asked else {
            panic!("{asked:?}");
        };
        assert!(ahead.starts_with("update-ref refs/heads/main "), "{ahead}");
        assert_eq!(*back, swapped(ahead));
        assert_eq!(refresh, "update-index -q --refresh");
        assert_eq!(refresh_back, refresh);
        assert!(read.starts_with("read-tree -m -u "), "{read}");
        assert_eq!(*read_back, swapped(read));
    }

    /// The gate is asked about what runs, in order, with the worktree's own
    /// branch — and a refusal at any step stops there. It was asked once
    /// about `merge --ff-only main`, a command this never ran.
    #[test]
    fn teardown_asks_the_gate_about_each_command_it_runs() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        let wt_path = plain(wt.path()).to_string_lossy().to_string();
        let mut asked = Vec::new();
        merge_and_teardown_worktree(
            repo.to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            true,
            None,
            &mut |args: &GateArgv<'_>| {
                asked.push(args.join(" "));
                Ok(())
            },
        )
        .unwrap();
        // `git hook list` runs only on a git that has it (2.54+), once per commit hook.
        asked.retain(|a| !a.starts_with("hook list "));
        assert_eq!(asked.len(), 10, "{asked:?}");
        assert!(
            asked[0].starts_with("merge-tree --write-tree --name-only --no-messages -z "),
            "{asked:?}"
        );
        assert!(asked[1].starts_with("commit-tree "), "{asked:?}");
        assert_eq!(asked[1].matches(" -p ").count(), 1, "{asked:?}");
        assert!(
            asked[1].contains("Merge branch 'feature-x' (squashed)"),
            "{asked:?}"
        );
        assert!(
            asked[2].starts_with("update-ref refs/heads/main "),
            "{asked:?}"
        );
        assert_there_and_back(&asked[2..8]);
        assert_eq!(asked[8], format!("worktree remove --force {wt_path}"));
        assert_eq!(asked[9], "branch -D feature-x");
        assert_eq!(commit_parents(repo, "HEAD").len(), 1);

        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        // The merge had landed when the removal was refused, so this is a
        // merge with a cleanup left to do, not a merge that did not happen.
        let kept = merge_and_teardown_worktree(
            repo.to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut |args: &GateArgv<'_>| {
                if args.first() == Some(&"worktree") {
                    Err("policy: worktree removal denied".into())
                } else {
                    Ok(())
                }
            },
        )
        .expect("a landed merge is not reported as a failure");
        assert!(kept.merged && !kept.worktree_removed && !kept.branch_deleted);
        let reason = kept.removal_error.expect("the refusal is the reason");
        assert!(reason.contains("worktree removal denied"), "{reason}");
        assert!(kept
            .branch_error
            .expect("a kept branch says why")
            .contains("still there"));
        assert!(
            repo.join("feature.txt").exists(),
            "the merge before the refusal stands"
        );
        assert!(
            wt.path().join("feature.txt").exists(),
            "a refused removal removed the worktree"
        );
        assert!(
            branch_exists(repo, "feature-x"),
            "a refused removal still deleted the branch"
        );
    }

    /// The merge and teardown happened; a post_merge hook that failed after
    /// them is said, not discarded.
    #[cfg(unix)]
    #[test]
    fn a_failed_post_merge_hook_is_reported_after_a_completed_teardown() {
        let (dir, wt) = teardown_fixture(Some(
            r#"{"worktree":{"post_merge":["echo cleanup broke >&2; exit 4"]}}"#,
        ));
        let result = merge_and_teardown_worktree(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut allow_all,
        )
        .unwrap();
        assert!(result.worktree_removed && result.branch_deleted);
        let hook = result.hook_error.expect("the failed hook was reported");
        assert!(
            hook.contains("post_merge") && hook.contains("cleanup broke"),
            "{hook}"
        );
    }

    #[test]
    fn test_merge_and_teardown_lifecycle() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo_path = dir.path().to_str().unwrap();
        // git init -b main
        let _ = std::process::Command::new("git")
            .args(["init", "-b", "main", repo_path])
            .output_locked()
            .expect("git init");
        let _ = std::process::Command::new("git")
            .args(["config", "user.email", "test@gitpulse.local"])
            .current_dir(repo_path)
            .output_locked();
        let _ = std::process::Command::new("git")
            .args(["config", "user.name", "GitPulse Tester"])
            .current_dir(repo_path)
            .output_locked();

        let readme = dir.path().join("README.md");
        std::fs::write(&readme, "hello\n").unwrap();
        let _ = std::process::Command::new("git")
            .args(["add", "."])
            .current_dir(repo_path)
            .output_locked();
        let _ = std::process::Command::new("git")
            .args(["commit", "-m", "initial commit"])
            .current_dir(repo_path)
            .output_locked();
        crate::test_support::trust_repo(dir.path());

        // Add linked worktree
        let wt_dir = tempfile::tempdir().expect("wt tempdir");
        let wt_path = wt_dir.path().to_str().unwrap();
        let created = add_worktree_extended(
            repo_path,
            wt_path,
            Some("feature-x"),
            None,
            false,
            false,
            false,
        )
        .expect("created worktree");
        assert_eq!(created.path, wt_path);
        assert_eq!((created.cache_error, created.hook_error), (None, None));
        crate::test_support::trust_repo(wt_dir.path());

        // Add commit in worktree
        let feature_file = wt_dir.path().join("feature.txt");
        std::fs::write(&feature_file, "lane work\n").unwrap();
        let _ = std::process::Command::new("git")
            .args(["add", "."])
            .current_dir(wt_path)
            .output_locked();
        let _ = std::process::Command::new("git")
            .args(["commit", "-m", "feature commit"])
            .current_dir(wt_path)
            .output_locked();

        // Merge and teardown
        let res = merge_and_teardown_worktree(
            repo_path,
            wt_path,
            Some("main"),
            false,
            None,
            &mut allow_all,
        )
        .expect("merged and torn down");
        assert_eq!(res.hook_error, None);
        assert_eq!(res.merged_branch, "feature-x");
        assert_eq!(res.target_branch, "main");
        assert_eq!(res.commits_merged, 1);
        assert!(res.worktree_removed);
        assert!(res.branch_deleted);

        // Verify main has the merged file
        assert!(dir.path().join("feature.txt").exists());
        // Verify worktree directory is removed or no longer tracked
        let worktrees = list_worktrees(repo_path).expect("worktrees");
        assert_eq!(worktrees.len(), 1);
        assert_eq!(worktrees[0].branch.as_deref(), Some("main"));
    }

    /// A lane whose branch may not be deleted is landed and stays whole; the
    /// gate is never asked to remove its worktree.
    #[test]
    fn a_merged_lane_keeps_its_worktree_when_its_branch_may_not_be_deleted() {
        for (ci_toml, kept) in [
            (Some("[land_queue]\nnonsense = 1\n"), Some("line 2")),
            (
                Some("[land_queue]\nprotected_branches = [\"feature-*\"]\n"),
                Some("protected_branches"),
            ),
            (
                Some("[land_queue]\nprotected_branches = [\"release/*\"]\n"),
                None,
            ),
            (None, None),
        ] {
            let (dir, wt) = teardown_fixture(None);
            let repo = dir.path();
            if let Some(text) = ci_toml {
                std::fs::create_dir_all(repo.join(".waylode")).unwrap();
                std::fs::write(repo.join(".waylode/ci.toml"), text).unwrap();
                git_text(repo, &["add", ".waylode/ci.toml"]).unwrap();
                git_text(repo, &["commit", "-m", "ci.toml"]).unwrap();
            }
            let mut asked = Vec::new();
            let res = merge_and_teardown_worktree(
                repo.to_str().unwrap(),
                wt.path().to_str().unwrap(),
                Some("main"),
                false,
                None,
                &mut |argv: &GateArgv<'_>| {
                    asked.push(argv.full().join(" "));
                    Ok(())
                },
            )
            .expect("the merge stands");
            assert!(res.merged);
            assert_eq!(wt.path().exists(), kept.is_some(), "{ci_toml:?}: {res:?}");
            assert_eq!(res.worktree_removed, kept.is_none(), "{res:?}");
            assert_eq!(res.branch_deleted, kept.is_none(), "{res:?}");
            if let Some(names) = kept {
                let why = res.removal_error.as_deref().unwrap_or_default();
                assert!(why.contains("were kept") && why.contains(names), "{why}");
                assert!(
                    !asked.iter().any(|line| line.contains("worktree remove")),
                    "{asked:?}"
                );
            }
        }
    }

    /// Runs a teardown whose gate performs `outside_write` on the worktree
    /// when asked about the removal: an outside agent writing after the merge
    /// was checked and before the worktree is destroyed.
    #[cfg(unix)]
    fn teardown_with_outside_write(
        outside_write: impl Fn(&Path),
    ) -> (
        Result<MergeTeardownResult, MergeTeardownError>,
        tempfile::TempDir,
        tempfile::TempDir,
    ) {
        let (dir, wt) = teardown_fixture(None);
        let wt_path = wt.path().to_path_buf();
        let mut gate = |argv: &GateArgv<'_>| -> Result<(), CommandError> {
            if argv.first() == Some(&"worktree") && argv.get(1) == Some(&"remove") {
                outside_write(&wt_path);
            }
            Ok(())
        };
        let result = merge_and_teardown_worktree(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut gate,
        );
        (result, dir, wt)
    }

    #[cfg(unix)]
    #[test]
    fn a_file_written_after_the_check_keeps_the_worktree() {
        let (result, dir, wt) = teardown_with_outside_write(|wt| {
            std::fs::write(wt.join("outside.txt"), "an agent's work\n").unwrap();
        });
        // The merge had landed: the late write keeps the worktree, and says
        // so on a merged result instead of failing the merge.
        let result = result.expect("a landed merge is not reported as a failure");
        assert!(result.merged && !result.worktree_removed);
        let reason = result
            .removal_error
            .expect("the removal says why it stopped");
        assert!(reason.contains("kept"), "{reason}");
        assert!(result.branch_error.is_some());
        assert!(
            wt.path().join("outside.txt").exists(),
            "the file was destroyed"
        );
        assert!(
            branch_exists(dir.path(), "feature-x"),
            "the branch was deleted"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_commit_landing_after_the_check_keeps_the_worktree_and_branch() {
        let (result, dir, wt) = teardown_with_outside_write(|wt| {
            crate::test_support::git_in(wt, &["commit", "-q", "--allow-empty", "-m", "late"]);
        });
        let result = result.expect("a landed merge is not reported as a failure");
        assert!(result.merged && !result.worktree_removed);
        let reason = result
            .removal_error
            .expect("the removal says why it stopped");
        assert!(reason.contains("moved"), "{reason}");
        assert!(wt.path().exists(), "the worktree was removed");
        assert!(
            branch_exists(dir.path(), "feature-x"),
            "the unmerged commit's branch was deleted"
        );
    }

    /// `teardown_fixture` plus a README edit on both sides, so the merge of
    /// `feature-x` into `main` conflicts.
    fn conflicting_fixture() -> (tempfile::TempDir, tempfile::TempDir) {
        let (dir, wt) = teardown_fixture(None);
        std::fs::write(wt.path().join("README.md"), "lane edit\n").unwrap();
        crate::test_support::git_in(wt.path(), &["commit", "-qam", "lane edits README"]);
        std::fs::write(dir.path().join("README.md"), "main edit\n").unwrap();
        crate::test_support::git_in(dir.path(), &["commit", "-qam", "main edits README"]);
        (dir, wt)
    }

    fn main_checkout_is_idle(repo: &Path) {
        let porcelain = git_text(repo, &["status", "--porcelain"]).unwrap();
        assert!(
            porcelain.trim().is_empty(),
            "primary checkout dirty: {porcelain}"
        );
        let git_dir = crate::engine::git_cli::resolve_git_dir(repo).unwrap();
        for control in ["MERGE_HEAD", "SQUASH_MSG", "MERGE_MSG"] {
            assert!(
                !git_dir.join(control).exists(),
                "{control} was left in the primary checkout"
            );
        }
    }

    /// The target was always validated; the lane's own branch was read back
    /// from `HEAD` and went into `merge` and `branch -d` unchecked. A
    /// checkout whose HEAD names `-evil` (no porcelain creates one, but
    /// `symbolic-ref` does) would have had it parsed as an option.
    #[test]
    fn a_lane_branch_shaped_like_an_option_is_refused_before_any_git_runs_on_it() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        crate::test_support::git_in(wt.path(), &["update-ref", "refs/heads/-evil", "HEAD"]);
        crate::test_support::git_in(wt.path(), &["symbolic-ref", "HEAD", "refs/heads/-evil"]);
        let before = git_text(repo, &["rev-parse", "main"]).unwrap();
        let refused = merge_and_teardown_worktree(
            repo.to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut allow_all,
        )
        .unwrap_err();
        assert!(
            refused.to_string().contains("Invalid ref name"),
            "the option-shaped branch was not refused as a ref name: {refused:?}"
        );
        assert_eq!(git_text(repo, &["rev-parse", "main"]).unwrap(), before);
        assert!(wt.path().exists());
    }

    #[test]
    fn a_conflicting_plain_merge_leaves_the_primary_checkout_as_it_was() {
        let (dir, wt) = conflicting_fixture();
        let repo = dir.path();
        let before = git_text(repo, &["rev-parse", "HEAD"]).unwrap();
        let refused = merge_and_teardown_worktree(
            repo.to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut allow_all,
        )
        .unwrap_err();
        let MergeTeardownError::Conflict {
            message,
            paths,
            total,
            rolled_back,
            rollback_error,
            candidate,
        } = refused
        else {
            panic!("a conflict was reported as {refused:?}");
        };
        assert_eq!(paths, ["README.md"], "{message}");
        assert_eq!((total, rolled_back, rollback_error), (1, true, None));
        let candidate = candidate.expect("the conflict names the merge tree");
        assert_eq!(
            git_text(repo, &["cat-file", "-t", &candidate])
                .unwrap()
                .trim(),
            "tree",
            "{candidate}"
        );
        main_checkout_is_idle(repo);
        assert_eq!(git_text(repo, &["rev-parse", "HEAD"]).unwrap(), before);
        assert!(wt.path().join("feature.txt").exists() && branch_exists(repo, "feature-x"));
    }

    #[test]
    fn a_conflicting_squash_merge_leaves_the_primary_checkout_as_it_was() {
        let (dir, wt) = conflicting_fixture();
        let repo = dir.path();
        let refused = merge_and_teardown_worktree(
            repo.to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            true,
            None,
            &mut allow_all,
        )
        .unwrap_err();
        let MergeTeardownError::Conflict {
            paths, rolled_back, ..
        } = refused
        else {
            panic!("a squash conflict was reported as {refused:?}");
        };
        assert_eq!(paths, ["README.md"]);
        assert!(rolled_back);
        main_checkout_is_idle(repo);
        assert_eq!(crate::engine::repo_op::detect_kind(repo).unwrap(), None);
        assert!(wt.path().join("feature.txt").exists() && branch_exists(repo, "feature-x"));
    }

    /// Runs a teardown into `main` with the gate allowing everything.
    fn teardown(
        dir: &tempfile::TempDir,
        wt: &tempfile::TempDir,
        squash: bool,
        expected_tip: Option<&str>,
    ) -> Result<MergeTeardownResult, MergeTeardownError> {
        merge_and_teardown_worktree(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            squash,
            expected_tip,
            &mut allow_all,
        )
    }

    fn rev(repo: &Path, name: &str) -> String {
        git_text(repo, &["rev-parse", name])
            .unwrap()
            .trim()
            .to_string()
    }

    /// Parents of `name`, in order, from `rev-list --parents`.
    fn commit_parents(repo: &Path, name: &str) -> Vec<String> {
        git_text(repo, &["rev-list", "--parents", "-n", "1", name])
            .unwrap()
            .split_whitespace()
            .skip(1)
            .map(str::to_string)
            .collect()
    }

    /// `main` gains a file the lane does not have, so the histories diverge
    /// and the integration records a merge commit, without conflicting.
    fn diverge_main(dir: &tempfile::TempDir) {
        std::fs::write(dir.path().join("main-only.txt"), "main work\n").unwrap();
        crate::test_support::git_in(dir.path(), &["add", "main-only.txt"]);
        crate::test_support::git_in(dir.path(), &["commit", "-qm", "main moves on"]);
    }

    #[test]
    fn a_rename_only_conflict_is_listed_and_rolled_back() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        crate::test_support::git_in(wt.path(), &["mv", "README.md", "lane-name.md"]);
        crate::test_support::git_in(wt.path(), &["commit", "-qm", "lane renames README"]);
        crate::test_support::git_in(repo, &["mv", "README.md", "main-name.md"]);
        crate::test_support::git_in(repo, &["commit", "-qm", "main renames README"]);
        for squash in [false, true] {
            let MergeTeardownError::Conflict {
                paths, rolled_back, ..
            } = teardown(&dir, &wt, squash, None).unwrap_err()
            else {
                panic!("a rename conflict was not reported as a conflict (squash: {squash})");
            };
            assert!(
                !paths.is_empty(),
                "no paths for a rename conflict (squash: {squash})"
            );
            assert!(rolled_back);
            main_checkout_is_idle(repo);
        }
    }

    #[test]
    fn a_successful_merge_reports_where_the_target_moved_from_and_to() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        let before = rev(repo, "main");
        let tip = rev(wt.path(), "HEAD");
        let result = teardown(&dir, &wt, false, Some(&tip)).unwrap();
        assert!(result.merged && result.worktree_removed && result.branch_deleted);
        assert_eq!(result.removal_error, None);
        assert_eq!(result.branch_error, None);
        assert_eq!(result.before_oid, before);
        assert_eq!(
            result.after_oid.as_deref(),
            Some(rev(repo, "main").as_str())
        );
        assert_eq!(result.after_oid.as_deref(), Some(tip.as_str()));
        assert_eq!(result.candidate_oid.as_deref(), Some(tip.as_str()));
        assert!(result.checkout_advanced && !result.checkout_fallback);
        assert_eq!(result.checkout_note, None);
    }

    #[test]
    fn a_branch_that_moved_since_it_was_checked_is_not_merged() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        let before = rev(repo, "main");
        let checked = rev(wt.path(), "HEAD");
        crate::test_support::git_in(wt.path(), &["commit", "-q", "--allow-empty", "-m", "late"]);
        let actual = rev(wt.path(), "HEAD");
        let MergeTeardownError::Moved {
            branch,
            expected,
            actual: reported,
            ..
        } = teardown(&dir, &wt, false, Some(&checked)).unwrap_err()
        else {
            panic!("a moved branch was not reported as moved");
        };
        assert_eq!(
            (branch.as_str(), expected, reported),
            ("feature-x", checked, actual)
        );
        assert_eq!(rev(repo, "HEAD"), before, "something was merged");
        main_checkout_is_idle(repo);
        assert!(wt.path().join("feature.txt").exists() && branch_exists(repo, "feature-x"));
    }

    #[test]
    fn an_expected_tip_that_is_not_a_commit_id_is_refused() {
        let (dir, wt) = teardown_fixture(None);
        for bad in ["feature-x", "abc1234", "--upload-pack=x", ""] {
            let refused = teardown(&dir, &wt, false, Some(bad)).unwrap_err();
            assert!(
                matches!(refused, MergeTeardownError::Refused { .. }),
                "{bad:?} was {refused:?}"
            );
        }
        assert!(!dir.path().join("feature.txt").exists());
    }

    #[test]
    fn a_parked_operation_in_the_main_checkout_refuses_the_merge() {
        let (dir, wt) = conflicting_fixture();
        let repo = dir.path();
        // The user's own conflicted merge, parked in the main checkout.
        crate::test_support::git_in(repo, &["switch", "-qc", "other", "HEAD~1"]);
        std::fs::write(repo.join("README.md"), "other edit\n").unwrap();
        crate::test_support::git_in(repo, &["commit", "-qam", "other edits README"]);
        crate::test_support::git_in(repo, &["switch", "-q", "main"]);
        let merge = git_captured_status(repo, &["merge", "other"]);
        assert_ne!(merge, 0, "the fixture merge should conflict");
        let refused = teardown(&dir, &wt, false, None).unwrap_err();
        assert!(
            matches!(&refused, MergeTeardownError::Refused { message } if message.contains("merge")),
            "{refused:?}"
        );
        assert!(
            repo.join(".git/MERGE_HEAD").exists(),
            "the user's merge was rolled back"
        );
    }

    fn git_captured_status(repo: &Path, args: &[&str]) -> i32 {
        crate::engine::git_cli::git_captured(repo, args)
            .unwrap()
            .status_code
    }

    #[test]
    fn a_parked_squash_refuses_the_next_merge_and_keeps_the_lane() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        // Plant the parked squash directly. The object-database path does not
        // leave one behind when its own commit is refused, and a checkout
        // pre-commit hook does not run for commit-tree.
        let planted = git_captured_status(repo, &["merge", "--squash", "feature-x"]);
        assert_eq!(planted, 0, "the fixture squash did not stage");
        assert_eq!(
            crate::engine::repo_op::detect_kind(repo).unwrap(),
            Some(crate::engine::repo_op::OperationKind::SquashMerge)
        );
        let before = rev(repo, "HEAD");
        let mut asked = Vec::new();
        let again = merge_and_teardown_worktree(
            repo.to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            true,
            None,
            &mut |args: &GateArgv<'_>| {
                asked.push(args.join(" "));
                Ok(())
            },
        )
        .unwrap_err();
        assert!(
            matches!(again, MergeTeardownError::SquashParked { .. }),
            "{again:?}"
        );
        assert!(asked.is_empty(), "a refused merge asked the gate {asked:?}");
        assert_eq!(rev(repo, "HEAD"), before);
        assert!(wt.path().join("feature.txt").exists() && branch_exists(repo, "feature-x"));
    }

    #[test]
    fn the_target_switched_since_provision_refuses_naming_both_branches() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        let base = rev(repo, "main");
        write_base_record(wt.path(), "main", &base).unwrap();
        crate::test_support::git_in(repo, &["switch", "-qc", "elsewhere"]);
        let refused = merge_and_teardown_worktree(
            repo.to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("elsewhere"),
            false,
            None,
            &mut allow_all,
        )
        .unwrap_err();
        let MergeTeardownError::BaseMismatch {
            message,
            base_branch,
            target_branch,
            ..
        } = &refused
        else {
            panic!("{refused:?}");
        };
        assert_eq!(
            (base_branch.as_str(), target_branch.as_str()),
            ("main", "elsewhere")
        );
        assert!(
            message.contains("main") && message.contains("elsewhere"),
            "{message}"
        );
        assert!(!repo.join("feature.txt").exists());
        assert!(wt.path().exists() && branch_exists(repo, "feature-x"));
    }

    #[test]
    fn a_target_rewritten_past_the_base_is_an_incompatible_merge_base() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        write_base_record(wt.path(), "main", &rev(repo, "main")).unwrap();
        crate::test_support::git_in(repo, &["commit", "-q", "--amend", "-m", "rewritten"]);
        let refused = teardown(&dir, &wt, false, None).unwrap_err();
        let MergeTeardownError::BaseMismatch { message, .. } = &refused else {
            panic!("{refused:?}");
        };
        assert!(message.contains("incompatible merge-base"), "{message}");
        assert!(!repo.join("feature.txt").exists());
        assert!(wt.path().exists() && branch_exists(repo, "feature-x"));
    }

    #[test]
    fn the_base_record_is_reported_and_an_unreadable_one_refuses() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        assert_eq!(read_base_record(wt.path()).unwrap(), None);
        let base = rev(repo, "main");
        write_base_record(wt.path(), "main", &base).unwrap();
        assert_eq!(
            read_base_record(wt.path()).unwrap(),
            Some(("main".to_string(), base.clone()))
        );
        let record = crate::engine::git_cli::resolve_git_dir(wt.path())
            .unwrap()
            .join(BASE_RECORD);
        std::fs::write(&record, "main\r\n").unwrap();
        let refused = teardown(&dir, &wt, false, None).unwrap_err();
        assert!(
            matches!(&refused, MergeTeardownError::Refused { message } if message.contains(BASE_RECORD)),
            "{refused:?}"
        );
        assert!(!repo.join("feature.txt").exists());

        std::fs::write(&record, format!("main\r\n{base}\r\n")).unwrap();
        let merged = teardown(&dir, &wt, false, None).unwrap();
        assert_eq!(merged.base_oid, Some(base));
    }

    #[test]
    fn a_lane_without_a_base_record_merges_with_no_base_reported() {
        let (dir, wt) = teardown_fixture(None);
        let merged = teardown(&dir, &wt, false, None).unwrap();
        assert_eq!(merged.base_oid, None);
    }

    /// The panel passes no target. On a repository whose default branch is
    /// `develop`, with no `main` or `master` at all, that is the resolved
    /// default, not a refusal for "main".
    #[test]
    fn a_null_target_merges_into_the_resolved_default() {
        let (dir, wt) = teardown_fixture_on(None, "develop");
        let merged = merge_and_teardown_worktree(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            None,
            false,
            None,
            &mut allow_all,
        )
        .expect("merged into the default branch");
        assert!(merged.merged);
        assert_eq!(merged.target_branch, "develop");
        assert!(dir.path().join("feature.txt").exists());
    }

    /// A destructive merge never guesses its target: a default that cannot be
    /// read, or that does not exist, refuses and leaves the lane whole.
    #[test]
    fn a_null_target_with_no_resolvable_default_is_refused() {
        let kept = |dir: &tempfile::TempDir, wt: &tempfile::TempDir| {
            assert!(wt.path().exists(), "the worktree was removed");
            assert!(
                branch_exists(dir.path(), "feature-x"),
                "the branch was deleted"
            );
            assert!(!dir.path().join("feature.txt").exists(), "something merged");
        };
        let merge = |dir: &tempfile::TempDir, wt: &tempfile::TempDir| {
            merge_and_teardown_worktree(
                dir.path().to_str().unwrap(),
                wt.path().to_str().unwrap(),
                None,
                false,
                None,
                &mut allow_all,
            )
        };

        let (dir, wt) = teardown_fixture_on(None, "develop");
        let refused = crate::engine::process::with_forced_spawn_failure_of(
            "refs/remotes/origin/HEAD",
            || merge(&dir, &wt),
        )
        .expect_err("an unreadable default is not a default");
        let MergeTeardownError::Refused { message } = &refused else {
            panic!("{refused:?}")
        };
        assert!(message.contains("forced by test"), "{message}");
        assert!(message.contains("Nothing was merged"), "{message}");
        kept(&dir, &wt);

        let (dir, wt) = teardown_fixture_on(None, "develop");
        git_text(dir.path(), &["branch", "-m", "develop", "x"]).unwrap();
        let refused = merge(&dir, &wt).expect_err("no default branch resolves");
        let MergeTeardownError::Refused { message } = &refused else {
            panic!("{refused:?}")
        };
        assert!(message.contains("name a target"), "{message}");
        assert!(branch_exists(dir.path(), "x"));
        assert!(wt.path().exists() && branch_exists(dir.path(), "feature-x"));
    }

    /// The listing measures every worktree against the same base the branch
    /// list does. With `develop` as the remote's default and a `main` on a
    /// different commit, the two used to disagree.
    #[test]
    fn worktree_divergence_equals_the_branch_list_against_develop() {
        let (main, _parent, linked) = repo_with_worktrees(1);
        let root = plain(main.path());
        git_in(&root, &["checkout", "-q", "-b", "develop"]);
        git_in(
            &root,
            &["commit", "-q", "--allow-empty", "-m", "develop moves"],
        );
        git_in(&root, &["checkout", "-q", "main"]);
        let develop = rev(&root, "develop");
        git_in(
            &root,
            &["remote", "add", "origin", "https://example.com/r.git"],
        );
        git_in(
            &root,
            &["update-ref", "refs/remotes/origin/develop", &develop],
        );
        git_in(
            &root,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/develop",
            ],
        );
        for n in 0..2 {
            std::fs::write(linked[0].join(format!("w{n}.txt")), "x").unwrap();
            git_in(&linked[0], &["add", "."]);
            git_in(&linked[0], &["commit", "-q", "-m", &format!("w{n}")]);
        }

        let branches = crate::engine::git_reader::GitReader::list_branches(root.to_str().unwrap())
            .expect("branches");
        let lane = branches
            .iter()
            .find(|b| b.name == "agent/00")
            .expect("lane listed");
        assert_eq!(lane.compared_to.as_deref(), Some("develop"));
        let expected = (lane.commits_ahead_of_base, lane.commits_behind_base);
        assert_eq!(expected, (2, 1));

        let measured = |list: &[WorktreeInfo]| {
            list.iter()
                .find(|w| w.branch.as_deref() == Some("agent/00"))
                .and_then(|w| w.main_divergence.clone())
                .map(|d| (d.ahead, d.behind))
        };
        let batched = list_worktrees(root.to_str().unwrap()).expect("list");
        assert_eq!(measured(&batched), Some(expected), "batched");
        // The same counts when the batch is refused and each worktree walks.
        let format = format!("--format=%(refname)%00%(ahead-behind:{develop})");
        let walked = crate::engine::process::with_forced_spawn_failure_of(&format, || {
            list_worktrees(root.to_str().unwrap())
        })
        .expect("list");
        assert_eq!(measured(&walked), Some(expected), "walked");
    }

    /// Adversarial L4: `batch_divergence` is fresh after each ref move, and a git
    /// that rejects the atom answers None with exactly one spawn.
    #[test]
    fn l4_batch_divergence_is_fresh_after_moves_and_none_without_a_retry() {
        let _held = crate::engine::ref_cache::retention();
        let (main, _parent, linked) = repo_with_worktrees(1);
        let root = plain(main.path());
        let truth = |base: &str, b: &str| {
            let c = rev_text(
                &root,
                &[
                    "rev-list",
                    "--left-right",
                    "--count",
                    &format!("{base}...{b}"),
                ],
            );
            let mut it = c.split_whitespace().map(|n| n.parse::<usize>().unwrap());
            let behind = it.next().unwrap();
            let ahead = it.next().unwrap();
            WorktreeDivergence { ahead, behind }
        };
        crate::engine::ref_cache::eager(|| {
            let ask = || {
                let base = rev(&root, "main");
                (
                    base.clone(),
                    batch_divergence(&root, &base, &["agent/00", "main"]).expect("a batch"),
                )
            };
            let check = |label: &str| {
                let (base, got) = ask();
                for b in ["agent/00", "main"] {
                    assert_eq!(got[b], truth(&base, b), "stale {b} after {label}");
                }
            };
            check("warm");
            check("warm again");
            std::fs::write(linked[0].join("x.txt"), "x").unwrap();
            git_in(&linked[0], &["add", "."]);
            git_in(&linked[0], &["commit", "-q", "-m", "x"]);
            check("a commit in the linked worktree");
            git_in(
                &root,
                &["commit", "-q", "--allow-empty", "-m", "main moves"],
            );
            check("the base moving");
            let tip = rev(&root, "agent/00");
            git_in(
                &root,
                &["update-ref", "refs/heads/agent/00", &rev(&root, "main")],
            );
            check("update-ref back to base");
            git_in(&root, &["pack-refs", "--all"]);
            check("pack-refs");
            git_in(&root, &["update-ref", "refs/heads/agent/00", &tip]);
            check("loose over packed");
        });
        let base = rev(&root, "main");
        let arg = format!("--format=%(refname)%00%(ahead-behind:{base})");
        let retries = || {
            crate::engine::process::spawn_log::spawns_in(&root)
                .iter()
                .filter(|argv| argv.iter().any(|a| a == "--format=%(refname)"))
                .count()
        };
        let before = retries();
        let got = crate::engine::process::with_forced_spawn_failure_of(&arg, || {
            batch_divergence(&root, &base, &["main"])
        });
        assert_eq!(got, None);
        assert_eq!(retries(), before, "no atom-less retry");
    }

    fn rev_text(repo: &Path, args: &[&str]) -> String {
        git_text(repo, args).unwrap().trim().to_string()
    }

    /// Pins `batch_divergence` on worktrees whose branches are diverged, one of
    /// them named with unicode, slashes and `@`: exact-name rows only, a
    /// namespace prefix and a missing branch absent, and `None` for a base git
    /// cannot measure.
    #[test]
    fn batch_divergence_pins_exact_branch_rows() {
        let (main, _parent, linked) = repo_with_worktrees(2);
        let root = plain(main.path());
        let odd = "w\u{fc}/\u{e7}@x";
        git_in(&root, &["branch", odd]);
        let odd_tree = _parent.path().join("odd-tree");
        git_in(
            &root,
            &["worktree", "add", "-q", odd_tree.to_str().unwrap(), odd],
        );
        for (tree, n) in [(&linked[0], 2), (&linked[1], 1), (&odd_tree, 3)] {
            for i in 0..n {
                std::fs::write(tree.join(format!("c{i}.txt")), "x").unwrap();
                git_in(tree, &["add", "."]);
                git_in(tree, &["commit", "-q", "-m", &format!("c{i}")]);
            }
        }
        std::fs::write(root.join("m.txt"), "x").unwrap();
        git_in(&root, &["add", "."]);
        git_in(&root, &["commit", "-q", "-m", "main moves"]);
        let base = rev(&root, "main");

        let asked = ["agent/00", "agent/01", odd, "main", "agent", "gone/branch"];
        let got = batch_divergence(&root, &base, &asked).expect("a batch");
        let pair = |a, b| WorktreeDivergence {
            ahead: a,
            behind: b,
        };
        let expected = HashMap::from([
            ("agent/00".to_string(), pair(2, 1)),
            ("agent/01".to_string(), pair(1, 1)),
            (odd.to_string(), pair(3, 1)),
            ("main".to_string(), pair(0, 0)),
        ]);
        assert_eq!(
            got, expected,
            "`agent` is a prefix and `gone/branch` absent"
        );
        assert_eq!(batch_divergence(&root, &base, &[]), Some(HashMap::new()));
        let missing = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(batch_divergence(&root, missing, &["main"]), None);
    }

    /// The test checkout's pre-commit guard, and the identity it refuses.
    fn guard_fixture_identity(repo: &Path) {
        std::fs::create_dir_all(repo.join(".githooks")).unwrap();
        std::fs::write(repo.join(".githooks/pre-commit"), "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::write(repo.join(".git/info/exclude"), ".githooks/\n").unwrap();
        // Not `test_support::git_in`, which refuses to persist this identity.
        git_text(repo, &["config", "user.name", "GitPulse Contract"]).unwrap();
        git_text(repo, &["config", "user.email", "contract@gitpulse.test"]).unwrap();
    }

    #[test]
    fn a_fixture_identity_is_refused_on_the_merge_commit_and_the_squash() {
        for squash in [false, true] {
            let (dir, wt) = teardown_fixture(None);
            let repo = dir.path();
            diverge_main(&dir);
            guard_fixture_identity(repo);
            let before = rev(repo, "main");
            let refused = teardown(&dir, &wt, squash, None).unwrap_err();
            assert!(
                matches!(&refused, MergeTeardownError::Refused { message } if message.contains("contract@gitpulse.test")),
                "squash {squash}: {refused:?}"
            );
            assert_eq!(
                rev(repo, "main"),
                before,
                "squash {squash}: a commit was made"
            );
            main_checkout_is_idle(repo);
            assert!(
                !repo.join("feature.txt").exists(),
                "squash {squash}: merged"
            );
            assert!(wt.path().exists() && branch_exists(repo, "feature-x"));
        }
    }

    #[test]
    fn a_diverged_plain_merge_makes_a_merge_commit_and_asks_the_gate_for_each_step() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        diverge_main(&dir);
        let wt_path = plain(wt.path()).to_string_lossy().to_string();
        let branch_tip = rev(wt.path(), "HEAD");
        let mut asked = Vec::new();
        let result = merge_and_teardown_worktree(
            repo.to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut |args: &GateArgv<'_>| {
                asked.push(args.join(" "));
                Ok(())
            },
        )
        .unwrap();
        // `git hook list` runs only on a git that has it (2.54+), once per commit hook.
        asked.retain(|a| !a.starts_with("hook list "));
        assert_eq!(asked.len(), 10, "{asked:?}");
        assert!(
            asked[0].starts_with("merge-tree --write-tree --name-only --no-messages -z "),
            "{asked:?}"
        );
        assert!(asked[1].starts_with("commit-tree "), "{asked:?}");
        assert_eq!(asked[1].matches(" -p ").count(), 2, "{asked:?}");
        assert!(
            asked[1].contains("Merge branch 'feature-x' into main"),
            "{asked:?}"
        );
        assert!(
            asked[2].starts_with("update-ref refs/heads/main "),
            "{asked:?}"
        );
        assert_there_and_back(&asked[2..8]);
        assert_eq!(asked[8], format!("worktree remove --force {wt_path}"));
        assert_eq!(asked[9], "branch -d feature-x");
        let parents = commit_parents(repo, "HEAD");
        assert_eq!(parents, vec![result.before_oid.clone(), branch_tip]);
        assert!(result.worktree_removed && result.branch_deleted);
        assert_ne!(
            result.after_oid.as_deref(),
            Some(result.before_oid.as_str())
        );
        assert!(repo.join("feature.txt").exists() && repo.join("main-only.txt").exists());
    }

    fn object_config(
        require_write_tree: bool,
        supported: bool,
    ) -> crate::engine::merge_tree::IntegrateConfig {
        crate::engine::merge_tree::IntegrateConfig {
            require_write_tree,
            write_tree: if supported {
                crate::engine::merge_tree::WriteTreeMode::ForceSupported
            } else {
                crate::engine::merge_tree::WriteTreeMode::ForceUnsupported
            },
        }
    }

    /// Main renames `foo` to `bar` while the lane adds a call to `foo`. The
    /// textual merge is clean and would not compile. The candidate is rejected
    /// and main is unchanged.
    #[test]
    fn a_red_candidate_is_never_merged() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        std::fs::write(repo.join("x.ts"), "function foo() { return 1; }\n").unwrap();
        std::fs::write(repo.join("y.ts"), "// callers\n").unwrap();
        crate::test_support::git_in(repo, &["add", "x.ts", "y.ts"]);
        crate::test_support::git_in(repo, &["commit", "-qm", "symbols"]);
        crate::test_support::git_in(wt.path(), &["merge", "-q", "--no-edit", "main"]);
        std::fs::write(repo.join("x.ts"), "function bar() { return 1; }\n").unwrap();
        crate::test_support::git_in(repo, &["commit", "-qam", "rename foo to bar"]);
        std::fs::write(wt.path().join("y.ts"), "foo();\n").unwrap();
        crate::test_support::git_in(wt.path(), &["commit", "-qam", "call foo"]);
        let before = rev(repo, "HEAD");
        let porcelain = git_text(repo, &["status", "--porcelain"]).unwrap();
        let mut verify = |path: &Path, _oid: &str| {
            let source = std::fs::read_to_string(path.join("x.ts")).unwrap_or_default();
            let caller = std::fs::read_to_string(path.join("y.ts")).unwrap_or_default();
            if caller.contains("foo(") && !source.contains("function foo") {
                Err("y.ts calls foo but x.ts no longer defines it".to_string())
            } else {
                Ok(())
            }
        };
        let refused = merge_and_teardown_configured(
            repo.to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            object_config(true, true),
            Some(&mut verify),
            &mut allow_all,
            &mut |_| {},
            &mut delete_dir_tree,
        )
        .unwrap_err();
        let MergeTeardownError::CandidateFailed { message, candidate } = refused else {
            panic!("{refused:?}");
        };
        assert!(message.contains("no longer defines"), "{message}");
        assert_eq!(
            git_text(repo, &["cat-file", "-t", &candidate])
                .unwrap()
                .trim(),
            "commit"
        );
        assert_ne!(candidate, before);
        assert_eq!(rev(repo, "HEAD"), before);
        assert_eq!(
            git_text(repo, &["status", "--porcelain"]).unwrap(),
            porcelain
        );
        assert!(std::fs::read_to_string(repo.join("x.ts"))
            .unwrap()
            .contains("function bar"));
        assert!(!std::fs::read_to_string(repo.join("y.ts"))
            .unwrap()
            .contains("foo("));
        main_checkout_is_idle(repo);
        assert!(wt.path().exists() && branch_exists(repo, "feature-x"));
        assert_eq!(
            list_worktrees(repo.to_str().unwrap()).unwrap().len(),
            2,
            "the scratch worktree was left registered"
        );
    }

    /// A verifier that accepts a combined tree lets the ref move, and the
    /// scratch checkout does not stay registered.
    #[test]
    fn an_accepted_candidate_is_merged_and_its_scratch_worktree_is_removed() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        diverge_main(&dir);
        let mut verify = |_path: &Path, _oid: &str| Ok(());
        let result = merge_and_teardown_configured(
            repo.to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            object_config(true, true),
            Some(&mut verify),
            &mut allow_all,
            &mut |_| {},
            &mut delete_dir_tree,
        )
        .unwrap();
        assert!(repo.join("feature.txt").exists());
        assert!(repo.join("main-only.txt").exists());
        assert!(result.worktree_removed);
        assert_eq!(list_worktrees(repo.to_str().unwrap()).unwrap().len(), 1);
        let listed = git_text(repo, &["worktree", "list", "--porcelain"]).unwrap();
        assert!(!listed.contains("gitpulse-candidate"), "{listed}");
    }

    /// One repository, three lanes: a clean integration, a textual conflict,
    /// and a candidate the verifier rejects. Each reports its own outcome and
    /// oid, and only the clean one moves main.
    #[test]
    fn three_lanes_report_merged_conflict_and_candidate_failed() {
        let (dir, clean) = teardown_fixture(None);
        let repo = dir.path();
        let tip = rev(clean.path(), "HEAD");
        let merged = teardown(&dir, &clean, false, None).unwrap();
        assert_eq!(merged.candidate_oid.as_deref(), Some(tip.as_str()));
        assert_eq!(
            git_text(repo, &["cat-file", "-t", &tip]).unwrap().trim(),
            "commit"
        );

        let conflict = tempfile::tempdir().unwrap();
        add_worktree_extended(
            repo.to_str().unwrap(),
            conflict.path().to_str().unwrap(),
            Some("feature-c"),
            None,
            false,
            false,
            false,
        )
        .unwrap();
        crate::test_support::trust_repo(conflict.path());
        std::fs::write(conflict.path().join("README.md"), "lane edit\n").unwrap();
        crate::test_support::git_in(conflict.path(), &["commit", "-qam", "lane edits README"]);
        std::fs::write(repo.join("README.md"), "main edit\n").unwrap();
        crate::test_support::git_in(repo, &["commit", "-qam", "main edits README"]);
        let before = rev(repo, "HEAD");
        let porcelain = git_text(repo, &["status", "--porcelain"]).unwrap();
        let refused = merge_and_teardown_worktree(
            repo.to_str().unwrap(),
            conflict.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut allow_all,
        )
        .unwrap_err();
        let MergeTeardownError::Conflict {
            paths, candidate, ..
        } = refused
        else {
            panic!("{refused:?}");
        };
        assert_eq!(paths, ["README.md"]);
        let tree = candidate.expect("a conflict names its tree");
        assert_eq!(
            git_text(repo, &["cat-file", "-t", &tree]).unwrap().trim(),
            "tree"
        );
        assert_eq!(rev(repo, "HEAD"), before);
        assert_eq!(
            git_text(repo, &["status", "--porcelain"]).unwrap(),
            porcelain
        );
        main_checkout_is_idle(repo);
        assert!(conflict.path().exists() && branch_exists(repo, "feature-c"));

        let red = tempfile::tempdir().unwrap();
        add_worktree_extended(
            repo.to_str().unwrap(),
            red.path().to_str().unwrap(),
            Some("feature-r"),
            None,
            false,
            false,
            false,
        )
        .unwrap();
        crate::test_support::trust_repo(red.path());
        std::fs::write(red.path().join("red.txt"), "red\n").unwrap();
        crate::test_support::git_in(red.path(), &["add", "red.txt"]);
        crate::test_support::git_in(red.path(), &["commit", "-qm", "red"]);
        let before = rev(repo, "HEAD");
        let mut verify = |_path: &Path, oid: &str| Err(format!("red {oid}"));
        let refused = merge_and_teardown_configured(
            repo.to_str().unwrap(),
            red.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            object_config(true, true),
            Some(&mut verify),
            &mut allow_all,
            &mut |_| {},
            &mut delete_dir_tree,
        )
        .unwrap_err();
        let MergeTeardownError::CandidateFailed { candidate, message } = refused else {
            panic!("{refused:?}");
        };
        assert!(message.contains(&candidate), "{message}");
        assert_eq!(
            git_text(repo, &["cat-file", "-t", &candidate])
                .unwrap()
                .trim(),
            "commit"
        );
        assert_eq!(rev(repo, "HEAD"), before);
        assert!(!repo.join("red.txt").exists());
        main_checkout_is_idle(repo);
        assert!(red.path().exists() && branch_exists(repo, "feature-r"));
    }

    /// The compare-and-swap loses when the target moves after the candidate
    /// was built. The attacker's tip stays; the candidate is not the tip.
    #[test]
    fn a_target_that_moves_during_the_compare_and_swap_is_refused() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path().to_path_buf();
        diverge_main(&dir);
        let before = rev(&repo, "HEAD");
        let refused = merge_and_teardown_worktree(
            repo.to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut |argv: &GateArgv<'_>| {
                if argv.first() == Some(&"update-ref") {
                    crate::test_support::git_in(
                        &repo,
                        &["commit", "-q", "--allow-empty", "-m", "raced"],
                    );
                }
                Ok(())
            },
        )
        .unwrap_err();
        let MergeTeardownError::Refused { message } = refused else {
            panic!("{refused:?}");
        };
        assert!(
            message.contains("nothing was written to refs/heads/main"),
            "{message}"
        );
        assert_ne!(rev(&repo, "refs/heads/main"), before);
        let landed = git_text(&repo, &["ls-tree", "-r", "--name-only", "refs/heads/main"]).unwrap();
        assert!(
            !landed.lines().any(|line| line == "feature.txt"),
            "{landed}"
        );
        assert!(!repo.join("feature.txt").exists());
        main_checkout_is_idle(&repo);
        assert!(wt.path().exists() && branch_exists(&repo, "feature-x"));
    }

    /// Data safety: a pre_merge hook that fails stops the integration before
    /// any object is written or any ref is moved, and the lane is kept.
    #[cfg(unix)]
    #[test]
    fn a_failed_pre_merge_hook_writes_no_commit_and_moves_no_ref() {
        let (dir, wt) = teardown_fixture(Some(
            r#"{"worktree":{"pre_merge":["echo not today >&2; exit 3"]}}"#,
        ));
        let repo = dir.path();
        diverge_main(&dir);
        let main_before = rev(repo, "refs/heads/main");
        let lane_before = rev(repo, "refs/heads/feature-x");
        let mut gated: Vec<String> = Vec::new();
        let refused = merge_and_teardown_worktree(
            repo.to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut |argv: &GateArgv<'_>| {
                gated.push(argv.join(" "));
                Ok(())
            },
        )
        .unwrap_err();
        assert!(format!("{refused:?}").contains("pre_merge"), "{refused:?}");
        assert_eq!(rev(repo, "refs/heads/main"), main_before);
        assert_eq!(rev(repo, "refs/heads/feature-x"), lane_before);
        assert!(
            !gated.iter().any(|a| a.starts_with("merge-tree")
                || a.starts_with("commit-tree")
                || a.starts_with("update-ref")),
            "{gated:?}"
        );
        // The hook run records itself in an untracked ledger; tracked files and
        // the merge control files are what an integration would have touched.
        let tracked = git_text(repo, &["status", "--porcelain", "--untracked-files=no"]).unwrap();
        assert!(tracked.trim().is_empty(), "{tracked}");
        let git_dir = crate::engine::git_cli::resolve_git_dir(repo).unwrap();
        for control in ["MERGE_HEAD", "SQUASH_MSG", "MERGE_MSG"] {
            assert!(!git_dir.join(control).exists(), "{control} was left behind");
        }
        assert!(wt.path().exists() && branch_exists(repo, "feature-x"));
    }

    /// Data safety: a conflicting merge-tree never reaches commit-tree or
    /// update-ref, so no ref moves and both tips stay reachable.
    #[test]
    fn a_conflicting_merge_tree_never_reaches_commit_tree_or_update_ref() {
        let (dir, wt) = conflicting_fixture();
        let repo = dir.path();
        let main_before = rev(repo, "refs/heads/main");
        let lane_before = rev(repo, "refs/heads/feature-x");
        let mut gated: Vec<String> = Vec::new();
        let refused = merge_and_teardown_worktree(
            repo.to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut |argv: &GateArgv<'_>| {
                gated.push(argv.join(" "));
                Ok(())
            },
        )
        .unwrap_err();
        assert!(
            matches!(refused, MergeTeardownError::Conflict { .. }),
            "{refused:?}"
        );
        assert!(
            gated.iter().any(|a| a.starts_with("merge-tree")),
            "{gated:?}"
        );
        assert!(
            !gated
                .iter()
                .any(|a| a.starts_with("commit-tree") || a.starts_with("update-ref")),
            "{gated:?}"
        );
        assert_eq!(rev(repo, "refs/heads/main"), main_before);
        assert_eq!(rev(repo, "refs/heads/feature-x"), lane_before);
        main_checkout_is_idle(repo);
    }

    /// The wave will not fall back to merging in the checkout.
    #[test]
    fn the_wave_refuses_when_merge_tree_cannot_write() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        let before = rev(repo, "HEAD");
        let porcelain = git_text(repo, &["status", "--porcelain"]).unwrap();
        let mut asked = Vec::new();
        let refused = merge_and_teardown_configured(
            repo.to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            object_config(true, false),
            None,
            &mut |argv: &GateArgv<'_>| {
                asked.push(argv.join(" "));
                Ok(())
            },
            &mut |_| {},
            &mut delete_dir_tree,
        )
        .unwrap_err();
        let message = refused.to_string();
        assert!(message.contains("merge-tree --write-tree"), "{message}");
        assert!(message.contains("Nothing was merged"), "{message}");
        assert!(asked.is_empty(), "{asked:?}");
        assert_eq!(rev(repo, "HEAD"), before);
        assert_eq!(
            git_text(repo, &["status", "--porcelain"]).unwrap(),
            porcelain
        );
        assert!(wt.path().exists() && branch_exists(repo, "feature-x"));
    }

    /// The panel, on the same git, takes the in-checkout path and says so.
    #[test]
    fn an_older_git_merges_in_the_checkout_and_says_so() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        let mut asked = Vec::new();
        let result = merge_and_teardown_configured(
            repo.to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            object_config(false, false),
            None,
            &mut |argv: &GateArgv<'_>| {
                asked.push(argv.join(" "));
                Ok(())
            },
            &mut |_| {},
            &mut delete_dir_tree,
        )
        .unwrap();
        assert!(result.checkout_fallback && result.checkout_advanced);
        assert_eq!(result.candidate_oid, None);
        let note = result.checkout_note.expect("the fallback is visible");
        assert!(note.contains("merged in the checkout"), "{note}");
        assert!(note.contains("merge-tree --write-tree"), "{note}");
        assert_eq!(asked[0], merge_teardown_argv("feature-x", false).join(" "));
        assert!(repo.join("feature.txt").exists());
        assert!(!wt.path().exists());
    }

    /// A lane whose base the default branch has moved past still lands, as a
    /// merge commit or a squash, instead of stopping because it is not a
    /// fast-forward.
    #[test]
    fn a_lane_integrates_after_the_default_branch_moves() {
        for squash in [false, true] {
            let (dir, wt) = teardown_fixture(None);
            let repo = dir.path();
            let base = rev(repo, "main");
            write_base_record(wt.path(), "main", &base).unwrap();
            let branch_tip = rev(wt.path(), "HEAD");
            diverge_main(&dir);
            let result = teardown(&dir, &wt, squash, None).expect("integrated");
            assert!(result.merged && result.checkout_advanced && !result.checkout_fallback);
            assert!(repo.join("feature.txt").exists() && repo.join("main-only.txt").exists());
            let parents = commit_parents(repo, "HEAD");
            if squash {
                assert_eq!(parents, vec![result.before_oid.clone()], "squash");
            } else {
                assert_eq!(
                    parents,
                    vec![result.before_oid.clone(), branch_tip],
                    "merge"
                );
            }
        }
    }

    /// Removal that git refuses (a locked worktree) after a merge that landed:
    /// the merge is reported, the worktree and branch are kept with reasons,
    /// and the removal was tried [`MAX_REMOVE_ATTEMPTS`] times, waiting
    /// [`REMOVE_BACKOFF`] between — on a clock the test supplies.
    #[test]
    fn a_removal_that_keeps_failing_is_retried_a_bounded_number_of_times() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        crate::test_support::git_in(repo, &["worktree", "lock", wt.path().to_str().unwrap()]);
        let mut waits = Vec::new();
        let result = merge_and_teardown_with(
            repo.to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut allow_all,
            &mut |wait| waits.push(wait),
        )
        .expect("a landed merge is not reported as a failure");
        assert!(result.merged && !result.worktree_removed && !result.branch_deleted);
        let reason = result
            .removal_error
            .expect("the removal says why it failed");
        assert!(
            reason.contains(&format!("after {MAX_REMOVE_ATTEMPTS} attempts")),
            "{reason}"
        );
        assert!(result.branch_error.is_some(), "a kept branch must say why");
        assert_eq!(
            waits, REMOVE_BACKOFF,
            "the retries did not back off as specified"
        );
        assert!(repo.join("feature.txt").exists(), "the merge was undone");
        assert!(wt.path().exists() && branch_exists(repo, "feature-x"));
    }

    /// A removal that fails once and then works leaves nothing behind, and a
    /// directory already gone is pruned rather than failed.
    #[test]
    fn a_worktree_directory_that_is_already_gone_is_pruned() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        std::fs::remove_dir_all(wt.path()).unwrap();
        let mut waits = Vec::new();
        remove_with_retry(repo, wt.path().to_str().unwrap(), &mut |wait| {
            waits.push(wait)
        })
        .unwrap();
        assert!(waits.is_empty(), "a vanished directory was waited for");
        assert_eq!(list_worktrees(repo.to_str().unwrap()).unwrap().len(), 1);
    }

    /// The defect: the record of a worktree made with `--relative-paths` was
    /// looked for under the process's own directory, so it was never found and a
    /// lane whose directory had vanished could not be unregistered.
    #[test]
    fn a_record_with_a_relative_or_absolute_pointer_names_its_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main", "."]);
        crate::test_support::git_in(&repo, &["commit", "--allow-empty", "-m", "base"]);
        for id in ["relative", "absolute"] {
            let lane = dir.path().join(id);
            crate::test_support::git_in(
                &repo,
                &["worktree", "add", "--detach", lane.to_str().unwrap()],
            );
            let record = repo.join(".git/worktrees").join(id);
            // Written here, so the test does not depend on the git version or
            // on which form it defaults to.
            let pointer = match id {
                "relative" => PathBuf::from("../../../..").join(id).join(".git"),
                _ => dir.path().canonicalize().unwrap().join(id).join(".git"),
            };
            std::fs::write(record.join("gitdir"), format!("{}\n", pointer.display())).unwrap();
            std::fs::remove_dir_all(&lane).unwrap();
            let found = find_own_worktree_record(&repo, lane.to_str().unwrap()).unwrap();
            assert_eq!(
                found.map(|r| r.canonicalize().unwrap()),
                Some(record.canonicalize().unwrap()),
                "{id}"
            );
        }
        let stranger = dir.path().join("stranger");
        assert_eq!(
            find_own_worktree_record(&repo, stranger.to_str().unwrap()).unwrap(),
            None
        );
    }

    #[test]
    fn a_locked_lane_whose_directory_is_gone_is_reported_not_unregistered() {
        let (dir, wt) = teardown_fixture(None);
        crate::test_support::git_in(
            dir.path(),
            &["worktree", "lock", wt.path().to_str().unwrap()],
        );
        std::fs::remove_dir_all(wt.path()).unwrap();
        let refused =
            remove_with_retry(dir.path(), wt.path().to_str().unwrap(), &mut |_| {}).unwrap_err();
        assert!(
            refused.contains("locked"),
            "{refused}",
            refused = refused.message()
        );
        assert_eq!(
            list_worktrees(dir.path().to_str().unwrap()).unwrap().len(),
            2,
            "the locked lane's record was removed"
        );
    }

    #[test]
    fn the_result_and_every_error_serialize_to_the_contract_shape() {
        let keys = |value: &serde_json::Value| -> Vec<String> {
            let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
            keys.sort();
            keys
        };
        let result = MergeTeardownResult {
            merged: true,
            merged_branch: "feature-x".into(),
            target_branch: "main".into(),
            commits_merged: 1,
            before_oid: "a".repeat(40),
            after_oid: Some("b".repeat(40)),
            base_oid: None,
            worktree_removed: false,
            removal_error: Some("locked".into()),
            branch_deleted: false,
            branch_error: Some("kept".into()),
            hook_error: None,
            hook_notice: None,
            cleanup_error: None,
            sweep_problems: Vec::new(),
            candidate_oid: Some("c".repeat(40)),
            checkout_advanced: true,
            checkout_fallback: false,
            checkout_note: Some("checkout not advanced".into()),
        };
        let value = serde_json::to_value(&result).unwrap();
        assert_eq!(
            keys(&value),
            [
                "after_oid",
                "base_oid",
                "before_oid",
                "branch_deleted",
                "branch_error",
                "candidate_oid",
                "checkout_advanced",
                "checkout_fallback",
                "checkout_note",
                "cleanup_error",
                "commits_merged",
                "hook_error",
                "hook_notice",
                "merged",
                "merged_branch",
                "removal_error",
                "sweep_problems",
                "target_branch",
                "worktree_removed",
            ]
        );
        assert_eq!(value["base_oid"], serde_json::Value::Null);
        assert_eq!(
            serde_json::from_value::<MergeTeardownResult>(value.clone()).unwrap(),
            result
        );
        // A result written before these fields existed still decodes.
        let mut slim = value;
        for key in [
            "candidate_oid",
            "checkout_advanced",
            "checkout_fallback",
            "checkout_note",
        ] {
            slim.as_object_mut().unwrap().remove(key);
        }
        let decoded = serde_json::from_value::<MergeTeardownResult>(slim).unwrap();
        assert_eq!(decoded.candidate_oid, None);
        assert!(!decoded.checkout_advanced && !decoded.checkout_fallback);
        assert_eq!(decoded.checkout_note, None);

        let cases: Vec<(MergeTeardownError, &str, Vec<&str>)> = vec![
            (
                MergeTeardownError::Conflict {
                    message: "m".into(),
                    paths: vec!["a".into()],
                    total: 1,
                    rolled_back: true,
                    rollback_error: None,
                    candidate: None,
                },
                "conflict",
                vec![
                    "candidate",
                    "code",
                    "message",
                    "paths",
                    "rollback_error",
                    "rolled_back",
                    "total",
                ],
            ),
            (
                MergeTeardownError::CandidateFailed {
                    message: "m".into(),
                    candidate: "c".repeat(40),
                },
                "candidate_failed",
                vec!["candidate", "code", "message"],
            ),
            (
                MergeTeardownError::Moved {
                    message: "m".into(),
                    branch: "b".into(),
                    expected: "e".into(),
                    actual: "a".into(),
                },
                "moved",
                vec!["actual", "branch", "code", "expected", "message"],
            ),
            (
                MergeTeardownError::BaseMismatch {
                    message: "m".into(),
                    base_branch: "x".into(),
                    target_branch: "y".into(),
                    base_oid: "o".into(),
                },
                "base_mismatch",
                vec![
                    "base_branch",
                    "base_oid",
                    "code",
                    "message",
                    "target_branch",
                ],
            ),
            (
                MergeTeardownError::SquashParked {
                    message: "m".into(),
                },
                "squash_parked",
                vec!["code", "message"],
            ),
            (
                MergeTeardownError::from("m".to_string()),
                "refused",
                vec!["code", "message"],
            ),
        ];
        for (error, code, expected_keys) in cases {
            let value = serde_json::to_value(&error).unwrap();
            assert_eq!(value["code"], code);
            assert_eq!(keys(&value), expected_keys, "{code}");
            assert_eq!(error.to_string(), "m");
            assert_eq!(
                serde_json::from_value::<MergeTeardownError>(value).unwrap(),
                error
            );
        }
    }

    /// A leftover `SQUASH_MSG` over an index that cannot be read is a read
    /// failure to report, not a squash known to be parked.
    #[test]
    fn an_unreadable_index_under_a_squash_message_is_reported_as_unreadable() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        std::fs::write(
            repo.join(".git/SQUASH_MSG"),
            "Squashed commit of the following:\n",
        )
        .unwrap();
        std::fs::write(repo.join(".git/index"), b"not an index").unwrap();
        let refused = teardown(&dir, &wt, false, None).unwrap_err();
        let MergeTeardownError::Refused { message } = &refused else {
            panic!("{refused:?}");
        };
        assert!(
            message.contains("could not be read")
                && message.contains("could not tell whether a squash is staged"),
            "{message}"
        );
        assert!(!message.contains("is parked"), "{message}");
    }

    fn spawned_with(cwds: &[PathBuf], needle: &str) -> usize {
        cwds.iter()
            .flat_map(|cwd| crate::engine::process::spawn_log::spawns_in(cwd))
            .filter(|argv| argv.iter().any(|arg| arg == needle))
            .count()
    }

    /// Unfiltered status reads of `cwds` by either backend: a `git status`
    /// child, or an in-process `gix` read ([`status_reads`]). Counting only
    /// children reads zero once the read moved in-process; a read that fell
    /// back to git is counted once, by its child.
    fn status_reads_with(cwds: &[PathBuf]) -> usize {
        let in_process = cwds
            .iter()
            .flat_map(|cwd| status_reads::in_dir(cwd))
            .filter(|(backend, _)| *backend == status_reads::StatusBackend::Gix)
            .count();
        spawned_with(cwds, "status") + in_process
    }

    /// The default-base lookup is a property of the repository: one per
    /// listing, not two processes for every worktree.
    #[test]
    fn a_full_listing_looks_up_main_once_whatever_the_worktree_count() {
        let (main, _parent, linked) = repo_with_worktrees(5);
        let root = plain(main.path());
        let before_lookups = crate::engine::git_reader::default_base_computations_in(&root);
        let listed = list_worktrees(root.to_str().unwrap()).expect("list");
        assert_eq!(listed.len(), 6);
        let mut cwds = linked.clone();
        cwds.push(root.clone());
        assert_eq!(spawned_with(&cwds, "--verify"), 0, "per-worktree probes");
        assert_eq!(
            spawned_with(&cwds, "rev-list"),
            0,
            "per-worktree divergence walks"
        );
        // Default-base computation runs once (and its symref runs in-process
        // via gix_refs with 0 subprocess spawns).
        assert_eq!(
            crate::engine::git_reader::default_base_computations_in(&root) - before_lookups,
            1,
            "expected exactly one default-base lookup"
        );
        assert_eq!(
            spawned_with(std::slice::from_ref(&root), "refs/remotes/origin/HEAD"),
            0,
            "default-base symref runs in-process"
        );
        // And what it measures is what git measures.
        for info in &listed[1..] {
            let branch = info.branch.as_deref().unwrap();
            let counts = crate::engine::git_cli::git_text(
                &root,
                &[
                    "rev-list",
                    "--left-right",
                    "--count",
                    &format!("main...{branch}"),
                ],
            )
            .unwrap();
            let mut parts = counts.split_whitespace();
            let behind: usize = parts.next().unwrap().parse().unwrap();
            let ahead: usize = parts.next().unwrap().parse().unwrap();
            let measured = info.main_divergence.as_ref().expect("measured");
            assert_eq!((measured.ahead, measured.behind), (ahead, behind));
            assert_eq!(info.scan_note, None);
        }
    }

    /// When the batch cannot answer (an older git rejects the atom), each
    /// worktree measures itself and the numbers are the same.
    #[test]
    fn a_batch_that_cannot_answer_falls_back_to_each_worktrees_own_walk() {
        let (main, _parent, linked) = repo_with_worktrees(3);
        let root = plain(main.path());
        // Two commits on one agent branch, so the counts are not all zero.
        for n in 0..2 {
            std::fs::write(linked[1].join(format!("w{n}.txt")), "x").unwrap();
            git_in(&linked[1], &["add", "."]);
            git_in(&linked[1], &["commit", "-q", "-m", &format!("w{n}")]);
        }
        let batched = list_worktrees(root.to_str().unwrap()).expect("list");
        let format = format!(
            "--format=%(refname)%00%(ahead-behind:{})",
            rev(&root, "main")
        );
        let before = spawned_with(std::slice::from_ref(&root), "rev-list");
        let walked = crate::engine::process::with_forced_spawn_failure_of(&format, || {
            list_worktrees(root.to_str().unwrap())
        })
        .expect("list");
        assert_eq!(
            spawned_with(std::slice::from_ref(&root), "rev-list") - before,
            3,
            "one walk per agent worktree"
        );
        let counts = |list: &[WorktreeInfo]| -> Vec<Option<WorktreeDivergence>> {
            list.iter().map(|w| w.main_divergence.clone()).collect()
        };
        assert_eq!(counts(&batched), counts(&walked));
        assert_eq!(
            batched[2].main_divergence,
            Some(WorktreeDivergence {
                ahead: 2,
                behind: 0
            })
        );
    }

    /// `refs/heads/main/x` is matched by the `refs/heads/main` pattern but is
    /// not a branch named main; master is the base then, and `trunk` once
    /// master is renamed. (Re-homed from the deleted main-probe helper: the exact-name
    /// rule now lives in the default base the worktree listing reads.)
    #[test]
    fn main_is_an_exact_branch_name_not_a_prefix() {
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-q", "-b", "master"]);
        git_in(dir.path(), &["commit", "-q", "--allow-empty", "-m", "base"]);
        git_in(dir.path(), &["branch", "main/feature"]);
        let root = plain(dir.path());
        let named = |repo: &Path| {
            crate::engine::git_reader::compute_default_base(repo)
                .base
                .map(|(name, _)| name)
        };
        assert_eq!(named(&root).as_deref(), Some("master"));
        git_in(dir.path(), &["branch", "-q", "-m", "master", "trunk"]);
        assert_eq!(named(&root).as_deref(), Some("trunk"));
    }

    /// A lookup that could not run is named on every worktree it would have
    /// measured, not read as "no default branch".
    #[test]
    fn a_failed_main_lookup_is_named_on_the_worktrees_it_left_unmeasured() {
        let (main, _parent, _linked) = repo_with_worktrees(2);
        let root = plain(main.path());
        let listed = crate::engine::process::with_forced_spawn_failure_of("for-each-ref", || {
            list_worktrees(root.to_str().unwrap())
        })
        .expect("list");
        // Without the base no branch is known to be it, so the primary
        // checkout is unmeasured too and says why (it used to be exempt as
        // "main itself", a name this no longer assumes).
        assert_eq!(listed[0].main_divergence, None);
        let primary = listed[0].scan_note.as_deref().unwrap_or_default();
        assert!(primary.contains("forced by test"), "{primary}");
        for info in &listed[1..] {
            assert_eq!(info.main_divergence, None);
            let note = info.scan_note.as_deref().unwrap_or_default();
            assert!(note.contains("forced by test"), "{note}");
        }
    }

    /// Each depth runs what it reads and nothing past it.
    #[test]
    fn each_scan_depth_spawns_only_what_it_measures() {
        let (main, _parent, linked) = repo_with_worktrees(3);
        let root = plain(main.path());
        let mut cwds = linked.clone();
        cwds.push(root.clone());

        let listing = list_worktrees_scanned(root.to_str().unwrap(), ScanDepth::Listing).unwrap();
        assert!(listing.iter().all(|w| w.dirty_files.is_none()));
        assert_eq!(status_reads_with(&cwds), 0);

        let dirty = list_worktrees_scanned(root.to_str().unwrap(), ScanDepth::Dirty).unwrap();
        assert!(dirty.iter().all(|w| w.dirty_files == Some(0)));
        assert!(dirty
            .iter()
            .all(|w| w.diff_stat.is_none() && w.main_divergence.is_none()));
        assert_eq!(status_reads_with(&cwds), 4);
        let diffs = |dir: &PathBuf| read_log::reads_of(read_log::Kind::DiffStat, dir);
        assert_eq!(cwds.iter().map(diffs).sum::<usize>(), 0);
        assert_eq!(spawned_with(&cwds, "rev-list"), 0);
        assert_eq!(spawned_with(&cwds, "for-each-ref"), 0);
    }

    /// Portless's `routes.json` is the machine's, not a worktree's: a full
    /// listing reads it once however many worktrees it scans, a lighter one
    /// not at all, and each route still lands on the worktree it names.
    #[test]
    fn a_listing_reads_the_portless_routes_once_whatever_the_worktree_count() {
        let (main, _parent, _linked) = repo_with_worktrees(3);
        let root = plain(main.path());
        let state = tempfile::tempdir().unwrap();
        std::fs::write(
            state.path().join("routes.json"),
            r#"[{"hostname": "agent-01.app.localhost", "port": 4301},
                {"hostname": "agent-0.app.localhost", "port": 4302}]"#,
        )
        .unwrap();
        let serial = crate::test_support::env::env_serial();
        let _env =
            crate::test_support::env::bind_env(&serial).set("PORTLESS_STATE_DIR", state.path());

        let lighter = list_worktrees_scanned(root.to_str().unwrap(), ScanDepth::Dirty).unwrap();
        assert!(lighter.iter().all(|w| w.active_routes.is_empty()));
        assert_eq!(
            crate::engine::portless::read_log::routes_reads(state.path()),
            0
        );

        let full = list_worktrees(root.to_str().unwrap()).expect("list");
        assert_eq!(full.len(), 4);
        assert_eq!(
            crate::engine::portless::read_log::routes_reads(state.path()),
            1,
            "one read for {} worktrees",
            full.len()
        );
        let claimed: Vec<(Option<&str>, Vec<&str>)> = full
            .iter()
            .map(|w| {
                (
                    w.branch.as_deref(),
                    w.active_routes
                        .iter()
                        .filter(|r| r.is_portless)
                        .map(|r| r.hostname.as_str())
                        .collect::<Vec<_>>(),
                )
            })
            .filter(|(_, routes)| !routes.is_empty())
            .collect();
        assert_eq!(
            claimed,
            vec![(Some("agent/01"), vec!["agent-01.app.localhost"])]
        );
    }

    /// A 50-worktree `ScanDepth::Full` listing must batch fallback port probes
    /// into the snapshot under `PROBE_BUDGET`, run zero probes inside `detect`,
    /// and run zero live TCP probes on a warm rescan within the probe cache TTL.
    #[test]
    fn a_50_worktree_full_listing_batches_caches_and_runs_zero_detect_probes() {
        let (main, _parent, _linked) = repo_with_worktrees(49);
        let root = plain(main.path());
        let state = tempfile::tempdir().unwrap();
        let serial = crate::test_support::env::env_serial();
        let _env =
            crate::test_support::env::bind_env(&serial).set("PORTLESS_STATE_DIR", state.path());

        crate::engine::portless::clear_probe_cache();
        crate::engine::portless::probe_log::reset();

        let cold = list_worktrees_scanned(root.to_str().unwrap(), ScanDepth::Full).expect("cold");
        assert_eq!(cold.len(), 50);
        assert_eq!(
            crate::engine::portless::probe_log::detect_probes(),
            0,
            "ScanDepth::Full must not run uncached probes inside PortlessSnapshot::detect"
        );

        let distinct_ports: std::collections::HashSet<u16> = cold
            .iter()
            .filter_map(|w| {
                let candidate = w
                    .branch
                    .as_deref()
                    .map(str::trim)
                    .filter(|b| !b.is_empty())
                    .map(str::to_owned)
                    .or_else(|| {
                        std::path::Path::new(&w.path)
                            .file_name()
                            .map(|f| f.to_string_lossy().into_owned())
                    })
                    .unwrap_or_default();
                (!candidate.is_empty()).then(|| crate::engine::portless::hash_port(&candidate))
            })
            .collect();
        let cold_probes = crate::engine::portless::probe_log::live_probes();
        assert!(
            cold_probes > 0 && cold_probes <= distinct_ports.len(),
            "expected cold probes in 1..={}, got {cold_probes}",
            distinct_ports.len()
        );
        assert_eq!(
            crate::engine::portless::read_log::routes_reads(state.path()),
            1
        );

        // Second full scan immediately within TTL must run 0 live TCP probes.
        crate::engine::portless::probe_log::reset();
        let warm = list_worktrees_scanned(root.to_str().unwrap(), ScanDepth::Full).expect("warm");
        assert_eq!(warm.len(), 50);
        assert_eq!(
            crate::engine::portless::probe_log::detect_probes(),
            0,
            "warm scan must not probe inside detect"
        );
        assert_eq!(
            crate::engine::portless::probe_log::live_probes(),
            0,
            "warm scan within probe cache TTL must run 0 live TCP probes"
        );
    }

    /// Filling in one worktree scans that worktree only.
    #[test]
    fn scanning_one_listed_worktree_leaves_its_siblings_alone() {
        let (main, _parent, linked) = repo_with_worktrees(2);
        std::fs::write(linked[1].join("new.txt"), "x").unwrap();
        let mut listed = list_worktrees_lite(main.path().to_str().unwrap()).unwrap();
        let mut target = listed.remove(2);
        scan_dirty(&mut target);
        assert_eq!(target.dirty_files, Some(1));
        assert_eq!(target.scan_note, None);
        let others = [plain(main.path()), linked[0].clone()];
        assert_eq!(status_reads_with(&others), 0);
        assert_eq!(status_reads_with(std::slice::from_ref(&linked[1])), 1);
    }

    /// The wire names are the variant names in lowercase, and nothing else:
    /// a misspelt depth is refused rather than read as some other depth.
    #[test]
    fn scan_depth_reads_only_its_own_lowercase_names() {
        let read = |text: &str| serde_json::from_str::<ScanDepth>(text);
        assert_eq!(read(r#""listing""#).unwrap(), ScanDepth::Listing);
        assert_eq!(read(r#""dirty""#).unwrap(), ScanDepth::Dirty);
        assert_eq!(read(r#""full""#).unwrap(), ScanDepth::Full);
        for wrong in [r#""Dirty""#, r#""deep""#, r#""""#, "1", "null"] {
            assert!(read(wrong).is_err(), "{wrong} was accepted");
        }
    }

    /// Reads of `root`'s worktree list so far, in-process or by `git`.
    fn listings_in(root: &Path) -> usize {
        read_log::reads_of(read_log::Kind::Listing, root)
    }

    /// The counter the sharing tests rely on moves by one for either route.
    #[test]
    fn a_read_of_the_worktree_list_is_counted_once_by_either_route() {
        let (main, _parent, _linked) = repo_with_worktrees(1);
        let root = plain(main.path());
        let read = || {
            let before = listings_in(&root);
            let (entries, labels) =
                crate::engine::process::spawn_labels_during(|| read_worktree_entries(&root));
            assert_eq!(entries.expect("listed").len(), 2);
            (listings_in(&root) - before, labels.len())
        };
        let in_process = || read_log::in_process(read_log::Kind::Listing, &root).len();
        let before = in_process();
        assert_eq!(read(), (1, 0), "in-process: one read, no git");
        assert_eq!(in_process() - before, 1);
        // A configured core.worktree is a layout the in-process reader leaves to git.
        git_in(&root, &["config", "core.worktree", root.to_str().unwrap()]);
        assert_eq!(read(), (1, 1), "through git: one read, one process");
        assert_eq!(
            in_process() - before,
            1,
            "a child is not an in-process read"
        );
    }

    /// Whether a listing of `root` is gathering callers right now.
    fn gathering(root: &Path) -> bool {
        let key = FlightKey {
            repo: validate_repo(root.to_str().unwrap()).unwrap(),
            class: crate::engine::process::current_admission(),
        };
        let lanes = flight_lanes().lock().unwrap();
        lanes.get(&key).is_some_and(|lane| lane.open.is_some())
    }

    /// How many callers share the listing of `root` that is gathering.
    fn sharing(root: &Path) -> usize {
        let key = FlightKey {
            repo: validate_repo(root.to_str().unwrap()).unwrap(),
            class: crate::engine::process::current_admission(),
        };
        let lanes = flight_lanes().lock().unwrap();
        // The lane and the leader hold one reference each; every joiner, one.
        lanes
            .get(&key)
            .and_then(|lane| lane.open.as_ref())
            .map_or(0, |open| Arc::strong_count(open) - 1)
    }

    fn as_json(listed: &[WorktreeInfo]) -> serde_json::Value {
        serde_json::to_value(listed).unwrap()
    }

    fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
        let started = std::time::Instant::now();
        while !ready() {
            assert!(
                started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(10)),
                "never {what}"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Starts a listing that gathers for `window` before reading.
    fn lead(
        root: &Path,
        depth: ScanDepth,
        window: Duration,
    ) -> std::thread::JoinHandle<Result<Vec<WorktreeInfo>, CommandError>> {
        let path = root.to_str().unwrap().to_string();
        std::thread::spawn(move || {
            GATHER_OVERRIDE.with(|cell| cell.set(Some(window)));
            list_worktrees_scanned(&path, depth)
        })
    }

    /// The sidebar and the Work view ask for the same listing on every
    /// activation; asks that arrive together share one scan, which is as deep
    /// as the deepest of them.
    #[test]
    fn concurrent_listings_share_one_scan_at_the_deepest_depth() {
        let (main, _parent, linked) = repo_with_worktrees(3);
        let root = plain(main.path());
        let before = listings_in(&root);
        let leader = lead(&root, ScanDepth::Dirty, Duration::from_secs(2));
        wait_until("gathering", || gathering(&root));
        let joiners: Vec<_> = [ScanDepth::Full, ScanDepth::Dirty, ScanDepth::Full]
            .into_iter()
            .map(|depth| {
                let path = root.to_str().unwrap().to_string();
                std::thread::spawn(move || list_worktrees_scanned(&path, depth))
            })
            .collect();
        wait_until("every caller joined", || sharing(&root) == 4);
        let mut answers = vec![leader.join().unwrap().expect("leader")];
        for joiner in joiners {
            answers.push(joiner.join().unwrap().expect("joiner"));
        }
        assert_eq!(listings_in(&root) - before, 1, "one shared listing");
        let mut cwds = linked.clone();
        cwds.push(root.clone());
        assert_eq!(
            status_reads_with(&cwds),
            linked.len() + 1,
            "one status per worktree"
        );
        for listed in &answers {
            assert_eq!(as_json(listed), as_json(&answers[0]));
            // The Dirty leader was raised to Full by its joiners.
            assert!(
                listed[1..].iter().all(|w| w.main_divergence.is_some()),
                "{listed:?}"
            );
        }
        assert!(!gathering(&root), "the lane was left open");
    }

    /// A caller arriving while a listing is reading never receives it: it
    /// waits for the next one, which reads after it arrived.
    #[test]
    fn a_listing_already_reading_is_never_handed_to_a_later_caller() {
        let (main, _parent, linked) = repo_with_worktrees(1);
        let root = plain(main.path());
        let before = listings_in(&root);
        let (computed_tx, computed_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let path = root.to_str().unwrap().to_string();
        let early = std::thread::spawn(move || {
            GATHER_OVERRIDE.with(|cell| cell.set(Some(Duration::ZERO)));
            BEFORE_PUBLISH.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    computed_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                }));
            });
            list_worktrees_scanned(&path, ScanDepth::Dirty)
        });
        computed_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the first listing read");
        // The worktree changes after the first listing read it.
        std::fs::write(linked[0].join("late.txt"), "late").unwrap();
        let path = root.to_str().unwrap().to_string();
        let late = std::thread::spawn(move || list_worktrees_scanned(&path, ScanDepth::Dirty));
        wait_until("queued behind the reading listing", || gathering(&root));
        // It does not read alongside the first: one scan of a repository at a
        // time.
        // Bounded negative: poll the whole window and fail at the first read
        // that appears, rather than sampling once after a fixed sleep. The
        // positive control is below: once released the later listing does
        // read, so a counter that could never move would fail there.
        let window = std::time::Instant::now() + Duration::from_millis(150);
        while std::time::Instant::now() < window {
            assert_eq!(
                listings_in(&root) - before,
                1,
                "the later listing read early"
            );
            assert!(!late.is_finished(), "the later listing ended while queued");
            std::thread::sleep(Duration::from_millis(2));
        }
        release_tx.send(()).unwrap();
        let early = early.join().unwrap().expect("early");
        let late = late.join().unwrap().expect("late");
        assert_eq!(
            listings_in(&root) - before,
            2,
            "positive control: the later listing read once released"
        );
        assert_eq!(early[1].dirty_files, Some(0), "read before the change");
        assert_eq!(
            late[1].dirty_files,
            Some(1),
            "the late caller saw the change"
        );
    }

    /// A background listing never rides a user-facing one, nor the other way
    /// round, and a `Listing`-depth ask never waits for a scan.
    #[test]
    fn listings_share_only_within_one_admission_class_and_depth_listing_never_waits() {
        use crate::engine::process::{with_admission, Admission};
        let (main, _parent, _linked) = repo_with_worktrees(1);
        let root = plain(main.path());
        let before = listings_in(&root);
        let leader = lead(&root, ScanDepth::Dirty, Duration::from_millis(500));
        wait_until("gathering", || gathering(&root));
        let path = root.to_str().unwrap().to_string();
        let started = std::time::Instant::now();
        let bare = list_worktrees_scanned(&path, ScanDepth::Listing).expect("listing");
        assert!(
            started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_millis(400)),
            "a bare listing waited {:?}",
            started.elapsed()
        );
        assert!(bare.iter().all(|w| w.dirty_files.is_none()));
        let background = std::thread::spawn(move || {
            with_admission(Admission::Background, || {
                list_worktrees_scanned(&path, ScanDepth::Dirty)
            })
        });
        background.join().unwrap().expect("background");
        leader.join().unwrap().expect("leader");
        assert_eq!(
            listings_in(&root) - before,
            3,
            "bare, background and reactive each listed"
        );
    }

    /// A failed listing reaches every caller sharing it, and frees the lane.
    #[test]
    fn a_failed_shared_listing_fails_every_caller_and_frees_the_lane() {
        let (main, _parent, _linked) = repo_with_worktrees(0);
        let root = plain(main.path());
        let leader = lead(&root, ScanDepth::Dirty, Duration::from_millis(300));
        wait_until("gathering", || gathering(&root));
        let path = root.to_str().unwrap().to_string();
        let joiner = std::thread::spawn(move || list_worktrees_scanned(&path, ScanDepth::Full));
        wait_until("the joiner joined", || sharing(&root) == 2);
        // Break the repository while the listing gathers.
        std::fs::write(root.join(".git/HEAD"), "garbage\n").unwrap();
        let led = leader.join().unwrap();
        let joined = joiner.join().unwrap();
        let led = led.expect_err("the broken repository listed");
        assert_eq!(Err(led), joined.map(|listed| as_json(&listed)));
        assert!(!gathering(&root));
    }

    /// The metadata view names exactly what `git worktree list` names — the
    /// primary checkout, live linked worktrees, no pruned ones — and gives up
    /// (`None`) where the layout cannot account for the primary checkout.
    #[test]
    fn metadata_checkouts_match_git_and_give_up_on_core_worktree() {
        let main = tempfile::TempDir::new().unwrap();
        git_in(main.path(), &["init", "-b", "main"]);
        std::fs::write(main.path().join("seed.txt"), "seed").unwrap();
        git_in(main.path(), &["add", "."]);
        git_in(main.path(), &["commit", "-m", "init"]);
        let parent = tempfile::TempDir::new().unwrap();
        let live = parent.path().join("live");
        let pruned = parent.path().join("pruned");
        for path in [&live, &pruned] {
            git_in(
                main.path(),
                &["worktree", "add", "--detach", path.to_str().unwrap()],
            );
        }
        crate::test_support::trust_repo(&live);
        std::fs::remove_dir_all(&pruned).unwrap();

        let repo = main.path().to_str().unwrap();
        let live_path = live.canonicalize().unwrap();
        let pair = admit_worktree_pair(repo, live_path.to_str().unwrap()).expect("admitted");
        let mut from_metadata = pair
            .metadata_checkouts()
            .expect("a plain layout is accounted for");
        from_metadata.sort();
        from_metadata.dedup();
        let mut from_git = pair.clone().authenticate().expect("authenticated").members;
        from_git.sort();
        assert_eq!(from_metadata, from_git);
        assert!(!from_metadata.iter().any(|path| path.ends_with("pruned")));

        git_in(
            main.path(),
            &["config", "extensions.worktreeConfig", "true"],
        );
        assert!(
            pair.metadata_checkouts().is_some(),
            "extensions.worktreeConfig does not move the primary checkout"
        );

        git_in(main.path(), &["config", "include.path", "elsewhere.cfg"]);
        assert_eq!(pair.metadata_checkouts(), None, "an include may set it");
        git_in(main.path(), &["config", "--unset", "include.path"]);
        assert!(pair.metadata_checkouts().is_some());

        git_in(main.path(), &["config", "core.worktree", repo]);
        assert_eq!(
            pair.metadata_checkouts(),
            None,
            "a configured core.worktree must send the caller to Git"
        );
    }

    // ---------------------------------------------------------------------
    // Adversarial cases for merge_and_teardown (card 22).
    // ---------------------------------------------------------------------

    fn adv_read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap_or_else(|e| format!("<unreadable: {e}>"))
    }

    fn adv_base_file(wt: &Path) -> PathBuf {
        crate::engine::git_cli::resolve_git_dir(wt)
            .unwrap()
            .join(BASE_RECORD)
    }

    /// Unstaged edit to a tracked file the merge does not touch, plus an
    /// untracked file: both must survive a conflicting merge and its rollback.
    #[test]
    fn adv_unrelated_unstaged_and_untracked_work_survives_a_conflict() {
        for squash in [false, true] {
            let (dir, wt) = conflicting_fixture();
            let repo = dir.path();
            std::fs::write(repo.join("notes.txt"), "base\n").unwrap();
            crate::test_support::git_in(repo, &["add", "notes.txt"]);
            crate::test_support::git_in(repo, &["commit", "-qm", "notes"]);
            // The lane was cut before notes.txt, so it is main-only.
            std::fs::write(repo.join("notes.txt"), "user unstaged edit\n").unwrap();
            std::fs::write(repo.join("scratch.txt"), "user untracked\n").unwrap();
            let err = teardown(&dir, &wt, squash, None).unwrap_err();
            assert!(
                matches!(err, MergeTeardownError::Conflict { .. }),
                "squash={squash}: {err:?}"
            );
            assert_eq!(
                adv_read(&repo.join("notes.txt")),
                "user unstaged edit\n",
                "squash={squash}"
            );
            assert_eq!(
                adv_read(&repo.join("scratch.txt")),
                "user untracked\n",
                "squash={squash}"
            );
        }
    }

    /// A STAGED unrelated change in main, then a conflicting merge.
    #[test]
    fn adv_unrelated_staged_work_survives_a_conflict() {
        for squash in [false, true] {
            let (dir, wt) = conflicting_fixture();
            let repo = dir.path();
            std::fs::write(repo.join("staged.txt"), "user staged\n").unwrap();
            crate::test_support::git_in(repo, &["add", "staged.txt"]);
            let _ = teardown(&dir, &wt, squash, None);
            assert_eq!(
                adv_read(&repo.join("staged.txt")),
                "user staged\n",
                "squash={squash}: staged file lost from the working tree"
            );
            let status = git_text(repo, &["status", "--porcelain"]).unwrap();
            assert!(
                status.contains("A  staged.txt"),
                "squash={squash}: the user's staged add is no longer staged: {status:?}"
            );
        }
    }

    /// Overlapping staged or untracked changes on a target checkout refuse
    /// with `HeldReason::CheckoutDirty` without detaching HEAD or modifying
    /// the checkout; disjoint staged changes succeed cleanly and preserve
    /// `A  staged.txt`.
    #[test]
    fn adv_a_dirty_target_checkout_refuses_whatever_the_dirt_is() {
        for squash in [false, true] {
            for dirt in ["staged-over-lane-file", "untracked-over-lane-file"] {
                let (dir, wt) = teardown_fixture(None);
                let repo = dir.path();
                diverge_main(&dir);
                std::fs::write(repo.join("feature.txt"), "user's own feature.txt\n").unwrap();
                if dirt == "staged-over-lane-file" {
                    crate::test_support::git_in(repo, &["add", "feature.txt"]);
                }
                let before = rev(repo, "HEAD");
                let porcelain = git_text(repo, &["status", "--porcelain"]).unwrap();
                let refused = teardown(&dir, &wt, squash, None).unwrap_err();
                let MergeTeardownError::Held { reason, path, .. } = refused else {
                    panic!("squash={squash} {dirt}: {refused:?}");
                };
                assert_eq!(
                    reason,
                    crate::engine::merge_tree::HeldReason::CheckoutDirty,
                    "squash={squash} {dirt}"
                );
                assert!(path.is_some());
                assert_eq!(
                    rev(repo, "refs/heads/main"),
                    before,
                    "squash={squash} {dirt}"
                );
                assert_eq!(
                    git_text(repo, &["symbolic-ref", "-q", "HEAD"])
                        .unwrap()
                        .trim(),
                    "refs/heads/main",
                    "squash={squash} {dirt}: the checkout was detached"
                );
                assert_eq!(
                    git_text(repo, &["status", "--porcelain"]).unwrap(),
                    porcelain,
                    "squash={squash} {dirt}"
                );
                assert!(
                    wt.path().exists() && branch_exists(repo, "feature-x"),
                    "squash={squash} {dirt}"
                );
            }

            // Disjoint staged file on target must succeed cleanly and preserve `A  staged.txt`.
            let (dir, wt) = teardown_fixture(None);
            let repo = dir.path();
            diverge_main(&dir);
            std::fs::write(repo.join("staged.txt"), "user staged\n").unwrap();
            crate::test_support::git_in(repo, &["add", "staged.txt"]);
            let before = rev(repo, "HEAD");
            let res = teardown(&dir, &wt, squash, None).unwrap_or_else(|e| {
                panic!("squash={squash}: disjoint staged should succeed: {e:?}")
            });
            assert!(
                res.merged && res.checkout_advanced,
                "squash={squash}: {res:?}"
            );
            assert_ne!(rev(repo, "refs/heads/main"), before, "squash={squash}");
            assert_eq!(
                git_text(repo, &["symbolic-ref", "-q", "HEAD"])
                    .unwrap()
                    .trim(),
                "refs/heads/main",
                "squash={squash}: the checkout was detached"
            );
            assert_eq!(adv_read(&repo.join("feature.txt")), "lane work\n");
            assert_eq!(adv_read(&repo.join("staged.txt")), "user staged\n");
            let status = git_text(repo, &["status", "--porcelain"]).unwrap();
            assert!(
                status.contains("A  staged.txt"),
                "squash={squash}: staged.txt must remain staged: {status:?}"
            );
        }
    }

    /// Unstaged edit to a tracked file the merge DOES touch.
    #[test]
    fn adv_unstaged_edit_to_a_file_the_merge_touches_is_kept() {
        for squash in [false, true] {
            let (dir, wt) = conflicting_fixture();
            let repo = dir.path();
            // README.md conflicts; the user also has an unstaged edit to it.
            std::fs::write(repo.join("README.md"), "user in-progress edit of README\n").unwrap();
            let _ = teardown(&dir, &wt, squash, None);
            assert_eq!(
                adv_read(&repo.join("README.md")),
                "user in-progress edit of README\n",
                "squash={squash}: unstaged edit overwritten"
            );
        }
    }

    /// The user is mid stash-pop: unmerged entries, no MERGE_HEAD. The merge
    /// refuses to start; the "no marker" rollback branch must not `reset
    /// --merge` the user's own conflicted files away.
    #[test]
    fn adv_a_users_unmerged_index_without_a_marker_is_not_reset() {
        for squash in [false, true] {
            let (dir, wt) = teardown_fixture(None);
            let repo = dir.path();
            std::fs::write(repo.join("README.md"), "stashed side\n").unwrap();
            crate::test_support::git_in(repo, &["stash", "push", "-q", "-m", "adv-card22-unique"]);
            std::fs::write(repo.join("README.md"), "head side\n").unwrap();
            crate::test_support::git_in(repo, &["commit", "-qam", "head moves"]);
            // Conflicting pop: exit status 1, leaves UU with no MERGE_HEAD.
            let _ = std::process::Command::new("git")
                .args(["stash", "pop"])
                .current_dir(repo)
                .output_locked();
            let unmerged_before = git_text(repo, &["ls-files", "--unmerged"]).unwrap();
            assert!(
                !unmerged_before.trim().is_empty(),
                "fixture did not conflict"
            );
            let user_file = adv_read(&repo.join("README.md"));
            assert!(user_file.contains("<<<<<<<"), "{user_file}");
            // The user has resolved by hand but not yet `git add`ed.
            std::fs::write(repo.join("README.md"), "hand resolved, precious\n").unwrap();
            let _ = teardown(&dir, &wt, squash, None);
            assert_eq!(
                adv_read(&repo.join("README.md")),
                "hand resolved, precious\n",
                "squash={squash}: the user's hand-resolved file was reset by the rollback"
            );
            crate::test_support::git_in(repo, &["stash", "drop", "-q"]);
        }
    }

    #[test]
    fn adv_expected_tip_forms() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        let tip = rev(wt.path(), "HEAD");
        let before = rev(repo, "main");
        let long65 = "a".repeat(65);
        let hex64 = "a".repeat(64);
        let hex41 = "a".repeat(41);
        // Only a full id (exactly 40 or 64 hex digits) names a commit for good,
        // so an odd length is refused as not-an-id, where it used to pass as an
        // id that happened never to match and come back "Moved".
        for bad in [
            tip[..7].to_string(),
            tip[..39].to_string(),
            "main".to_string(),
            "feature-x".to_string(),
            "".to_string(),
            "   ".to_string(),
            "HEAD".to_string(),
            format!("{tip}\n{tip}"),
            format!("{tip}\0"),
            long65,
            hex41,
        ] {
            let r = teardown(&dir, &wt, false, Some(&bad));
            assert!(r.is_err(), "tip {bad:?} merged: {r:?}");
            assert_eq!(rev(repo, "main"), before, "tip {bad:?} moved main");
            assert!(wt.path().exists() && branch_exists(repo, "feature-x"));
        }
        // 64 hex is a well-formed id, just not a sha1 tip: never equal, so Moved.
        let r = teardown(&dir, &wt, false, Some(&hex64));
        assert!(
            matches!(r, Err(MergeTeardownError::Moved { .. })),
            "64-hex tip: {r:?}"
        );
        assert_eq!(rev(repo, "main"), before);
        // Uppercase of the right tip is accepted (normalised).
        let r = teardown(&dir, &wt, false, Some(&tip.to_ascii_uppercase()));
        assert!(r.is_ok(), "uppercase tip refused: {r:?}");
    }

    #[test]
    fn adv_target_branch_names_are_refused_before_anything_runs() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        let before = rev(repo, "main");
        for bad in [
            "-x",
            "--abort",
            "a..b",
            "main\nfoo",
            "",
            " main",
            "main.lock",
            "@{-1}",
            "refs/heads/../main",
            "main\0",
            "ma in",
            "ma~in",
            "HEAD",
            "refs/heads/main",
        ] {
            let r = merge_and_teardown_worktree(
                repo.to_str().unwrap(),
                wt.path().to_str().unwrap(),
                Some(bad),
                false,
                None,
                &mut allow_all,
            );
            assert!(r.is_err(), "target {bad:?} was accepted: {r:?}");
            assert_eq!(rev(repo, "main"), before, "target {bad:?}");
            assert!(wt.path().exists(), "target {bad:?} tore the worktree down");
        }
    }

    #[test]
    fn adv_worktree_path_forms() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        let run = |p: &str| {
            merge_and_teardown_worktree(
                repo.to_str().unwrap(),
                p,
                Some("main"),
                false,
                None,
                &mut allow_all,
            )
        };
        let before = rev(repo, "main");
        // The main checkout itself, spelled several ways.
        for p in [
            repo.to_str().unwrap().to_string(),
            format!("{}/", repo.display()),
            format!("{}/.", repo.display()),
            format!(
                "{}/../{}",
                repo.display(),
                repo.file_name().unwrap().to_str().unwrap()
            ),
            format!("{}/.git", repo.display()),
            format!("{}/.git/worktrees", repo.display()),
        ] {
            let r = run(&p);
            assert!(r.is_err(), "primary checkout as {p:?} merged: {r:?}");
            assert!(repo.join(".git").exists());
            assert_eq!(rev(repo, "main"), before);
        }
        // Missing, empty, traversal into a non-worktree, NUL.
        for p in [
            "",
            "/nonexistent/zzz",
            "..",
            "../..",
            "relative/path",
            "a\0b",
        ] {
            let r = run(p);
            assert!(r.is_err(), "path {p:?} merged: {r:?}");
        }
        assert!(wt.path().exists());
        // A symlink to the real worktree is the same worktree: either accepted
        // and torn down cleanly, or refused; never a half state.
        #[cfg(unix)]
        {
            let link_dir = tempfile::tempdir().unwrap();
            let link = link_dir.path().join("link to wt");
            std::os::unix::fs::symlink(wt.path(), &link).unwrap();
            let r = run(link.to_str().unwrap());
            match r {
                Ok(res) => {
                    assert!(res.merged);
                    assert!(res.worktree_removed, "{:?}", res.removal_error);
                    assert!(!wt.path().exists());
                }
                Err(e) => {
                    assert!(wt.path().exists(), "{e:?}");
                }
            }
        }
    }

    #[test]
    fn adv_worktree_path_with_spaces_and_unicode() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("re po");
        std::fs::create_dir_all(&repo).unwrap();
        crate::test_support::git_in(&repo, &["init", "-q", "-b", "main", "."]);
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "."]);
        crate::test_support::git_in(&repo, &["commit", "-qm", "init"]);
        crate::test_support::trust_repo(&repo);
        let wt_path = dir.path().join("laneé 日本 \u{202e}x");
        add_worktree_extended(
            repo.to_str().unwrap(),
            wt_path.to_str().unwrap(),
            Some("feat-é"),
            None,
            false,
            false,
            false,
        )
        .expect("worktree");
        crate::test_support::trust_repo(&wt_path);
        std::fs::write(wt_path.join("b.txt"), "b\n").unwrap();
        crate::test_support::git_in(&wt_path, &["add", "."]);
        crate::test_support::git_in(&wt_path, &["commit", "-qm", "lane"]);
        let res = merge_and_teardown_worktree(
            repo.to_str().unwrap(),
            wt_path.to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut allow_all,
        )
        .expect("merge");
        assert!(res.worktree_removed, "{:?}", res.removal_error);
        assert!(res.branch_deleted, "{:?}", res.branch_error);
        assert!(repo.join("b.txt").exists());
    }

    fn adv_with_base_record(content: &[u8]) -> Result<Option<(String, String)>, CommandError> {
        let (_dir, wt) = teardown_fixture(None);
        std::fs::write(adv_base_file(wt.path()), content).unwrap();
        read_base_record(wt.path())
    }

    #[test]
    fn adv_hostile_base_records_are_refused_not_trusted() {
        let oid = "a".repeat(40);
        let big = vec![b'a'; 1 << 20];
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("huge", big),
            ("nul in branch", format!("ma\0in\n{oid}\n").into_bytes()),
            (
                "nul in oid",
                format!("main\n{}\0\n", &oid[..39]).into_bytes(),
            ),
            ("three lines", format!("main\n{oid}\nextra\n").into_bytes()),
            ("one line", b"main\n".to_vec()),
            ("empty", Vec::new()),
            ("non-hex oid", b"main\nzzzz\n".to_vec()),
            ("non-utf8", vec![0xff, 0xfe, b'\n', b'a', b'\n']),
            ("flag-like branch", format!("--abort\n{oid}\n").into_bytes()),
            ("dotdot branch", format!("a..b\n{oid}\n").into_bytes()),
            (
                "oid 65 long",
                format!("main\n{}\n", "a".repeat(65)).into_bytes(),
            ),
            ("oid empty", b"main\n\n".to_vec()),
            ("blank line first", format!("\nmain\n{oid}\n").into_bytes()),
        ];
        for (name, bytes) in cases {
            let r = adv_with_base_record(&bytes);
            assert!(r.is_err(), "{name}: hostile base record accepted: {r:?}");
        }
        // Well-formed forms that must be accepted: CRLF (Windows), no final newline.
        assert_eq!(
            adv_with_base_record(format!("main\r\n{oid}\r\n").as_bytes()).unwrap(),
            Some(("main".into(), oid.clone()))
        );
        assert_eq!(
            adv_with_base_record(format!("main\n{oid}").as_bytes()).unwrap(),
            Some(("main".into(), oid.clone()))
        );
        // A 4-hex "oid" is syntactically a valid abbreviation. Is it accepted?
        let short = adv_with_base_record(b"main\nabcd\n");
        assert!(
            short.is_err(),
            "a 4-character oid was accepted as the base: {short:?}"
        );
    }

    /// A hostile record must refuse the merge, not skip the check.
    #[test]
    fn adv_a_corrupt_base_record_refuses_the_merge() {
        let (dir, wt) = teardown_fixture(None);
        std::fs::write(adv_base_file(wt.path()), b"main\nnot-an-oid\n").unwrap();
        let before = rev(dir.path(), "main");
        let r = teardown(&dir, &wt, false, None);
        assert!(r.is_err(), "{r:?}");
        assert_eq!(rev(dir.path(), "main"), before);
        assert!(wt.path().exists() && branch_exists(dir.path(), "feature-x"));
    }

    /// The base record is a directory, or a symlink to a record elsewhere.
    #[cfg(unix)]
    #[test]
    fn adv_base_record_as_a_directory_or_symlink() {
        let (dir, wt) = teardown_fixture(None);
        let path = adv_base_file(wt.path());
        let _ = std::fs::remove_file(&path);
        std::fs::create_dir(&path).unwrap();
        let r = teardown(&dir, &wt, false, None);
        assert!(
            r.is_err(),
            "a directory as the base record skipped the check: {r:?}"
        );
        std::fs::remove_dir(&path).unwrap();
        // Symlink to a record naming another branch: followed, and mismatch is caught.
        let other = tempfile::tempdir().unwrap();
        let target = other.path().join("rec");
        std::fs::write(&target, format!("other\n{}\n", "a".repeat(40))).unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        let r = teardown(&dir, &wt, false, None);
        assert!(
            matches!(r, Err(MergeTeardownError::BaseMismatch { .. })),
            "{r:?}"
        );
    }

    #[test]
    fn adv_a_conflict_of_ten_thousand_files_is_bounded() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        for side in [wt.path(), repo] {
            for i in 0..10_000 {
                let sub = side.join(format!("d{}", i % 100));
                std::fs::create_dir_all(&sub).unwrap();
                std::fs::write(
                    sub.join(format!("f{i}.txt")),
                    format!("{}\n", side.display()),
                )
                .unwrap();
            }
            crate::test_support::git_in(side, &["add", "-A"]);
            crate::test_support::git_in(side, &["commit", "-qm", "ten thousand"]);
        }
        for squash in [false, true] {
            let started = std::time::Instant::now();
            let err = teardown(&dir, &wt, squash, None).unwrap_err();
            let MergeTeardownError::Conflict {
                message,
                paths,
                total,
                rolled_back,
                candidate,
                ..
            } = err
            else {
                panic!("squash={squash}: {err:?}");
            };
            let json = serde_json::to_string(&MergeTeardownError::Conflict {
                message: message.clone(),
                paths: paths.clone(),
                total,
                rolled_back,
                rollback_error: None,
                candidate,
            })
            .unwrap();
            assert!(rolled_back, "squash={squash}");
            assert!(
                total >= 10_000,
                "squash={squash}: total {total} is a capped count"
            );
            assert!(
                paths.len() <= 1000,
                "squash={squash}: {} paths cross the IPC boundary",
                paths.len()
            );
            assert!(
                message.len() < 2000,
                "squash={squash}: message {} bytes",
                message.len()
            );
            assert!(
                json.len() < 200_000,
                "squash={squash}: error is {} bytes",
                json.len()
            );
            main_checkout_is_idle(repo);
            eprintln!("squash={squash} took {:?}", started.elapsed());
        }
    }

    #[test]
    fn adv_modify_delete_and_rename_delete_conflicts_list_paths() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        crate::test_support::git_in(wt.path(), &["rm", "-q", "README.md"]);
        crate::test_support::git_in(wt.path(), &["commit", "-qm", "lane deletes README"]);
        std::fs::write(repo.join("README.md"), "main edit\n").unwrap();
        crate::test_support::git_in(repo, &["commit", "-qam", "main edits README"]);
        for squash in [false, true] {
            let MergeTeardownError::Conflict {
                paths,
                total,
                rolled_back,
                ..
            } = teardown(&dir, &wt, squash, None).unwrap_err()
            else {
                panic!("squash={squash}");
            };
            assert!(
                !paths.is_empty() && total >= 1 && rolled_back,
                "squash={squash}"
            );
            main_checkout_is_idle(repo);
            assert_eq!(adv_read(&repo.join("README.md")), "main edit\n");
        }
    }

    /// index.lock held by another git process when the merge starts.
    #[test]
    fn adv_index_lock_held_during_the_merge() {
        for squash in [false, true] {
            let (dir, wt) = teardown_fixture(None);
            let repo = dir.path();
            diverge_main(&dir);
            let lock = repo.join(".git/index.lock");
            std::fs::write(&lock, b"").unwrap();
            let before = rev(repo, "main");
            let r = teardown(&dir, &wt, squash, None);
            assert!(
                r.is_err(),
                "squash={squash}: merged under a held index.lock: {r:?}"
            );
            assert!(
                lock.exists(),
                "squash={squash}: another process's index.lock was removed"
            );
            assert_eq!(rev(repo, "main"), before);
            assert!(
                wt.path().exists() && branch_exists(repo, "feature-x"),
                "squash={squash}"
            );
            std::fs::remove_file(&lock).unwrap();
            // And once the lock is gone the same call goes through.
            let r = teardown(&dir, &wt, squash, None).expect("retry after the lock cleared");
            assert!(r.merged && r.worktree_removed, "squash={squash}: {r:?}");
        }
    }

    #[test]
    fn adv_rollback_under_a_held_index_lock_is_an_error_not_clean() {
        for squash in [false, true] {
            let (dir, _wt) = conflicting_fixture();
            let repo = dir.path();
            let _ = std::process::Command::new("git")
                .args(if squash {
                    vec!["merge", "--squash", "feature-x"]
                } else {
                    vec!["merge", "--no-edit", "feature-x"]
                })
                .current_dir(repo)
                .output_locked();
            assert!(crate::engine::repo_op::detect_kind(repo).unwrap().is_some() || squash);
            let lock = repo.join(".git/index.lock");
            std::fs::write(&lock, b"").unwrap();
            let r = GitWriter::rollback_failed_merge_locked(repo);
            assert!(
                r.is_err(),
                "squash={squash}: rollback reported clean while index.lock blocked it (unmerged left: {:?})",
                git_text(repo, &["ls-files", "--unmerged"])
            );
            std::fs::remove_file(&lock).unwrap();
            GitWriter::rollback_failed_merge_locked(repo).expect("rollback after lock cleared");
            main_checkout_is_idle(repo);
        }
    }

    /// Two merge_and_teardown calls at once on two lanes of one repo.
    #[test]
    fn adv_two_concurrent_teardowns_serialise() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path().to_path_buf();
        let wt2 = tempfile::tempdir().unwrap();
        add_worktree_extended(
            repo.to_str().unwrap(),
            wt2.path().to_str().unwrap(),
            Some("feature-y"),
            None,
            false,
            false,
            false,
        )
        .unwrap();
        crate::test_support::trust_repo(wt2.path());
        std::fs::write(wt2.path().join("other.txt"), "lane y\n").unwrap();
        crate::test_support::git_in(wt2.path(), &["add", "."]);
        crate::test_support::git_in(wt2.path(), &["commit", "-qm", "lane y"]);
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let run = |lane: PathBuf| {
            let repo = repo.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                merge_and_teardown_worktree(
                    repo.to_str().unwrap(),
                    lane.to_str().unwrap(),
                    Some("main"),
                    false,
                    None,
                    &mut allow_all,
                )
            })
        };
        let a = run(wt.path().to_path_buf());
        let b = run(wt2.path().to_path_buf());
        let (a, b) = (a.join().unwrap(), b.join().unwrap());
        let a = a.expect("lane x");
        let b = b.expect("lane y");
        assert!(
            a.merged && b.merged && a.worktree_removed && b.worktree_removed,
            "{a:?} {b:?}"
        );
        assert!(repo.join("feature.txt").exists() && repo.join("other.txt").exists());
        // Whichever merged second saw the first's tip as its before_oid.
        let (first, second) = if a.after_oid.as_deref() == Some(b.before_oid.as_str()) {
            (&a, &b)
        } else {
            (&b, &a)
        };
        assert_eq!(
            first.after_oid.as_deref(),
            Some(second.before_oid.as_str()),
            "{a:?} {b:?}"
        );
        main_checkout_is_idle(&repo);
    }

    /// The same lane torn down twice at once: one wins, the other refuses.
    #[test]
    fn adv_the_same_lane_twice_concurrently() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path().to_path_buf();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let run = || {
            let (repo, lane, barrier) = (repo.clone(), wt.path().to_path_buf(), barrier.clone());
            std::thread::spawn(move || {
                barrier.wait();
                merge_and_teardown_worktree(
                    repo.to_str().unwrap(),
                    lane.to_str().unwrap(),
                    Some("main"),
                    false,
                    None,
                    &mut allow_all,
                )
            })
        };
        let (a, b) = (run(), run());
        let (a, b) = (a.join().unwrap(), b.join().unwrap());
        let oks = [&a, &b].iter().filter(|r| r.is_ok()).count();
        assert!(oks >= 1, "neither succeeded: {a:?} {b:?}");
        for res in [&a, &b].into_iter().flatten() {
            assert!(res.merged);
        }
        main_checkout_is_idle(&repo);
        assert!(repo.join("feature.txt").exists());
    }

    /// Crash after the merge but before teardown: the next call recovers.
    #[test]
    fn adv_recovers_after_a_crash_between_merge_and_teardown() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        crate::test_support::git_in(repo, &["merge", "--ff-only", "feature-x"]);
        let r = teardown(&dir, &wt, false, None).expect("recovery");
        assert!(r.merged && r.worktree_removed && r.branch_deleted, "{r:?}");
    }

    #[test]
    fn adv_recovers_after_a_squash_commit_that_landed_before_teardown() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        crate::test_support::git_in(repo, &["merge", "--squash", "feature-x"]);
        crate::test_support::git_in(repo, &["commit", "-qm", "squash by hand"]);
        assert_eq!(
            crate::engine::repo_op::detect_kind(repo).unwrap(),
            None,
            "a squash that was committed (with -m) is still reported as parked: SQUASH_MSG is stale"
        );
        let r = teardown(&dir, &wt, true, None);
        // Nothing to commit, branch's changes already on target: success or a
        // clean refusal; never leaving a half state.
        match r {
            Ok(res) => assert!(res.merged, "{res:?}"),
            Err(e) => assert!(wt.path().exists(), "{e:?}"),
        }
        main_checkout_is_idle(repo);
    }

    /// A squash with nothing to commit (the lane's change is already on main)
    /// returns Ok(false) with SQUASH_MSG still on disk, which repo_op now reads
    /// as a parked squash: the next teardown is refused for good.
    #[test]
    fn adv_a_squash_with_nothing_to_commit_does_not_park_main() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        // The same change lands on main by another route (a cherry-pick).
        crate::test_support::git_in(repo, &["cherry-pick", "feature-x"]);
        let first = teardown(&dir, &wt, true, None).expect("first squash teardown");
        assert!(first.merged, "{first:?}");
        assert_eq!(
            crate::engine::repo_op::detect_kind(repo).unwrap(),
            None,
            "main is reported as having a parked squash after a squash that had nothing to commit"
        );
        // A second lane must not be refused with SquashParked.
        let wt2 = tempfile::tempdir().unwrap();
        add_worktree_extended(
            repo.to_str().unwrap(),
            wt2.path().to_str().unwrap(),
            Some("feature-q"),
            None,
            false,
            false,
            false,
        )
        .unwrap();
        crate::test_support::trust_repo(wt2.path());
        std::fs::write(wt2.path().join("q.txt"), "q\n").unwrap();
        crate::test_support::git_in(wt2.path(), &["add", "."]);
        crate::test_support::git_in(wt2.path(), &["commit", "-qm", "q"]);
        let second = teardown(&dir, &wt2, true, None);
        assert!(second.is_ok(), "the next merge was refused: {second:?}");
    }

    /// Crash mid-merge (MERGE_HEAD present from the first call) refuses the next.
    #[test]
    fn adv_a_crash_mid_merge_makes_the_next_call_refuse_without_touching_it() {
        let (dir, wt) = conflicting_fixture();
        let repo = dir.path();
        let _ = std::process::Command::new("git")
            .args(["merge", "--no-edit", "feature-x"])
            .current_dir(repo)
            .output_locked();
        let marker = crate::engine::git_cli::resolve_git_dir(repo)
            .unwrap()
            .join("MERGE_HEAD");
        assert!(marker.exists());
        let before = adv_read(&repo.join("README.md"));
        let err = teardown(&dir, &wt, false, None).unwrap_err();
        assert!(matches!(err, MergeTeardownError::Refused { .. }), "{err:?}");
        assert!(
            marker.exists(),
            "the parked merge was aborted by the refusal"
        );
        assert_eq!(adv_read(&repo.join("README.md")), before);
    }

    /// The gate refuses the removal and the branch delete: Ok with reasons.
    #[test]
    fn adv_gate_refusing_removal_and_branch_delete_is_ok_with_reasons() {
        let (dir, wt) = teardown_fixture(None);
        let mut gate = |argv: &GateArgv<'_>| -> Result<(), CommandError> {
            if argv.first() == Some(&"worktree") || argv.first() == Some(&"branch") {
                Err("policy: denied".into())
            } else {
                Ok(())
            }
        };
        let res = merge_and_teardown_worktree(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut gate,
        )
        .expect("the merge landed");
        assert!(res.merged && !res.worktree_removed && !res.branch_deleted);
        assert!(res.removal_error.is_some() && res.branch_error.is_some());
        assert!(wt.path().exists() && branch_exists(dir.path(), "feature-x"));
    }

    /// Branch delete refused by the gate after a successful removal.
    #[test]
    fn adv_branch_delete_refused_after_removal() {
        let (dir, wt) = teardown_fixture(None);
        let mut gate = |argv: &GateArgv<'_>| -> Result<(), CommandError> {
            if argv.first() == Some(&"branch") {
                Err("policy: no branch delete".into())
            } else {
                Ok(())
            }
        };
        let res = merge_and_teardown_worktree(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut gate,
        )
        .unwrap();
        assert!(res.worktree_removed && !res.branch_deleted);
        assert!(res.branch_error.unwrap().contains("no branch delete"));
    }

    /// A locked worktree: removal fails every attempt, retried exactly 3 times.
    #[test]
    fn adv_a_locked_lane_is_reported_after_bounded_retries() {
        let (dir, wt) = teardown_fixture(None);
        crate::test_support::git_in(
            dir.path(),
            &["worktree", "lock", wt.path().to_str().unwrap()],
        );
        let mut sleeps = Vec::new();
        let res = merge_and_teardown_with(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut allow_all,
            &mut |d| sleeps.push(d),
        )
        .expect("merge landed");
        assert!(res.merged && !res.worktree_removed, "{res:?}");
        assert_eq!(sleeps.len(), 2, "{sleeps:?}");
        assert!(res.branch_error.is_some());
        assert!(wt.path().exists());
    }

    /// `worktree prune --expire now` after a failed removal prunes EVERY stale
    /// record. An unrelated lane whose directory is momentarily absent (an
    /// unmounted volume) must not lose its admin data.
    #[test]
    fn adv_the_removal_retry_prune_does_not_delete_an_unrelated_lanes_record() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        // An unrelated lane on a "volume" that is unmounted right now.
        let unrelated_parent = tempfile::tempdir().unwrap();
        let unrelated = unrelated_parent.path().join("lane-z");
        add_worktree_extended(
            repo.to_str().unwrap(),
            unrelated.to_str().unwrap(),
            Some("feature-z"),
            None,
            false,
            false,
            false,
        )
        .unwrap();
        let parked = unrelated_parent.path().join("lane-z-unmounted");
        std::fs::rename(&unrelated, &parked).unwrap();
        // The merged lane is locked so the first removal fails, then its
        // directory goes away (as a partial delete would leave it).
        crate::test_support::git_in(repo, &["worktree", "lock", wt.path().to_str().unwrap()]);
        let wt_dir = wt.path().to_path_buf();
        let mut sleeps = 0;
        let res = merge_and_teardown_with(
            repo.to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut allow_all,
            &mut |_| {
                sleeps += 1;
                let _ = std::fs::remove_dir_all(&wt_dir);
            },
        )
        .expect("merge landed");
        eprintln!("result: {res:?}");
        // The "volume" comes back: the lane must still be a registered worktree.
        std::fs::rename(&parked, &unrelated).unwrap();
        let listed = git_text(repo, &["worktree", "list", "--porcelain"]).unwrap();
        assert!(
            listed.contains("lane-z"),
            "the unrelated lane's worktree record was pruned by the removal retry:\n{listed}"
        );
    }

    /// Originally `adv_the_retry_prune_is_gated`, which recorded the defect
    /// that the retry ran a repo-wide `worktree prune --expire now` (and only
    /// asked that the gate see it). It flipped when the prune was removed: a
    /// prune drops every stale record, an unmounted unrelated lane's included.
    /// Now no prune reaches the gate or runs, and a partial removal deletes
    /// only this lane's own record.
    #[test]
    fn adv_removal_never_prunes_the_whole_repository() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        let lane = wt.path().to_str().unwrap().to_string();
        crate::test_support::git_in(repo, &["worktree", "lock", &lane]);
        let wt_dir = wt.path().to_path_buf();
        let mut asked: Vec<String> = Vec::new();
        let mut gate = |argv: &GateArgv<'_>| -> Result<(), CommandError> {
            asked.push(argv.join(" "));
            Ok(())
        };
        let result = merge_and_teardown_with(
            repo.to_str().unwrap(),
            &lane,
            Some("main"),
            false,
            None,
            &mut gate,
            &mut |_| {
                // The lock is lifted and the directory goes, as a partial delete leaves it.
                let _ = git_text(repo, &["worktree", "unlock", &lane]);
                let _ = std::fs::remove_dir_all(&wt_dir);
            },
        )
        .expect("the merge landed");
        assert!(
            !asked.iter().any(|a| a.contains("prune")),
            "a prune reached the gate: {asked:?}"
        );
        assert!(
            result.worktree_removed,
            "only this lane's record should have finished the removal: {:?}",
            result.removal_error
        );
        let listed = git_text(repo, &["worktree", "list", "--porcelain"]).unwrap();
        assert_eq!(listed.matches("worktree ").count(), 1, "{listed}");
        let records = crate::engine::git_cli::resolve_git_common_dir(repo)
            .unwrap()
            .join("worktrees");
        let left = std::fs::read_dir(&records).map(|d| d.count()).unwrap_or(0);
        assert_eq!(left, 0, "this lane's record was not removed");
    }

    /// Originally `adv_the_rollback_runs_commands_the_gate_never_saw`, which
    /// recorded the bypass: the rollback's `merge --abort` / `reset --merge`
    /// ran without the gate being asked. It flipped when the rollback was put
    /// to the gate, and then flipped again on review: a refusal is honoured,
    /// not overruled, because running a command the ledger recorded as
    /// blocked makes the audit trail false. Main is left parked, the wave
    /// halts on the `conflict` code, and the error carries the gate's reason.
    #[test]
    fn adv_the_rollback_is_shown_to_the_gate() {
        // The object-database path never starts a merge, so a conflict has
        // nothing to roll back and the checkout stays idle.
        let (dir, wt) = conflicting_fixture();
        let repo = dir.path();
        let mut asked: Vec<String> = Vec::new();
        let refused = merge_and_teardown_worktree(
            repo.to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut |argv: &GateArgv<'_>| {
                asked.push(argv.join(" "));
                Ok(())
            },
        )
        .unwrap_err();
        let MergeTeardownError::Conflict {
            rolled_back,
            candidate,
            ..
        } = refused
        else {
            panic!("{refused:?}");
        };
        assert!(rolled_back);
        assert!(candidate.is_some(), "the conflict names the merge tree");
        assert!(
            asked.iter().any(|a| a.starts_with("merge-tree ")),
            "{asked:?}"
        );
        assert!(
            asked
                .iter()
                .all(|a| a != "merge --abort" && a != "reset --merge"),
            "an object-database conflict rolled the checkout back: {asked:?}"
        );
        main_checkout_is_idle(repo);

        // The in-checkout fallback still puts the rollback to the gate, and a
        // refusal is honoured: the command is asked about, never run, and the
        // error says why. Main stays parked.
        for squash in [false, true] {
            let (dir, wt) = conflicting_fixture();
            let repo = dir.path();
            let mut asked: Vec<String> = Vec::new();
            let refused = merge_and_teardown_configured(
                repo.to_str().unwrap(),
                wt.path().to_str().unwrap(),
                Some("main"),
                squash,
                None,
                crate::engine::merge_tree::IntegrateConfig {
                    require_write_tree: false,
                    write_tree: crate::engine::merge_tree::WriteTreeMode::ForceUnsupported,
                },
                None,
                &mut |argv: &GateArgv<'_>| {
                    asked.push(argv.join(" "));
                    if argv.contains(&"--abort") || argv.contains(&"reset") {
                        Err("policy: no aborts".into())
                    } else {
                        Ok(())
                    }
                },
                &mut |_| {},
                &mut delete_dir_tree,
            )
            .unwrap_err();
            let MergeTeardownError::Conflict {
                message,
                rolled_back,
                rollback_error,
                ..
            } = refused
            else {
                panic!("{refused:?}");
            };
            assert!(!rolled_back, "squash={squash}: {message}");
            let reason = rollback_error.expect("the refusal is the rollback error");
            assert!(
                reason.contains("the gate refused") && reason.contains("no aborts"),
                "{reason}"
            );
            assert!(
                asked
                    .iter()
                    .any(|a| a == "merge --abort" || a == "reset --merge"),
                "squash={squash}: the rollback was never put to the gate: {asked:?}"
            );
            // Nothing ran: the conflict is still in the checkout.
            assert!(
                crate::engine::repo_op::detect_kind(repo).unwrap().is_some(),
                "squash={squash}: the refused rollback ran anyway"
            );
            assert!(!git_text(repo, &["ls-files", "--unmerged"])
                .unwrap()
                .trim()
                .is_empty());
        }
    }

    /// Originally `adv_a_gate_that_denies_reset_still_sees_a_reset_run`: with
    /// the user's own unmerged index (a conflicted stash pop) in the main
    /// checkout, a marker-less rollback used to `reset --merge` it away even
    /// under a gate that denies reset. The merge is now refused up front, so
    /// no reset is ever asked for or run, whatever the gate says.
    #[test]
    fn adv_a_denied_reset_never_runs_on_a_users_unmerged_index() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        std::fs::write(repo.join("README.md"), "stashed side\n").unwrap();
        crate::test_support::git_in(repo, &["stash", "push", "-q", "-m", "adv-card22-gate"]);
        std::fs::write(repo.join("README.md"), "head side\n").unwrap();
        crate::test_support::git_in(repo, &["commit", "-qam", "head moves"]);
        let _ = std::process::Command::new("git")
            .args(["stash", "pop"])
            .current_dir(repo)
            .output_locked();
        std::fs::write(repo.join("README.md"), "hand resolved\n").unwrap();
        let mut gate = |argv: &GateArgv<'_>| -> Result<(), CommandError> {
            if argv.first() == Some(&"reset") {
                Err("policy: reset denied".into())
            } else {
                Ok(())
            }
        };
        let _ = merge_and_teardown_worktree(
            repo.to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut gate,
        );
        assert_eq!(
            adv_read(&repo.join("README.md")),
            "hand resolved\n",
            "a reset the gate denies ran anyway and discarded the working-tree file"
        );
        crate::test_support::git_in(repo, &["stash", "drop", "-q"]);
    }

    /// Untracked file inside the lane's path set: removal must not delete a
    /// file written between the check and the removal. (Covered by
    /// ft-e460b9c2; guarded here so the rework keeps it.)
    #[test]
    fn adv_a_file_added_to_the_lane_by_the_gate_is_not_destroyed() {
        let (dir, wt) = teardown_fixture(None);
        let lane = wt.path().to_path_buf();
        let mut gate = |argv: &GateArgv<'_>| -> Result<(), CommandError> {
            if argv.first() == Some(&"worktree") {
                std::fs::write(lane.join("late.txt"), "written after the check\n").unwrap();
            }
            Ok(())
        };
        let res = merge_and_teardown_worktree(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut gate,
        )
        .unwrap();
        assert!(res.merged && !res.worktree_removed, "{res:?}");
        assert!(wt.path().join("late.txt").exists());
    }

    /// A second worktree of `repo`, on its own branch, that the tests lock
    /// while a teardown is in progress.
    fn second_lane(repo: &Path) -> tempfile::TempDir {
        let lane = tempfile::tempdir().expect("second lane dir");
        add_worktree_extended(
            repo.to_str().unwrap(),
            lane.path().to_str().unwrap(),
            Some("other-lane"),
            None,
            false,
            false,
            false,
        )
        .expect("second worktree");
        crate::test_support::trust_repo(lane.path());
        lane
    }

    /// While a deleter is parked, in the way the real recursive delete would be,
    /// another mutation of the repository (`lock_worktree` on a second lane)
    /// and a listing both complete, and the listing no longer shows the lane
    /// being torn down.
    fn assert_repo_is_free_meanwhile(repo: &Path, other: &Path, gone: &Path) {
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let repo_text = repo.to_str().unwrap().to_string();
        let other_text = other.to_str().unwrap().to_string();
        std::thread::spawn(move || {
            let locked = lock_worktree(&repo_text, &other_text, Some("contender"));
            let listed = list_worktrees_lite(&repo_text);
            let _ = done_tx.send((locked, listed));
        });
        let (locked, listed) = done_rx.recv_timeout(Duration::from_secs(10)).expect(
            "a mutation and a listing were still waiting ten seconds into the deletion: \
             the repository lock is held across it",
        );
        locked.expect("the contender's lock_worktree");
        let listed = listed.expect("listing");
        let gone = lane_identity(gone);
        assert!(
            listed
                .iter()
                .all(|entry| lane_identity(Path::new(&entry.path)) != gone),
            "the lane being deleted is still listed: {listed:?}"
        );
    }

    /// The deletion of the files runs after the repository lock is released:
    /// the deleter is parked, and meanwhile `lock_worktree` on another lane and
    /// a listing both finish. Before the split the removal ran under the lock,
    /// and the deleter was never reached.
    #[test]
    fn teardown_delete_runs_outside_lock() {
        let (dir, wt) = teardown_fixture(None);
        let other = second_lane(dir.path());
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<PathBuf>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let repo_text = dir.path().to_str().unwrap().to_string();
        let wt_text = wt.path().to_str().unwrap().to_string();
        let teardown = std::thread::spawn(move || {
            merge_and_teardown_with_seams(
                &repo_text,
                &wt_text,
                Some("main"),
                false,
                None,
                &mut allow_all,
                &mut |_| {},
                &mut |aside: &Path| {
                    entered_tx.send(aside.to_path_buf()).unwrap();
                    let _ = release_rx.recv_timeout(Duration::from_secs(30));
                    std::fs::remove_dir_all(aside)
                },
            )
        });
        let aside = entered_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the deleter was never reached: the removal did not move the lane aside");
        assert!(aside.exists(), "the aside directory is not there to delete");
        assert!(!wt.path().exists(), "the lane is still in place");
        assert_repo_is_free_meanwhile(dir.path(), other.path(), wt.path());
        release_tx.send(()).unwrap();
        let result = teardown.join().unwrap().expect("the merge landed");
        assert!(
            result.worktree_removed && result.branch_deleted,
            "{result:?}"
        );
        assert_eq!(result.cleanup_error, None);
        assert!(!aside.exists(), "the aside directory was left behind");
    }

    /// The listing never takes the repository lock, so it is not held up for
    /// the duration of a teardown. Pinned with the gate parked inside the
    /// locked span, which holds whichever the implementation's lock is.
    #[test]
    fn listing_not_blocked_by_teardown() {
        let (dir, wt) = teardown_fixture(None);
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let repo_text = dir.path().to_str().unwrap().to_string();
        let wt_text = wt.path().to_str().unwrap().to_string();
        let teardown = std::thread::spawn(move || {
            merge_and_teardown_worktree(
                &repo_text,
                &wt_text,
                Some("main"),
                false,
                None,
                &mut |argv: &GateArgv<'_>| {
                    if argv.first() == Some(&"worktree") {
                        entered_tx.send(()).unwrap();
                        let _ = release_rx.recv_timeout(Duration::from_secs(30));
                    }
                    Ok(())
                },
            )
        });
        entered_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the teardown never reached its removal");
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let repo_text = dir.path().to_str().unwrap().to_string();
        std::thread::spawn(move || {
            let _ = done_tx.send((list_worktrees_lite(&repo_text), list_worktrees(&repo_text)));
        });
        let (lite, full) = done_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("a listing was blocked by a teardown in progress");
        assert_eq!(lite.expect("lite listing").len(), 2);
        assert_eq!(full.expect("full listing").len(), 2);
        release_tx.send(()).unwrap();
        let result = teardown.join().unwrap().expect("the merge landed");
        assert!(result.worktree_removed, "{result:?}");
    }

    fn teardown_holding_dir(repo: &Path) -> PathBuf {
        resolve_git_common_dir(repo).unwrap().join(TEARDOWN_DIR)
    }

    /// Entries in `<common>/gitpulse-teardown`, or none when it does not exist.
    /// An aside beside the old place (every aside where the two are not known
    /// to share a device, as on Windows) is listed by its marker, named
    /// `<aside name>.sibling`.
    fn teardown_entries(repo: &Path) -> Vec<String> {
        std::fs::read_dir(teardown_holding_dir(repo))
            .map(|listing| {
                listing
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The name of the aside a [`teardown_entries`] entry stands for: the
    /// entry itself, or the marker's name without its `.sibling`.
    fn aside_name(entry: &str) -> &str {
        entry.strip_suffix(".sibling").unwrap_or(entry)
    }

    /// The directory holding the files of the aside a [`teardown_entries`]
    /// entry stands for: the entry itself under the holding directory, or the
    /// place its marker names when it was put beside the old one.
    fn teardown_aside_dir(repo: &Path, entry: &str) -> PathBuf {
        let holding = teardown_holding_dir(repo);
        std::fs::read_to_string(holding.join(entry))
            .ok()
            .filter(|_| entry.ends_with(".sibling"))
            .and_then(|text| text.lines().next().map(PathBuf::from))
            .unwrap_or_else(|| holding.join(entry))
    }

    /// A planted leftover named like ours, old enough that no sweep treats it
    /// as another process's work in progress.
    fn plant_aside(repo: &Path, name: &str) -> PathBuf {
        let aside = teardown_holding_dir(repo).join(name);
        std::fs::create_dir_all(aside.join("build")).unwrap();
        std::fs::write(aside.join("build/out.o"), "object\n").unwrap();
        aside
    }

    /// The Worktrees panel's delete goes through the same split: the lock is
    /// free while the files are deleted, and the lane is gone from the listing.
    #[test]
    fn panel_remove_worktree_uses_the_same_split() {
        let (dir, wt) = teardown_fixture(None);
        let other = second_lane(dir.path());
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<PathBuf>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let repo_text = dir.path().to_str().unwrap().to_string();
        let wt_text = wt.path().to_str().unwrap().to_string();
        let removal = std::thread::spawn(move || {
            remove_worktree_with(&repo_text, &wt_text, true, &mut |aside: &Path| {
                entered_tx.send(aside.to_path_buf()).unwrap();
                let _ = release_rx.recv_timeout(Duration::from_secs(30));
                std::fs::remove_dir_all(aside)
            })
        });
        let aside = entered_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the panel's removal never reached its deleter");
        assert!(aside.starts_with(teardown_holding_dir(dir.path())) || aside.exists());
        assert_repo_is_free_meanwhile(dir.path(), other.path(), wt.path());
        release_tx.send(()).unwrap();
        let removed = removal.join().unwrap().expect("removed");
        assert_eq!(removed, WorktreeRemoval::default());
        assert!(!aside.exists() && !wt.path().exists());
    }

    /// Without `force`, git's own refusal of a worktree with uncommitted work
    /// still applies: nothing is moved and the deleter is not called.
    #[test]
    fn a_file_whose_ignore_rule_is_gone_keeps_its_worktree() {
        let (dir, wt, included) = lane_with_an_included_ignore_rule();
        let lane = wt.path().to_str().unwrap();
        // Whatever an earlier look at the worktree keeps is kept now.
        assert_eq!(changed_paths(lane).unwrap().0, Vec::<String>::new());
        std::fs::write(included.path(), "").unwrap();

        assert_eq!(
            changed_paths_before_removal(lane).unwrap().0,
            ["hidden.txt"]
        );
        assert_eq!(
            user_changed_paths_before_removal(lane).unwrap().0,
            ["hidden.txt"]
        );
        remove_worktree(dir.path().to_str().unwrap(), lane, false)
            .expect_err("the file would be gone");
        assert_eq!(
            std::fs::read_to_string(wt.path().join("hidden.txt")).unwrap(),
            "work\n"
        );
    }

    /// The same for the removal after a merge, which is forced: Git would not refuse it.
    #[test]
    fn a_forced_removal_after_a_merge_keeps_a_file_whose_ignore_rule_is_gone() {
        let (dir, wt, included) = lane_with_an_included_ignore_rule();
        let lane = wt.path().to_str().unwrap();
        assert_eq!(changed_paths(lane).unwrap().0, Vec::<String>::new());
        // The rule goes when the merge is done and the removal is asked about.
        let mut gate = |argv: &GateArgv<'_>| {
            if argv[0] == "worktree" {
                std::fs::write(included.path(), "").unwrap();
            }
            Ok(())
        };
        let result = merge_and_teardown_with(
            dir.path().to_str().unwrap(),
            lane,
            Some("main"),
            false,
            None,
            &mut gate,
            &mut |_| {},
        )
        .expect("the merge itself is done");
        assert!(result.merged && !result.worktree_removed, "{result:?}");
        let why = result.removal_error.unwrap();
        assert!(why.contains("not in the merge"), "{why}");
        assert_eq!(
            std::fs::read_to_string(wt.path().join("hidden.txt")).unwrap(),
            "work\n"
        );
        assert!(branch_exists(dir.path(), "feature-x"));
    }

    /// A lane that recorded a commit which only its own submodule repository has.
    /// Returns the submodule's folder and that commit.
    fn commit_only_in_a_submodule(repo: &Path, lane: &Path, source: &Path) -> (PathBuf, String) {
        let git = crate::test_support::git_in;
        git(source, &["init", "-q", "-b", "main"]);
        std::fs::write(source.join("lib.txt"), "lib\n").unwrap();
        git(source, &["add", "."]);
        git(source, &["commit", "-qm", "lib"]);
        let from = source.to_str().unwrap();
        let allow = "protocol.file.allow=always";
        git(
            lane,
            &["-c", allow, "submodule", "--quiet", "add", from, "sub"],
        );
        let sub = lane.join("sub");
        git(&sub, &["config", "user.name", "Test User"]);
        git(&sub, &["config", "user.email", "user@example.com"]);
        std::fs::write(sub.join("lib.txt"), "only here\n").unwrap();
        git(&sub, &["commit", "-qam", "only here"]);
        git(lane, &["add", "-A"]);
        git(lane, &["commit", "-qm", "use the new lib"]);
        crate::test_support::trust_repo(repo);
        crate::test_support::trust_repo(lane);
        let commit = crate::test_support::git_stdout(&sub, &["rev-parse", "HEAD"]);
        (sub, commit.trim().to_string())
    }

    /// The merge makes the target point at the submodule's commit, so the only
    /// copy of it must not go with the lane.
    #[test]
    fn a_merge_keeps_a_lane_whose_submodule_has_the_only_copy_of_a_commit() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        let source = tempfile::tempdir().unwrap();
        let (sub, commit) = commit_only_in_a_submodule(repo, wt.path(), source.path());
        let lane = wt.path().to_str().unwrap();
        assert!(changed_paths_before_removal(lane).unwrap().0.is_empty());

        let result = merge_and_teardown_with(
            repo.to_str().unwrap(),
            lane,
            Some("main"),
            false,
            None,
            &mut allow_all,
            &mut |_| {},
        )
        .expect("the merge itself is done");

        assert!(result.merged, "{result:?}");
        assert!(!result.worktree_removed && !result.branch_deleted);
        let why = result.removal_error.unwrap();
        assert!(why.contains("submodules") && why.contains("Push"), "{why}");
        let recorded = git_text(repo, &["rev-parse", "main:sub"]).unwrap();
        assert_eq!(recorded.trim(), commit);
        // Fails when the commit is gone.
        crate::test_support::git_in(&sub, &["cat-file", "-e", &commit]);
        assert!(branch_exists(repo, "feature-x"));

        // Not without force either, and also not when only the record is left.
        assert!(remove_worktree(repo.to_str().unwrap(), lane, false).is_err());
        let away = wt.path().with_extension("away");
        std::fs::rename(wt.path(), &away).unwrap();
        let refused = remove_worktree(repo.to_str().unwrap(), lane, false).unwrap_err();
        std::fs::rename(&away, wt.path()).unwrap();
        assert!(refused.message().contains("submodules"), "{refused:?}");
        // Fails when the commit is gone.
        crate::test_support::git_in(&sub, &["cat-file", "-e", &commit]);
    }

    /// A repository an agent made in the worktree and committed with `git add -A`:
    /// no `.gitmodules`, nothing in the record, and no change to show.
    #[test]
    fn a_repository_committed_as_a_link_keeps_its_worktree_without_force() {
        let (dir, wt) = teardown_fixture(None);
        let git = crate::test_support::git_in;
        let nested = wt.path().join("nested");
        std::fs::create_dir(&nested).unwrap();
        git(&nested, &["init", "-q", "-b", "main"]);
        std::fs::write(nested.join("work.txt"), "only here\n").unwrap();
        git(&nested, &["add", "."]);
        git(&nested, &["commit", "-qm", "only here"]);
        git(wt.path(), &["add", "-A"]);
        git(wt.path(), &["commit", "-qm", "add nested"]);
        crate::test_support::trust_repo(wt.path());
        let repo = dir.path().to_str().unwrap();
        let lane = wt.path().to_str().unwrap();
        assert!(changed_paths_before_removal(lane).unwrap().0.is_empty());
        assert!(!wt.path().join(".gitmodules").exists());

        let refused = remove_worktree(repo, lane, false).unwrap_err();

        assert!(refused.message().contains("submodules"), "{refused:?}");
        assert_eq!(
            std::fs::read_to_string(nested.join("work.txt")).unwrap(),
            "only here\n"
        );
        git(&nested, &["rev-parse", "--verify", "HEAD"]);
        assert!(still_listed(dir.path(), lane).unwrap());
        assert!(teardown_entries(dir.path()).is_empty());

        remove_worktree(repo, lane, true).expect("a person may still force it");
        assert!(!wt.path().exists());
    }

    #[test]
    fn the_advice_for_submodules_says_what_is_lost_and_can_be_pasted() {
        let advice = submodule_advice("/work/it's a lane");
        assert!(
            advice.contains(r"`git worktree remove --force '/work/it'\''s a lane'`"),
            "{advice}"
        );
        assert!(advice.contains("HEAD:refs/heads/<name>"), "{advice}");
        assert!(
            advice.contains("uncommitted, untracked and ignored"),
            "{advice}"
        );
    }

    /// Git itself deletes these, also without `--force`.
    #[test]
    fn a_changed_file_that_git_was_told_not_to_compare_keeps_its_worktree() {
        for mark in ["--assume-unchanged", "--skip-worktree"] {
            let (dir, wt) = teardown_fixture(None);
            let repo = dir.path().to_str().unwrap();
            let lane = wt.path().to_str().unwrap();
            crate::test_support::git_in(wt.path(), &["update-index", mark, "README.md"]);
            assert!(changed_paths_before_removal(lane).unwrap().0.is_empty());
            std::fs::write(wt.path().join("README.md"), "work\n").unwrap();
            let shown = git_text(wt.path(), crate::engine::git_cli::STATUS_ARGV).unwrap();
            assert_eq!(shown, "", "{mark}: status does not show it");

            assert_eq!(
                changed_paths_before_removal(lane).unwrap().0,
                ["README.md"],
                "{mark}"
            );
            let refused = remove_worktree(repo, lane, false).unwrap_err();
            assert!(refused.message().contains("README.md"), "{refused:?}");
            let result = merge_and_teardown_with(
                repo,
                lane,
                Some("main"),
                false,
                None,
                &mut allow_all,
                &mut |_| {},
            )
            .expect("the merge itself is done");
            assert!(result.merged && !result.worktree_removed, "{result:?}");
            assert_eq!(
                std::fs::read_to_string(wt.path().join("README.md")).unwrap(),
                "work\n"
            );
            assert!(branch_exists(dir.path(), "feature-x"));

            // A person who says so gets it removed.
            remove_worktree(repo, lane, true).expect("forced");
            assert!(!wt.path().exists());
        }
    }

    #[test]
    fn a_sparse_checkout_is_removed_without_force() {
        let (dir, wt) = teardown_fixture(None);
        let lane = wt.path().to_str().unwrap();
        crate::test_support::git_in(wt.path(), &["update-index", "--skip-worktree", "README.md"]);
        std::fs::remove_file(wt.path().join("README.md")).unwrap();

        assert!(changed_paths_before_removal(lane).unwrap().0.is_empty());
        remove_worktree(dir.path().to_str().unwrap(), lane, false).expect("nothing is lost");
        assert!(!wt.path().exists());
    }

    #[test]
    fn a_submodule_change_that_a_setting_hides_counts_before_a_removal() {
        let (dir, wt) = teardown_fixture(None);
        let source = tempfile::tempdir().unwrap();
        let (sub, _) = commit_only_in_a_submodule(dir.path(), wt.path(), source.path());
        let lane = wt.path().to_str().unwrap();
        std::fs::write(sub.join("lib.txt"), "not committed\n").unwrap();
        for setting in ["submodule.sub.ignore", "diff.ignoreSubmodules"] {
            crate::test_support::git_in(dir.path(), &["config", setting, "all"]);
            crate::test_support::trust_repo(dir.path());
            crate::test_support::trust_repo(wt.path());
            let shown = git_text(wt.path(), crate::engine::git_cli::STATUS_ARGV).unwrap();
            assert_eq!(shown, "", "{setting}: status does not show it");
            assert_eq!(changed_paths_before_removal(lane).unwrap().0, ["sub"]);
            crate::test_support::git_in(dir.path(), &["config", "--unset", setting]);
        }
    }

    /// The pipeline stops what still works in the lane, and that may write a file
    /// when it is asked to.
    #[cfg(unix)]
    #[test]
    fn a_file_written_while_a_lanes_processes_stop_is_kept() {
        use std::io::BufRead;
        let sandbox = tempfile::tempdir().unwrap();
        let repo = sandbox.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = crate::test_support::git_in;
        git(&repo, &["init", "-b", "main"]);
        git(&repo, &["config", "user.name", "Test User"]);
        git(&repo, &["config", "user.email", "user@example.com"]);
        std::fs::write(repo.join("root.txt"), "root\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "root"]);
        crate::test_support::trust_repo(&repo);
        let lane = sandbox.path().join("lane");
        add_worktree(
            repo.to_str().unwrap(),
            lane.to_str().unwrap(),
            Some("feat/late"),
            Some("main"),
            false,
        )
        .unwrap();
        crate::test_support::trust_repo(&lane);
        std::fs::write(lane.join("feature.txt"), "work\n").unwrap();
        git(&lane, &["add", "feature.txt"]);
        git(&lane, &["commit", "-m", "work"]);

        // Not a shell: those are left running. It ends by itself in any case.
        let script = "$SIG{TERM} = sub { open(my $f, '>', 'late.txt'); print $f \"late\\n\"; \
                      close $f; exit 0 }; $| = 1; print \"ready\\n\"; sleep 1 for 1..60;";
        let mut program = std::process::Command::new("perl")
            .args(["-e", script])
            .current_dir(&lane)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .spawn_locked()
            .unwrap();
        let mut said = String::new();
        std::io::BufReader::new(program.stdout.take().unwrap())
            .read_line(&mut said)
            .unwrap();
        assert_eq!(said, "ready\n");
        let waiter = std::thread::spawn(move || program.wait().unwrap());

        let merged = merge_worktree_pipeline_on(
            merge_tool(),
            repo.to_str().unwrap(),
            "feat/late",
            Some("main"),
            true,
            Some("feat: late"),
            true,
        )
        .expect("the merge itself is done");
        waiter.join().unwrap();

        assert!(merged.ok && !merged.worktree_removed, "{merged:?}");
        let why = merged.worktree_kept_reason.unwrap();
        assert!(why.contains("uncommitted changes"), "{why}");
        assert_eq!(
            std::fs::read_to_string(lane.join("late.txt")).unwrap(),
            "late\n"
        );
        assert!(branch_exists(&repo, "feat/late"));
    }

    /// [`teardown_fixture`] whose worktree holds `hidden.txt`, ignored only by a rule that
    /// a configuration file outside the repository names. Returns that file as well.
    fn lane_with_an_included_ignore_rule() -> (
        tempfile::TempDir,
        tempfile::TempDir,
        tempfile::NamedTempFile,
    ) {
        let (dir, wt) = teardown_fixture(None);
        let rules = dir.path().join(".git/ignore-rules");
        std::fs::write(&rules, "hidden.txt\n").unwrap();
        let included = tempfile::NamedTempFile::new().unwrap();
        let excludes = rules.to_str().unwrap().replace('\\', "/");
        std::fs::write(
            included.path(),
            format!("[core]\n\texcludesFile = \"{excludes}\"\n"),
        )
        .unwrap();
        let include = included.path().to_str().unwrap();
        crate::test_support::git_in(dir.path(), &["config", "include.path", include]);
        crate::test_support::trust_repo(dir.path());
        crate::test_support::trust_repo(wt.path());
        std::fs::write(wt.path().join("hidden.txt"), "work\n").unwrap();
        (dir, wt, included)
    }

    #[test]
    fn panel_remove_without_force_keeps_a_dirty_lane() {
        let (dir, wt) = teardown_fixture(None);
        std::fs::write(wt.path().join("scratch.txt"), "not committed\n").unwrap();
        let mut deleted = Vec::new();
        let refused = remove_worktree_with(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            false,
            &mut |aside: &Path| {
                deleted.push(aside.to_path_buf());
                Ok(())
            },
        )
        .unwrap_err();
        assert!(!refused.message().is_empty());
        assert!(deleted.is_empty(), "{deleted:?}");
        assert!(wt.path().join("scratch.txt").exists());
        assert!(teardown_entries(dir.path()).is_empty());
    }

    /// Without `force`, a clean lane takes the rename path too.
    #[test]
    fn panel_remove_without_force_splits_a_clean_lane() {
        let (dir, wt) = teardown_fixture(None);
        let mut deleted = Vec::new();
        let removed = remove_worktree_with(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            false,
            &mut |aside: &Path| {
                deleted.push(aside.to_path_buf());
                std::fs::remove_dir_all(aside)
            },
        )
        .expect("removed");
        assert_eq!(removed.cleanup_error, None);
        assert_eq!(deleted.len(), 1, "{deleted:?}");
        assert!(!wt.path().exists());
        assert_eq!(
            list_worktrees(dir.path().to_str().unwrap()).unwrap().len(),
            1
        );
    }

    /// A deleter that fails: git no longer knows the lane, so it is removed and
    /// the branch is deleted; the failure is reported naming the path, the
    /// files stay where they were put, and the next removal sweeps them.
    #[test]
    fn a_failed_delete_is_reported_and_swept_by_the_next_teardown() {
        let (dir, wt) = teardown_fixture(None);
        let result = merge_and_teardown_with_seams(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut allow_all,
            &mut |_| {},
            &mut |_: &Path| Err(std::io::Error::other("disk on fire")),
        )
        .expect("the merge landed");
        assert!(
            result.worktree_removed && result.branch_deleted,
            "{result:?}"
        );
        assert_eq!(result.removal_error, None);
        let reported = result.cleanup_error.expect("the failed delete is reported");
        assert!(reported.contains("disk on fire"), "{reported}");
        let left = teardown_entries(dir.path());
        assert_eq!(left.len(), 1, "{left:?}");
        assert!(
            reported.contains(aside_name(&left[0])),
            "the report does not name the aside {}: {reported}",
            left[0]
        );
        assert!(!wt.path().exists());

        // The next removal on this repository clears it.
        let other = second_lane(dir.path());
        let removed = remove_worktree(
            dir.path().to_str().unwrap(),
            other.path().to_str().unwrap(),
            true,
        )
        .expect("removed");
        assert_eq!(removed.cleanup_error, None, "{removed:?}");
        assert!(
            teardown_entries(dir.path()).is_empty(),
            "the sweep left {:?}",
            teardown_entries(dir.path())
        );
    }

    /// A rename that cannot happen (here, the holding directory refuses
    /// entries) falls back to removing the worktree in place, and the
    /// CARD 22 result is the same as ever: removed, branch deleted, nothing to
    /// clean up, the deleter never called.
    #[cfg(unix)]
    #[test]
    fn a_rename_that_fails_falls_back_to_removal_under_the_lock() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, wt) = teardown_fixture(None);
        let holding = teardown_holding_dir(dir.path());
        std::fs::create_dir_all(&holding).unwrap();
        std::fs::set_permissions(&holding, std::fs::Permissions::from_mode(0o555)).unwrap();
        let mut deleted = Vec::new();
        let result = merge_and_teardown_with_seams(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut allow_all,
            &mut |_| {},
            &mut |aside: &Path| {
                deleted.push(aside.to_path_buf());
                Ok(())
            },
        );
        std::fs::set_permissions(&holding, std::fs::Permissions::from_mode(0o755)).unwrap();
        let result = result.expect("the merge landed");
        assert!(
            result.worktree_removed && result.branch_deleted,
            "{result:?}"
        );
        assert_eq!(result.cleanup_error, None);
        assert!(
            deleted.is_empty(),
            "the deleter ran for an in-place removal"
        );
        assert!(!wt.path().exists());
        assert!(teardown_entries(dir.path()).is_empty());
    }

    /// A locked record is refused before anything is renamed: the directory
    /// stays where it is and nothing is put in the holding directory.
    #[test]
    fn a_locked_lane_is_refused_before_the_rename() {
        let (dir, wt) = teardown_fixture(None);
        crate::test_support::git_in(
            dir.path(),
            &["worktree", "lock", wt.path().to_str().unwrap()],
        );
        let mut deleted = Vec::new();
        let result = merge_and_teardown_with_seams(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut allow_all,
            &mut |_| {},
            &mut |aside: &Path| {
                deleted.push(aside.to_path_buf());
                Ok(())
            },
        )
        .expect("the merge landed");
        assert!(!result.worktree_removed, "{result:?}");
        assert!(result.removal_error.is_some());
        assert!(deleted.is_empty());
        assert!(
            wt.path().join("feature.txt").exists(),
            "the lane was touched"
        );
        assert!(teardown_entries(dir.path()).is_empty());
    }

    /// A worktree with a `.gitmodules` file is left to git: no rename, and
    /// whatever git says about it is the result.
    #[test]
    fn a_lane_with_submodules_is_not_renamed() {
        let (dir, wt) = teardown_fixture(None);
        std::fs::write(
            wt.path().join(".gitmodules"),
            "[submodule \"lib\"]\n\tpath = lib\n\turl = ./lib.git\n",
        )
        .unwrap();
        crate::test_support::git_in(wt.path(), &["add", ".gitmodules"]);
        crate::test_support::git_in(wt.path(), &["commit", "-m", "declare a submodule"]);
        let mut deleted = Vec::new();
        let result = merge_and_teardown_with_seams(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut allow_all,
            &mut |_| {},
            &mut |aside: &Path| {
                deleted.push(aside.to_path_buf());
                Ok(())
            },
        )
        .expect("the merge landed");
        assert!(deleted.is_empty(), "a submodule lane was renamed aside");
        assert_eq!(result.worktree_removed, !wt.path().exists(), "{result:?}");
    }

    #[test]
    fn the_sweep_deletes_a_planted_aside_no_record_points_to() {
        let (dir, _wt) = teardown_fixture(None);
        let aside = plant_aside(dir.path(), "1-1-1");
        let report = sweep_teardown_asides(dir.path());
        assert_eq!(report.removed, 1, "{report:?}");
        assert_eq!(report.note(), None);
        assert!(!aside.exists());
    }

    #[test]
    fn the_sweep_keeps_an_aside_a_worktree_record_points_into() {
        let (dir, _wt) = teardown_fixture(None);
        let aside = plant_aside(dir.path(), "1-2-2");
        let record = resolve_git_common_dir(dir.path())
            .unwrap()
            .join("worktrees/pointing-in");
        std::fs::create_dir_all(&record).unwrap();
        std::fs::write(
            record.join("gitdir"),
            format!("{}\n", aside.join(".git").display()),
        )
        .unwrap();
        let report = sweep_teardown_asides(dir.path());
        assert_eq!((report.removed, report.kept), (0, 1), "{report:?}");
        assert!(
            aside.join("build/out.o").exists(),
            "a live lane was deleted"
        );
    }

    /// A symlink named like an aside is never followed or deleted through.
    #[cfg(unix)]
    #[test]
    fn the_sweep_refuses_a_symlinked_aside() {
        let (dir, _wt) = teardown_fixture(None);
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::write(elsewhere.path().join("precious.txt"), "keep\n").unwrap();
        let holding = teardown_holding_dir(dir.path());
        std::fs::create_dir_all(&holding).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), holding.join("1-3-3")).unwrap();
        let report = sweep_teardown_asides(dir.path());
        assert_eq!(report.removed, 0, "{report:?}");
        assert_eq!(report.problems.len(), 1, "{report:?}");
        assert!(report.note().is_some());
        assert!(elsewhere.path().join("precious.txt").exists());
    }

    /// Past the cap the rest wait, and the cap being hit is said.
    #[test]
    fn the_sweep_stops_at_its_cap_and_says_so() {
        let (dir, _wt) = teardown_fixture(None);
        for n in 0..SWEEP_CAP + 4 {
            plant_aside(dir.path(), &format!("1-{}-{n}", 100 + n));
        }
        let report = sweep_teardown_asides(dir.path());
        assert_eq!(report.removed, SWEEP_CAP, "{report:?}");
        assert_eq!(report.beyond_cap, 4, "{report:?}");
        let note = report.note().expect("the cap is reported");
        assert!(note.contains("4 more"), "{note}");
        assert_eq!(teardown_entries(dir.path()).len(), 4);
        // The next one finishes the job.
        let again = sweep_teardown_asides(dir.path());
        assert_eq!((again.removed, again.beyond_cap), (4, 0), "{again:?}");
        assert!(teardown_entries(dir.path()).is_empty());
    }

    /// Another process's fresh aside may still be in use by it.
    #[test]
    fn the_sweep_leaves_a_young_aside_of_another_process() {
        let (dir, _wt) = teardown_fixture(None);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let foreign = std::process::id().wrapping_add(1);
        let aside = plant_aside(dir.path(), &format!("{foreign}-{now}-0"));
        let report = sweep_teardown_asides(dir.path());
        assert_eq!(report.removed, 0, "{report:?}");
        assert!(aside.exists());
    }

    /// A sibling aside (made when the worktree is on another volume than the
    /// git directory) is found through its marker and deleted with it.
    #[test]
    fn the_sweep_deletes_a_sibling_aside_through_its_marker() {
        let (dir, wt) = teardown_fixture(None);
        let beside = wt
            .path()
            .parent()
            .unwrap()
            .join(".lane.gitpulse-teardown-1-4-4");
        std::fs::create_dir_all(beside.join("build")).unwrap();
        let holding = teardown_holding_dir(dir.path());
        std::fs::create_dir_all(&holding).unwrap();
        let marker = holding.join("1-4-4.sibling");
        // What a teardown writes: the path and a token in the marker, the
        // repository's common directory and the same token in the aside.
        std::fs::write(&marker, format!("{}\n{}", beside.display(), "feed01")).unwrap();
        std::fs::write(
            beside.join(SENTINEL_FILE),
            format!(
                "{}\n{}",
                resolve_git_common_dir(dir.path()).unwrap().display(),
                "feed01"
            ),
        )
        .unwrap();
        let report = sweep_teardown_asides(dir.path());
        assert_eq!(report.removed, 1, "{report:?}");
        assert!(!beside.exists() && !marker.exists());
    }

    /// A marker and a sentinel that disagree on the token, or a sentinel from
    /// another repository, delete nothing.
    #[test]
    fn the_sweep_needs_the_sentinel_to_match_the_marker() {
        let (dir, wt) = teardown_fixture(None);
        let holding = teardown_holding_dir(dir.path());
        std::fs::create_dir_all(&holding).unwrap();
        let common = resolve_git_common_dir(dir.path()).unwrap();
        for (stem, written, token) in [
            ("1-4-5", format!("{}\nother", common.display()), "feed01"),
            (
                "1-4-6",
                "/some/other/repo/.git\nfeed01".to_string(),
                "feed01",
            ),
        ] {
            let beside = wt
                .path()
                .parent()
                .unwrap()
                .join(format!(".lane.gitpulse-teardown-{stem}"));
            std::fs::create_dir_all(&beside).unwrap();
            std::fs::write(beside.join(SENTINEL_FILE), written).unwrap();
            std::fs::write(
                holding.join(format!("{stem}.sibling")),
                format!("{}\n{token}", beside.display()),
            )
            .unwrap();
            let report = sweep_teardown_asides(dir.path());
            assert_eq!(report.removed, 0, "{stem}: {report:?}");
            assert!(
                beside.exists(),
                "{stem}: a marker deleted what was not marked"
            );
            std::fs::remove_dir_all(&beside).unwrap();
        }
    }

    /// A process whose directory was moved aside goes on writing there. What it
    /// writes before the record goes puts the worktree back, forced or not.
    #[test]
    fn a_file_written_into_a_lane_on_its_way_out_puts_it_back() {
        for (force, dirty) in [(false, false), (true, false), (true, true)] {
            let (dir, wt) = teardown_fixture(None);
            let lane = wt.path().to_str().unwrap().to_string();
            if dirty {
                std::fs::write(wt.path().join("known.txt"), "known\n").unwrap();
            }
            let kept = try_rename_aside(dir.path(), &lane, force, &mut |aside| {
                std::fs::write(aside.join("late.txt"), "late\n").unwrap();
                Ok(())
            })
            .err()
            .expect("the late file was taken away with the lane");
            assert!(
                kept.message().contains("was put back"),
                "{}",
                kept.message()
            );
            assert_eq!(
                std::fs::read_to_string(wt.path().join("late.txt")).unwrap(),
                "late\n"
            );
            // A second try knows the file; only force takes it.
            let again = try_rename_aside(dir.path(), &lane, force, &mut |_| Ok(())).unwrap();
            assert_eq!(matches!(again, Taken::Aside(_)), force);
        }
    }

    /// Git takes ignored files along without a word. One that came in while the
    /// lane was being removed is somebody's, and is kept with it.
    #[test]
    fn an_ignored_file_written_into_a_lane_on_its_way_out_is_kept() {
        for force in [false, true] {
            let (dir, wt) = teardown_fixture(None);
            let lane = wt.path().to_str().unwrap().to_string();
            std::fs::write(dir.path().join(".git/info/exclude"), "*.env\nout/\n").unwrap();
            std::fs::write(wt.path().join("known.env"), "known\n").unwrap();
            std::fs::create_dir(wt.path().join("out")).unwrap();
            std::fs::write(wt.path().join("out/a.o"), "a").unwrap();
            let kept = try_rename_aside(dir.path(), &lane, force, &mut |aside| {
                std::fs::write(aside.join("late.env"), "late\n").unwrap();
                Ok(())
            })
            .err()
            .expect("the late file was taken away with the lane");
            assert!(
                kept.message().contains("was put back"),
                "{}",
                kept.message()
            );
            assert_eq!(
                std::fs::read_to_string(wt.path().join("late.env")).unwrap(),
                "late\n"
            );
            // What was there before goes with the lane, and so does a build's output.
            let gone = try_rename_aside(dir.path(), &lane, force, &mut |aside| {
                std::fs::write(aside.join("out/b.o"), "b").unwrap();
                Ok(())
            })
            .unwrap();
            assert!(matches!(gone, Taken::Aside(_)));
        }
    }

    /// The merge checked an empty list, so a file that came in just before the
    /// rename is not one a person agreed to lose.
    #[test]
    fn a_merged_lane_with_a_new_file_is_not_forced_away() {
        let (dir, wt) = teardown_fixture(None);
        let lane = wt.path().to_str().unwrap().to_string();
        std::fs::write(wt.path().join("late.txt"), "late\n").unwrap();
        let kept = try_rename_aside(dir.path(), &lane, true, &mut |at| {
            refuse_changes_at(dir.path(), &lane, at)
        })
        .err()
        .expect("the late file was forced away with the lane");
        assert!(
            kept.message().contains("after the merge"),
            "{}",
            kept.message()
        );
        assert!(wt.path().join("late.txt").exists());
        refuse_changes_at(dir.path(), &lane, wt.path()).unwrap_err();
    }

    /// The put-back that fails after the record is gone (the second step of
    /// the rename path) keeps the files: a hold file is written inside them,
    /// the error says where they are, and the sweep refuses them and says so.
    #[test]
    fn a_failed_put_back_keeps_the_files_from_the_sweep() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        let lane = wt.path().to_str().unwrap().to_string();
        let held = try_rename_aside_with(
            repo,
            &lane,
            true,
            &mut |_| Ok(()),
            &mut |repo, lane| {
                // The record goes, then the check that follows fails: the
                // rename path must undo its rename, and cannot.
                remove_own_worktree_record(repo, lane)?;
                Err("injected: the record check failed".into())
            },
            &mut |_, _| Err(std::io::Error::other("injected: put back failed")),
        );
        let why = held.err().expect("the rename path reports the failure");
        assert!(
            why.contains("not swept") && why.contains("put back"),
            "{why}",
            why = why.message()
        );
        let (undecided, entries): (Vec<String>, Vec<String>) = teardown_entries(repo)
            .into_iter()
            .partition(|entry| entry.ends_with(UNDECIDED));
        assert_eq!(undecided.len(), 1, "{undecided:?}");
        assert_eq!(entries.len(), 1, "{entries:?}");
        let aside = teardown_aside_dir(repo, &entries[0]);
        assert!(aside.join("feature.txt").exists(), "the files were lost");
        assert!(aside.join(HOLD_FILE).exists());
        // Old enough that nothing but the hold file protects it.
        let report = sweep_teardown_asides(repo);
        assert_eq!(report.removed, 0, "{report:?}");
        assert_eq!(report.problems.len(), 1, "{report:?}");
        assert!(
            aside.join("feature.txt").exists(),
            "the sweep took held files"
        );
    }

    /// The lane as it was: its files, its record, and nothing of a removal left behind.
    fn assert_untouched(repo: &Path, lane: &Path, said: &CommandError) {
        assert!(
            said.message().contains("was kept") || said.message().contains("stays"),
            "{}",
            said.message()
        );
        assert_eq!(
            std::fs::read_to_string(lane.join("feature.txt")).unwrap(),
            "lane work\n",
            "{}",
            said.message()
        );
        assert!(is_listed(repo, lane), "{}", said.message());
        assert!(teardown_entries(repo).is_empty(), "{}", said.message());
    }

    /// A look that could not be made is not one that found nothing in the way.
    #[test]
    fn a_worktree_whose_files_cannot_be_listed_is_kept_also_when_forced() {
        for force in [false, true] {
            let (dir, wt) = teardown_fixture(None);
            let (repo, lane) = (dir.path().to_str().unwrap(), wt.path().to_str().unwrap());
            let kept =
                crate::engine::process::with_forced_spawn_failure_of("--ignored=matching", || {
                    remove_worktree(repo, lane, force)
                })
                .expect_err("it was removed without a look");
            assert_untouched(dir.path(), wt.path(), &kept);
            assert!(kept.contains("could not be listed"), "{}", kept.message());
            remove_worktree(repo, lane, force).unwrap();
            assert!(!wt.path().exists() && !is_listed(dir.path(), wt.path()));
        }
    }

    /// Git cannot say what is in it either, and a person has to get rid of it.
    #[test]
    fn a_worktree_with_a_broken_index_goes_when_forced() {
        let (dir, wt) = teardown_fixture(None);
        let (repo, lane) = (dir.path().to_str().unwrap(), wt.path().to_str().unwrap());
        let record = find_own_worktree_record(dir.path(), lane).unwrap().unwrap();
        std::fs::write(record.join("index"), "not an index").unwrap();
        let kept = remove_worktree(repo, lane, false).expect_err("not without force");
        assert_untouched(dir.path(), wt.path(), &kept);
        remove_worktree(repo, lane, true).unwrap();
        assert!(!wt.path().exists() && !is_listed(dir.path(), wt.path()));
    }

    #[test]
    fn a_git_that_never_got_its_turn_says_nothing_about_a_worktree() {
        let (dir, wt) = teardown_fixture(None);
        let lane = wt.path().to_str().unwrap();
        let record = find_own_worktree_record(dir.path(), lane).unwrap().unwrap();
        for (why, lasting) in [
            ("git status timed out after 30s", true),
            (
                "git status timed out after 30.000s waiting for a process slot",
                false,
            ),
            ("the host is busy", false),
        ] {
            assert_eq!(never_to_be_listed(why, &record), lasting, "{why}");
        }
    }

    /// The step aside that a removal by Git waits for on Windows: the folder is back in
    /// its place afterwards, with nothing left to settle.
    #[test]
    fn a_folder_that_nothing_holds_steps_aside_and_back() {
        let (dir, wt) = teardown_fixture(None);
        refuse_held_folder(dir.path(), wt.path()).unwrap();
        assert!(wt.path().join("feature.txt").exists() && is_listed(dir.path(), wt.path()));
        assert!(teardown_entries(dir.path()).is_empty());
    }

    /// The files went with the look, and what is written at the place they had is not
    /// theirs. It is there afterwards.
    #[test]
    fn what_is_written_where_a_worktree_was_stays() {
        for force in [false, true] {
            let (dir, wt) = teardown_fixture(None);
            let late = wt.path().join("late.txt");
            let mut asked = 0;
            remove_worktree_with(
                dir.path().to_str().unwrap(),
                wt.path().to_str().unwrap(),
                force,
                &mut |aside: &Path| {
                    asked += 1;
                    std::fs::create_dir(wt.path()).unwrap();
                    std::fs::write(&late, "late\n").unwrap();
                    std::fs::remove_dir_all(aside)
                },
            )
            .unwrap();
            assert_eq!(asked, 1, "the files were deleted where they were");
            assert_eq!(std::fs::read_to_string(&late).unwrap(), "late\n");
        }
    }

    /// What holds a folder on Windows, and lets go when it is dropped or ended.
    #[cfg(windows)]
    enum Holder {
        File(std::fs::File),
        Program(std::process::Child),
    }

    #[cfg(windows)]
    impl Holder {
        /// A program reads a file of the lane and lets nobody delete it.
        fn file(lane: &Path) -> Self {
            use std::os::windows::fs::OpenOptionsExt;
            let mut options = std::fs::OpenOptions::new();
            // Others may read and write, and not delete.
            let file = options.read(true).share_mode(1 | 2);
            Self::File(file.open(lane.join("feature.txt")).unwrap())
        }

        fn program(lane: &Path) -> Self {
            Self::Program(
                std::process::Command::new("git")
                    .args(["hash-object", "--stdin"])
                    .current_dir(lane)
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::null())
                    .spawn_locked()
                    .unwrap(),
            )
        }

        fn let_go(self) {
            match self {
                Self::File(file) => drop(file),
                Self::Program(mut program) => {
                    drop(program.stdin.take());
                    program.wait().unwrap();
                }
            }
        }
    }

    /// Git would delete what it can, fail at the rest, and take the worktree off its
    /// list. Nothing is touched instead, forced or not, and a later try works.
    #[cfg(windows)]
    #[test]
    fn a_worktree_that_a_program_holds_open_is_not_touched() {
        for force in [false, true] {
            for submodules in [false, true] {
                for hold in [Holder::file, Holder::program] {
                    let (dir, wt) = teardown_fixture(None);
                    let (repo, lane) = (dir.path().to_str().unwrap(), wt.path().to_str().unwrap());
                    if submodules {
                        // Such a worktree is removed by Git.
                        std::fs::write(wt.path().join(".gitmodules"), "").unwrap();
                        crate::test_support::git_in(wt.path(), &["add", "."]);
                        crate::test_support::git_in(wt.path(), &["commit", "-m", "modules"]);
                    }
                    let holder = hold(wt.path());
                    let named = match &holder {
                        Holder::File(_) => "Close that program and try again".to_string(),
                        Holder::Program(program) => format!("pid {}", program.id()),
                    };
                    let kept = remove_worktree(repo, lane, force)
                        .expect_err("it went although a program holds it");
                    assert_untouched(dir.path(), wt.path(), &kept);
                    assert!(
                        kept.contains("a program still has") && kept.contains(&named),
                        "force {force}, submodules {submodules}: {}",
                        kept.message()
                    );
                    holder.let_go();
                    remove_worktree(repo, lane, force).unwrap();
                    assert!(!wt.path().exists() && !is_listed(dir.path(), wt.path()));
                }
            }
        }
    }

    /// The merge has happened and stands. Its worktree and branch stay, with the reason.
    #[cfg(windows)]
    #[test]
    fn a_merge_whose_worktree_is_held_open_is_still_a_merge() {
        let (dir, wt) = teardown_fixture(None);
        let holder = Holder::file(wt.path());
        let result = merge_and_teardown_worktree(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut allow_all,
        )
        .expect("merged");
        assert!(result.merged && !result.worktree_removed && !result.branch_deleted);
        let why = result.removal_error.expect("why it stays");
        assert!(why.contains("a program still has"), "{why}");
        assert!(dir.path().join("feature.txt").exists(), "it landed");
        assert!(wt.path().join("feature.txt").exists() && is_listed(dir.path(), wt.path()));
        holder.let_go();
    }

    /// Moves the lane aside and stops there, as an app that dies would: the
    /// unwinding drops only what lives in memory.
    fn die_after_the_move(repo: &Path, lane: &str) -> PathBuf {
        let mut at = PathBuf::new();
        let died = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            try_rename_aside(repo, lane, true, &mut |aside| {
                at = aside.to_path_buf();
                std::panic::resume_unwind(Box::new("died"));
            })
        }));
        assert!(died.is_err());
        assert!(at.join("feature.txt").exists() && !Path::new(lane).exists());
        at
    }

    #[test]
    fn a_worktree_moved_by_a_removal_that_died_is_put_back_by_the_next_sweep() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        let lane = wt.path().to_str().unwrap();
        let aside = die_after_the_move(repo, lane);
        std::fs::write(aside.join("late.txt"), "written after the save\n").unwrap();

        let report = sweep_teardown_asides(repo);

        assert_eq!(report.removed, 0, "{report:?}");
        assert!(report.problems[0].contains("put back"), "{report:?}");
        assert!(wt.path().join("late.txt").exists());
        assert!(!wt.path().join(SENTINEL_FILE).exists());
        assert!(still_listed(repo, lane).unwrap());
        assert!(teardown_entries(repo).is_empty(), "nothing is left to say");
    }

    #[test]
    fn a_worktree_that_cannot_go_back_is_kept_and_its_record_with_it() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        let lane = wt.path().to_str().unwrap();
        let aside = die_after_the_move(repo, lane);
        std::fs::create_dir(lane).unwrap();

        for _ in 0..2 {
            let report = sweep_teardown_asides(repo);
            assert_eq!(report.removed, 0, "{report:?}");
            assert_eq!(report.problems.len(), 1, "{report:?}");
            assert!(aside.join("feature.txt").exists());
        }
        let held = files_set_aside(repo, lane).unwrap().expect("still aside");
        assert_eq!(
            held.at.canonicalize().unwrap(),
            aside.canonicalize().unwrap()
        );
        assert!(held.why.contains("something else is at"), "{held:?}");

        // Its place is free again.
        std::fs::remove_dir(lane).unwrap();
        assert_eq!(files_set_aside(repo, lane).unwrap(), None);
        assert!(wt.path().join("feature.txt").exists() && !aside.exists());
    }

    /// Another living Waylode took longer than [`FOREIGN_ASIDE_MIN_AGE`] over
    /// its last look: its aside is neither deleted nor put back.
    #[test]
    fn a_move_that_another_living_process_has_not_decided_on_is_left_alone() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        let lane = wt.path().to_str().unwrap();
        let mut other = std::process::Command::new("git")
            .args(["hash-object", "--stdin"])
            .current_dir(repo)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn_locked()
            .unwrap();
        let holding = teardown_holding_dir(repo);
        std::fs::create_dir_all(&holding).unwrap();
        let name = format!("{}-11-1", other.id());
        let aside = holding.join(&name);
        let started = crate::sysload::procscan::process_start_us(other.id());
        assert!(started.is_some());
        let marker = holding.join(format!("{name}{UNDECIDED}"));
        write_undecided(&marker, Path::new(lane), &aside, started).unwrap();
        std::fs::rename(lane, &aside).unwrap();

        let report = sweep_teardown_asides(repo);
        let vanished = finish_vanished_worktree(repo, lane, &mut |_| Ok(()));
        let pruned = prune_worktree(repo.to_str().unwrap()).unwrap_err();

        assert_eq!(report, SweepReport::default());
        assert!(
            pruned.message().contains("still at work"),
            "{pruned}",
            pruned = pruned.message()
        );
        assert!(aside.join("feature.txt").exists() && !Path::new(lane).exists());
        assert!(vanished.is_err(), "its record is not finished off either");
        assert!(still_listed(repo, lane).unwrap());

        drop(other.stdin.take());
        other.wait().unwrap();
        sweep_teardown_asides(repo);
        assert!(wt.path().join("feature.txt").exists());
    }

    /// The pid in a marker belongs to a living process, but to one that started
    /// at another time than the one that moved the worktree.
    #[test]
    fn a_worktree_does_not_stay_aside_for_a_process_that_only_has_the_movers_pid() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        let lane = wt.path().to_str().unwrap();
        let mut other = std::process::Command::new("git")
            .args(["hash-object", "--stdin"])
            .current_dir(repo)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn_locked()
            .unwrap();
        let started = crate::sysload::procscan::process_start_us(other.id()).unwrap();
        let holding = teardown_holding_dir(repo);
        std::fs::create_dir_all(&holding).unwrap();
        let name = format!("{}-11-1", other.id());
        let aside = holding.join(&name);
        let marker = holding.join(format!("{name}{UNDECIDED}"));
        let earlier = started - 60_000_000;
        write_undecided(&marker, Path::new(lane), &aside, Some(earlier)).unwrap();
        std::fs::rename(lane, &aside).unwrap();

        let notes = settle_removals(repo.to_str().unwrap());

        assert!(notes[0].contains("was put back"), "{notes:?}");
        assert!(wt.path().join("feature.txt").exists() && !aside.exists());
        assert!(!marker.exists());
        drop(other.stdin.take());
        other.wait().unwrap();
    }

    /// What a removal writes about itself is what the next start compares with.
    #[test]
    fn a_marker_holds_the_start_of_the_process_that_wrote_it() {
        let (dir, wt) = teardown_fixture(None);
        die_after_the_move(dir.path(), wt.path().to_str().unwrap());
        let moves = undecided_in(&teardown_holding_dir(dir.path())).unwrap();
        assert_eq!(moves.len(), 1);
        assert_eq!(moves[0].pid, std::process::id());
        assert!(moves[0].started_us.is_some());
        assert_eq!(
            moves[0].started_us,
            crate::sysload::procscan::process_start_us(std::process::id())
        );
    }

    /// The record is the only thing that knows what was staged, and the commit
    /// that a detached `HEAD` is on.
    #[test]
    fn a_prune_after_a_removal_that_died_takes_nothing_of_the_worktree() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        let repo_text = repo.to_str().unwrap();
        let lane = wt.path().to_str().unwrap();
        git_text(wt.path(), &["checkout", "-q", "--detach"]).unwrap();
        let commit = ["commit", "-q", "--allow-empty", "-m", "only here"];
        git_text(wt.path(), &commit).unwrap();
        let head = git_text(wt.path(), &["rev-parse", "HEAD"]).unwrap();
        std::fs::write(wt.path().join("staged.txt"), "staged\n").unwrap();
        git_text(wt.path(), &["add", "staged.txt"]).unwrap();
        let aside = die_after_the_move(repo, lane);

        // Its place is taken: the record has to stay.
        std::fs::create_dir(lane).unwrap();
        let refused = prune_worktree(repo_text).unwrap_err();
        assert!(
            refused.message().contains("something else is at"),
            "{why}",
            why = refused.message()
        );
        assert!(aside.join("staged.txt").exists());
        assert!(still_listed(repo, lane).unwrap());

        std::fs::remove_dir(lane).unwrap();
        prune_worktree(repo_text).expect("prune");

        assert_eq!(git_text(wt.path(), &["rev-parse", "HEAD"]).unwrap(), head);
        let staged = git_text(wt.path(), &["diff", "--cached", "--name-only"]).unwrap();
        assert_eq!(staged.trim(), "staged.txt");
    }

    #[cfg(unix)]
    #[test]
    fn opening_a_repository_puts_a_worktree_back_also_without_its_folder() {
        let (dir, _wt) = teardown_fixture(None);
        let repo = dir.path();
        let outer = tempfile::tempdir().unwrap();
        let races = outer.path().join("races");
        let lane = races.join("one").join("lane");
        let lane_text = lane.to_str().unwrap();
        let add = ["worktree", "add", "-q", "--detach", lane_text];
        git_text(repo, &add).unwrap();
        std::fs::write(lane.join("feature.txt"), "work\n").unwrap();
        die_after_the_move(repo, lane_text);
        std::fs::remove_dir_all(&races).unwrap();

        // Something that is no folder is where the folder has to be.
        std::fs::write(&races, "").unwrap();
        let held = settle_removals(repo.to_str().unwrap());
        assert!(held[0].contains("could not be made"), "{held:?}");

        std::fs::remove_file(&races).unwrap();
        let back = settle_removals(repo.to_str().unwrap());
        assert!(back[0].contains("was put back"), "{back:?}");
        assert!(lane.join("feature.txt").exists());
        assert!(still_listed(repo, lane_text).unwrap());
        assert!(settle_removals(repo.to_str().unwrap()).is_empty());
    }

    /// A lane in the repository's own folder, as those of a race are, so its
    /// record names it relative to itself where Git can do that. A removal of
    /// it died, and the folder it was in was cleaned up since.
    #[cfg(unix)]
    fn dead_removal_without_its_folder() -> (tempfile::TempDir, tempfile::TempDir, PathBuf) {
        let (dir, wt) = teardown_fixture(None);
        let folder = dir.path().join(".gitpulse").join("races").join("one");
        std::fs::create_dir_all(&folder).unwrap();
        let lane = folder.join("lane");
        let lane_text = lane.to_str().unwrap();
        add_worktree_extended(
            dir.path().to_str().unwrap(),
            lane_text,
            Some("lane"),
            None,
            false,
            false,
            false,
        )
        .expect("created worktree");
        let record = find_own_worktree_record(dir.path(), lane_text)
            .unwrap()
            .unwrap();
        let named = std::fs::read_to_string(record.join("gitdir")).unwrap();
        assert_eq!(
            Path::new(named.trim()).is_relative(),
            worktree_relative_paths_supported(),
            "{named}"
        );
        std::fs::write(lane.join("feature.txt"), "work\n").unwrap();
        die_after_the_move(dir.path(), lane_text);
        std::fs::remove_dir(&folder).unwrap();
        (dir, wt, lane)
    }

    #[cfg(unix)]
    #[test]
    fn a_worktree_with_a_relative_record_is_put_back_also_without_its_folder() {
        let (dir, _wt, lane) = dead_removal_without_its_folder();

        let back = settle_removals(dir.path().to_str().unwrap());

        assert!(back[0].contains("was put back"), "{back:?}");
        assert!(lane.join("feature.txt").exists());
        assert!(still_listed(dir.path(), lane.to_str().unwrap()).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn a_prune_puts_a_worktree_with_a_relative_record_back_also_without_its_folder() {
        let (dir, _wt, lane) = dead_removal_without_its_folder();
        let repo_text = dir.path().to_str().unwrap();

        // Something that is no folder is where its folder has to be.
        let folder = lane.parent().unwrap();
        std::fs::write(folder, "").unwrap();
        let refused = prune_worktree(repo_text).unwrap_err();
        assert!(
            refused.message().contains("could not be made"),
            "{why}",
            why = refused.message()
        );
        // Asked of the records: Git lists it with an empty path meanwhile.
        let record = find_own_worktree_record(dir.path(), lane.to_str().unwrap()).unwrap();
        assert!(record.is_some_and(|record| record.join("HEAD").exists()));

        std::fs::remove_file(folder).unwrap();
        prune_worktree(repo_text).expect("prune");

        assert!(lane.join("feature.txt").exists());
        assert!(still_listed(dir.path(), lane.to_str().unwrap()).unwrap());
    }

    #[test]
    fn a_path_is_the_same_place_also_when_the_folders_above_it_are_gone() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("a/b")).unwrap();
        let known = dir.path().canonicalize().unwrap();
        let around = dir.path().join("a/b/../..");

        for gone in ["lane", "one/lane", "races/one/lane"] {
            assert_eq!(lane_identity(&around.join(gone)), known.join(gone));
            assert_eq!(lane_identity(&dir.path().join(gone)), known.join(gone));
        }
        assert_ne!(
            lane_identity(&around.join("one/lane")),
            lane_identity(&dir.path().join("two/lane"))
        );
        // What a `..` after a missing folder means cannot be known.
        let unknown = dir.path().join("gone/../lane/..");
        assert_eq!(lane_identity(&unknown), unknown);
    }

    /// A marker that names any other folder moves nothing, and nothing is
    /// deleted or pruned on the strength of it.
    #[test]
    fn a_marker_that_names_a_folder_of_somebody_else_moves_nothing() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        let lane = wt.path().to_str().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::write(elsewhere.path().join("precious.txt"), "keep\n").unwrap();
        let holding = teardown_holding_dir(repo);
        std::fs::create_dir_all(&holding).unwrap();
        let away = wt.path().with_extension("away");
        std::fs::rename(lane, &away).unwrap();
        let marker = holding.join(format!("1-11-1{UNDECIDED}"));
        write_undecided(&marker, Path::new(lane), elsewhere.path(), None).unwrap();

        assert!(prune_worktree(repo.to_str().unwrap()).is_err());
        assert_eq!(settle_removals(repo.to_str().unwrap()).len(), 1);

        assert!(elsewhere.path().join("precious.txt").exists());
        assert!(!Path::new(lane).exists());
        std::fs::rename(&away, lane).unwrap();
    }

    /// Folders that stay do not use up the cap for those that can go.
    #[test]
    fn folders_that_stay_do_not_hold_up_the_sweep() {
        let (dir, _wt) = teardown_fixture(None);
        for n in 0..SWEEP_CAP + 2 {
            let name = format!("1-{}-{n}", 100 + n);
            plant_aside(dir.path(), &name);
            std::fs::write(
                teardown_holding_dir(dir.path()).join(&name).join(HOLD_FILE),
                "",
            )
            .unwrap();
        }
        plant_aside(dir.path(), "1-900-1");

        let report = sweep_teardown_asides(dir.path());

        assert_eq!((report.removed, report.beyond_cap), (1, 0), "{report:?}");
        assert_eq!(report.problems.len(), SWEEP_CAP + 2);
        let notes = report.notes();
        assert_eq!(notes.len(), SWEEP_CAP + 1);
        assert!(notes[SWEEP_CAP].contains("2 more"), "{notes:?}");
    }

    /// A marker is trusted only for a name that is ours: one pointing at any
    /// other directory deletes nothing.
    #[test]
    fn the_sweep_will_not_follow_a_marker_to_a_directory_that_is_not_ours() {
        let (dir, _wt) = teardown_fixture(None);
        let victim = tempfile::tempdir().unwrap();
        std::fs::write(victim.path().join("precious.txt"), "keep\n").unwrap();
        let holding = teardown_holding_dir(dir.path());
        std::fs::create_dir_all(&holding).unwrap();
        std::fs::write(
            holding.join("1-6-6.sibling"),
            victim.path().to_string_lossy().as_bytes(),
        )
        .unwrap();
        let report = sweep_teardown_asides(dir.path());
        assert_eq!(report.removed, 0, "{report:?}");
        assert_eq!(report.problems.len(), 1, "{report:?}");
        assert!(victim.path().join("precious.txt").exists());
    }

    /// Entries not named like ours are none of the sweep's business.
    #[test]
    fn the_sweep_ignores_what_it_did_not_make() {
        let (dir, _wt) = teardown_fixture(None);
        let holding = teardown_holding_dir(dir.path());
        std::fs::create_dir_all(holding.join("keep-me")).unwrap();
        std::fs::write(holding.join("notes.txt"), "mine\n").unwrap();
        let report = sweep_teardown_asides(dir.path());
        assert_eq!(report, SweepReport::default());
        assert!(holding.join("keep-me").exists() && holding.join("notes.txt").exists());
    }

    // ---- Adversarial cases for the teardown lock split (CARD 22 S5-11) ----

    fn now_nanos() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    }

    fn add_lane_at(repo: &Path, at: &Path, branch: &str) {
        add_worktree_extended(
            repo.to_str().unwrap(),
            at.to_str().unwrap(),
            Some(branch),
            None,
            false,
            false,
            false,
        )
        .expect("worktree");
        crate::test_support::trust_repo(at);
    }

    /// Paths `git worktree list` reports, by lane identity.
    fn listed_lanes(repo: &Path) -> Vec<PathBuf> {
        git_text(repo, &["worktree", "list", "--porcelain"])
            .unwrap()
            .lines()
            .filter_map(|line| line.strip_prefix("worktree "))
            .map(|path| lane_identity(Path::new(path)))
            .collect()
    }

    fn is_listed(repo: &Path, lane: &Path) -> bool {
        listed_lanes(repo).contains(&lane_identity(lane))
    }

    /// Removes the lane with a recording deleter that really deletes.
    fn remove_recording(
        repo: &Path,
        lane: &Path,
        force: bool,
    ) -> (Result<WorktreeRemoval, CommandError>, Vec<PathBuf>) {
        let mut asides = Vec::new();
        let result = remove_worktree_with(
            repo.to_str().unwrap(),
            lane.to_str().unwrap(),
            force,
            &mut |aside: &Path| {
                asides.push(aside.to_path_buf());
                std::fs::remove_dir_all(aside)
            },
        );
        (result, asides)
    }

    /// 1. Sweep safety: a hard link and symlinks inside an aside are unlinked,
    ///    and what they reach is untouched.
    #[cfg(unix)]
    #[test]
    fn adv_sweep_unlinks_links_without_touching_what_they_reach() {
        use std::os::unix::fs::symlink;
        let (dir, _wt) = teardown_fixture(None);
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("precious.txt"), "keep\n").unwrap();
        std::fs::create_dir(outside.path().join("sub")).unwrap();
        std::fs::write(outside.path().join("sub/deep.txt"), "deep\n").unwrap();
        let aside = plant_aside(dir.path(), "1-11-1");
        std::fs::hard_link(
            outside.path().join("precious.txt"),
            aside.join("linked.txt"),
        )
        .unwrap();
        symlink(outside.path(), aside.join("home-link")).unwrap();
        symlink(outside.path().join("sub"), aside.join("build/sub-link")).unwrap();
        let report = sweep_teardown_asides(dir.path());
        assert_eq!(
            (report.removed, report.problems.len()),
            (1, 0),
            "{report:?}"
        );
        assert!(!aside.exists());
        assert_eq!(
            std::fs::read_to_string(outside.path().join("precious.txt")).unwrap(),
            "keep\n"
        );
        assert_eq!(
            std::fs::read_to_string(outside.path().join("sub/deep.txt")).unwrap(),
            "deep\n"
        );
    }

    /// 1. A pattern-named path that is a regular file is left and reported.
    #[test]
    fn adv_sweep_leaves_a_regular_file_named_like_an_aside() {
        let (dir, _wt) = teardown_fixture(None);
        let holding = teardown_holding_dir(dir.path());
        std::fs::create_dir_all(&holding).unwrap();
        std::fs::write(holding.join("1-12-1"), "not a directory\n").unwrap();
        let report = sweep_teardown_asides(dir.path());
        assert_eq!(report.removed, 0, "{report:?}");
        assert_eq!(report.problems.len(), 1, "{report:?}");
        assert!(holding.join("1-12-1").is_file());
    }

    /// 1. Pattern-looking things the sweep does not own are never visited: a
    ///    nested one under a user's folder in the holding directory, and a
    ///    sibling-pattern directory with no marker beside a worktree.
    #[test]
    fn adv_sweep_ignores_pattern_names_outside_its_own_listing() {
        let (dir, wt) = teardown_fixture(None);
        let holding = teardown_holding_dir(dir.path());
        std::fs::create_dir_all(holding.join("mine/1-13-1")).unwrap();
        std::fs::write(holding.join("mine/1-13-1/keep.txt"), "mine\n").unwrap();
        let beside = wt
            .path()
            .parent()
            .unwrap()
            .join(".docs.gitpulse-teardown-1-13-2");
        std::fs::create_dir_all(&beside).unwrap();
        std::fs::write(beside.join("keep.txt"), "mine\n").unwrap();
        let report = sweep_teardown_asides(dir.path());
        assert_eq!(report, SweepReport::default());
        assert!(holding.join("mine/1-13-1/keep.txt").exists() && beside.join("keep.txt").exists());
        std::fs::remove_dir_all(&beside).unwrap();
    }

    /// 1. A hostile or corrupt marker: `/`, a home directory, a path through
    ///    `..`, a symlink with a correct name, a name with a trailing newline.
    #[cfg(unix)]
    #[test]
    fn adv_sweep_refuses_hostile_markers() {
        use std::os::unix::fs::symlink;
        let (dir, _wt) = teardown_fixture(None);
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("precious.txt"), "keep\n").unwrap();
        let holding = teardown_holding_dir(dir.path());
        std::fs::create_dir_all(&holding).unwrap();
        let named = |stem: &str, text: String| {
            std::fs::write(holding.join(format!("{stem}.sibling")), text).unwrap();
        };
        named("1-14-1", "/".into());
        named("1-14-2", home.path().to_string_lossy().into_owned());
        named("1-14-3", format!("{}/..", home.path().display()));
        let link = home
            .path()
            .parent()
            .unwrap()
            .join(".x.gitpulse-teardown-1-14-4");
        let _ = std::fs::remove_file(&link);
        symlink(home.path(), &link).unwrap();
        named("1-14-4", link.to_string_lossy().into_owned());
        named("1-14-5", format!("{}\n", link.display()));
        named("1-14-6", String::new());
        named("1-14-7", "x".repeat(10_000));
        let report = sweep_teardown_asides(dir.path());
        let _ = std::fs::remove_file(&link);
        assert_eq!(report.removed, 0, "{report:?}");
        assert!(home.path().join("precious.txt").exists());
    }

    /// 1. A marker that names a correctly spelled directory in a user's own
    ///    folder deletes it: the sweep checks the spelling, not that the place
    ///    is one a teardown could have used. Needs a planted or corrupt marker
    ///    under the git directory.
    #[test]
    fn adv_a_marker_cannot_make_the_sweep_delete_a_users_own_pattern_named_folder() {
        let (dir, _wt) = teardown_fixture(None);
        let users = tempfile::tempdir().unwrap();
        let theirs = users.path().join(".docs.gitpulse-teardown-1-15-1");
        std::fs::create_dir_all(&theirs).unwrap();
        std::fs::write(theirs.join("precious.txt"), "keep\n").unwrap();
        let holding = teardown_holding_dir(dir.path());
        std::fs::create_dir_all(&holding).unwrap();
        std::fs::write(
            holding.join("1-15-1.sibling"),
            theirs.to_string_lossy().as_bytes(),
        )
        .unwrap();
        let _ = sweep_teardown_asides(dir.path());
        assert!(
            theirs.join("precious.txt").exists(),
            "the sweep deleted a directory only because a marker named it"
        );
    }

    /// 1. An aside whose name says it was made in the future (a clock that
    ///    went backwards, or a bad name) is not held off forever.
    #[test]
    fn adv_a_foreign_aside_dated_far_in_the_future_is_eventually_swept() {
        let (dir, _wt) = teardown_fixture(None);
        let foreign = std::process::id().wrapping_add(1);
        let tomorrow = now_nanos() + 24 * 3600 * 1_000_000_000;
        let aside = plant_aside(dir.path(), &format!("{foreign}-{tomorrow}-1"));
        let report = sweep_teardown_asides(dir.path());
        assert_eq!(report.removed, 1, "{report:?}");
        assert!(!aside.exists());
    }

    /// 1. A foreign aside older than the age rule is swept.
    #[test]
    fn adv_a_foreign_aside_past_the_age_rule_is_swept() {
        let (dir, _wt) = teardown_fixture(None);
        let foreign = std::process::id().wrapping_add(1);
        let old = now_nanos() - 31 * 1_000_000_000;
        let aside = plant_aside(dir.path(), &format!("{foreign}-{old}-1"));
        let report = sweep_teardown_asides(dir.path());
        assert_eq!(report.removed, 1, "{report:?}");
        assert!(!aside.exists());
    }

    /// 1. Two sweeps at once (two threads here; two processes behave the same
    ///    way) over the same leftovers must both come back clean: the one that
    ///    loses the race is not a failure to report.
    #[test]
    fn adv_concurrent_sweeps_do_not_report_each_other_as_failures() {
        let (dir, _wt) = teardown_fixture(None);
        for round in 0..40 {
            for n in 0..4 {
                let aside = plant_aside(dir.path(), &format!("1-16-{round}{n}"));
                for file in 0..200 {
                    std::fs::write(aside.join(format!("f{file}")), "x").unwrap();
                }
            }
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
            let reports: Vec<SweepReport> = (0..2)
                .map(|_| {
                    let barrier = barrier.clone();
                    let repo = dir.path().to_path_buf();
                    std::thread::spawn(move || {
                        barrier.wait();
                        sweep_teardown_asides(&repo)
                    })
                })
                .collect::<Vec<_>>()
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect();
            for report in &reports {
                assert!(
                    report.problems.is_empty(),
                    "round {round}: a sweep reported a problem that was only the other sweep: {report:?}"
                );
            }
            assert!(teardown_entries(dir.path()).is_empty());
        }
    }

    fn list_holding(holding: &Path) -> EntryListing {
        Ok(std::fs::read_dir(holding)?
            .map(|entry| {
                entry.map(|entry| {
                    (
                        entry.file_name().to_string_lossy().into_owned(),
                        entry.path(),
                    )
                })
            })
            .collect())
    }

    /// 1. The aside is deleted by another sweep between this sweep's listing
    ///    and its delete: the delete says NotFound, which is the goal state.
    #[test]
    fn the_sweep_does_not_report_an_aside_a_concurrent_sweep_deleted_first() {
        let (dir, _wt) = teardown_fixture(None);
        let aside = plant_aside(dir.path(), "1-35-1");
        let report = sweep_teardown_asides_from(dir.path(), &list_holding, &|path| {
            std::fs::remove_dir_all(path)?; // the other sweep wins
            std::fs::remove_dir_all(path) // this sweep's delete finds nothing
        });
        assert!(report.problems.is_empty(), "{report:?}");
        assert!(!aside.exists());
    }

    /// A delete another delete is finishing answers NotFound on unix and, on
    /// Windows, "access denied" or "directory not empty" until the tree is
    /// gone. Anything else is the caller's error as it came.
    #[test]
    fn only_the_answers_of_a_tree_another_delete_is_finishing_are_waited_out() {
        use std::io::{Error, ErrorKind};
        assert!(is_vanishing_walk(&Error::from(ErrorKind::NotFound)));
        for kind in [
            ErrorKind::PermissionDenied,
            ErrorKind::DirectoryNotEmpty,
            ErrorKind::ResourceBusy,
        ] {
            assert_eq!(
                is_vanishing_walk(&Error::from(kind)),
                cfg!(windows),
                "{kind:?}"
            );
        }
        assert!(!is_vanishing_walk(&Error::other("disk on fire")));
        assert!(!is_vanishing_walk(&Error::from(ErrorKind::TimedOut)));
    }

    /// The sweep's look at an aside a concurrent sweep is deleting waits out
    /// the same answers the delete does: on Windows a delete-pending entry says
    /// "Access is denied" until it is gone (CI: the concurrent-sweeps test,
    /// round 25, "could not look at …: Access is denied. (os error 5)").
    /// Elsewhere, and for any other error, the first answer stands, and a
    /// denial that never settles is returned after a bounded number of looks.
    #[test]
    fn a_look_at_an_aside_another_delete_is_finishing_waits_for_the_answer() {
        use std::cell::Cell;
        use std::io::{Error, ErrorKind};
        let calls = Cell::new(0);
        let settled: std::io::Result<()> = settle_vanishing(
            || {
                calls.set(calls.get() + 1);
                Err(Error::from(if calls.get() < 3 {
                    ErrorKind::PermissionDenied
                } else {
                    ErrorKind::NotFound
                }))
            },
            Duration::ZERO,
        );
        let (kind, looks) = if cfg!(windows) {
            (ErrorKind::NotFound, 3)
        } else {
            (ErrorKind::PermissionDenied, 1)
        };
        assert_eq!(settled.unwrap_err().kind(), kind);
        assert_eq!(calls.get(), looks);

        let calls = Cell::new(0);
        let stuck: std::io::Result<()> = settle_vanishing(
            || {
                calls.set(calls.get() + 1);
                Err(Error::from(ErrorKind::PermissionDenied))
            },
            Duration::ZERO,
        );
        assert_eq!(stuck.unwrap_err().kind(), ErrorKind::PermissionDenied);
        assert_eq!(
            calls.get(),
            if cfg!(windows) {
                VANISHED_WALK_RETRIES + 1
            } else {
                1
            }
        );

        let calls = Cell::new(0);
        let other: std::io::Result<()> = settle_vanishing(
            || {
                calls.set(calls.get() + 1);
                Err(Error::other("disk on fire"))
            },
            Duration::ZERO,
        );
        assert!(other.is_err());
        assert_eq!(calls.get(), 1);
    }

    /// 1. The other sweep deletes children while this one walks the tree, so
    ///    NotFound surfaces from inside the recursive delete.
    #[test]
    fn deleting_an_aside_survives_children_vanishing_mid_walk() {
        let dir = tempfile::tempdir().unwrap();
        let aside = dir.path().join("1-36-1");
        std::fs::create_dir_all(aside.join("build")).unwrap();
        std::fs::write(aside.join("build/out.o"), "object\n").unwrap();
        let attempts = std::cell::Cell::new(0);
        let result = delete_dir_tree_with(&aside, &|path| {
            attempts.set(attempts.get() + 1);
            if attempts.get() == 1 {
                // The other sweep removes a child, then this walk trips on it.
                std::fs::remove_file(path.join("build/out.o")).unwrap();
                return Err(std::io::Error::from(std::io::ErrorKind::NotFound));
            }
            std::fs::remove_dir_all(path)
        });
        assert!(result.is_ok(), "{result:?}");
        assert!(!aside.exists());
        assert_eq!(attempts.get(), 2);
    }

    /// 1. Only NotFound is the goal state: a delete that is refused is still
    ///    reported.
    #[cfg(unix)]
    #[test]
    fn the_sweep_still_reports_an_aside_it_is_not_permitted_to_delete() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, _wt) = teardown_fixture(None);
        let aside = plant_aside(dir.path(), "1-37-1");
        let holding = aside.parent().unwrap().to_path_buf();
        std::fs::set_permissions(&holding, std::fs::Permissions::from_mode(0o500)).unwrap();
        let report = sweep_teardown_asides_from(dir.path(), &list_holding, &delete_dir_tree);
        std::fs::set_permissions(&holding, std::fs::Permissions::from_mode(0o700)).unwrap();
        if report.removed == 1 {
            return; // running as a user the mode does not bind (root)
        }
        assert_eq!(report.problems.len(), 1, "{report:?}");
        assert!(
            report.problems[0].contains("could not delete the leftover"),
            "{report:?}"
        );
        assert!(aside.exists());
    }

    /// 1. An aside this process is deleting right now is not swept, marker or
    ///    no marker, even when its name is old enough for any other rule.
    #[test]
    fn adv_an_aside_in_flight_in_this_process_is_not_swept() {
        let (dir, _wt) = teardown_fixture(None);
        let aside = plant_aside(dir.path(), &format!("{}-1-17", std::process::id()));
        let held = TeardownAside::register(aside.clone(), None);
        let report = sweep_teardown_asides(dir.path());
        assert_eq!(report.removed, 0, "{report:?}");
        assert!(aside.join("build/out.o").exists());
        drop(held);
        let report = sweep_teardown_asides(dir.path());
        assert_eq!(report.removed, 1, "{report:?}");
    }

    /// 1/3. A sweep that runs while a teardown's deleter is parked (the real
    /// delete is in progress) leaves that teardown's aside alone.
    #[test]
    fn adv_a_sweep_during_a_live_delete_leaves_that_aside_alone() {
        let (dir, wt) = teardown_fixture(None);
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<PathBuf>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let repo_text = dir.path().to_str().unwrap().to_string();
        let wt_text = wt.path().to_str().unwrap().to_string();
        let removal = std::thread::spawn(move || {
            remove_worktree_with(&repo_text, &wt_text, true, &mut |aside: &Path| {
                entered_tx.send(aside.to_path_buf()).unwrap();
                let _ = release_rx.recv_timeout(Duration::from_secs(30));
                std::fs::remove_dir_all(aside)
            })
        });
        let aside = entered_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("deleter");
        let report = sweep_teardown_asides(dir.path());
        assert_eq!(
            report,
            SweepReport::default(),
            "the sweep touched a live delete"
        );
        assert!(
            aside.join("feature.txt").exists(),
            "the sweep deleted a live aside"
        );
        release_tx.send(()).unwrap();
        assert_eq!(removal.join().unwrap().unwrap(), WorktreeRemoval::default());
    }

    /// 2. A worktree path with spaces and non-ASCII characters.
    #[test]
    fn adv_unicode_and_space_worktree_path_takes_the_split() {
        let (dir, _wt) = teardown_fixture(None);
        let parent = tempfile::tempdir().unwrap();
        let lane = parent.path().join("wörk tree ✓ 日本");
        add_lane_at(dir.path(), &lane, "uni-lane");
        std::fs::write(lane.join("ünï.txt"), "x").unwrap();
        let (result, asides) = remove_recording(dir.path(), &lane, true);
        assert_eq!(result.unwrap(), WorktreeRemoval::default());
        assert_eq!(asides.len(), 1, "{asides:?}");
        assert!(!lane.exists() && !is_listed(dir.path(), &lane));
        assert!(teardown_entries(dir.path()).is_empty());
    }

    /// 2. A long final component (the holding-directory aside has its own short
    ///    name, so the length of the worktree's does not matter).
    #[test]
    fn adv_a_very_long_worktree_name_takes_the_split() {
        let (dir, _wt) = teardown_fixture(None);
        let parent = tempfile::tempdir().unwrap();
        // Windows refuses a path past MAX_PATH (260), and git's own
        // `.git/worktrees/<name>` record is named after the final component
        // too, so 240 characters under a temp directory cannot be created
        // there at all: git stops at "Filename too long" before the removal
        // this test is about. 100 is the longest name that leaves the record,
        // and the sibling aside Windows moves a lane to, inside the limit.
        let name_len = if cfg!(windows) { 100 } else { 240 };
        let lane = parent.path().join("l".repeat(name_len));
        add_lane_at(dir.path(), &lane, "long-lane");
        let (result, asides) = remove_recording(dir.path(), &lane, true);
        assert_eq!(result.unwrap(), WorktreeRemoval::default());
        assert_eq!(asides.len(), 1, "{asides:?}");
        assert!(!lane.exists() && !is_listed(dir.path(), &lane));
    }

    /// 2. A process whose cwd is inside the worktree: macOS allows the rename.
    #[cfg(unix)]
    #[test]
    fn adv_a_running_process_inside_the_worktree_does_not_stop_the_removal() {
        let (dir, wt) = teardown_fixture(None);
        let mut child = std::process::Command::new("sleep")
            .arg("120")
            .current_dir(wt.path())
            .spawn_locked()
            .expect("sleep");
        let (result, asides) = remove_recording(dir.path(), wt.path(), true);
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(result.unwrap(), WorktreeRemoval::default());
        assert_eq!(asides.len(), 1, "{asides:?}");
        assert!(!wt.path().exists() && !is_listed(dir.path(), wt.path()));
    }

    /// 2. A worktree holding a nested repository: forced, it goes whole; not
    ///    forced, git's refusal applies and nothing moves.
    #[test]
    fn adv_a_nested_repository_inside_the_worktree() {
        let (dir, wt) = teardown_fixture(None);
        let nested = wt.path().join("vendor/inner");
        std::fs::create_dir_all(&nested).unwrap();
        crate::test_support::git_in(&nested, &["init", "-b", "main", "."]);
        std::fs::write(nested.join("f"), "x").unwrap();
        crate::test_support::git_in(&nested, &["add", "."]);
        crate::test_support::git_in(
            &nested,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-m",
                "i",
            ],
        );
        let (refused, asides) = remove_recording(dir.path(), wt.path(), false);
        assert!(
            refused.is_err() && asides.is_empty(),
            "{refused:?} {asides:?}"
        );
        assert!(nested.join("f").exists() && teardown_entries(dir.path()).is_empty());
        let (result, asides) = remove_recording(dir.path(), wt.path(), true);
        assert_eq!(result.unwrap(), WorktreeRemoval::default());
        assert_eq!(asides.len(), 1);
        assert!(!wt.path().exists());
    }

    /// 2. A worktree path that is a symlink to the worktree: the real
    ///    directory goes, as `git worktree remove` of the resolved path did.
    #[cfg(unix)]
    #[test]
    fn adv_a_symlinked_worktree_path_removes_the_real_directory() {
        let (dir, wt) = teardown_fixture(None);
        let links = tempfile::tempdir().unwrap();
        let link = links.path().join("lane-link");
        std::os::unix::fs::symlink(wt.path(), &link).unwrap();
        let (result, _) = remove_recording(dir.path(), &link, true);
        assert_eq!(result.unwrap(), WorktreeRemoval::default());
        assert!(!wt.path().exists(), "the real directory is still there");
        assert!(!is_listed(dir.path(), wt.path()));
        assert!(teardown_entries(dir.path()).is_empty());
    }

    /// 2. Removing the checkout the call is made from (repo = the worktree
    ///    itself) leaves no half state: the directory is there exactly when git
    ///    lists it.
    #[test]
    fn adv_removing_the_worktree_the_call_is_rooted_in_is_not_half_done() {
        let (dir, wt) = teardown_fixture(None);
        let mut deleted = Vec::new();
        let result = remove_worktree_with(
            wt.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            true,
            &mut |aside: &Path| {
                deleted.push(aside.to_path_buf());
                std::fs::remove_dir_all(aside)
            },
        );
        let here = wt.path().exists();
        let listed = is_listed(dir.path(), wt.path());
        eprintln!("self-removal: {result:?} dir_exists={here} listed={listed} deleted={deleted:?}");
        assert_eq!(
            here, listed,
            "half state: dir_exists={here} listed={listed} ({result:?})"
        );
        assert!(teardown_entries(dir.path()).is_empty() || deleted.is_empty());
    }

    /// 2. The main checkout is never renamed.
    #[test]
    fn adv_the_main_checkout_is_not_renamed() {
        let (dir, _wt) = teardown_fixture(None);
        let (result, asides) = remove_recording(dir.path(), dir.path(), true);
        assert!(result.is_err(), "{result:?}");
        assert!(asides.is_empty());
        assert!(dir.path().join("README.md").exists());
        assert!(teardown_entries(dir.path()).is_empty());
    }

    /// 2. A worktree whose parent is read-only cannot be renamed out, and Git could
    ///    empty it but not remove it. It is kept whole, and nothing is left behind.
    #[cfg(unix)]
    #[test]
    fn adv_a_worktree_in_a_read_only_folder_is_kept_whole() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, _wt) = teardown_fixture(None);
        let parent = tempfile::tempdir().unwrap();
        let lane = parent.path().join("lane");
        add_lane_at(dir.path(), &lane, "ro-parent-lane");
        std::fs::set_permissions(parent.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let files = |lane: &Path| std::fs::read_dir(lane).unwrap().count();
        let before = files(&lane);
        let (result, asides) = remove_recording(dir.path(), &lane, true);
        std::fs::set_permissions(parent.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let kept = result.expect_err("nothing in that folder can be removed");
        assert!(kept.contains("could not be moved"), "{}", kept.message());
        assert_eq!(files(&lane), before, "{}", kept.message());
        assert!(is_listed(dir.path(), &lane), "{}", kept.message());
        assert!(
            asides.is_empty(),
            "renamed out of a read-only parent: {asides:?}"
        );
        assert!(teardown_entries(dir.path()).is_empty());
    }

    /// 2/4. A read-only directory inside the worktree makes the delete fail
    /// after the worktree is already unlisted: reported, named, kept for the
    /// sweep, and cleared by the next removal once it can be.
    #[cfg(unix)]
    #[test]
    fn adv_an_undeletable_tree_is_reported_and_retried() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, wt) = teardown_fixture(None);
        let locked = wt.path().join("ro");
        std::fs::create_dir(&locked).unwrap();
        std::fs::write(locked.join("f"), "x").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        let (result, _) = remove_recording(dir.path(), wt.path(), true);
        let first = result.expect("the worktree is removed");
        let left = teardown_entries(dir.path());
        let reported = first
            .cleanup_error
            .clone()
            .expect("the failed delete is reported");
        assert!(!is_listed(dir.path(), wt.path()), "still listed");
        assert_eq!(left.len(), 1, "{left:?}");
        assert!(reported.contains(&left[0]), "{reported}");
        let aside = teardown_holding_dir(dir.path()).join(&left[0]);
        // Still stuck: the next removal reports it again rather than hiding it.
        let other = tempfile::tempdir().unwrap();
        add_lane_at(dir.path(), other.path(), "undeletable-b");
        let (second, _) = remove_recording(dir.path(), other.path(), true);
        let second = second.expect("removed");
        assert!(
            !second.sweep_problems.is_empty() && second.cleanup_error.is_none(),
            "a leftover that cannot be deleted went quiet: {second:?}"
        );
        std::fs::set_permissions(aside.join("ro"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let third = tempfile::tempdir().unwrap();
        add_lane_at(dir.path(), third.path(), "undeletable-c");
        let (third, _) = remove_recording(dir.path(), third.path(), true);
        assert_eq!(third.unwrap(), WorktreeRemoval::default());
        assert!(teardown_entries(dir.path()).is_empty());
    }

    /// 3. Crash after the rename and before the record is removed: the aside
    ///    is swept by the next call, and the record left behind is consistent
    ///    (listed as a missing directory), clearable by prune.
    #[test]
    fn adv_crash_between_rename_and_record_removal_recovers() {
        let (dir, wt) = teardown_fixture(None);
        let holding = teardown_holding_dir(dir.path());
        std::fs::create_dir_all(&holding).unwrap();
        let aside = holding.join("1-20-1");
        std::fs::rename(wt.path(), &aside).unwrap();
        assert!(
            is_listed(dir.path(), wt.path()),
            "the record should still be there"
        );
        let other = second_lane(dir.path());
        let (result, _) = remove_recording(dir.path(), other.path(), true);
        assert_eq!(result.unwrap(), WorktreeRemoval::default());
        assert!(!aside.exists(), "the aside was not swept");
        // Retrying the same removal: what does the person get?
        let retry = remove_worktree(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            true,
        );
        let merge_retry = merge_and_teardown_worktree(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut allow_all,
        );
        eprintln!("retry after crash: panel={retry:?} merge={merge_retry:?}");
        prune_worktree(dir.path().to_str().unwrap()).unwrap();
        assert!(
            !is_listed(dir.path(), wt.path()),
            "prune did not clear the record"
        );
        assert!(branch_exists(dir.path(), "feature-x"));
    }

    /// 3. The retry of a teardown whose worktree directory was moved aside by
    ///    a crash must not be stuck: either it finishes, or it says what to do.
    #[test]
    fn adv_the_same_removal_retried_after_a_crash_finishes() {
        let (dir, wt) = teardown_fixture(None);
        let holding = teardown_holding_dir(dir.path());
        std::fs::create_dir_all(&holding).unwrap();
        std::fs::rename(wt.path(), holding.join("1-21-1")).unwrap();
        let retry = remove_worktree(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            true,
        );
        assert!(
            retry.is_ok(),
            "the retry of the same removal is refused: {retry:?}"
        );
        assert!(!is_listed(dir.path(), wt.path()));
    }

    /// 3. Crash after the record is gone and before the delete: the aside is
    ///    all that is left, and the sweep takes it.
    #[test]
    fn adv_crash_after_record_removal_leaves_only_an_aside_the_sweep_takes() {
        let (dir, wt) = teardown_fixture(None);
        let holding = teardown_holding_dir(dir.path());
        std::fs::create_dir_all(&holding).unwrap();
        let aside = holding.join("1-22-1");
        std::fs::rename(wt.path(), &aside).unwrap();
        git_text(dir.path(), &["worktree", "prune", "--expire", "now"]).unwrap();
        assert!(!is_listed(dir.path(), wt.path()));
        let report = sweep_teardown_asides(dir.path());
        assert_eq!(report.removed, 1, "{report:?}");
        assert!(!aside.exists());
    }

    /// 3. A delete that died half way: a partial tree is swept.
    #[test]
    fn adv_a_partially_deleted_tree_is_swept() {
        let (dir, _wt) = teardown_fixture(None);
        let aside = plant_aside(dir.path(), "1-23-1");
        std::fs::create_dir_all(aside.join("a/b/c")).unwrap();
        std::fs::write(aside.join("a/b/c/leaf"), "x").unwrap();
        std::fs::create_dir_all(aside.join("emptied")).unwrap();
        let report = sweep_teardown_asides(dir.path());
        assert_eq!(
            (report.removed, report.problems.len()),
            (1, 0),
            "{report:?}"
        );
        assert!(!aside.exists());
    }

    /// 4. The panel's removal with a failing delete: removed, unlisted,
    ///    the error names the aside.
    #[test]
    fn adv_panel_removal_with_a_failing_delete_reports_the_path() {
        let (dir, wt) = teardown_fixture(None);
        let removal = remove_worktree_with(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            true,
            &mut |_: &Path| Err(std::io::Error::other("disk on fire")),
        )
        .expect("removed");
        let left = teardown_entries(dir.path());
        let reported = removal.cleanup_error.expect("reported");
        assert!(
            reported.contains("disk on fire") && reported.contains(aside_name(&left[0])),
            "{reported}"
        );
        assert!(!is_listed(dir.path(), wt.path()) && !wt.path().exists());
    }

    /// 4. A sweep problem (a symlinked leftover) is carried in `cleanup_error`
    ///    of a removal whose own delete succeeded. The field is "something to
    ///    clean up", not "this delete failed".
    #[cfg(unix)]
    #[test]
    fn adv_a_sweep_problem_shows_on_an_unrelated_successful_removal() {
        let (dir, wt) = teardown_fixture(None);
        let target = tempfile::tempdir().unwrap();
        let holding = teardown_holding_dir(dir.path());
        std::fs::create_dir_all(&holding).unwrap();
        std::os::unix::fs::symlink(target.path(), holding.join("1-24-1")).unwrap();
        let (result, asides) = remove_recording(dir.path(), wt.path(), true);
        let removal = result.unwrap();
        assert_eq!(asides.len(), 1);
        // Reported, but in its own field: `cleanup_error` is about this
        // removal's own files, and this removal's delete succeeded.
        assert_eq!(removal.cleanup_error, None, "{removal:?}");
        assert_eq!(removal.sweep_problems.len(), 1, "{removal:?}");
        assert!(target.path().exists());
    }

    /// 5. When the deleter starts: the lock is free, the branch is already
    ///    deleted (under the lock), the lane is unlisted, and the post-merge hook
    ///    has not run yet; it runs after the delete.
    #[test]
    fn adv_lock_released_before_delete_branch_deleted_under_it_hooks_after() {
        // Hooks run through `sh -c`, or `cmd /C` on Windows. The Windows
        // command gate admits only plain words and `& && | ||` / `> >> <`: no
        // `:`, `\`, quotes or built-ins like `type`. So the Windows hook names
        // its marker relative to the hook's working directory, which is the
        // repository root (`run_repo_hooks(&repo, &repo, ..)`): the main
        // checkout, which neither the branch delete nor the lane's removal
        // touches. The marker is read from the same place.
        let marker_dir = tempfile::tempdir().unwrap();
        let unix_ran = marker_dir.path().join("hook-ran");
        let command = if cfg!(windows) {
            "echo ran> hook-ran".to_string()
        } else {
            format!("touch {}", unix_ran.display())
        };
        let hooks = serde_json::json!({"worktree": {"post_merge": [command]}}).to_string();
        let (dir, wt) = teardown_fixture(Some(&hooks));
        let ran = if cfg!(windows) {
            dir.path().join("hook-ran")
        } else {
            unix_ran
        };
        let other = second_lane(dir.path());
        let mut observed = None;
        let result = merge_and_teardown_with_seams(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut allow_all,
            &mut |_| {},
            &mut |aside: &Path| {
                assert_repo_is_free_meanwhile(dir.path(), other.path(), wt.path());
                observed = Some((branch_exists(dir.path(), "feature-x"), ran.exists()));
                std::fs::remove_dir_all(aside)
            },
        )
        .expect("merged");
        assert_eq!(
            observed,
            Some((false, false)),
            "(branch still there, hook already ran)"
        );
        assert!(
            result.worktree_removed && result.branch_deleted && result.hook_error.is_none(),
            "{result:?}"
        );
        assert!(ran.exists(), "the post-merge hook never ran");
    }

    /// A `pre_remove` hook list with one command, and the marker it leaves when
    /// it runs for the fixture's lane with the worktree still in its place.
    #[cfg(unix)]
    fn pre_remove_marker() -> (tempfile::TempDir, PathBuf, String) {
        let marker_dir = tempfile::tempdir().unwrap();
        let ran = marker_dir.path().join("torn-down");
        let command = format!(
            "test \"$WAYLODE_BRANCH\" = feature-x && test -e .git && touch {}",
            ran.display()
        );
        let hooks = serde_json::json!({"worktree": {"pre_remove": [command]}}).to_string();
        (marker_dir, ran, hooks)
    }

    #[cfg(unix)]
    fn remove_lane(
        dir: &tempfile::TempDir,
        wt: &tempfile::TempDir,
        force: bool,
    ) -> Result<WorktreeRemoval, CommandError> {
        remove_worktree(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            force,
        )
    }

    /// A container or database the worktree's setup made outlived it: nothing
    /// ran before the files were gone.
    #[cfg(unix)]
    #[test]
    fn an_approved_pre_remove_hook_runs_in_the_worktree_before_it_goes() {
        let (_marker, ran, hooks) = pre_remove_marker();
        let (dir, wt) = teardown_fixture(Some(&hooks));
        let removal = remove_lane(&dir, &wt, false).expect("removed");
        assert_eq!(removal, WorktreeRemoval::default());
        assert!(ran.exists(), "the hook never ran");
        assert!(!wt.path().exists() && !is_listed(dir.path(), wt.path()));
    }

    /// Once the files are gone the hook cannot be tried again, so a failure
    /// keeps the worktree; only force goes past it, and says so.
    #[cfg(unix)]
    #[test]
    fn a_failing_pre_remove_hook_keeps_the_worktree_unless_forced() {
        let (dir, wt) = teardown_fixture(Some(
            r#"{"worktree":{"pre_remove":["echo compose broke >&2; exit 4"]}}"#,
        ));
        let kept = remove_lane(&dir, &wt, false).expect_err("kept");
        // What the Worktrees panel offers to go past the hook on.
        assert_eq!(kept.kind(), IpcErrorKind::PreRemoveHookFailed, "{kept:?}");
        assert!(kept.contains("compose broke"), "{kept:?}");
        assert!(wt.path().is_dir() && is_listed(dir.path(), wt.path()));

        let removal = remove_lane(&dir, &wt, true).expect("forced");
        let said = removal.hook_error.expect("the failure is reported");
        assert!(said.contains("compose broke"), "{said}");
        assert!(!wt.path().exists());
    }

    /// A removal that is refused anyway leaves the worktree with what the hook
    /// would have taken down.
    #[cfg(unix)]
    #[test]
    fn a_worktree_that_stays_keeps_what_its_pre_remove_hook_takes_down() {
        let (_marker, ran, hooks) = pre_remove_marker();
        let (dir, wt) = teardown_fixture(Some(&hooks));
        let (repo, lane) = (dir.path().to_str().unwrap(), wt.path().to_str().unwrap());
        for force in [false, true] {
            let kept = remove_worktree_after_check(repo, lane, force, &mut |_| {
                Err("somebody works in it".into())
            })
            .expect_err("the check keeps it");
            assert!(kept.contains("somebody works in it"), "{kept:?}");
        }
        lock_worktree(repo, lane, None).expect("lock");
        remove_worktree(repo, lane, false).expect_err("a locked worktree stays");
        unlock_worktree(repo, lane).expect("unlock");
        std::fs::write(wt.path().join("unsaved.txt"), "work\n").unwrap();
        remove_worktree(repo, lane, false).expect_err("unsaved work stays");
        assert!(!ran.exists(), "the hook ran for a worktree that stayed");
        remove_worktree(repo, lane, true).expect("forced");
        assert!(ran.exists());
    }

    /// A hook takes minutes, and what the caller knew of the worktree before it
    /// is old by then: somebody can have started to work there meanwhile.
    #[cfg(unix)]
    #[test]
    fn what_a_caller_checks_is_asked_again_after_the_pre_remove_hook() {
        let (_marker, ran, hooks) = pre_remove_marker();
        let (dir, wt) = teardown_fixture(Some(&hooks));
        let (repo, lane) = (dir.path().to_str().unwrap(), wt.path().to_str().unwrap());
        let kept = remove_worktree_after_check(repo, lane, true, &mut |_| {
            if ran.exists() {
                return Err("somebody works in it now".into());
            }
            Ok(())
        })
        .expect_err("kept");
        assert!(kept.contains("somebody works in it now"), "{kept:?}");
        assert!(ran.exists(), "the hook never ran");
        assert!(wt.path().is_dir() && is_listed(dir.path(), wt.path()));
    }

    /// Neither consent that was not given nor a file that does not parse makes
    /// a worktree impossible to remove, and neither passes in silence.
    #[cfg(unix)]
    #[test]
    fn a_pre_remove_hook_that_may_not_run_is_said_and_the_worktree_goes() {
        let (_marker, ran, hooks) = pre_remove_marker();
        let (dir, wt) = teardown_fixture(Some(&hooks));
        let file = dir.path().join(".gitpulse/hooks.json");
        std::fs::write(&file, format!("{hooks} ")).unwrap();
        let removal = remove_lane(&dir, &wt, false).expect("removed");
        let said = removal.hook_notice.expect("the skip is reported");
        assert!(said.contains("not been approved"), "{said}");
        assert_eq!(removal.hook_error, None);
        assert!(!ran.exists() && !wt.path().exists());

        let other = second_lane(dir.path());
        std::fs::write(&file, "{ not json").unwrap();
        let removal = remove_lane(&dir, &other, false).expect("removed");
        let said = removal.hook_error.expect("the unread file is reported");
        assert!(said.contains("Invalid .gitpulse/hooks.json"), "{said}");
        assert!(!other.path().exists());
    }

    /// The landing's own teardown runs the hook too, with the repository free
    /// meanwhile, and not at all when the gate refuses the removal.
    #[cfg(unix)]
    #[test]
    fn a_merge_teardown_runs_the_pre_remove_hook_after_the_merge() {
        let (_marker, ran, hooks) = pre_remove_marker();
        let (dir, wt) = teardown_fixture(Some(&hooks));
        let refused = merge_and_teardown_worktree(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut |argv: &GateArgv<'_>| {
                if argv.join(" ").contains("worktree remove") {
                    return Err("not this one".into());
                }
                Ok(())
            },
        )
        .expect("merged");
        assert!(
            refused.merged && !refused.worktree_removed && !refused.branch_deleted,
            "{refused:?}"
        );
        assert!(!ran.exists(), "the hook ran for a refused removal");

        let (dir, wt) = teardown_fixture(Some(&hooks));
        let merged = merge_and_teardown_worktree(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut allow_all,
        )
        .expect("merged");
        assert!(
            merged.worktree_removed && merged.branch_deleted && merged.hook_notice.is_none(),
            "{merged:?}"
        );
        assert!(ran.exists(), "the hook never ran");
    }

    /// The merge stands; the lane whose hook failed is kept with the reason.
    #[cfg(unix)]
    #[test]
    fn a_failing_pre_remove_hook_keeps_a_merged_lane() {
        let (dir, wt) = teardown_fixture(Some(
            r#"{"worktree":{"pre_remove":["echo compose broke >&2; exit 4"]}}"#,
        ));
        let result = merge_and_teardown_worktree(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut allow_all,
        )
        .expect("merged");
        assert!(
            result.merged && !result.worktree_removed && !result.branch_deleted,
            "{result:?}"
        );
        let kept = result.removal_error.expect("why it was kept");
        assert!(
            kept.contains("pre_remove hook failed") && kept.contains("compose broke"),
            "{kept}"
        );
        assert!(wt.path().is_dir());
        // The repository's lock was given back.
        lock_worktree(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            None,
        )
        .expect("the repository is free");
    }

    /// Windows hooks run through `cmd /C`, and the command gate refuses an
    /// absolute drive path (`:`, `\`) and the `type` built-in. The refusal is
    /// reported after the merge and teardown it follows, and names the
    /// character it holds (the gate scans characters before command words, so
    /// `:` is named); the hook did not run. Tracked as a DevCouncil model
    /// extension (see CHANGELOG).
    #[cfg(windows)]
    #[test]
    fn a_post_merge_hook_outside_the_admitted_cmd_subset_is_refused_after_the_merge() {
        let marker_dir = tempfile::tempdir().unwrap();
        let ran = marker_dir.path().join("hook-ran");
        let command = format!("type nul > {}", ran.display());
        let hooks = serde_json::json!({"worktree": {"post_merge": [command]}}).to_string();
        let (dir, wt) = teardown_fixture(Some(&hooks));
        let result = merge_and_teardown_worktree(
            dir.path().to_str().unwrap(),
            wt.path().to_str().unwrap(),
            Some("main"),
            false,
            None,
            &mut allow_all,
        )
        .expect("merged");
        assert!(
            result.merged && result.worktree_removed && result.branch_deleted,
            "{result:?}"
        );
        let hook = result.hook_error.expect("the refused hook was reported");
        assert!(
            hook.contains("post_merge")
                && hook.contains("was refused")
                && hook.contains("holds `:`"),
            "{hook}"
        );
        assert!(!ran.exists(), "a refused hook ran");
    }

    /// 5. Two removals of the same lane at once: one wins, the other is
    ///    refused cleanly, and nothing is left behind.
    #[test]
    fn adv_two_removals_of_one_lane_leave_nothing_behind() {
        let (dir, wt) = teardown_fixture(None);
        let results: Vec<_> = (0..2)
            .map(|_| {
                let repo = dir.path().to_str().unwrap().to_string();
                let lane = wt.path().to_str().unwrap().to_string();
                std::thread::spawn(move || remove_worktree(&repo, &lane, true))
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        assert!(results.iter().any(Result::is_ok), "{results:?}");
        assert!(!wt.path().exists() && !is_listed(dir.path(), wt.path()));
        assert!(teardown_entries(dir.path()).is_empty());
    }

    /// One `hdiutil` call. A healthy one takes seconds; one that wedges (the
    /// image helper, a busy volume on detach) would otherwise park the suite.
    #[cfg(target_os = "macos")]
    const HDIUTIL_BUDGET: Duration = Duration::from_secs(60);

    /// A small APFS volume mounted under a temp directory, so a worktree can
    /// sit on another device than the repository's git directory.
    #[cfg(target_os = "macos")]
    struct DiskImage {
        mount: PathBuf,
        _dir: tempfile::TempDir,
    }

    #[cfg(target_os = "macos")]
    impl DiskImage {
        fn attach() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let image = dir.path().join("volume.dmg");
            let mount = dir.path().join("mnt");
            std::fs::create_dir(&mount).unwrap();
            // Built before the first hdiutil call so a call that wedges or
            // dies after mounting still reaches `Drop` and its detach.
            let mut volume = Self { mount, _dir: dir };
            let run = |args: &[&std::ffi::OsStr]| {
                let mut cmd = std::process::Command::new("hdiutil");
                cmd.args(args);
                let out = crate::test_support::run_within(
                    cmd,
                    "hdiutil",
                    crate::test_support::coverage_relaxed(HDIUTIL_BUDGET),
                );
                assert!(
                    out.success,
                    "hdiutil {args:?}: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            };
            run(&[
                "create".as_ref(),
                "-size".as_ref(),
                "64m".as_ref(),
                "-fs".as_ref(),
                "APFS".as_ref(),
                "-volname".as_ref(),
                "gpxdev".as_ref(),
                image.as_os_str(),
            ]);
            run(&[
                "attach".as_ref(),
                "-nobrowse".as_ref(),
                "-mountpoint".as_ref(),
                volume.mount.as_os_str(),
                image.as_os_str(),
            ]);
            volume.mount = volume.mount.canonicalize().unwrap();
            volume
        }
    }

    #[cfg(target_os = "macos")]
    impl Drop for DiskImage {
        fn drop(&mut self) {
            // Never panics: this also runs while another failure unwinds.
            let mut cmd = std::process::Command::new("hdiutil");
            cmd.args(["detach", "-force"]).arg(&self.mount);
            let _ = crate::engine::process::run_bounded(
                cmd,
                "hdiutil detach",
                // Held to the runner's ceiling: relaxed past it, the detach is refused unrun.
                crate::test_support::coverage_relaxed(HDIUTIL_BUDGET)
                    .min(crate::engine::process::NETWORK_TIMEOUT),
                None,
            );
        }
    }

    /// 2. Cross-device: the aside goes beside the lane with a marker in the
    ///    holding directory, both are cleaned up after the delete.
    #[cfg(target_os = "macos")]
    #[test]
    fn adv_cross_device_worktree_gets_a_sibling_aside_and_marker() {
        let (dir, _wt) = teardown_fixture(None);
        let volume = DiskImage::attach();
        let lane = volume.mount.join("lane");
        add_lane_at(dir.path(), &lane, "xdev-lane");
        assert!(
            !same_device(&lane, teardown_holding_dir(dir.path()).parent().unwrap()),
            "not a cross-device fixture"
        );
        let mut seen = None;
        let result = remove_worktree_with(
            dir.path().to_str().unwrap(),
            lane.to_str().unwrap(),
            true,
            &mut |aside: &Path| {
                seen = Some((aside.to_path_buf(), teardown_entries(dir.path())));
                std::fs::remove_dir_all(aside)
            },
        )
        .expect("removed");
        assert_eq!(result, WorktreeRemoval::default());
        let (aside, markers) = seen.expect("the deleter ran");
        assert_eq!(aside.parent().unwrap(), volume.mount, "{aside:?}");
        assert!(aside
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(".lane.gitpulse-teardown-"));
        assert_eq!(markers.len(), 1, "{markers:?}");
        assert!(markers[0].ends_with(".sibling"));
        assert!(
            teardown_entries(dir.path()).is_empty(),
            "marker left behind"
        );
        assert!(!lane.exists() && !aside.exists() && !is_listed(dir.path(), &lane));
    }

    /// 2/3. Cross-device, delete fails: the sibling aside and its marker stay;
    /// the next removal sweeps both.
    #[cfg(target_os = "macos")]
    #[test]
    fn adv_cross_device_failed_delete_is_swept_through_its_marker() {
        let (dir, _wt) = teardown_fixture(None);
        let volume = DiskImage::attach();
        let lane = volume.mount.join("lane");
        add_lane_at(dir.path(), &lane, "xdev-lane");
        let removal = remove_worktree_with(
            dir.path().to_str().unwrap(),
            lane.to_str().unwrap(),
            true,
            &mut |_: &Path| Err(std::io::Error::other("disk on fire")),
        )
        .expect("removed");
        assert!(removal.cleanup_error.is_some());
        assert_eq!(teardown_entries(dir.path()).len(), 1);
        let beside: Vec<_> = std::fs::read_dir(&volume.mount)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("gitpulse-teardown"))
            .collect();
        assert_eq!(beside.len(), 1, "{beside:?}");
        // The marker's name carries our pid and the time, so it is ours to
        // retry at once.
        let other = second_lane(dir.path());
        let (swept, _) = remove_recording(dir.path(), other.path(), true);
        assert_eq!(swept.unwrap(), WorktreeRemoval::default());
        assert!(teardown_entries(dir.path()).is_empty());
        assert!(
            !volume.mount.join(&beside[0]).exists(),
            "sibling aside not swept"
        );
    }

    /// 2. Cross-device with a final name so long the sibling aside's name
    ///    would exceed NAME_MAX: the rename cannot happen, so the removal is
    ///    in place as before, and no marker is left.
    #[cfg(target_os = "macos")]
    #[test]
    fn adv_cross_device_name_too_long_for_a_sibling_falls_back() {
        let (dir, _wt) = teardown_fixture(None);
        let volume = DiskImage::attach();
        let lane = volume.mount.join("n".repeat(250));
        add_lane_at(dir.path(), &lane, "xdev-long");
        let (result, asides) = remove_recording(dir.path(), &lane, true);
        assert_eq!(result.unwrap(), WorktreeRemoval::default());
        assert!(asides.is_empty(), "{asides:?}");
        assert!(teardown_entries(dir.path()).is_empty(), "marker leaked");
        assert!(!lane.exists() && !is_listed(dir.path(), &lane));
    }

    /// Records that cannot be read leave "a record points into it" unchecked,
    /// so the sweep deletes nothing that pass and says why.
    #[cfg(unix)]
    #[test]
    fn the_sweep_deletes_nothing_when_the_worktree_records_cannot_be_read() {
        if !crate::test_support::mode_000_denies(
            "the_sweep_deletes_nothing_when_the_worktree_records_cannot_be_read",
        ) {
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let (dir, _wt) = teardown_fixture(None);
        let aside = plant_aside(dir.path(), "1-31-1");
        let records = resolve_git_common_dir(dir.path())
            .unwrap()
            .join("worktrees");
        std::fs::set_permissions(&records, std::fs::Permissions::from_mode(0o000)).unwrap();
        let report = sweep_teardown_asides(dir.path());
        std::fs::set_permissions(&records, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(report.removed, 0, "{report:?}");
        assert_eq!(report.problems.len(), 1, "{report:?}");
        assert!(report.problems[0].contains("records"), "{report:?}");
        assert!(aside.join("build/out.o").exists(), "deleted blind");
        // Readable again, the same pass succeeds.
        assert_eq!(sweep_teardown_asides(dir.path()).removed, 1);
    }

    /// A record whose `gitdir` cannot be read is not skipped as pointing
    /// nowhere: that could be the one pointing into the aside.
    #[cfg(unix)]
    #[test]
    fn the_sweep_deletes_nothing_when_one_records_gitdir_cannot_be_read() {
        if !crate::test_support::mode_000_denies(
            "the_sweep_deletes_nothing_when_one_records_gitdir_cannot_be_read",
        ) {
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let (dir, _wt) = teardown_fixture(None);
        let aside = plant_aside(dir.path(), "1-32-1");
        let records = resolve_git_common_dir(dir.path())
            .unwrap()
            .join("worktrees");
        let record = std::fs::read_dir(&records)
            .unwrap()
            .flatten()
            .next()
            .expect("the fixture's lane has a record")
            .path();
        let gitdir = record.join("gitdir");
        std::fs::set_permissions(&gitdir, std::fs::Permissions::from_mode(0o000)).unwrap();
        let report = sweep_teardown_asides(dir.path());
        std::fs::set_permissions(&gitdir, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            (report.removed, report.problems.len()),
            (0, 1),
            "{report:?}"
        );
        assert!(aside.exists());
    }

    /// No `worktrees` directory means no linked worktrees, which is not a
    /// failure to read them: the sweep goes ahead.
    #[test]
    fn the_sweep_goes_ahead_when_there_are_no_linked_worktrees() {
        let (dir, _wt) = teardown_fixture(None);
        let aside = plant_aside(dir.path(), "1-33-1");
        let records = resolve_git_common_dir(dir.path())
            .unwrap()
            .join("worktrees");
        std::fs::remove_dir_all(&records).unwrap();
        let report = sweep_teardown_asides(dir.path());
        assert_eq!(
            (report.removed, report.problems.len()),
            (1, 0),
            "{report:?}"
        );
        assert!(!aside.exists());
    }

    /// A directory entry that fails to read is reported, and the entries that
    /// did read are still looked at.
    #[test]
    fn the_sweep_reports_a_directory_entry_it_could_not_read() {
        let (dir, _wt) = teardown_fixture(None);
        let aside = plant_aside(dir.path(), "1-34-1");
        let path = aside.clone();
        let report = sweep_teardown_asides_from(
            dir.path(),
            &|_| {
                Ok(vec![
                    Err(std::io::Error::other("injected: entry unreadable")),
                    Ok(("1-34-1".to_string(), path.clone())),
                ])
            },
            &delete_dir_tree,
        );
        assert_eq!(report.removed, 1, "{report:?}");
        assert_eq!(report.problems.len(), 1, "{report:?}");
        assert!(
            report.problems[0].contains("entry unreadable"),
            "{report:?}"
        );
        assert!(!aside.exists());
    }

    // ---- CARD 20 adversarial review ------------------------------------

    /// Primary on `develop` (the remote's default), `main` and `master` as
    /// worktree branches that collide with the old guess list, a detached
    /// worktree, and an ordinary lane.
    fn adv_develop_repo() -> (tempfile::TempDir, tempfile::TempDir, PathBuf, String) {
        let (main, parent, _) = crate::test_support::repo_with_worktrees(0);
        let root = plain(main.path());
        git_in(&root, &["checkout", "-q", "-b", "develop"]);
        git_in(
            &root,
            &["commit", "-q", "--allow-empty", "-m", "develop moves"],
        );
        let develop = rev(&root, "develop");
        git_in(
            &root,
            &["remote", "add", "origin", "https://example.com/r.git"],
        );
        git_in(
            &root,
            &["update-ref", "refs/remotes/origin/develop", &develop],
        );
        git_in(
            &root,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/develop",
            ],
        );
        (main, parent, root, develop)
    }

    /// `git worktree add -q <flags> <path> <tail>`, then `commits` commits in it.
    fn adv_add(
        root: &Path,
        parent: &Path,
        name: &str,
        flags: &[&str],
        tail: &[&str],
        commits: usize,
    ) -> PathBuf {
        let path = parent.join(name);
        let mut args = vec!["worktree", "add", "-q"];
        args.extend_from_slice(flags);
        args.push(path.to_str().unwrap());
        args.extend_from_slice(tail);
        git_in(root, &args);
        crate::test_support::trust_repo(&path);
        let path = plain(&path);
        for n in 0..commits {
            std::fs::write(path.join(format!("{name}-{n}.txt")), "x").unwrap();
            git_in(&path, &["add", "."]);
            git_in(&path, &["commit", "-q", "-m", &format!("{name} {n}")]);
        }
        path
    }

    fn adv_measured(list: &[WorktreeInfo], branch: &str) -> Option<(usize, usize)> {
        list.iter()
            .find(|w| w.branch.as_deref() == Some(branch))
            .unwrap_or_else(|| panic!("{branch} not listed"))
            .main_divergence
            .clone()
            .map(|d| (d.ahead, d.behind))
    }

    /// Attack 3: batched, walked and list_branches must agree for every
    /// branch, including names that collide with main/master.
    #[test]
    fn adv_divergence_parity_with_colliding_names_detached_and_default() {
        let (main, parent, root, develop) = adv_develop_repo();
        let _keep = (&main, &parent);
        adv_add(&root, parent.path(), "wt-main", &[], &["main"], 1);
        adv_add(
            &root,
            parent.path(),
            "wt-master",
            &["-b", "master"],
            &["develop"],
            2,
        );
        adv_add(
            &root,
            parent.path(),
            "wt-lane",
            &["-b", "feat/x"],
            &["develop"],
            1,
        );
        adv_add(
            &root,
            parent.path(),
            "wt-det",
            &["--detach"],
            &["develop"],
            0,
        );
        let repo = root.to_str().unwrap();
        let batched = list_worktrees(repo).expect("list");
        let format = format!("--format=%(refname)%00%(ahead-behind:{develop})");
        let walked =
            crate::engine::process::with_forced_spawn_failure_of(&format, || list_worktrees(repo))
                .expect("list");
        let branches = crate::engine::git_reader::GitReader::list_branches(repo).expect("branches");
        for name in ["main", "master", "feat/x"] {
            let b = branches
                .iter()
                .find(|b| b.name == name && !b.is_remote)
                .unwrap();
            let expected = Some((b.commits_ahead_of_base, b.commits_behind_base));
            assert_eq!(adv_measured(&batched, name), expected, "batched {name}");
            assert_eq!(adv_measured(&walked, name), expected, "walked {name}");
        }
        assert_eq!(
            adv_measured(&batched, "develop"),
            Some((0, 0)),
            "default itself"
        );
        assert_eq!(
            adv_measured(&walked, "develop"),
            Some((0, 0)),
            "default itself, walked"
        );
        for list in [&batched, &walked] {
            let detached = list
                .iter()
                .find(|w| w.branch.is_none())
                .expect("detached listed");
            assert_eq!(detached.main_divergence, None);
        }
    }

    /// Attack 3: an unborn-branch worktree and an unrelated history (the base
    /// is not an ancestor) in both paths.
    #[test]
    fn adv_divergence_parity_unborn_and_unrelated_history() {
        let (main, parent, root, develop) = adv_develop_repo();
        let _keep = (&main, &parent);
        let unborn = parent.path().join("wt-unborn");
        git_in(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                "--orphan",
                "-b",
                "unborn",
                unborn.to_str().unwrap(),
            ],
        );
        crate::test_support::trust_repo(&unborn);
        let unrelated = parent.path().join("wt-unrelated");
        git_in(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                "--orphan",
                "-b",
                "unrelated",
                unrelated.to_str().unwrap(),
            ],
        );
        crate::test_support::trust_repo(&unrelated);
        let unrelated = plain(&unrelated);
        std::fs::write(unrelated.join("u.txt"), "u").unwrap();
        git_in(&unrelated, &["add", "."]);
        git_in(&unrelated, &["commit", "-q", "-m", "unrelated root"]);
        let repo = root.to_str().unwrap();
        let batched = list_worktrees(repo).expect("list");
        let format = format!("--format=%(refname)%00%(ahead-behind:{develop})");
        let walked =
            crate::engine::process::with_forced_spawn_failure_of(&format, || list_worktrees(repo))
                .expect("list");
        let branches = crate::engine::git_reader::GitReader::list_branches(repo).expect("branches");
        let b = branches.iter().find(|b| b.name == "unrelated").unwrap();
        let expected = Some((b.commits_ahead_of_base, b.commits_behind_base));
        assert_eq!(adv_measured(&batched, "unrelated"), expected, "batched");
        assert_eq!(adv_measured(&walked, "unrelated"), expected, "walked");
        assert_eq!(
            adv_measured(&batched, "unborn"),
            adv_measured(&walked, "unborn"),
            "unborn parity"
        );
    }

    /// Attack 3: a tag that shares a lane's name. The batched path reads
    /// `refs/heads/<lane>`; the fallback hands the bare name to rev-list,
    /// where a tag wins.
    #[test]
    fn adv_divergence_fallback_reads_the_branch_not_a_same_named_tag() {
        let (main, parent, root, develop) = adv_develop_repo();
        let _keep = (&main, &parent);
        adv_add(
            &root,
            parent.path(),
            "wt-lane",
            &["-b", "lane"],
            &["develop"],
            2,
        );
        git_in(&root, &["tag", "lane", "main"]);
        let repo = root.to_str().unwrap();
        let batched = list_worktrees(repo).expect("list");
        let format = format!("--format=%(refname)%00%(ahead-behind:{develop})");
        let walked =
            crate::engine::process::with_forced_spawn_failure_of(&format, || list_worktrees(repo))
                .expect("list");
        assert_eq!(adv_measured(&batched, "lane"), Some((2, 0)), "batched");
        assert_eq!(
            adv_measured(&walked, "lane"),
            Some((2, 0)),
            "the rev-list fallback measured the tag, not the branch"
        );
    }

    /// Attack 5: fifty linked worktrees cost one default-base lookup, and a
    /// second listing with no racy window costs none.
    #[test]
    fn adv_fifty_worktrees_one_default_base_lookup_and_warm_costs_none() {
        let _kept = crate::engine::ref_cache::retention();
        let (main, parent, linked) = crate::test_support::repo_with_worktrees(50);
        let _keep = (&main, &parent);
        let root = plain(main.path());
        let count = |needle: &str| {
            crate::engine::process::spawn_log::spawns_in(&root)
                .iter()
                .filter(|argv| argv.iter().any(|a| a == needle))
                .count()
        };
        crate::engine::ref_cache::eager(|| {
            let before_comp = crate::engine::git_reader::default_base_computations_in(&root);
            let cold = list_worktrees(root.to_str().unwrap()).expect("list");
            assert_eq!(cold.len(), 51);
            assert_eq!(
                crate::engine::git_reader::default_base_computations_in(&root) - before_comp,
                1,
                "cold lookups"
            );
            assert_eq!(count("refs/remotes/origin/HEAD"), 0, "symref in-process");
            let spawned = crate::engine::process::spawn_log::spawns_in(&root).len();
            let _ = list_worktrees(root.to_str().unwrap()).expect("list");
            assert_eq!(
                crate::engine::git_reader::default_base_computations_in(&root) - before_comp,
                1,
                "warm lookups"
            );
            let again = crate::engine::process::spawn_log::spawns_in(&root).len();
            eprintln!("root spawns cold={spawned} warm-extra={}", again - spawned);
        });
        let _ = linked;
    }

    /// Attack 4: the default is a remote-tracking ref with no local head, and
    /// the primary's HEAD is unborn on that name. Nothing may be touched.
    #[test]
    fn adv_null_target_with_a_remote_only_default_touches_nothing() {
        let (dir, wt) = teardown_fixture_on(None, "main");
        let repo = dir.path();
        git_in(
            repo,
            &["remote", "add", "origin", "https://example.com/r.git"],
        );
        git_in(repo, &["update-ref", "refs/remotes/origin/main", "main"]);
        git_in(
            repo,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        );
        git_in(repo, &["branch", "-m", "main", "work"]);
        git_in(repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        let work_tip = rev(repo, "work");
        let result = merge_and_teardown_worktree(
            repo.to_str().unwrap(),
            wt.path().to_str().unwrap(),
            None,
            false,
            None,
            &mut allow_all,
        );
        let refused = result.expect_err("a remote-only default must not be merged into");
        eprintln!("refusal: {refused:?}");
        assert!(wt.path().exists(), "the worktree was removed");
        assert!(
            branch_exists(repo, "feature-x"),
            "the lane branch was deleted"
        );
        assert_eq!(rev(repo, "work"), work_tip, "work moved");
        assert!(
            !branch_exists(repo, "main"),
            "a local main was created from the merge"
        );
        assert!(!repo.join("feature.txt").exists());
    }

    /// Attack 4: the default is the lane's own branch.
    #[test]
    fn adv_null_target_equal_to_the_lanes_own_branch_is_refused() {
        let (dir, wt) = teardown_fixture_on(None, "main");
        let repo = dir.path();
        git_in(
            repo,
            &["remote", "add", "origin", "https://example.com/r.git"],
        );
        git_in(
            repo,
            &["update-ref", "refs/remotes/origin/feature-x", "feature-x"],
        );
        git_in(
            repo,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/feature-x",
            ],
        );
        let main_tip = rev(repo, "main");
        let refused = merge_and_teardown_worktree(
            repo.to_str().unwrap(),
            wt.path().to_str().unwrap(),
            None,
            false,
            None,
            &mut allow_all,
        )
        .expect_err("merging a lane into itself");
        eprintln!("refusal: {refused:?}");
        assert!(wt.path().exists() && branch_exists(repo, "feature-x"));
        assert_eq!(rev(repo, "main"), main_tip);
    }

    /// Attack 4: the default moves after it was resolved (the gate runs the
    /// move when the merge starts). The merge must stay coherent: it lands in
    /// the branch it resolved and reports that branch.
    #[test]
    fn adv_default_moving_after_resolution_does_not_split_the_merge() {
        let (dir, wt) = teardown_fixture_on(None, "main");
        let repo = dir.path().to_path_buf();
        git_in(
            &repo,
            &["remote", "add", "origin", "https://example.com/r.git"],
        );
        git_in(&repo, &["branch", "develop"]);
        git_in(&repo, &["update-ref", "refs/remotes/origin/main", "main"]);
        git_in(
            &repo,
            &["update-ref", "refs/remotes/origin/develop", "develop"],
        );
        git_in(
            &repo,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        );
        let mut moved = false;
        let mut gate = |argv: &GateArgv<'_>| -> Result<(), CommandError> {
            if !moved && matches!(argv.first(), Some(&"merge" | &"merge-tree" | &"update-ref")) {
                moved = true;
                git_in(
                    &repo,
                    &[
                        "symbolic-ref",
                        "refs/remotes/origin/HEAD",
                        "refs/remotes/origin/develop",
                    ],
                );
            }
            Ok(())
        };
        let merged = merge_and_teardown_worktree(
            repo.to_str().unwrap(),
            wt.path().to_str().unwrap(),
            None,
            false,
            None,
            &mut gate,
        )
        .expect("merged");
        assert_eq!(merged.target_branch, "main");
        assert!(repo.join("feature.txt").exists());
    }

    // ---- adversarial review: aside deletion (ft-22bcf053) ----

    fn vanishing(_: &Path) -> std::io::Result<()> {
        Err(std::io::Error::from(std::io::ErrorKind::NotFound))
    }

    /// A symlink inside an aside, pointing outside it, is unlinked and never
    /// followed.
    #[cfg(unix)]
    #[test]
    fn adv22_a_symlink_inside_an_aside_is_not_followed() {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("precious"), "keep").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let aside = dir.path().join("1-50-1");
        std::fs::create_dir_all(aside.join("build")).unwrap();
        std::os::unix::fs::symlink(outside.path(), aside.join("build/link")).unwrap();
        delete_dir_tree(&aside).unwrap();
        assert!(!aside.exists());
        assert!(outside.path().join("precious").exists());
    }

    /// TOCTOU: the aside is swapped for a symlink to a real directory after the
    /// sweep checked it and before it deletes. The target must survive.
    #[cfg(unix)]
    #[test]
    fn adv22_an_aside_swapped_for_a_symlink_does_not_delete_the_target() {
        let (dir, _wt) = teardown_fixture(None);
        let victim = tempfile::tempdir().unwrap();
        std::fs::write(victim.path().join("precious"), "keep").unwrap();
        plant_aside(dir.path(), "1-51-1");
        let victim_path = victim.path().to_path_buf();
        let _ = sweep_teardown_asides_from(dir.path(), &list_holding, &|path| {
            std::fs::remove_dir_all(path)?;
            std::os::unix::fs::symlink(&victim_path, path)?;
            delete_dir_tree(path)
        });
        assert!(
            victim.path().join("precious").exists(),
            "the symlink target was deleted"
        );
    }

    /// A walk that keeps vanishing with the tree still there is retried a
    /// bounded number of times and then returned as an error.
    #[test]
    fn adv22_a_walk_that_keeps_vanishing_is_bounded_and_returns_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let aside = dir.path().join("1-52-1");
        std::fs::create_dir_all(&aside).unwrap();
        let attempts = std::cell::Cell::new(0usize);
        let result = delete_dir_tree_with(&aside, &|_| {
            attempts.set(attempts.get() + 1);
            vanishing(&aside)
        });
        assert!(result.is_err(), "{result:?}");
        assert_eq!(attempts.get(), VANISHED_WALK_RETRIES + 1);
        assert!(aside.exists());
    }

    /// Permission-denied on a nested child is returned, not swallowed.
    #[cfg(unix)]
    #[test]
    fn adv22_permission_denied_on_a_nested_child_is_reported() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let aside = dir.path().join("1-53-1");
        std::fs::create_dir_all(aside.join("a/b")).unwrap();
        std::fs::write(aside.join("a/b/f"), "x").unwrap();
        std::fs::set_permissions(aside.join("a/b"), std::fs::Permissions::from_mode(0o500))
            .unwrap();
        let result = delete_dir_tree(&aside);
        std::fs::set_permissions(aside.join("a/b"), std::fs::Permissions::from_mode(0o700))
            .unwrap();
        if result.is_ok() {
            return; // running as a user the mode does not bind (root)
        }
        assert_eq!(
            result.unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert!(aside.exists());
    }

    /// The sweep must not turn a persistent in-walk NotFound (tree still
    /// there) into "already removed": it is a problem, and the marker, the
    /// only thing that finds a sibling aside, must stay.
    #[test]
    fn adv22_sweep_reports_a_persistent_vanishing_walk_and_keeps_the_marker() {
        let (dir, wt) = teardown_fixture(None);
        let beside = wt
            .path()
            .parent()
            .unwrap()
            .join(".lane.gitpulse-teardown-1-54-1");
        std::fs::create_dir_all(beside.join("build")).unwrap();
        let holding = teardown_holding_dir(dir.path());
        std::fs::create_dir_all(&holding).unwrap();
        let marker = holding.join("1-54-1.sibling");
        std::fs::write(&marker, format!("{}\n{}", beside.display(), "feed02")).unwrap();
        std::fs::write(
            beside.join(SENTINEL_FILE),
            format!(
                "{}\n{}",
                resolve_git_common_dir(dir.path()).unwrap().display(),
                "feed02"
            ),
        )
        .unwrap();
        let report = sweep_teardown_asides_from(dir.path(), &list_holding, &|path| {
            delete_dir_tree_with(path, &vanishing)
        });
        assert!(beside.exists());
        assert!(
            marker.exists(),
            "the marker was removed while the aside is still there: {report:?}"
        );
        assert_eq!(
            report.problems.len(),
            1,
            "a persistent failure went unreported: {report:?}"
        );
    }

    /// finish_teardown keeps its contract: a delete that cannot finish is
    /// reported to the caller, and the marker stays.
    #[test]
    fn adv22_finish_teardown_reports_a_persistent_vanishing_walk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("1-55-1");
        std::fs::create_dir_all(&path).unwrap();
        let marker = dir.path().join("1-55-1.sibling");
        std::fs::write(&marker, "m").unwrap();
        let aside = TeardownAside {
            path: path.clone(),
            marker: Some(marker.clone()),
        };
        let note = finish_teardown(Some(aside), &mut |p| delete_dir_tree_with(p, &vanishing));
        assert!(note.is_some_and(|n| n.contains("could not be deleted")));
        assert!(marker.exists());
        assert!(path.exists());
    }

    /// finish_teardown with a path already gone (a sweep won) is clean.
    #[test]
    fn adv22_finish_teardown_of_an_already_deleted_aside_is_clean() {
        let dir = tempfile::tempdir().unwrap();
        let aside = TeardownAside {
            path: dir.path().join("nope"),
            marker: None,
        };
        assert_eq!(finish_teardown(Some(aside), &mut delete_dir_tree), None);
    }

    fn small_sparse_fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let sandbox = tempfile::tempdir().unwrap();
        let anchor = sandbox.path().join("mono").canonicalize_or_create();
        std::fs::create_dir_all(anchor.join("src")).unwrap();
        std::fs::write(anchor.join("src/lib.rs"), "pub fn a() {}\n").unwrap();
        git_in(&anchor, &["init", "-q", "-b", "main"]);
        git_in(&anchor, &["config", "user.name", "Sparse Test"]);
        git_in(&anchor, &["config", "user.email", "sparse@example.com"]);
        git_in(&anchor, &["add", "."]);
        git_in(&anchor, &["commit", "-q", "-m", "init"]);
        let target = sandbox.path().join("lane");
        (sandbox, anchor, target)
    }

    trait CanonicalizeOrCreate {
        fn canonicalize_or_create(self) -> PathBuf;
    }

    impl CanonicalizeOrCreate for PathBuf {
        fn canonicalize_or_create(self) -> PathBuf {
            std::fs::create_dir_all(&self).unwrap();
            self.canonicalize().unwrap()
        }
    }

    /// Every git write of a sparse creation is judged: the add, sparse-checkout
    /// init/set and the checkout, and none of them is `git config`.
    #[test]
    fn a_sparse_creation_hands_every_git_write_to_the_gate_and_writes_no_config() {
        let (_sandbox, anchor, target) = small_sparse_fixture();
        let mut judged: Vec<Vec<String>> = Vec::new();
        let created = add_sparse_worktree_zero_copy(
            anchor.to_str().unwrap(),
            target.to_str().unwrap(),
            "agent/judged",
            None,
            &["src".to_string()],
            false,
            &mut |args| {
                judged.push(args.iter().map(|a| a.to_string()).collect());
                Ok(())
            },
        )
        .expect("sparse worktree");
        let heads: Vec<&str> = judged.iter().map(|a| a[0].as_str()).collect();
        assert_eq!(
            heads,
            ["worktree", "sparse-checkout", "sparse-checkout", "checkout"],
            "{judged:?}"
        );
        assert!(judged.iter().all(|a| a[0] != "config"), "{judged:?}");
        assert!(Path::new(&created.path).join("src/lib.rs").is_file());
    }

    /// Whether a sparse creation turned the shared config `before` into
    /// `after` by exactly the owner's allowances, and what else changed if not.
    fn only_the_allowed_config_changes(
        before: &str,
        after: &str,
        relative_paths: bool,
    ) -> Result<(), String> {
        // Lists, not sets: a line repeated elsewhere is a change too.
        let lines = |text: &str| -> Vec<String> {
            let mut lines: Vec<String> = text
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect();
            lines.sort();
            lines
        };
        let without = |from: &[String], these: &[String]| -> Vec<String> {
            let mut left = from.to_vec();
            for line in these {
                if let Some(at) = left.iter().position(|l| l == line) {
                    left.remove(at);
                }
            }
            left
        };
        let (before, after) = (lines(before), lines(after));
        let added = without(&after, &before);
        let removed = without(&before, &after);
        let (may_add, may_remove): (&[&str], &[&str]) = if relative_paths {
            (
                &[
                    "[extensions]",
                    "relativeWorktrees = true",
                    "repositoryformatversion = 1",
                    "worktreeConfig = true",
                ],
                &["repositoryformatversion = 0"],
            )
        } else {
            (&["[extensions]", "worktreeConfig = true"], &[])
        };
        if added == may_add && removed == may_remove {
            Ok(())
        } else {
            Err(format!("added {added:?}, removed {removed:?}"))
        }
    }

    /// The owner's two allowances under ft-7450105d, and nothing else, may
    /// change the shared config. Git writes every one of these lines itself;
    /// Waylode runs no `git config` (the test above):
    ///
    /// - `extensions.worktreeConfig = true` (owner, 2026-11-03), written by
    ///   `git sparse-checkout init`. The cone lives in the lane's
    ///   `config.worktree`;
    /// - `extensions.relativeWorktrees = true`, and with it
    ///   `repositoryformatversion` going from 0 to 1 (owner, 2026-12-21),
    ///   written by `git worktree add --relative-paths`. Waylode passes that
    ///   flag only to Git 2.48 or newer, so below it neither line may change.
    #[test]
    fn a_sparse_creation_changes_the_shared_config_by_worktree_config_only() {
        let (_sandbox, anchor, target) = small_sparse_fixture();
        let shared = anchor.join(".git/config");
        let before = std::fs::read_to_string(&shared).unwrap();
        add_sparse_worktree_zero_copy(
            anchor.to_str().unwrap(),
            target.to_str().unwrap(),
            "agent/shared-config",
            None,
            &["src".to_string()],
            false,
            &mut |_| Ok(()),
        )
        .expect("sparse worktree");
        let after = std::fs::read_to_string(&shared).unwrap();
        let relative = worktree_relative_paths_supported();
        assert_eq!(
            only_the_allowed_config_changes(&before, &after, relative),
            Ok(()),
            "{after}"
        );

        // The check goes red on anything else in the same real config: an extra
        // key, an allowed key with another value, a repeated or a lost line.
        let mut planted = vec![
            format!("{after}[core]\n\thooksPath = /planted\n"),
            format!("{after}[extensions]\n\tpartialClone = origin\n"),
            format!("{after}[core]\n\tbare = false\n"),
            after.replace("worktreeConfig = true", "worktreeConfig = false"),
            after.replace("bare = false", ""),
        ];
        if relative {
            planted.push(after.replace("relativeWorktrees = true", "relativeWorktrees = false"));
            planted
                .push(after.replace("repositoryformatversion = 1", "repositoryformatversion = 2"));
        } else {
            planted.push(format!("{after}\trelativeWorktrees = true\n"));
        }
        for text in planted {
            assert_ne!(text, after, "the plant changed nothing");
            assert!(
                only_the_allowed_config_changes(&before, &text, relative).is_err(),
                "allowed:\n{text}"
            );
        }
        // Each Git version is held to its own list, whichever one runs this.
        let old = "[core]\n\trepositoryformatversion = 0\n";
        let below = format!("{old}[extensions]\n\tworktreeConfig = true\n");
        let above = "[core]\n\trepositoryformatversion = 1\n[extensions]\n\t\
                     relativeWorktrees = true\n\tworktreeConfig = true\n";
        for (text, relative, ok) in [
            (below.as_str(), false, true),
            (below.as_str(), true, false),
            (above, true, true),
            (above, false, false),
        ] {
            assert_eq!(
                only_the_allowed_config_changes(old, text, relative).is_ok(),
                ok,
                "relative={relative}:\n{text}"
            );
        }

        // Creating a second sparse worktree when `extensions.worktreeConfig` is
        // already enabled must not invoke `sparse-checkout init` or mutate `.git/config`.
        let config_bytes_before = std::fs::read(&shared).unwrap();
        let target2 = _sandbox.path().join("lane-sparse-2");
        let mut judged2: Vec<Vec<String>> = Vec::new();
        let created2 = add_sparse_worktree_zero_copy(
            anchor.to_str().unwrap(),
            target2.to_str().unwrap(),
            "agent/shared-config-2",
            None,
            &["src".to_string()],
            false,
            &mut |args| {
                judged2.push(args.iter().map(|a| a.to_string()).collect());
                Ok(())
            },
        )
        .expect("second sparse worktree");
        let heads2: Vec<&str> = judged2.iter().map(|a| a[0].as_str()).collect();
        assert_eq!(
            heads2,
            ["worktree", "sparse-checkout", "checkout"],
            "second sparse worktree must skip redundant sparse-checkout init: {judged2:?}"
        );
        assert_eq!(
            std::fs::read(&shared).unwrap(),
            config_bytes_before,
            "second sparse worktree must leave shared .git/config byte-identical"
        );
        assert!(Path::new(&created2.path).join("src/lib.rs").is_file());
    }

    /// A refused write stops the sequence, and the undo is judged too: a
    /// refusal of the first sparse step leaves no half-made worktree or branch.
    #[test]
    fn a_refused_sparse_step_stops_the_sequence_and_rolls_back_through_the_gate() {
        let (_sandbox, anchor, target) = small_sparse_fixture();
        let mut judged: Vec<String> = Vec::new();
        let err = add_sparse_worktree_zero_copy(
            anchor.to_str().unwrap(),
            target.to_str().unwrap(),
            "agent/refused",
            None,
            &["src".to_string()],
            false,
            &mut |args| {
                judged.push(args[0].to_string());
                if args[0] == "sparse-checkout" {
                    return Err(CommandError::plain("refused by policy"));
                }
                Ok(())
            },
        )
        .expect_err("a refusal is an error");
        assert!(
            err.message().contains("refused by policy"),
            "{}",
            err.message()
        );
        assert_eq!(
            judged,
            ["worktree", "sparse-checkout", "worktree", "branch"]
        );
        assert!(!target.exists(), "the worktree was rolled back");
        let branches = git_text(&anchor, &["branch", "--list", "agent/refused"]).unwrap();
        assert!(
            branches.trim().is_empty(),
            "the branch was deleted: {branches}"
        );
    }

    /// A folder that was there already is not known to be the one that was
    /// made, so it is never removed by force.
    #[test]
    fn a_rollback_keeps_a_folder_it_cannot_tell_is_its_own() {
        let (_sandbox, anchor, target) = small_sparse_fixture();
        std::fs::create_dir(&target).unwrap();
        let mut judged: Vec<String> = Vec::new();
        let err = add_sparse_worktree_zero_copy(
            anchor.to_str().unwrap(),
            target.to_str().unwrap(),
            "agent/there-before",
            None,
            &["src".to_string()],
            false,
            &mut |args| {
                judged.push(args[0].to_string());
                if args[0] == "sparse-checkout" {
                    return Err(CommandError::plain("refused by policy"));
                }
                Ok(())
            },
        )
        .expect_err("a refusal is an error");
        assert!(
            err.message().contains("was not removed"),
            "{}",
            err.message()
        );
        assert_eq!(judged, ["worktree", "sparse-checkout"]);
        assert!(target.join(".git").exists());
    }

    /// When the undo itself is refused, the error says what is left behind.
    #[test]
    fn a_refused_rollback_names_what_it_left_behind() {
        let (_sandbox, anchor, target) = small_sparse_fixture();
        let err = add_sparse_worktree_zero_copy(
            anchor.to_str().unwrap(),
            target.to_str().unwrap(),
            "agent/stuck",
            None,
            &["src".to_string()],
            false,
            &mut |args| {
                if args[0] == "sparse-checkout" || args[0] == "branch" {
                    return Err(CommandError::plain("refused"));
                }
                Ok(())
            },
        )
        .expect_err("refused");
        assert!(
            err.message().contains("rollback incomplete"),
            "{}",
            err.message()
        );
        assert!(
            err.message().contains("branch agent/stuck was not deleted"),
            "{}",
            err.message()
        );
    }

    /// A caller that did not ask for a DevMap store pays nothing for one, and
    /// the result says so; one that asks is told what happened.
    #[test]
    fn a_worktree_created_without_asking_seeds_no_devmap_store_and_says_so() {
        let (_sandbox, anchor, target) = small_sparse_fixture();
        let created = add_worktree_cached(
            anchor.to_str().unwrap(),
            target.to_str().unwrap(),
            Some("agent/plain"),
            None,
            false,
            None,
            false,
        )
        .expect("worktree");
        assert_eq!(created.devmap, DevmapOutcome::NotRequested);
        assert!(!devmap_query::paths::store_path(Path::new(&created.path)).exists());

        let asked = add_worktree_with_devmap(
            anchor.to_str().unwrap(),
            anchor.parent().unwrap().join("lane2").to_str().unwrap(),
            Some("agent/asked"),
            None,
            false,
            None,
            false,
            DevmapMode::Copy,
        )
        .expect("worktree");
        assert_ne!(
            asked.devmap,
            DevmapOutcome::NotRequested,
            "an asked-for seeding reports an outcome"
        );
    }

    #[test]
    fn test_sparse_worktree_zero_copy_expands_devmap_deps_and_skips_unrelated_dirs() {
        let sandbox = tempfile::tempdir().unwrap();
        let anchor = sandbox.path().join("mono");
        std::fs::create_dir_all(anchor.join("crates/api/src")).unwrap();
        std::fs::create_dir_all(anchor.join("crates/shared/src")).unwrap();
        std::fs::create_dir_all(anchor.join("crates/unrelated_heavy/src")).unwrap();
        std::fs::create_dir_all(anchor.join("crates/api/node_modules/pkg")).unwrap();
        std::fs::create_dir_all(anchor.join("crates/unrelated_heavy/node_modules/pkg")).unwrap();

        std::fs::write(anchor.join(".gitignore"), "**/node_modules/\n.devmap/\n").unwrap();
        std::fs::write(anchor.join("Cargo.toml"), "[workspace]\n").unwrap();
        std::fs::write(
            anchor.join("crates/api/src/lib.rs"),
            "pub fn handle() { shared_helper(); }\n",
        )
        .unwrap();
        std::fs::write(
            anchor.join("crates/shared/src/lib.rs"),
            "pub fn shared_helper() {}\n",
        )
        .unwrap();
        std::fs::write(
            anchor.join("crates/unrelated_heavy/src/lib.rs"),
            "pub fn heavy_unused() {}\n",
        )
        .unwrap();
        std::fs::write(
            anchor.join("crates/api/node_modules/pkg/index.js"),
            "module.exports = 'api';\n",
        )
        .unwrap();
        std::fs::write(
            anchor.join("crates/unrelated_heavy/node_modules/pkg/index.js"),
            "module.exports = 'heavy';\n",
        )
        .unwrap();

        git_in(&anchor, &["init", "-q", "-b", "main"]);
        git_in(&anchor, &["config", "user.name", "Sparse Test"]);
        git_in(&anchor, &["config", "user.email", "sparse@example.com"]);
        git_in(&anchor, &["add", "."]);
        git_in(&anchor, &["commit", "-q", "-m", "init monorepo"]);
        crate::test_support::trust_repo(&anchor);

        // Seed a real DevMap SQLite store in `anchor` with an outbound edge:
        // crates/api/src/lib.rs -> crates/shared/src/lib.rs
        let canon_anchor = anchor.canonicalize().unwrap();
        let db_path = devmap_query::paths::store_path(&canon_anchor);
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let store = devmap_store::Store::open(&db_path).unwrap();
        drop(store);

        let head_sha = rev(&canon_anchor, "HEAD");
        crate::devmap::ensure_state_dir_excluded(&canon_anchor);
        let scanned = devmap_extract::scan_tree(&canon_anchor).unwrap();
        let mut hashes: std::collections::BTreeMap<String, u64> = scanned
            .file_hashes()
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "UPDATE pending_state SET repo_root = ?1 WHERE singleton = 1",
            [canon_anchor.to_str().unwrap()],
        )
        .unwrap();
        let ordered_files = [
            "crates/api/src/lib.rs",
            "crates/shared/src/lib.rs",
            "crates/unrelated_heavy/src/lib.rs",
        ];
        let mut all_files: Vec<(String, u64)> = Vec::new();
        for p in ordered_files {
            let h = hashes.remove(p).expect("scanned crate file");
            all_files.push((p.to_string(), h));
        }
        for (p, h) in hashes {
            all_files.push((p, h));
        }
        for (idx, (path, raw_hash)) in all_files.iter().enumerate() {
            let id = (idx + 1) as i64;
            let lang = devmap_extract::detect_language(Path::new(path));
            let (grammar_ver, analyzer_ver) = devmap_extract::cache::current_payload_identity(lang);
            let engine_json =
                serde_json::to_string(&devmap_extract::ExtractionEngine::TreeSitter {
                    grammar: lang.to_string(),
                    grammar_version: grammar_ver.parse::<u32>().unwrap_or(1),
                })
                .unwrap();
            let extraction_json = serde_json::json!({
                "file_path": path,
                "language": lang,
                "content_hash": *raw_hash,
                "parse_outcome": "Clean",
                "symbols": [],
                "imports": [],
                "calls": []
            })
            .to_string();
            conn.execute("INSERT INTO paths (id, path) VALUES (?1, ?2)", (id, path))
                .unwrap();
            conn.execute(
                "INSERT INTO file_payloads
                   (payload_id, file_id, content_hash, language,
                    parse_outcome_json, engine_json, extraction_json,
                    entry_wiring_json, grammar_version, analyzer_version)
                 VALUES (?1, ?1, ?2, ?3, '\"Clean\"', ?4, ?5, '[]', ?6, ?7)",
                (
                    id,
                    *raw_hash as i64,
                    lang,
                    &engine_json,
                    &extraction_json,
                    &grammar_ver,
                    &analyzer_ver,
                ),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to)
                 VALUES (?1, ?1, 1, NULL)",
                [id],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
             VALUES (1, 0.0, ?1, ?2, ?3)",
            (
                &head_sha,
                r#"{"total_files":3,"total_symbols":3,"total_edges":1,"dead_symbols":[],"communities":[],"status":"Ok","unresolved_calls":0}"#,
                canon_anchor.to_str().unwrap(),
            ),
        )
        .unwrap();
        crate::test_support::stamp_current_resolver_epoch(&conn);
        conn.execute(
            "INSERT INTO edge_rows
               (edge_id, source_file_id, target_file_id,
                source_symbol, target_symbol, edge_kind, confidence,
                valid_from, valid_to)
             VALUES (0, 1, 2, 'handle', 'shared_helper', 'Calls', 0.95, 1, NULL)",
            [],
        )
        .unwrap();
        drop(conn);

        let wt_target = sandbox.path().join("lane-sparse-api");
        let created = add_sparse_worktree_zero_copy(
            canon_anchor.to_str().unwrap(),
            wt_target.to_str().unwrap(),
            "agent/sparse-api",
            None,
            &["crates/api".to_string()],
            true,
            &mut |_| Ok(()),
        )
        .expect("sparse zero-copy worktree");

        assert!(created.zero_copy_devmap, "{created:?}");
        assert!(
            created
                .materialized_cone_dirs
                .iter()
                .any(|d| d.starts_with("crates/api")),
            "{created:?}"
        );
        assert!(
            created
                .materialized_cone_dirs
                .iter()
                .any(|d| d.starts_with("crates/shared")),
            "DevMap dependency crates/shared must be auto-expanded into sparse cone: {created:?}"
        );
        assert!(
            !created
                .materialized_cone_dirs
                .iter()
                .any(|d| d.contains("unrelated_heavy")),
            "unrelated subsystem must NOT be in sparse cone: {created:?}"
        );

        // Verify disk materialization: root + api + shared exist; unrelated_heavy is NOT copied!
        assert!(wt_target.join("Cargo.toml").is_file());
        assert!(wt_target.join("crates/api/src/lib.rs").is_file());
        assert!(wt_target.join("crates/shared/src/lib.rs").is_file());
        assert!(
            !wt_target.join("crates/unrelated_heavy").exists(),
            "unrelated_heavy must NOT be materialized on disk in sparse worktree"
        );
        // Main checkout remains 100% intact (per-worktree sparse config isolation).
        assert!(canon_anchor
            .join("crates/unrelated_heavy/src/lib.rs")
            .is_file());

        // Selective cache cloning copied `crates/api/node_modules` and NOT `crates/unrelated_heavy/node_modules`!
        assert!(wt_target
            .join("crates/api/node_modules/pkg/index.js")
            .is_file());
        assert!(!wt_target
            .join("crates/unrelated_heavy/node_modules")
            .exists());

        // Zero-copy DevMap check: no devmap.sqlite or delta.sqlite copied; stack_lease.json exists!
        assert!(!devmap_query::paths::store_path(&wt_target).exists());
        assert!(!devmap_query::paths::stack_delta_path(&wt_target).exists());
        crate::test_support::trust_repo(&wt_target);
        let lease = devmap_query::stacked::StackLease::read_from(
            &devmap_query::paths::stack_lease_path(&wt_target),
        )
        .expect("stack_lease.json present");
        assert_eq!(lease.generation_id, 1);

        let (dirty, truncated) = user_changed_paths(wt_target.to_str().unwrap()).unwrap();
        assert!(dirty.is_empty() && !truncated, "dirty={dirty:?}");
    }

    #[test]
    fn test_sparse_worktree_rejects_traversal_and_absolute_paths() {
        let dir = tempfile::tempdir().unwrap();
        assert!(expand_sparse_cone_with_devmap(dir.path(), &[]).is_err());
        assert!(expand_sparse_cone_with_devmap(dir.path(), &["../secret".into()]).is_err());
        assert!(expand_sparse_cone_with_devmap(dir.path(), &["/etc/passwd".into()]).is_err());
        assert!(expand_sparse_cone_with_devmap(dir.path(), &["-bad-flag".into()]).is_err());
    }

    #[test]
    fn test_sparse_worktree_dotted_dirs_chained_zero_copy_and_lane_target_refusal() {
        let sandbox = tempfile::tempdir().unwrap();
        let anchor = sandbox.path().join("anchor");
        std::fs::create_dir_all(&anchor).unwrap();
        let run_git = |cwd: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .current_dir(cwd)
                .args(args)
                .output_locked()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };

        run_git(&anchor, &["init", "-q", "-b", "main"]);
        run_git(&anchor, &["config", "user.name", "Test"]);
        run_git(&anchor, &["config", "user.email", "test@example.com"]);

        std::fs::create_dir_all(anchor.join(".github/workflows")).unwrap();
        std::fs::create_dir_all(anchor.join("releases/v1.0")).unwrap();
        std::fs::create_dir_all(anchor.join("heavy_unwanted")).unwrap();
        std::fs::write(anchor.join(".github/workflows/ci.yml"), "name: CI\n").unwrap();
        std::fs::write(anchor.join("releases/v1.0/notes.txt"), "v1.0\n").unwrap();
        std::fs::write(anchor.join("heavy_unwanted/blob.rs"), "pub fn big() {}\n").unwrap();
        run_git(&anchor, &["add", "."]);
        run_git(&anchor, &["commit", "-q", "-m", "init dotted dirs"]);

        let canon_anchor = std::fs::canonicalize(&anchor).unwrap();
        crate::test_support::trust_repo(&canon_anchor);
        crate::devmap::ensure_state_dir_excluded(&canon_anchor);

        let head_sha = run_git(&canon_anchor, &["rev-parse", "HEAD"]);
        let scanned = devmap_extract::scan_tree(&canon_anchor).unwrap();
        let db = devmap_query::paths::store_path(&canon_anchor);
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let store = devmap_store::Store::open(&db).unwrap();
        store.bind_repo_root(&canon_anchor).unwrap();
        drop(store);
        let conn = rusqlite::Connection::open(&db).unwrap();
        for (idx, (path, raw_hash)) in scanned.file_hashes().into_iter().enumerate() {
            let id = (idx + 1) as i64;
            let lang = devmap_extract::detect_language(Path::new(path));
            let (grammar_ver, analyzer_ver) = devmap_extract::cache::current_payload_identity(lang);
            let engine_json =
                serde_json::to_string(&devmap_extract::ExtractionEngine::TreeSitter {
                    grammar: lang.to_string(),
                    grammar_version: grammar_ver.parse::<u32>().unwrap_or(1),
                })
                .unwrap();
            let extraction_json = serde_json::json!({
                "file_path": path,
                "language": lang,
                "content_hash": raw_hash,
                "parse_outcome": "Clean",
                "symbols": [],
                "imports": [],
                "calls": []
            })
            .to_string();
            conn.execute("INSERT INTO paths (id, path) VALUES (?1, ?2)", (id, path))
                .unwrap();
            conn.execute(
                "INSERT INTO file_payloads
                   (payload_id, file_id, content_hash, language,
                    parse_outcome_json, engine_json, extraction_json,
                    entry_wiring_json, grammar_version, analyzer_version)
                 VALUES (?1, ?1, ?2, ?3, '\"Clean\"', ?4, ?5, '[]', ?6, ?7)",
                (
                    id,
                    raw_hash as i64,
                    lang,
                    &engine_json,
                    &extraction_json,
                    &grammar_ver,
                    &analyzer_ver,
                ),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to)
                 VALUES (?1, ?1, 1, NULL)",
                [id],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
             VALUES (1, 0.0, ?1, ?2, ?3)",
            (
                &head_sha,
                r#"{"total_files":0,"total_symbols":0,"total_edges":0,"dead_symbols":[],"communities":[],"status":"Ok","unresolved_calls":0}"#,
                canon_anchor.to_str().unwrap(),
            ),
        )
        .unwrap();
        crate::test_support::stamp_current_resolver_epoch(&conn);
        drop(conn);

        // 1. Refuse `.gitpulse/worktrees/...` targets in both `add_sparse_worktree_zero_copy`
        //    and `resolve_worktree_path_for_branch`.
        let illegal_lane_target = canon_anchor.join(".gitpulse/worktrees/illegal-lane");
        let sparse_refused = add_sparse_worktree_zero_copy(
            canon_anchor.to_str().unwrap(),
            illegal_lane_target.to_str().unwrap(),
            "agent/illegal",
            None,
            &[".github".to_string()],
            true,
            &mut |_| Ok(()),
        )
        .expect_err("must refuse .gitpulse/worktrees target");
        assert!(
            sparse_refused.message().contains(".gitpulse/worktrees"),
            "{sparse_refused:?}"
        );

        let resolved_refused = resolve_worktree_path_for_branch(
            canon_anchor.to_str().unwrap(),
            "agent/illegal",
            Some(illegal_lane_target.to_str().unwrap()),
        )
        .expect_err("resolve_worktree_path_for_branch must refuse .gitpulse/worktrees target");
        assert!(
            resolved_refused.message().contains(".gitpulse/worktrees"),
            "{resolved_refused:?}"
        );

        // 2. Top-level dotted directory `.github` must resolve to `.github` cone (not root `None`!).
        let wt1 = sandbox.path().join("wt1-github");
        let created1 = add_sparse_worktree_zero_copy(
            canon_anchor.to_str().unwrap(),
            wt1.to_str().unwrap(),
            "agent/wt1-github",
            None,
            &[".github".to_string()],
            true,
            &mut |_| Ok(()),
        )
        .expect("wt1 sparse .github");
        assert_eq!(created1.materialized_cone_dirs, vec![".github".to_string()]);
        assert!(wt1.join(".github/workflows/ci.yml").is_file());
        assert!(!wt1.join("releases/v1.0").exists());
        assert!(!wt1.join("heavy_unwanted").exists());

        // 3. Chaining `add_sparse_worktree_zero_copy` from `wt1` (a sparse zero-copy linked worktree
        //    where `releases/v1.0` is NOT on disk and `devmap.sqlite` is NOT local!) MUST resolve
        //    `releases/v1.0` via git tree object and chain zero-copy DevMap from the primary anchor!
        crate::test_support::trust_repo(&wt1);
        let wt2 = sandbox.path().join("wt2-releases");
        let created2 = add_sparse_worktree_zero_copy(
            wt1.to_str().unwrap(),
            wt2.to_str().unwrap(),
            "agent/wt2-releases",
            None,
            &["releases/v1.0".to_string()],
            true,
            &mut |_| Ok(()),
        )
        .expect("wt2 chained from wt1");
        assert_eq!(
            created2.materialized_cone_dirs,
            vec!["releases/v1.0".to_string()]
        );
        assert!(
            created2.zero_copy_devmap,
            "chained sparse worktree from zero-copy worktree must still get zero_copy_devmap: {created2:?}"
        );
        assert!(wt2.join("releases/v1.0/notes.txt").is_file());
        assert!(!wt2.join("heavy_unwanted").exists());
    }

    #[cfg(unix)]
    #[test]
    fn add_worktree_materializes_clean_head_preserves_modes_and_isolates_dirty_donor_edits() {
        use std::os::unix::fs::PermissionsExt;

        let sandbox = tempfile::TempDir::new().unwrap();
        let main = sandbox.path().join("main");
        std::fs::create_dir_all(main.join("src/nested")).unwrap();
        git_in(&main, &["init", "-b", "main"]);
        git_in(&main, &["config", "user.name", "Test"]);
        git_in(&main, &["config", "user.email", "test@example.com"]);
        crate::test_support::trust_repo(&main);

        std::fs::write(main.join("src/clean.rs"), "pub fn clean() -> u32 { 42 }\n").unwrap();
        std::fs::write(
            main.join("src/nested/dirty.rs"),
            "pub fn committed() -> &'static str { \"head\" }\n",
        )
        .unwrap();
        let script_path = main.join("run.sh");
        std::fs::write(&script_path, "#!/bin/sh\necho ok\n").unwrap();
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("src/clean.rs", main.join("clean-link.rs")).unwrap();

        git_in(&main, &["add", "."]);
        git_in(&main, &["commit", "-m", "initial"]);

        // Dirty `src/nested/dirty.rs` and add an untracked file in `main`; neither may leak!
        std::fs::write(
            main.join("src/nested/dirty.rs"),
            "pub fn uncommitted_leak() -> &'static str { \"LEAKED\" }\n",
        )
        .unwrap();
        std::fs::write(main.join("untracked.secret"), "do-not-copy\n").unwrap();

        let wt = sandbox.path().join("lane-cow");
        let created = add_worktree(
            main.to_str().unwrap(),
            wt.to_str().unwrap(),
            Some("feat/cow-checkout"),
            None,
            false,
        )
        .expect("add_worktree");
        assert_eq!(created, wt.to_str().unwrap());

        let status = crate::engine::git_cli::git_captured(&wt, &["status", "--porcelain"])
            .expect("git status in wt");
        assert_eq!(
            String::from_utf8_lossy(&status.stdout).trim(),
            "",
            "worktree must have empty git status"
        );
        assert_eq!(
            std::fs::read_to_string(wt.join("src/clean.rs")).unwrap(),
            "pub fn clean() -> u32 { 42 }\n"
        );
        assert_eq!(
            std::fs::read_to_string(wt.join("src/nested/dirty.rs")).unwrap(),
            "pub fn committed() -> &'static str { \"head\" }\n",
            "dirty donor working-tree file must NOT leak into new worktree"
        );
        assert!(!wt.join("untracked.secret").exists());
        assert!(wt
            .join("clean-link.rs")
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink());
        let mode = std::fs::metadata(wt.join("run.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(
            mode & 0o111,
            0,
            "executable bit must be preserved: {mode:o}"
        );
    }

    #[test]
    fn add_worktree_with_stacked_devmap_provisions_sealed_base_lease() {
        let sandbox = tempfile::TempDir::new().unwrap();
        let anchor_fixture = crate::codeintel::tests::repo_with_one_generation();
        let repo_dir = anchor_fixture.path().to_path_buf();
        crate::test_support::trust_repo(&repo_dir);
        // A stacked base must come from a committed checkout (BaseKey::new
        // refuses a non-commit head_sha), so the fixture gets a real commit.
        crate::codeintel::tests::commit_and_stamp_head(&repo_dir);

        let wt = sandbox.path().join("wt-stacked");
        let created = add_worktree_with_devmap(
            repo_dir.to_str().unwrap(),
            wt.to_str().unwrap(),
            Some("feat/stacked"),
            None,
            false,
            None,
            false,
            DevmapMode::Stacked,
        )
        .expect("add_worktree_with_devmap Stacked");

        assert_eq!(
            created.devmap,
            DevmapOutcome::Provisioned { zero_copy: true }
        );
        let lease_path = devmap_query::paths::state_dir(&wt).join("codeintel/stack_lease.json");
        assert!(
            lease_path.is_file(),
            "expected stack_lease.json at {lease_path:?}"
        );
    }

    #[test]
    fn add_worktree_with_stacked_devmap_falls_back_to_copy_when_stacked_unavailable() {
        let sandbox = tempfile::TempDir::new().unwrap();
        // `repo_with_one_generation` has `head_sha = "fixture"` (not a full commit
        // id), so `provision_worktree_devmap_stacked` fails `BaseKey::new` and
        // `DevmapMode::Stacked` must fall back automatically to `Copy`.
        let anchor_fixture = crate::codeintel::tests::repo_with_one_generation();
        let repo_dir = anchor_fixture.path().to_path_buf();
        crate::test_support::trust_repo(&repo_dir);
        git_text(&repo_dir, &["add", "src"]).unwrap();
        git_text(
            &repo_dir,
            &[
                "-c",
                "user.name=Fallback Test",
                "-c",
                "user.email=fallback@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-m",
                "init",
            ],
        )
        .unwrap();

        let wt = sandbox.path().join("wt-stacked-fallback");
        let created = add_worktree_with_devmap(
            repo_dir.to_str().unwrap(),
            wt.to_str().unwrap(),
            Some("feat/stacked-fallback"),
            None,
            false,
            None,
            false,
            DevmapMode::Stacked,
        )
        .expect("add_worktree_with_devmap Stacked fallback");

        assert_eq!(
            created.devmap,
            DevmapOutcome::Provisioned { zero_copy: false }
        );
        assert!(
            devmap_query::paths::store_path(&wt).is_file(),
            "expected Copy fallback devmap.sqlite in {}",
            wt.display()
        );
        assert!(
            !devmap_extract::paths::stack_lease_path(&wt).exists(),
            "fallback Copy must not leave a stack_lease.json"
        );
    }

    #[test]
    fn add_worktree_propagates_claude_account_marker_with_clean_git_status_and_info_exclude() {
        let sandbox = tempfile::TempDir::new().unwrap();
        let main = sandbox.path().join("main");
        std::fs::create_dir_all(main.join("src")).unwrap();
        git_in(&main, &["init", "-b", "main"]);
        git_in(&main, &["config", "user.name", "Test"]);
        git_in(&main, &["config", "user.email", "test@example.com"]);
        crate::test_support::trust_repo(&main);

        std::fs::write(main.join("src/lib.rs"), "pub fn ok() -> bool { true }\n").unwrap();
        git_in(&main, &["add", "."]);
        git_in(&main, &["commit", "-m", "init"]);

        // Pin seat in main checkout without a tracked .gitignore.
        std::fs::write(main.join(".claude-account"), "chandra\n").unwrap();

        let wt1 = sandbox.path().join("sibling-wt-one");
        add_worktree(
            main.to_str().unwrap(),
            wt1.to_str().unwrap(),
            Some("feat/seat-one"),
            None,
            false,
        )
        .expect("add_worktree wt1");

        // Second worktree branched from wt1 (linked-to-linked) also tests info/exclude idempotency.
        let wt2 = sandbox.path().join("sibling-wt-two");
        add_worktree(
            wt1.to_str().unwrap(),
            wt2.to_str().unwrap(),
            Some("feat/seat-two"),
            None,
            false,
        )
        .expect("add_worktree wt2");

        // Sparse worktree path must also inherit the seat cleanly.
        let wt_sparse = sandbox.path().join("sibling-wt-sparse");
        add_sparse_worktree_zero_copy_optional_branch(
            main.to_str().unwrap(),
            wt_sparse.to_str().unwrap(),
            Some("feat/seat-sparse"),
            None,
            false,
            &["src".to_string()],
            false,
            false,
            false,
            &mut |_| Ok(()),
        )
        .expect("add_sparse_worktree");

        for checkout in [&main, &wt1, &wt2, &wt_sparse] {
            assert_eq!(
                std::fs::read_to_string(checkout.join(".claude-account")).unwrap(),
                "chandra\n",
                "expected .claude-account in {}",
                checkout.display()
            );
            assert!(
                !checkout.join(".gitignore").exists(),
                "must never create or touch .gitignore in {}",
                checkout.display()
            );
            let status = crate::engine::git_cli::git_captured(checkout, &["status", "--porcelain"])
                .expect("git status");
            assert_eq!(
                String::from_utf8_lossy(&status.stdout).trim(),
                "",
                "git status --porcelain must stay 100% clean in {}",
                checkout.display()
            );
        }

        let common = crate::engine::git_cli::resolve_git_common_dir(&main).unwrap();
        let exclude = std::fs::read_to_string(common.join("info/exclude")).unwrap();
        let count = exclude
            .lines()
            .filter(|line| line.trim() == "/.claude-account")
            .count();
        assert_eq!(
            count, 1,
            "info/exclude must list /.claude-account once: {exclude}"
        );
    }

    /// Both ways of adding one read where the folder will really be.
    #[cfg(unix)]
    #[test]
    fn a_worktree_is_not_created_in_a_git_directory_or_agent_settings() {
        let sandbox = tempfile::TempDir::new().unwrap();
        let base = sandbox.path().canonicalize().unwrap();
        let repo = base.join("repo");
        std::fs::create_dir(&repo).unwrap();
        git_in(&repo, &["init", "-q", "-b", "main"]);
        git_in(&repo, &["config", "user.name", "Test"]);
        git_in(&repo, &["config", "user.email", "test@example.com"]);
        git_in(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
        crate::test_support::trust_repo(&repo);
        let bare = base.join("server");
        std::fs::create_dir(&bare).unwrap();
        git_in(&bare, &["init", "-q", "--bare"]);
        std::fs::remove_dir_all(bare.join("hooks")).ok();
        std::fs::create_dir(repo.join(".claude")).unwrap();
        std::fs::create_dir(repo.join("src")).unwrap();
        let link = |to: &Path, name: &str| {
            let at = base.join(name);
            std::os::unix::fs::symlink(to, &at).unwrap();
            at
        };
        let gone = link(&base.join("nowhere"), "gone");
        let refused = [
            link(&repo.join("src"), "src-link").join("../.claude/x"),
            link(&repo.join(".claude"), "settings").join("x"),
            link(&repo.join(".git"), "git-link").join("hooks2"),
            repo.join(".git/hooks2"),
            repo.join(".claude/x"),
            repo.join(".claude/worktrees/a/b"),
            bare.join("hooks"),
            bare.join("Refs/x"),
            bare.join("ORIG_HEAD"),
            bare.join("gitpulse/x"),
            gone.clone(),
            gone.join("x"),
        ];
        let repo_s = repo.to_str().unwrap();
        for target in &refused {
            let target = target.to_str().unwrap();
            let plain = add_worktree(repo_s, target, Some("feat/a"), None, false);
            assert!(plain.is_err(), "{target}: {plain:?}");
            let sparse = add_sparse_worktree_zero_copy(
                repo_s,
                target,
                "feat/a",
                None,
                &["src".into()],
                false,
                &mut |_| panic!("asked about {target}"),
            );
            assert!(sparse.is_err(), "{target}");
        }
        assert!(!bare.join("hooks").exists() && !base.join("nowhere").exists());
        assert!(std::fs::read_dir(repo.join(".claude"))
            .unwrap()
            .next()
            .is_none());
        let branches = git_text(&repo, &["branch", "--list", "feat/a"]).unwrap();
        assert_eq!(branches.trim(), "", "a refused worktree leaves no branch");

        for (at, target) in [
            bare.join("feat"),
            repo.join(".claude/worktrees/a"),
            base.join("v1..v2"),
            link(&base.join("repo"), "alias").join("nested"),
        ]
        .iter()
        .enumerate()
        {
            let branch = format!("ok/{at}");
            add_worktree(repo_s, target.to_str().unwrap(), Some(&branch), None, false)
                .unwrap_or_else(|e| panic!("{}: {e:?}", target.display()));
        }
    }

    #[cfg(unix)]
    #[test]
    fn add_worktree_refuses_to_propagate_symlink_oversized_or_malformed_claude_account() {
        let sandbox = tempfile::TempDir::new().unwrap();
        let main = sandbox.path().join("main");
        std::fs::create_dir_all(&main).unwrap();
        git_in(&main, &["init", "-b", "main"]);
        git_in(&main, &["config", "user.name", "Test"]);
        git_in(&main, &["config", "user.email", "test@example.com"]);
        crate::test_support::trust_repo(&main);

        std::fs::write(main.join("README.md"), "# test\n").unwrap();
        git_in(&main, &["add", "."]);
        git_in(&main, &["commit", "-m", "init"]);

        let secret = sandbox.path().join("outside-secret");
        std::fs::write(&secret, "chandra\n").unwrap();

        // 1. Symlink .claude-account -> refused
        std::os::unix::fs::symlink(&secret, main.join(".claude-account")).unwrap();
        let wt_sym = sandbox.path().join("wt-sym");
        add_worktree(
            main.to_str().unwrap(),
            wt_sym.to_str().unwrap(),
            Some("feat/sym"),
            None,
            false,
        )
        .unwrap();
        assert!(wt_sym.join(".claude-account").symlink_metadata().is_err());
        std::fs::remove_file(main.join(".claude-account")).unwrap();

        // 2. Oversized (> 256 bytes) .claude-account -> refused
        std::fs::write(main.join(".claude-account"), "a".repeat(300)).unwrap();
        let wt_big = sandbox.path().join("wt-big");
        add_worktree(
            main.to_str().unwrap(),
            wt_big.to_str().unwrap(),
            Some("feat/big"),
            None,
            false,
        )
        .unwrap();
        assert!(!wt_big.join(".claude-account").exists());

        // 3. Malformed token (path traversal / multi-token) -> refused
        for bad in ["../evil\n", "two words\n", "\n"] {
            std::fs::write(main.join(".claude-account"), bad).unwrap();
            let slug = format!("wt-bad-{}", bad.len());
            let wt_bad = sandbox.path().join(&slug);
            add_worktree(
                main.to_str().unwrap(),
                wt_bad.to_str().unwrap(),
                Some(&format!("feat/{slug}")),
                None,
                false,
            )
            .unwrap();
            assert!(!wt_bad.join(".claude-account").exists(), "bad={bad:?}");
        }
    }

    #[test]
    fn add_worktree_propagates_rotated_main_seat_and_excludes_at_older_start_point() {
        let sandbox = tempfile::TempDir::new().unwrap();
        let main = sandbox.path().join("main");
        std::fs::create_dir_all(main.join("src")).unwrap();
        git_in(&main, &["init", "-b", "main"]);
        git_in(&main, &["config", "user.name", "Test"]);
        git_in(&main, &["config", "user.email", "test@example.com"]);
        crate::test_support::trust_repo(&main);

        std::fs::write(main.join("src/lib.rs"), "pub fn v1() -> u32 { 1 }\n").unwrap();
        git_in(&main, &["add", "."]);
        git_in(&main, &["commit", "-m", "v1 without gitignore"]);
        let v1_sha = String::from_utf8(
            crate::engine::git_cli::git_captured(&main, &["rev-parse", "HEAD"])
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_string();

        // Later commit on main adds a tracked .gitignore ignoring .claude-account.
        std::fs::write(main.join(".gitignore"), ".claude-account\n").unwrap();
        git_in(&main, &["add", ".gitignore"]);
        git_in(&main, &["commit", "-m", "v2 with gitignore"]);

        std::fs::write(main.join(".claude-account"), "chandra\n").unwrap();

        // Create wt_old at v1_sha (where .gitignore does NOT exist).
        // Because wt_old lacks .gitignore, info/exclude MUST be populated so wt_old stays clean!
        let wt_old = sandbox.path().join("wt-old");
        add_worktree(
            main.to_str().unwrap(),
            wt_old.to_str().unwrap(),
            Some("feat/from-v1"),
            Some(&v1_sha),
            false,
        )
        .expect("add_worktree at v1_sha");

        assert_eq!(
            std::fs::read_to_string(wt_old.join(".claude-account")).unwrap(),
            "chandra\n"
        );
        let status_old = crate::engine::git_cli::git_captured(&wt_old, &["status", "--porcelain"])
            .expect("git status in wt_old");
        assert_eq!(
            String::from_utf8_lossy(&status_old.stdout).trim(),
            "",
            "wt_old at older start_point without .gitignore must still have clean git status"
        );

        // Rotate seat in main checkout from chandra -> work, then create wt_from_linked using wt_old as repo_path.
        std::fs::write(main.join(".claude-account"), "work\n").unwrap();
        let wt_from_linked = sandbox.path().join("wt-from-linked");
        add_worktree(
            wt_old.to_str().unwrap(),
            wt_from_linked.to_str().unwrap(),
            Some("feat/rotated-seat"),
            None,
            false,
        )
        .expect("add_worktree from linked worktree after main seat rotation");
        assert_eq!(
            std::fs::read_to_string(wt_from_linked.join(".claude-account")).unwrap(),
            "work\n",
            "new worktree created from linked worktree must inherit rotated canonical seat from main checkout"
        );
    }

    #[test]
    fn integrate_branch_locked_records_land_identity_drops_proposal_and_detects_already_landed_on_retry(
    ) {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        diverge_main(&dir);
        let main_tip = rev(repo, "refs/heads/main");
        let source_oid = rev(repo, "refs/heads/feature-x");

        let proposal = crate::engine::land_proposals::create_proposal(
            repo,
            &crate::engine::land_proposals::CreateProposalRequest {
                branch: "main".to_string(),
                tip_oid: main_tip.clone(),
                source_commit_oid: source_oid.clone(),
                resolver: "test-resolver".to_string(),
                requested_by: "author-wire-core".to_string(),
                files: vec![crate::engine::land_proposals::ProposedFileInput {
                    path: "feature.txt".to_string(),
                    mode: "100644".to_string(),
                    bytes: b"lane work\n".to_vec(),
                }],
                expected_old_oid: None,
            },
        )
        .expect("create proposal");
        assert_eq!(
            crate::engine::land_proposals::list_proposals(repo, Some("main"))
                .unwrap()
                .len(),
            1
        );

        let repo_lock = repo_mutation_lock(repo);
        let guard = repo_lock.lock().unwrap();
        let (outcome, guard) = integrate_branch_locked(
            IntegrateBranchRequest {
                repo,
                source_wt: Some(wt.path()),
                branch: "feature-x",
                target: "main",
                squash: true,
                commit_message: Some("squash feature-x"),
                expected_tip: Some(&source_oid),
                config: crate::engine::merge_tree::IntegrateConfig::default(),
                check_six_point: false,
                filter_runtime_artifacts_on_source: false,
                allow_dirty_main_hooks_fallback: true,
            },
            &repo_lock,
            guard,
            None,
            &mut allow_all,
        )
        .expect("integrate_branch_locked first land");
        drop(guard);

        let landed_oid = outcome
            .squashed_commit
            .clone()
            .expect("squash commit recorded");
        assert_eq!(rev(repo, "refs/heads/main"), landed_oid);
        main_checkout_is_idle(repo);

        // Proposal ref was dropped on successful land.
        assert!(
            crate::engine::land_proposals::list_proposals(repo, Some("main"))
                .unwrap()
                .is_empty(),
            "matching proposal ref {} must be dropped on land",
            proposal.ref_name
        );

        // Land identity was recorded in `.devcouncil/ledger.sqlite`.
        let matched = crate::ledger::land_identity::check_already_landed(
            repo,
            "refs/heads/main",
            &source_oid,
            &landed_oid,
        )
        .expect("check_already_landed")
        .expect("land_identity recorded");
        assert_eq!(matched.landed_oid, landed_oid);
        assert_eq!(matched.reverted_by, None);

        // Advance `main` modifying `feature.txt` so a naive re-merge would conflict.
        std::fs::write(repo.join("feature.txt"), "main updated feature\n").unwrap();
        crate::test_support::git_in(repo, &["add", "feature.txt"]);
        crate::test_support::git_in(repo, &["commit", "-qm", "main updates feature.txt"]);
        let moved_main = rev(repo, "refs/heads/main");

        // Retry `integrate_branch_locked` -> detects AlreadyLanded without re-applying or conflicting.
        let guard = repo_lock.lock().unwrap();
        let (retry_outcome, guard) = integrate_branch_locked(
            IntegrateBranchRequest {
                repo,
                source_wt: Some(wt.path()),
                branch: "feature-x",
                target: "main",
                squash: true,
                commit_message: Some("squash feature-x"),
                expected_tip: Some(&source_oid),
                config: crate::engine::merge_tree::IntegrateConfig::default(),
                check_six_point: false,
                filter_runtime_artifacts_on_source: false,
                allow_dirty_main_hooks_fallback: true,
            },
            &repo_lock,
            guard,
            None,
            &mut allow_all,
        )
        .expect("retried integrate_branch_locked detects AlreadyLanded cleanly");
        drop(guard);

        assert_eq!(rev(repo, "refs/heads/main"), moved_main);
        assert_eq!(
            retry_outcome.candidate_oid.as_deref(),
            Some(landed_oid.as_str())
        );
        assert!(
            retry_outcome
                .checkout_note
                .as_deref()
                .is_some_and(|n| n.contains("AlreadyLanded")),
            "expected AlreadyLanded note, got {:?}",
            retry_outcome.checkout_note
        );
    }

    #[test]
    fn integrate_branch_locked_refuses_retry_with_reverted_by_when_landed_commit_was_reverted() {
        let (dir, wt) = teardown_fixture(None);
        let repo = dir.path();
        diverge_main(&dir);
        let source_oid = rev(repo, "refs/heads/feature-x");

        let repo_lock = repo_mutation_lock(repo);
        let guard = repo_lock.lock().unwrap();
        let (outcome, guard) = integrate_branch_locked(
            IntegrateBranchRequest {
                repo,
                source_wt: Some(wt.path()),
                branch: "feature-x",
                target: "main",
                squash: true,
                commit_message: Some("squash feature-x"),
                expected_tip: Some(&source_oid),
                config: crate::engine::merge_tree::IntegrateConfig::default(),
                check_six_point: false,
                filter_runtime_artifacts_on_source: false,
                allow_dirty_main_hooks_fallback: true,
            },
            &repo_lock,
            guard,
            None,
            &mut allow_all,
        )
        .expect("first land");
        drop(guard);

        let landed_oid = outcome.squashed_commit.expect("landed squash commit");
        crate::test_support::git_in(repo, &["revert", "--no-edit", &landed_oid]);
        let revert_oid = rev(repo, "refs/heads/main");

        let guard = repo_lock.lock().unwrap();
        let err = match integrate_branch_locked(
            IntegrateBranchRequest {
                repo,
                source_wt: Some(wt.path()),
                branch: "feature-x",
                target: "main",
                squash: true,
                commit_message: Some("squash feature-x"),
                expected_tip: Some(&source_oid),
                config: crate::engine::merge_tree::IntegrateConfig::default(),
                check_six_point: false,
                filter_runtime_artifacts_on_source: false,
                allow_dirty_main_hooks_fallback: true,
            },
            &repo_lock,
            guard,
            None,
            &mut allow_all,
        ) {
            Ok(_) => panic!("retried land of reverted commit must refuse and surface reverted_by"),
            Err(err) => err,
        };
        let MergeTeardownError::Refused { message } = err else {
            panic!("expected Refused error, got {err:?}");
        };
        assert!(
            message.contains("AlreadyLanded") && message.contains(&revert_oid),
            "expected AlreadyLanded and reverted_by ({revert_oid}) in message, got: {message}"
        );
        assert_eq!(rev(repo, "refs/heads/main"), revert_oid);
    }
}

/// ft-b7a499bf: a worktree is read once per pass, and a shortstat is skipped
/// only when a stamp proves nothing it depends on moved.
#[cfg(test)]
mod scan_once_tests {
    use super::*;
    use crate::engine::process::spawn_log::spawns_in;
    use crate::engine::ref_cache::ManualClock;
    use crate::test_support::{git_in, repo_with_worktrees};

    fn plain(path: &Path) -> PathBuf {
        crate::engine::process::canonicalize_plain(path).unwrap()
    }

    fn spawned(cwds: &[PathBuf], needle: &str) -> usize {
        cwds.iter()
            .flat_map(|cwd| spawns_in(cwd))
            .filter(|argv| argv.iter().any(|arg| arg == needle))
            .count()
    }

    /// Line-count measurements of `dirs` so far, in-process or by `git diff`.
    fn diffs_measured(dirs: &[PathBuf]) -> usize {
        dirs.iter()
            .map(|dir| read_log::reads_of(read_log::Kind::DiffStat, dir))
            .sum()
    }

    fn everywhere(root: &Path, linked: &[PathBuf]) -> Vec<PathBuf> {
        let mut cwds = linked.to_vec();
        cwds.push(root.to_path_buf());
        cwds
    }

    fn change_every_worktree(linked: &[PathBuf]) {
        for dir in linked {
            std::fs::write(dir.join("seed.txt"), "seed\nchanged\n").unwrap();
        }
    }

    fn gathering(root: &Path) -> bool {
        let key = FlightKey {
            repo: validate_repo(root.to_str().unwrap()).unwrap(),
            class: crate::engine::process::current_admission(),
        };
        let lanes = flight_lanes().lock().unwrap();
        lanes.get(&key).is_some_and(|lane| lane.open.is_some())
    }

    fn gix_reads(cwds: &[PathBuf]) -> usize {
        cwds.iter()
            .flat_map(|cwd| status_reads::in_dir(cwd))
            .inspect(|(backend, _)| assert_eq!(*backend, status_reads::StatusBackend::Gix))
            .count()
    }

    /// The snapshot's main-checkout status, its rows and its collision scan are
    /// one read of each worktree: N worktrees, N statuses (it was N + 1, the
    /// main checkout twice).
    #[test]
    fn a_snapshot_spawns_one_status_per_worktree() {
        let (main, _parent, linked) = repo_with_worktrees(3);
        let root = plain(main.path());
        change_every_worktree(&linked);
        let cwds = everywhere(&root, &linked);
        let before = spawned(&cwds, "status");
        let before_reads = gix_reads(&cwds);
        let snapshot = crate::insights::snapshot(root.to_str().unwrap());
        assert!(snapshot.collisions.ok, "{:?}", snapshot.collisions);
        assert_eq!(
            spawned(&cwds, "status") - before,
            0,
            "happy path must use in-process gix status without spawning git status"
        );
        assert_eq!(
            gix_reads(&cwds) - before_reads,
            cwds.len(),
            "one status read per worktree"
        );
    }

    /// A full listing and a snapshot that overlap read each worktree once
    /// between them: the one that reads first serves the other, because its read
    /// began after both had asked (it was 2N + 1).
    #[test]
    fn a_full_listing_and_a_snapshot_in_flight_together_share_each_status() {
        let (main, _parent, linked) = repo_with_worktrees(3);
        let root = plain(main.path());
        change_every_worktree(&linked);
        let cwds = everywhere(&root, &linked);
        let before = spawned(&cwds, "status");
        let before_reads = gix_reads(&cwds);
        let path = root.to_str().unwrap().to_string();
        let listing = std::thread::spawn(move || {
            GATHER_OVERRIDE.with(|cell| cell.set(Some(Duration::from_millis(400))));
            list_worktrees(&path)
        });
        let started = Instant::now();
        while !gathering(&root) {
            assert!(
                started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(10)),
                "never gathered"
            );
            std::thread::yield_now();
        }
        let snapshot = crate::insights::snapshot(root.to_str().unwrap());
        let listed = listing.join().unwrap().expect("listing");
        assert!(snapshot.collisions.ok, "{:?}", snapshot.collisions);
        assert!(
            listed[1..].iter().all(|w| w.dirty_files == Some(1)),
            "{listed:?}"
        );
        assert_eq!(
            spawned(&cwds, "status") - before,
            0,
            "happy path must use in-process gix status without spawning git status"
        );
        assert_eq!(
            gix_reads(&cwds) - before_reads,
            cwds.len(),
            "one status per worktree between the two"
        );
    }

    /// Two full listings further apart than the racy window: the second measures
    /// no diff, the stamp proving nothing moved. The clock is the
    /// one `ref_cache` injects, so no test sleeps three seconds.
    #[test]
    fn an_unchanged_worktree_is_not_diffed_again_once_it_is_older_than_the_racy_window() {
        // The stamp reads HOME and XDG_CONFIG_HOME: no test may rebind them
        // under this one.
        let _serial = crate::test_support::env::env_serial();
        let clock = ManualClock::install();
        let (main, _parent, linked) = repo_with_worktrees(3);
        let root = plain(main.path());
        change_every_worktree(&linked);
        let first = list_worktrees(root.to_str().unwrap()).expect("first");
        assert_eq!(diffs_measured(&linked), linked.len());
        clock.advance(crate::engine::ref_cache::racy_window() + Duration::from_secs(1));
        let second = list_worktrees(root.to_str().unwrap()).expect("second");
        // Only unix can prove a stamp (`diff_stamp`); elsewhere every listing
        // measures, which is the honest answer to a stamp that cannot be proven.
        let expected = if cfg!(unix) {
            linked.len()
        } else {
            linked.len() * 2
        };
        assert_eq!(
            diffs_measured(&linked),
            expected,
            "the second listing diffed again"
        );
        assert_eq!(
            serde_json::to_value(&first).unwrap(),
            serde_json::to_value(&second).unwrap()
        );
    }

    /// Whatever changes a diff, the next listing says what a fresh measurement
    /// says, and the stamp skips the measurement only on the steps that
    /// changed nothing.
    #[test]
    fn the_listing_always_agrees_with_a_fresh_measurement_across_every_kind_of_change() {
        let _serial = crate::test_support::env::env_serial();
        let clock = ManualClock::install();
        let (main, _parent, linked) = repo_with_worktrees(1);
        let root = plain(main.path());
        let dir = linked[0].clone();
        let seed = dir.join("seed.txt");
        std::fs::write(&seed, "seed\nx\n").unwrap();
        type Step = (&'static str, Box<dyn Fn()>);
        let steps: Vec<Step> = vec![
            ("first measurement", Box::new(|| {})),
            ("untouched", Box::new(|| {})),
            ("same size, mtime restored", {
                let seed = seed.clone();
                Box::new(move || {
                    let mtime = std::fs::metadata(&seed).unwrap().modified().unwrap();
                    std::fs::write(&seed, "seed\ny\n").unwrap();
                    std::fs::File::options()
                        .write(true)
                        .open(&seed)
                        .unwrap()
                        .set_modified(mtime)
                        .unwrap();
                })
            }),
            ("another size", {
                let seed = seed.clone();
                Box::new(move || std::fs::write(&seed, "seed\nyy\nzz\n").unwrap())
            }),
            ("an untracked file", {
                let dir = dir.clone();
                Box::new(move || std::fs::write(dir.join("loose.txt"), "x").unwrap())
            }),
            ("an index-only add", {
                let dir = dir.clone();
                Box::new(move || git_in(&dir, &["add", "seed.txt"]))
            }),
            ("a commit", {
                let dir = dir.clone();
                Box::new(move || git_in(&dir, &["commit", "-q", "-m", "next"]))
            }),
            ("an edit after it", {
                let seed = seed.clone();
                Box::new(move || std::fs::write(&seed, "seed\nyy\nzz\nmore\n").unwrap())
            }),
            ("the branch moved under HEAD", {
                let dir = dir.clone();
                Box::new(move || git_in(&dir, &["update-ref", "refs/heads/agent/00", "HEAD~1"]))
            }),
            ("a rename", {
                let dir = dir.clone();
                Box::new(move || {
                    git_in(&dir, &["mv", "seed.txt", "moved.txt"]);
                    std::fs::write(dir.join("moved.txt"), "seed\nmoved\n").unwrap();
                })
            }),
            ("settled again", Box::new(|| {})),
        ];
        let mut skipped = 0;
        let mut trace = Vec::new();
        for (label, step) in steps {
            step();
            let before = diffs_measured(std::slice::from_ref(&dir));
            let listed = list_worktrees(root.to_str().unwrap()).expect("list");
            let measured_by_listing = diffs_measured(std::slice::from_ref(&dir)) - before;
            let wt = listed
                .iter()
                .find(|w| Path::new(&w.path) == dir)
                .expect("listed");
            assert_eq!(wt.scan_note, None, "{label}");
            assert_eq!(wt.diff_stat, measure_diff_stat(&dir), "{label}");
            trace.push((label, measured_by_listing));
            // Time passes between listings: the injected clock stands still
            // otherwise, and a later pass would read as older than an entry
            // an earlier one stored.
            clock.advance(Duration::from_secs(1));
            if measured_by_listing == 0 && wt.dirty_files != Some(0) {
                skipped += 1;
            }
        }
        if cfg!(unix) {
            assert!(
                skipped >= 1,
                "the stamp never skipped: the test proves nothing ({trace:?})"
            );
            assert!(
                trace.iter().any(|(_, measured)| *measured > 0),
                "no listing measured: the counter proves nothing ({trace:?})"
            );
        } else {
            // No stamp can be proven off unix, so no step may be skipped; the
            // agreement with a fresh measurement above is the whole claim.
            assert_eq!(
                skipped, 0,
                "a stamp skipped where none can exist ({trace:?})"
            );
        }
    }

    /// A stamp that cannot be proven never skips and is never kept.
    #[test]
    fn an_unprovable_stamp_measures_every_time() {
        if !crate::test_support::mode_000_denies("an_unprovable_stamp_measures_every_time") {
            return;
        }
        let _serial = crate::test_support::env::env_serial();
        let (main, _parent, linked) = repo_with_worktrees(1);
        let dir = linked[0].clone();
        std::fs::write(dir.join("seed.txt"), "seed\nchanged\n").unwrap();
        std::fs::create_dir(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub").join("f.txt"), "f").unwrap();
        let status: Arc<str> = Arc::from(" M seed.txt\0");
        let stat = Some(WorktreeDiffStat::default());
        let measures = |status: &Arc<str>, dir: &Path, times: usize| {
            let pass = ScanPass::now();
            let mut ran = 0;
            for _ in 0..times {
                diff_stamp::through(dir, status, &pass, || {
                    ran += 1;
                    stat.clone()
                });
            }
            ran
        };

        // Control: with settled timestamps and nothing in the way, the second
        // ask is served from the stamp.
        {
            let clock = ManualClock::install();
            let _ = clock.now();
            let control = if cfg!(unix) { 1 } else { 2 };
            assert_eq!(measures(&status, &dir, 2), control, "control");
        }
        // Racy: a file written inside the window cannot be told from a later
        // write in the same tick.
        {
            let clock = ManualClock::install();
            let soon = clock.now() + Duration::from_secs(10);
            std::fs::File::options()
                .write(true)
                .open(dir.join("seed.txt"))
                .unwrap()
                .set_modified(soon)
                .unwrap();
            assert_eq!(measures(&status, &dir, 2), 2, "racy");
        }
        let _clock = ManualClock::install();
        std::fs::File::options()
            .write(true)
            .open(dir.join("seed.txt"))
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(600))
            .unwrap();
        // A changed path that cannot be read. Unix only: the block below
        // removes the directory's permissions, which Windows has no mode for.
        #[cfg(unix)]
        let unreadable: Arc<str> = Arc::from(" M sub/f.txt\0");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let sub = dir.join("sub");
            std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o000)).unwrap();
            let ran = measures(&unreadable, &dir, 2);
            std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(ran, 2, "an unreadable path");
        }
        // A changed path that is a directory (a submodule's own commits move
        // nothing in this worktree).
        let nested: Arc<str> = Arc::from(" M sub\0");
        assert_eq!(measures(&nested, &dir, 2), 2, "a directory row");
        // An untracked attributes file changes how tracked files diff.
        let attributes: Arc<str> = Arc::from("?? .gitattributes\0 M seed.txt\0");
        assert_eq!(measures(&attributes, &dir, 2), 2, "untracked attributes");
        // A worktree that is gone.
        let gone = main.path().join("no-such-worktree");
        assert_eq!(measures(&status, &gone, 2), 2, "a missing directory");
        // A deletion explains an absent path; nothing else does.
        std::fs::remove_file(dir.join("sub").join("f.txt")).unwrap();
        let deleted: Arc<str> = Arc::from(" D sub/f.txt\0");
        let provable = if cfg!(unix) { 1 } else { 2 };
        assert_eq!(
            measures(&deleted, &dir, 2),
            provable,
            "a deleted path is provable"
        );
        let vanished: Arc<str> = Arc::from(" M sub/f.txt\0");
        assert_eq!(
            measures(&vanished, &dir, 2),
            2,
            "an absent path with no deletion"
        );
    }

    /// Two states that differ only in HEAD's commit, or only in the ctime of a
    /// changed file, have different stamps.
    #[test]
    fn a_stamp_sees_a_moved_head_and_an_edit_that_kept_size_and_mtime() {
        let _serial = crate::test_support::env::env_serial();
        let _clock = ManualClock::install();
        let (_main, _parent, linked) = repo_with_worktrees(1);
        let dir = linked[0].clone();
        let seed = dir.join("seed.txt");
        std::fs::write(&seed, "seed\nchanged\n").unwrap();
        let status: Arc<str> = Arc::from(" M seed.txt\0");
        let capture = || diff_stamp::DiffStamp::capture(&dir, &status, &ScanPass::now());

        if !cfg!(unix) {
            assert_eq!(
                capture(),
                None,
                "a platform with no change time proves no stamp"
            );
            return;
        }
        let base = capture().expect("a provable stamp");
        assert_eq!(capture().as_ref(), Some(&base), "stable while untouched");

        let mtime = std::fs::metadata(&seed).unwrap().modified().unwrap();
        std::fs::write(&seed, "seed\nCHANGED\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&seed)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        let edited = capture().expect("a provable stamp");
        assert_ne!(edited, base, "same size and mtime, new ctime");

        // A new commit on the checked-out branch by plumbing: neither the
        // index nor a file moves, only the branch under HEAD.
        let next = git_text(
            &dir,
            &[
                "commit-tree",
                "HEAD^{tree}",
                "-p",
                "HEAD",
                "-m",
                "moves HEAD only",
            ],
        )
        .unwrap();
        git_in(&dir, &["update-ref", "refs/heads/agent/00", next.trim()]);
        let moved = capture().expect("a provable stamp");
        assert_ne!(
            moved, edited,
            "same status bytes and files, new HEAD commit"
        );
    }

    /// One status per worktree whatever the number of asks inside one pass, and
    /// a read begun before a caller asked is never its answer.
    #[test]
    fn a_status_read_is_reused_only_if_it_began_after_the_ask() {
        let (_main, _parent, linked) = repo_with_worktrees(1);
        let dir = linked[0].clone();
        let early = Instant::now();
        let first = read_status_since(&dir, None, early).unwrap();
        assert!(first.led);
        let again = read_status_since(&dir, None, early).unwrap();
        assert!(!again.led, "a read since the ask is shared");
        assert_eq!(again.started, first.started);
        let later = read_status_since(&dir, None, Instant::now()).unwrap();
        assert!(
            later.led,
            "a read that began before the ask is not its answer"
        );
        assert_eq!(spawned(std::slice::from_ref(&dir), "status"), 0);
        assert_eq!(gix_reads(std::slice::from_ref(&dir)), 2);
    }

    /// `body` with the caller's consent to a vouched read (see `status_cell`).
    #[cfg(unix)]
    fn consenting<T>(body: impl FnOnce() -> T) -> T {
        crate::engine::process::read_cancel::with_reuse_unchanged(body)
    }

    /// ft-b7a499bf: with consent and a live watch that saw nothing since the
    /// kept read began, a later ask is answered from it with no read, and
    /// counts as made when the watch vouched.
    #[cfg(unix)]
    #[test]
    fn an_unchanged_worktree_is_answered_from_its_kept_read_on_a_watch_s_word() {
        let (_main, _parent, linked) = repo_with_worktrees(1);
        let dir = linked[0].clone();
        let _watch = crate::watcher::vouch::test_seam::arm(&dir);
        let first = read_status_since(&dir, None, Instant::now()).unwrap();
        assert!(first.led);
        let asked = Instant::now();
        let again = consenting(|| read_status_since(&dir, None, asked)).unwrap();
        assert!(!again.led, "no read: the watch vouched");
        assert_eq!(again.bytes, first.bytes);
        assert!(again.started >= asked, "counts as made when vouched for");
        assert_eq!(gix_reads(std::slice::from_ref(&dir)), 1);
        assert_eq!(status_reads::vouched_in(&dir), 1);
        assert!(status_age(&dir).unwrap() <= asked.elapsed());
        assert!(
            status_read_age(&dir).unwrap() > asked.elapsed(),
            "the real read is older than the vouch"
        );
    }

    /// Every way the watch cannot vouch ends in a real read.
    #[cfg(unix)]
    #[test]
    fn a_kept_read_is_read_again_whenever_the_watch_cannot_vouch_for_it() {
        let reuse_read =
            |dir: &Path| consenting(|| read_status_since(dir, None, Instant::now())).unwrap();
        let (_main, _parent, linked) = repo_with_worktrees(5);

        // An event since the read began.
        let dir = &linked[0];
        let watch = crate::watcher::vouch::test_seam::arm(dir);
        read_status_since(dir, None, Instant::now()).unwrap();
        watch.filter.skip().event();
        assert!(reuse_read(dir).led, "an event since the read");

        // No consent: a vouching watch is never asked.
        let dir = &linked[1];
        let _watch = crate::watcher::vouch::test_seam::arm(dir);
        read_status_since(dir, None, Instant::now()).unwrap();
        assert!(
            read_status_since(dir, None, Instant::now()).unwrap().led,
            "no consent"
        );

        // No watch at all.
        let dir = &linked[2];
        read_status_since(dir, None, Instant::now()).unwrap();
        assert!(reuse_read(dir).led, "no watch");

        // The watch ended.
        let dir = &linked[3];
        let watch = crate::watcher::vouch::test_seam::arm(dir);
        read_status_since(dir, None, Instant::now()).unwrap();
        watch.filter.skip().end();
        assert!(reuse_read(dir).led, "an ended watch");

        // The read reached the age cap.
        let dir = &linked[4];
        let watch = crate::watcher::vouch::test_seam::arm(dir);
        watch
            .filter
            .skip()
            .set_timings(Duration::from_millis(1), Duration::from_secs(3));
        read_status_since(dir, None, Instant::now()).unwrap();
        std::thread::sleep(Duration::from_millis(5));
        assert!(reuse_read(dir).led, "past the age cap");

        for dir in &linked {
            assert_eq!(status_reads::vouched_in(dir), 0, "{}", dir.display());
        }
    }

    /// The epoch is taken before the read starts: an event that lands while it
    /// runs leaves it unable to vouch, so the next ask reads.
    #[cfg(unix)]
    #[test]
    fn an_event_during_the_read_is_never_vouched_for() {
        let (_main, _parent, linked) = repo_with_worktrees(1);
        let dir = linked[0].clone();
        let watch = crate::watcher::vouch::test_seam::arm(&dir);
        let filter = Arc::clone(&watch.filter);
        status_probes::with_probe(
            std::slice::from_ref(&plain(&dir)),
            move |_: &Path| filter.skip().event(),
            || read_status_since(&dir, None, Instant::now()),
        )
        .unwrap();
        let next = consenting(|| read_status_since(&dir, None, Instant::now())).unwrap();
        assert!(next.led, "the event raced the read");
        assert_eq!(status_reads::vouched_in(&dir), 0);
    }

    /// Two reads at one unchanged epoch that disagree are a change no event
    /// announced: the watch is suspect and vouches for nothing, then convicted.
    #[cfg(unix)]
    #[test]
    fn a_read_that_disagrees_at_an_unchanged_epoch_makes_the_watch_suspect() {
        let (_main, _parent, linked) = repo_with_worktrees(1);
        let dir = linked[0].clone();
        let watch = crate::watcher::vouch::test_seam::arm(&dir);
        watch
            .filter
            .skip()
            .set_timings(Duration::from_secs(60), Duration::from_millis(1));
        read_status_since(&dir, None, Instant::now()).unwrap();
        // The armed watch has no stream: this edit sends no event.
        std::fs::write(dir.join("unannounced.txt"), "x").unwrap();
        let real = read_status_since(&dir, None, Instant::now()).unwrap();
        assert!(real.led);
        let next = consenting(|| read_status_since(&dir, None, Instant::now())).unwrap();
        assert!(next.led, "a suspect watch vouches for nothing");
        std::thread::sleep(Duration::from_millis(5));
        let _ = consenting(|| read_status_since(&dir, None, Instant::now()));
        assert!(
            watch.filter.skip().is_convicted(),
            "no event came in the grace"
        );
        assert_eq!(status_reads::vouched_in(&dir), 0);
    }

    /// A status row under a directory the stream leaves out proves the
    /// narrowing wrong: that read is not kept under the watch.
    #[cfg(unix)]
    #[test]
    fn a_row_under_an_excluded_directory_is_never_vouched_for() {
        let (_main, _parent, linked) = repo_with_worktrees(1);
        let dir = linked[0].clone();
        let watch = crate::watcher::vouch::test_seam::arm(&dir);
        watch.filter.set_excluded(vec!["build".to_string()]);
        std::fs::create_dir_all(dir.join("build")).unwrap();
        std::fs::write(dir.join("build").join("x.txt"), "x").unwrap();
        let first = read_status_since(&dir, None, Instant::now()).unwrap();
        assert!(
            std::str::from_utf8(first.bytes.as_bytes())
                .unwrap()
                .contains("build/"),
            "{:?}",
            first.bytes
        );
        let next = consenting(|| read_status_since(&dir, None, Instant::now())).unwrap();
        assert!(next.led);
        assert_eq!(status_reads::vouched_in(&dir), 0);
    }

    /// A failure is not kept: once the worktree is back the next ask reads it.
    #[test]
    fn a_failed_read_is_never_kept() {
        let (main, _parent, _linked) = repo_with_worktrees(0);
        let root = plain(main.path());
        let early = Instant::now();
        let probe = |_: &Path| {};
        let ok = status_probes::with_probe(std::slice::from_ref(&root), probe, || {
            read_status_since(&root, None, early)
        });
        assert!(ok.is_ok());
        let expired = ScanDeadline::after(Instant::now(), Duration::ZERO);
        let cut = read_status_since(&root, Some(&expired), Instant::now());
        assert!(cut.is_err());
        assert!(
            read_status_since(&root, None, Instant::now()).is_ok(),
            "the cut left no failure behind"
        );
    }

    /// A deadline-less read that ends at git's own time limit ends every caller
    /// waiting on it, together: six waiters on a hung worktree used to retry one
    /// after another and finish at six times the limit.
    #[test]
    fn callers_waiting_on_a_hung_read_fail_with_it_together() {
        let (_main, _parent, linked) = repo_with_worktrees(1);
        let dir = linked[0].clone();
        let early = Instant::now();
        let started = Instant::now();
        let hang = Duration::from_millis(300);
        let results = status_probes::with_probe(
            std::slice::from_ref(&dir),
            move |_| std::thread::sleep(hang),
            || {
                status_probes::with_forced_timeout(&dir, || {
                    std::thread::scope(|scope| {
                        let waiters: Vec<_> = (0..6)
                            .map(|_| scope.spawn(|| read_status_since(&dir, None, early)))
                            .collect();
                        waiters
                            .into_iter()
                            .map(|waiter| waiter.join().unwrap())
                            .collect::<Vec<_>>()
                    })
                })
            },
        );
        let took = started.elapsed();
        for result in &results {
            let error = result.as_ref().expect_err("the read hung");
            assert!(error.message().contains("timed out"), "{error:?}");
        }
        assert!(
            took < crate::test_support::coverage_relaxed(hang * 3),
            "six waiters took {took:?} for a {hang:?} hang: they retried one at a time"
        );
    }

    /// A caller arriving after a hung leader started (`not_before > leader.started`)
    /// must still inherit the unbounded timeout instead of launching a second
    /// 90 s hang behind it.
    #[test]
    fn a_later_caller_waiting_on_a_hung_read_fails_with_it_without_retrying() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (_main, _parent, linked) = repo_with_worktrees(1);
        let dir = linked[0].clone();
        let early = Instant::now();
        let calls = Arc::new(AtomicUsize::new(0));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let calls_in_probe = Arc::clone(&calls);
        let (leader_res, waiter_res) = status_probes::with_probe(
            std::slice::from_ref(&dir),
            move |_| {
                calls_in_probe.fetch_add(1, Ordering::AcqRel);
                let _ = entered_tx.send(());
                std::thread::sleep(Duration::from_millis(250));
            },
            || {
                let dir_ref = &dir;
                let dir_waiter = dir.clone();
                status_probes::with_forced_timeout(dir_ref, || {
                    std::thread::scope(|scope| {
                        let leader = scope.spawn(|| read_status_since(dir_ref, None, early));
                        entered_rx.recv().expect("leader entered probe");
                        let later = Instant::now();
                        let waiter =
                            scope.spawn(move || read_status_since(&dir_waiter, None, later));
                        (leader.join().unwrap(), waiter.join().unwrap())
                    })
                })
            },
        );
        assert!(leader_res.is_err());
        let waiter_err = waiter_res.expect_err("later waiter must inherit the hang");
        assert!(waiter_err.message().contains("timed out"), "{waiter_err:?}");
        assert_eq!(
            calls.load(Ordering::Acquire),
            1,
            "later waiter must not retry after leader hung"
        );
    }

    /// Cancelling one waiter on a shared cell releases that waiter promptly
    /// without poisoning the leader for non-cancelled waiters.
    #[test]
    fn a_cancelled_waiter_leaves_promptly_while_the_leader_continues_for_others() {
        use crate::engine::process::read_cancel::{enter, is_cancelled_error, ReadCancel};
        let (_main, _parent, linked) = repo_with_worktrees(1);
        let dir = linked[0].clone();
        let early = Instant::now();
        let (in_probe_tx, in_probe_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let cancel = ReadCancel::new();

        let (leader_res, cancelled_res, bystander_res) = status_probes::with_probe(
            std::slice::from_ref(&dir),
            move |_| {
                let _ = in_probe_tx.send(());
                let _ = release_rx.lock().unwrap().recv();
            },
            || {
                let dir_ref = &dir;
                let dir_cancel = dir.clone();
                std::thread::scope(|scope| {
                    let leader = scope.spawn(|| read_status_since(dir_ref, None, early));
                    in_probe_rx.recv().expect("leader entered probe");
                    let cancel_waiter = cancel.clone();
                    let cancelled = scope.spawn(move || {
                        let _guard = enter(Some(&cancel_waiter));
                        read_status_since(&dir_cancel, None, early)
                    });
                    let bystander = scope.spawn(|| read_status_since(dir_ref, None, early));
                    std::thread::sleep(Duration::from_millis(150));
                    cancel.cancel();
                    let cancelled_res = cancelled.join().unwrap();
                    let _ = release_tx.send(());
                    (
                        leader.join().unwrap(),
                        cancelled_res,
                        bystander.join().unwrap(),
                    )
                })
            },
        );

        let err = cancelled_res.expect_err("cancelled waiter must fail");
        assert!(is_cancelled_error(&err), "{err:?}");
        assert!(leader_res.is_ok(), "{leader_res:?}");
        assert!(bystander_res.is_ok(), "{bystander_res:?}");
    }
}

#[cfg(test)]
mod worktree_list_porcelain_tests {
    use super::worktree_list_porcelain_argv;

    #[test]
    fn porcelain_list_argv_is_the_line_the_gate_judges() {
        assert_eq!(
            worktree_list_porcelain_argv(),
            vec!["git", "worktree", "list", "--porcelain", "-z"]
        );
    }
}

/// Adversarial attacks on ft-b7a499bf (adversary, wave 2).
#[cfg(test)]
mod scan_once_adversarial_tests {
    use super::*;
    use crate::engine::ref_cache::ManualClock;
    use crate::test_support::env::{bind_env, env_serial};
    use crate::test_support::{git_in, repo_with_worktrees};
    use std::sync::Arc;

    /// Runs the shortstat through the stamp twice, `change` between them, and
    /// says how many times the measurement ran and whether the second answer
    /// differs from a fresh measurement.
    fn measured_twice(dir: &Path, clock: &ManualClock, change: impl FnOnce()) -> (usize, bool) {
        let status: Arc<str> = Arc::from(" M seed.txt\0");
        let runs = std::cell::Cell::new(0usize);
        let measure = || {
            runs.set(runs.get() + 1);
            measure_diff_stat(dir)
        };
        let first = diff_stamp::through(dir, &status, &ScanPass::now(), measure);
        assert!(first.is_some());
        change();
        clock.advance(crate::engine::ref_cache::racy_window() + Duration::from_secs(1));
        let second = diff_stamp::through(dir, &status, &ScanPass::now(), measure);
        (runs.get(), second != measure_diff_stat(dir))
    }

    /// A user-level attributes file (`$XDG_CONFIG_HOME/git/attributes`, which
    /// git reads for every diff) is an input of `git diff HEAD --shortstat`
    /// that the stamp does not carry: `-diff` turns the line counts into a
    /// binary summary.
    #[test]
    fn a_user_attributes_file_edit_is_not_served_a_stale_shortstat() {
        let serial = env_serial();
        let clock = ManualClock::install();
        let (_main, _parent, linked) = repo_with_worktrees(1);
        let dir = linked[0].clone();
        std::fs::write(dir.join("seed.txt"), "seed\nchanged\n").unwrap();
        let home = tempfile::tempdir().unwrap();
        let _env = bind_env(&serial)
            .set("HOME", home.path())
            .set("XDG_CONFIG_HOME", home.path());
        let attributes = home.path().join("git").join("attributes");
        let (runs, stale) = measured_twice(&dir, &clock, || {
            std::fs::create_dir_all(attributes.parent().unwrap()).unwrap();
            std::fs::write(&attributes, "seed.txt -diff\n").unwrap();
        });
        assert_eq!(runs, 2, "the attributes file changed, the stamp did not");
        assert!(!stale, "a stale shortstat was served");
    }

    /// Same, through `core.attributesFile`: the config that names the file is
    /// stamped, the file it names is not.
    #[test]
    fn an_edit_to_the_file_core_attributes_file_names_is_not_served_stale() {
        let _serial = env_serial();
        let clock = ManualClock::install();
        let (_main, _parent, linked) = repo_with_worktrees(1);
        let dir = linked[0].clone();
        std::fs::write(dir.join("seed.txt"), "seed\nchanged\n").unwrap();
        let outside = tempfile::tempdir().unwrap();
        let attributes = outside.path().join("attrs");
        std::fs::write(&attributes, "# nothing yet\n").unwrap();
        git_in(
            &dir,
            &[
                "config",
                "core.attributesFile",
                attributes.to_str().unwrap(),
            ],
        );
        let (runs, stale) = measured_twice(&dir, &clock, || {
            std::fs::write(&attributes, "seed.txt -diff\n").unwrap();
        });
        assert_eq!(runs, 2, "the named file changed, the stamp did not");
        assert!(!stale, "a stale shortstat was served");
    }

    #[test]
    fn fork_worktree_carries_staged_unstaged_and_untracked_leaves_source_and_stash_untouched_and_records_base(
    ) {
        let (dir, src_wt) = super::tests::teardown_fixture(None);
        let repo = dir.path();
        let src = src_wt.path();

        let base_oid = git_text(repo, &["rev-parse", "refs/heads/main"])
            .unwrap()
            .trim()
            .to_string();
        write_base_record(src, "main", &base_oid).unwrap();

        // Pre-existing stash on the stack must stay untouched and unshifted.
        std::fs::write(repo.join("stash-seed.txt"), "keep on stack\n").unwrap();
        git_in(repo, &["add", "stash-seed.txt"]);
        git_in(repo, &["stash", "push", "-m", "preexisting"]);
        let stash_before = git_text(repo, &["stash", "list"]).unwrap();
        assert!(!stash_before.trim().is_empty());

        // Track an extra file in source worktree, commit it so source HEAD advances past main.
        std::fs::write(src.join("extra.txt"), "base extra\n").unwrap();
        git_in(src, &["add", "extra.txt"]);
        git_in(src, &["commit", "-m", "source commit"]);
        let src_head = git_text(src, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Uncommitted changes: staged, unstaged, plus untracked (and one ignored file).
        std::fs::write(src.join(".gitignore"), "*.ignored\n").unwrap();
        git_in(src, &["add", ".gitignore"]);
        std::fs::write(src.join("README.md"), "staged readme edit\n").unwrap();
        git_in(src, &["add", "README.md"]);
        std::fs::write(src.join("extra.txt"), "unstaged extra edit\n").unwrap();
        std::fs::create_dir_all(src.join("nested")).unwrap();
        std::fs::write(src.join("nested/untracked.txt"), "fresh untracked note\n").unwrap();
        std::fs::write(src.join("skip.ignored"), "do not copy ignored\n").unwrap();
        let src_porcelain = git_text(src, &["status", "--porcelain"]).unwrap();

        let fork_dir = tempfile::tempdir().unwrap();
        let fork_target = fork_dir.path().join("fork-lane");
        let mut gated: Vec<Vec<String>> = Vec::new();
        let created = fork_worktree_extended(
            repo.to_str().unwrap(),
            src.to_str().unwrap(),
            fork_target.to_str().unwrap(),
            Some("feature-x-fork"),
            false,
            false,
            DevmapMode::None,
            &mut |args| {
                gated.push(args.iter().map(|s| (*s).to_string()).collect());
                Ok(())
            },
        )
        .expect("clean fork succeeds");
        crate::test_support::trust_repo(Path::new(&created.path));

        assert_eq!(created.branch.as_deref(), Some("feature-x-fork"));
        assert_eq!(created.head_oid.as_deref(), Some(src_head.as_str()));
        assert!(created.carried_uncommitted);
        assert!(
            gated
                .iter()
                .any(|a| a.first().map(String::as_str) == Some("stash")),
            "stash create/apply must pass gate: {gated:?}"
        );

        let fork_path = Path::new(&created.path);
        assert_eq!(
            git_text(fork_path, &["rev-parse", "HEAD"]).unwrap().trim(),
            src_head,
            "fork HEAD must equal source lane HEAD"
        );
        assert_eq!(
            git_text(fork_path, &["status", "--porcelain"]).unwrap(),
            src_porcelain,
            "fork porcelain must match source lane porcelain"
        );
        assert_eq!(
            std::fs::read_to_string(fork_path.join("README.md")).unwrap(),
            "staged readme edit\n"
        );
        assert_eq!(
            std::fs::read_to_string(fork_path.join("extra.txt")).unwrap(),
            "unstaged extra edit\n"
        );
        assert_eq!(
            std::fs::read_to_string(fork_path.join("nested/untracked.txt")).unwrap(),
            "fresh untracked note\n"
        );
        assert!(
            !fork_path.join("skip.ignored").exists(),
            "gitignored files must not be copied as untracked"
        );
        assert_eq!(
            read_base_record(fork_path).unwrap(),
            Some(("main".to_string(), base_oid)),
            "CARD 22 base record inherited so CARD 23 integration into main passes"
        );

        // Source lane working tree and repo stash stack stay completely untouched.
        assert_eq!(
            git_text(src, &["status", "--porcelain"]).unwrap(),
            src_porcelain
        );
        assert_eq!(git_text(repo, &["stash", "list"]).unwrap(), stash_before);
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_fork_keeps_a_file_it_did_not_put_there() {
        let (dir, src_wt) = super::tests::teardown_fixture(Some(
            r#"{"worktree":{"post_create":["echo work > notes.txt; exit 7"]}}"#,
        ));
        let holder = tempfile::tempdir().unwrap();
        let target = holder.path().join("fork");
        let err = fork_worktree_extended(
            dir.path().to_str().unwrap(),
            src_wt.path().to_str().unwrap(),
            target.to_str().unwrap(),
            Some("feature-x-fork"),
            false,
            true,
            DevmapMode::None,
            &mut |_| Ok(()),
        )
        .expect_err("the hook failed");
        assert!(target.join("notes.txt").is_file(), "{}", err.message());
        assert!(err.message().contains("was kept"), "{}", err.message());
        assert!(super::tests::branch_exists(dir.path(), "feature-x-fork"));
    }

    /// Somebody commits in the fork while it is being set up. The branch is
    /// the only thing holding that commit.
    #[cfg(unix)]
    #[test]
    fn a_failed_fork_keeps_a_branch_somebody_has_committed_to() {
        let (dir, src_wt) = super::tests::teardown_fixture(None);
        std::fs::write(src_wt.path().join("README.md"), "carried\n").unwrap();
        let holder = tempfile::tempdir().unwrap();
        let target = holder.path().join("fork");
        let mut committed = false;
        let err = fork_worktree_extended(
            dir.path().to_str().unwrap(),
            src_wt.path().to_str().unwrap(),
            target.to_str().unwrap(),
            Some("feature-x-fork"),
            false,
            false,
            DevmapMode::None,
            &mut |args| {
                if target.exists() && args.contains(&"apply") {
                    std::fs::write(target.join("theirs.txt"), "work\n").unwrap();
                    crate::test_support::git_in(&target, &["add", "theirs.txt"]);
                    crate::test_support::git_in(&target, &["commit", "-q", "-m", "theirs"]);
                    committed = true;
                    return Err(CommandError::plain("apply refused"));
                }
                Ok(())
            },
        )
        .expect_err("the apply was refused");
        assert!(committed, "{}", err.message());
        assert!(
            super::tests::branch_exists(dir.path(), "feature-x-fork"),
            "the commit was deleted with its branch: {}",
            err.message()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_sparse_add_keeps_a_file_it_did_not_put_there() {
        let (dir, _src) = super::tests::teardown_fixture(None);
        std::fs::create_dir_all(dir.path().join("docs")).unwrap();
        std::fs::write(dir.path().join("docs/a.md"), "a\n").unwrap();
        crate::test_support::git_in(dir.path(), &["add", "docs"]);
        crate::test_support::git_in(dir.path(), &["commit", "-q", "-m", "docs"]);
        let holder = tempfile::tempdir().unwrap();
        let target = holder.path().join("sparse");
        let err = add_worktree_configured(
            dir.path().to_str().unwrap(),
            target.to_str().unwrap(),
            Some("sparse-lane"),
            None,
            false,
            false,
            false,
            DevmapMode::None,
            Some(&["docs".to_string()]),
            &mut |args| {
                if args.first() == Some(&"checkout") {
                    std::fs::write(target.join("notes.txt"), "work\n").unwrap();
                    return Err(CommandError::plain("checkout refused"));
                }
                Ok(())
            },
        )
        .expect_err("the checkout was refused");
        assert!(target.join("notes.txt").is_file(), "{}", err.message());
        assert!(err.message().contains("notes.txt"), "{}", err.message());
    }

    #[cfg(unix)]
    #[test]
    fn fork_worktree_stash_conflict_reports_error_and_removes_fork_worktree_and_branch() {
        let (dir, src_wt) = super::tests::teardown_fixture(Some(
            r#"{"worktree":{"post_create":["printf 'hook conflict\\n' > README.md && git add README.md && git commit -m hook"]}}"#,
        ));
        let repo = dir.path();
        let src = src_wt.path();

        std::fs::write(src.join("README.md"), "source conflicting edit\n").unwrap();
        let src_porcelain = git_text(src, &["status", "--porcelain"]).unwrap();

        let fork_dir = tempfile::tempdir().unwrap();
        let fork_target = fork_dir.path().join("fork-conflict");
        let err = fork_worktree_extended(
            repo.to_str().unwrap(),
            src.to_str().unwrap(),
            fork_target.to_str().unwrap(),
            Some("feature-x-conflict"),
            false,
            true,
            DevmapMode::None,
            &mut |_| Ok(()),
        )
        .expect_err("conflicting fork must fail closed");

        let msg = err.message();
        assert!(
            msg.contains("conflicted") || msg.contains("Applying uncommitted changes"),
            "unexpected conflict error: {msg}"
        );
        assert!(
            !fork_target.exists(),
            "conflicted fork worktree directory must be removed per stated rule"
        );
        assert!(
            !super::tests::branch_exists(repo, "feature-x-conflict"),
            "conflicted fork branch must be deleted per stated rule"
        );
        assert_eq!(
            git_text(src, &["status", "--porcelain"]).unwrap(),
            src_porcelain
        );
    }

    #[test]
    fn add_worktree_argv_with_relative_matches_git_version_capability() {
        let with_rel = add_worktree_argv_with_relative(
            "/tmp/wt-1",
            Some("feat-1"),
            Some("main"),
            false,
            false,
            true,
        );
        assert_eq!(
            with_rel,
            vec![
                "git",
                "worktree",
                "add",
                "--relative-paths",
                "-b",
                "feat-1",
                "/tmp/wt-1",
                "main"
            ]
        );

        let without_rel = add_worktree_argv_with_relative(
            "/tmp/wt-1",
            Some("feat-1"),
            Some("main"),
            false,
            true,
            false,
        );
        assert_eq!(
            without_rel,
            vec![
                "git",
                "worktree",
                "add",
                "--no-checkout",
                "-b",
                "feat-1",
                "/tmp/wt-1",
                "main"
            ]
        );
    }

    #[test]
    fn add_worktree_writes_relative_pointer_and_survives_parent_relocation() {
        if !worktree_relative_paths_supported() {
            return;
        }
        let outer = tempfile::tempdir().unwrap();
        let old_parent = outer.path().join("mount-a");
        let new_parent = outer.path().join("mount-b");
        let old_repo = old_parent.join("repo");
        std::fs::create_dir_all(&old_repo).unwrap();
        crate::test_support::git_in(&old_repo, &["init", "-b", "main"]);
        std::fs::write(old_repo.join("README.md"), "hi\n").unwrap();
        crate::test_support::git_in(&old_repo, &["add", "README.md"]);
        crate::test_support::git_in(&old_repo, &["commit", "-m", "init"]);

        let old_wt = old_parent.join("wt-rel");
        add_worktree(
            old_repo.to_str().unwrap(),
            old_wt.to_str().unwrap(),
            Some("feat-rel"),
            None,
            false,
        )
        .unwrap();

        let dotgit = std::fs::read_to_string(old_wt.join(".git")).unwrap();
        let target = dotgit
            .trim()
            .strip_prefix("gitdir: ")
            .expect("gitdir pointer");
        assert!(
            !Path::new(target).is_absolute(),
            "expected relative gitdir pointer on Git >= 2.48, got {target:?}"
        );

        // Shared .git/config must never be mutated with worktree.useRelativePaths.
        let cfg = std::fs::read_to_string(old_repo.join(".git/config")).unwrap();
        assert!(
            !cfg.contains("useRelativePaths"),
            "shared .git/config must not be mutated:\n{cfg}"
        );

        // Relocate parent directory, trust the relocated primary repo, and verify
        // admission + git status pass immediately for the relative-pointer worktree.
        std::fs::rename(&old_parent, &new_parent).unwrap();
        let new_repo = new_parent.join("repo");
        let new_wt = new_parent.join("wt-rel");
        let preview = crate::repository_trust::inspect(new_repo.to_str().unwrap()).unwrap();
        crate::repository_trust::grant(new_repo.to_str().unwrap(), &preview.identity, false)
            .unwrap();
        let pair = admit_worktree_pair(new_repo.to_str().unwrap(), new_wt.to_str().unwrap())
            .expect("relocated relative worktree must pass admission");
        assert_eq!(pair.worktree, new_wt.canonicalize().unwrap());
        assert!(git_text(&new_wt, &["status", "--short"]).is_ok());
    }

    #[test]
    fn a_relocated_legacy_worktree_is_refused_and_left_as_it_was() {
        let outer = tempfile::tempdir().unwrap();
        let old_parent = outer.path().join("legacy-a");
        let new_parent = outer.path().join("legacy-b");
        let old_repo = old_parent.join("repo");
        let old_wt = old_parent.join("wt-legacy");
        std::fs::create_dir_all(&old_repo).unwrap();
        crate::test_support::git_in(&old_repo, &["init", "-b", "main"]);
        std::fs::write(old_repo.join("README.md"), "hi\n").unwrap();
        crate::test_support::git_in(&old_repo, &["add", "README.md"]);
        crate::test_support::git_in(&old_repo, &["commit", "-m", "init"]);

        // Simulate a legacy pre-2.48 linked worktree with an absolute gitdir pointer.
        if worktree_relative_paths_supported() {
            crate::test_support::git_in(
                &old_repo,
                &[
                    "worktree",
                    "add",
                    "--no-relative-paths",
                    "-b",
                    "feat-legacy",
                    old_wt.to_str().unwrap(),
                ],
            );
        } else {
            crate::test_support::git_in(
                &old_repo,
                &[
                    "worktree",
                    "add",
                    "-b",
                    "feat-legacy",
                    old_wt.to_str().unwrap(),
                ],
            );
        }

        let stale_dotgit = std::fs::read_to_string(old_wt.join(".git")).unwrap();
        // Read as a path: Git writes `C:/...` on Windows, whatever it was given.
        let pointer = Path::new(stale_dotgit.trim().trim_start_matches("gitdir: "));
        assert!(
            pointer.is_absolute() && pointer.ends_with("legacy-a/repo/.git/worktrees/wt-legacy"),
            "expected absolute stale pointer, got {stale_dotgit:?}"
        );

        std::fs::rename(&old_parent, &new_parent).unwrap();
        let new_repo = new_parent.join("repo");
        let new_wt = new_parent.join("wt-legacy");
        let preview = crate::repository_trust::inspect(new_repo.to_str().unwrap()).unwrap();
        crate::repository_trust::grant(new_repo.to_str().unwrap(), &preview.identity, false)
            .unwrap();

        // 1. Forged outside worktree copying the stale pointer MUST be rejected.
        let forged = outer.path().join("forged-outside");
        std::fs::create_dir_all(&forged).unwrap();
        std::fs::write(forged.join(".git"), &stale_dotgit).unwrap();
        assert!(
            admit_worktree_pair(new_repo.to_str().unwrap(), forged.to_str().unwrap()).is_err(),
            "forged outside worktree must be rejected"
        );

        // 2. Symlinked .git MUST be rejected.
        #[cfg(unix)]
        {
            let sym_wt = new_parent.join("symlink-wt");
            std::fs::create_dir_all(&sym_wt).unwrap();
            std::os::unix::fs::symlink(new_wt.join(".git"), sym_wt.join(".git")).unwrap();
            assert!(
                admit_worktree_pair(new_repo.to_str().unwrap(), sym_wt.to_str().unwrap()).is_err(),
                "symlinked .git worktree must be rejected"
            );
        }

        // 3. The genuine one is refused too: from here it looks the same as a forged one.
        // A person repairs it, and then the two name each other.
        let refused = admit_worktree_pair(new_repo.to_str().unwrap(), new_wt.to_str().unwrap())
            .expect_err("nothing is repaired for a directory that asks");
        assert!(refused.message().contains("worktree"), "{refused:?}");
        assert_eq!(
            std::fs::read_to_string(new_wt.join(".git")).unwrap(),
            stale_dotgit
        );
        crate::test_support::git_in(&new_repo, &["worktree", "repair", new_wt.to_str().unwrap()]);
        let pair = admit_worktree_pair(new_repo.to_str().unwrap(), new_wt.to_str().unwrap())
            .expect("a repaired worktree is admitted");
        assert_eq!(pair.worktree, new_wt.canonicalize().unwrap());
        assert!(git_text(&new_wt, &["status", "--short"]).is_ok());
    }

    #[test]
    fn add_worktree_uses_relative_gitdir_on_git_248_plus() {
        if !worktree_relative_paths_supported() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::git_in(&repo, &["commit", "--allow-empty", "-q", "-m", "init"]);

        let wt = tmp.path().join("wt-rel");
        add_worktree(
            repo.to_str().unwrap(),
            wt.to_str().unwrap(),
            Some("feat/rel"),
            None,
            false,
        )
        .unwrap();

        let dotgit = std::fs::read_to_string(wt.join(".git")).unwrap();
        let target = dotgit
            .trim()
            .strip_prefix("gitdir: ")
            .expect("expected gitdir pointer");
        assert!(
            !Path::new(target).is_absolute(),
            "expected relative gitdir pointer on git >= 2.48, got {target:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn seventy_two_worktree_sweep_has_zero_evictions_in_gix_pool_and_diff_stamp() {
        // Both caches and their counters are process-wide: repositories opened by
        // tests beside this one would fill the pool and be counted here.
        const CHILD: &str = "GITPULSE_TEST_WORKTREE_SWEEP_CHILD";
        if std::env::var_os(CHILD).is_none() {
            use crate::procguard::LockedSpawn;
            use std::process::Stdio;
            let (mut command, _harness) = crate::test_support::isolated_libtest_command("engine::worktree::scan_once_adversarial_tests::seventy_two_worktree_sweep_has_zero_evictions_in_gix_pool_and_diff_stamp");
            command
                .env(CHILD, "1")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let child = {
                // The child keeps the environment it starts with, so no other
                // test's override may be in place at that moment.
                let _env = crate::test_support::env::env_serial();
                command
                    .spawn_locked()
                    .expect("start the test's own process")
            };
            let run = child.wait_with_output().expect("wait for the test");
            let stdout = String::from_utf8_lossy(&run.stdout);
            // `--exact` with a name that matches nothing also exits 0.
            assert!(
                run.status.success() && stdout.contains("1 passed"),
                "{stdout}\n{}",
                String::from_utf8_lossy(&run.stderr)
            );
            return;
        }

        let clock = ManualClock::install();
        // The counters below are about this sweep only: the other tests of the
        // process fill the shared pool and table while this one sets up.
        let _own_pool = crate::engine::gix_pool::own_pool_for_test();
        let _own_table = diff_stamp::own_table_for_test();
        crate::engine::gix_pool::reset_for_tests();
        diff_stamp::reset_for_tests();

        let root = tempfile::tempdir().expect("tempdir");
        let mut worktrees: Vec<PathBuf> = Vec::with_capacity(72);

        // 24 repositories x 3 worktrees (1 main + 2 linked) = 72 worktrees.
        for r in 0..24usize {
            let main_dir = root.path().join(format!("repo-{r:02}"));
            std::fs::create_dir_all(&main_dir).unwrap();
            git_in(&main_dir, &["init", "-q", "-b", "main"]);
            git_in(&main_dir, &["config", "commit.gpgsign", "false"]);
            git_in(&main_dir, &["config", "user.name", "Test"]);
            git_in(&main_dir, &["config", "user.email", "test@example.com"]);
            std::fs::write(main_dir.join("f.txt"), "seed\n").unwrap();
            git_in(&main_dir, &["add", "-A"]);
            git_in(&main_dir, &["commit", "-q", "-m", "init"]);
            let main_str = main_dir.to_str().unwrap();
            let preview = crate::repository_trust::inspect(main_str).expect("inspect");
            crate::repository_trust::grant(main_str, &preview.identity, false).expect("trust");
            std::fs::write(main_dir.join("f.txt"), format!("seed\nmain-{r}\n")).unwrap();
            worktrees.push(main_dir.clone());

            for w in 0..2usize {
                let wt_dir = root.path().join(format!("repo-{r:02}-wt-{w}"));
                let branch = format!("wt-{r}-{w}");
                git_in(
                    &main_dir,
                    &[
                        "worktree",
                        "add",
                        "-q",
                        "-b",
                        &branch,
                        wt_dir.to_str().unwrap(),
                    ],
                );
                std::fs::write(wt_dir.join("f.txt"), format!("seed\nwt-{r}-{w}\n")).unwrap();
                worktrees.push(wt_dir);
            }
        }
        assert_eq!(worktrees.len(), 72);
        clock.advance(crate::engine::ref_cache::racy_window() + Duration::from_secs(1));

        let status: Arc<str> = Arc::from(" M f.txt\0");
        let pass = ScanPass::now();

        // Both caches stamp the user's git config files, which are found through
        // the environment, so no other test may move `HOME` between the sweeps.
        let _env = env_serial();

        // Sweep 1: warm both caches.
        for wt in &worktrees {
            let repo = crate::engine::gix_pool::open_repo(wt, "test sweep 1").expect("open");
            assert!(repo.is_some());
            let stat = diff_stamp::through(wt, &status, &pass, || measure_diff_stat(wt));
            assert_eq!(
                stat,
                Some(WorktreeDiffStat {
                    files_changed: 1,
                    insertions: 1,
                    deletions: 0,
                })
            );
        }

        let pool_after_1 = crate::engine::gix_pool::pool_stats();
        let stamp_after_1 = diff_stamp::stats();
        assert_eq!(pool_after_1.evictions, 0, "gix_pool evicted during sweep 1");
        assert_eq!(
            stamp_after_1.evictions, 0,
            "diff_stamp evicted during sweep 1"
        );

        // Sweep 2: every single worktree must hit both caches with 0 evictions.
        let mut measure_calls = 0usize;
        for wt in &worktrees {
            let repo = crate::engine::gix_pool::open_repo(wt, "test sweep 2").expect("open");
            assert!(repo.is_some());
            let stat = diff_stamp::through(wt, &status, &pass, || {
                measure_calls += 1;
                measure_diff_stat(wt)
            });
            assert!(stat.is_some());
        }

        let pool_after_2 = crate::engine::gix_pool::pool_stats();
        let stamp_after_2 = diff_stamp::stats();
        assert_eq!(pool_after_2.evictions, 0, "gix_pool evicted during sweep 2");
        assert_eq!(
            stamp_after_2.evictions, 0,
            "diff_stamp evicted during sweep 2"
        );
        assert_eq!(measure_calls, 0, "diff_stamp missed on unchanged sweep 2");
        assert!(
            pool_after_2.hits >= 72,
            "expected >= 72 gix_pool hits, got {}",
            pool_after_2.hits
        );
        assert!(
            stamp_after_2.hits >= 72,
            "expected >= 72 diff_stamp hits, got {}",
            stamp_after_2.hits
        );
    }

    #[cfg(unix)]
    #[test]
    fn trust_revocation_evicts_gix_pool_and_diff_stamp_across_sibling_worktrees() {
        let clock = ManualClock::install();
        let root = tempfile::tempdir().expect("tempdir");
        let main_dir = root.path().join("main");
        let linked_dir = root.path().join("linked");
        std::fs::create_dir_all(&main_dir).unwrap();
        git_in(&main_dir, &["init", "-q", "-b", "main"]);
        git_in(&main_dir, &["config", "commit.gpgsign", "false"]);
        git_in(&main_dir, &["config", "user.name", "Test"]);
        git_in(&main_dir, &["config", "user.email", "test@example.com"]);
        std::fs::write(main_dir.join("f.txt"), "seed\n").unwrap();
        git_in(&main_dir, &["add", "-A"]);
        git_in(&main_dir, &["commit", "-q", "-m", "init"]);
        git_in(
            &main_dir,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "side",
                linked_dir.to_str().unwrap(),
            ],
        );
        let main_str = main_dir.to_str().unwrap();
        let preview = crate::repository_trust::inspect(main_str).expect("inspect");
        crate::repository_trust::grant(main_str, &preview.identity, false).expect("trust");

        std::fs::write(main_dir.join("f.txt"), "seed\nmain\n").unwrap();
        std::fs::write(linked_dir.join("f.txt"), "seed\nlinked\n").unwrap();
        clock.advance(crate::engine::ref_cache::racy_window() + Duration::from_secs(1));

        let status: Arc<str> = Arc::from(" M f.txt\0");
        let pass = ScanPass::now();
        assert!(
            diff_stamp::through(&main_dir, &status, &pass, || measure_diff_stat(&main_dir))
                .is_some()
        );
        assert!(
            diff_stamp::through(&linked_dir, &status, &pass, || measure_diff_stat(
                &linked_dir
            ))
            .is_some()
        );
        assert!(crate::engine::gix_pool::contains_worktree(&main_dir));
        assert!(crate::engine::gix_pool::contains_worktree(&linked_dir));
        assert!(diff_stamp::contains_worktree(&main_dir));
        assert!(diff_stamp::contains_worktree(&linked_dir));

        crate::repository_trust::revoke(main_dir.to_str().unwrap()).expect("revoke");

        assert!(
            !crate::engine::gix_pool::contains_worktree(&main_dir),
            "main worktree must be evicted from gix_pool"
        );
        assert!(
            !crate::engine::gix_pool::contains_worktree(&linked_dir),
            "linked sibling worktree must be evicted from gix_pool"
        );
        assert!(
            !diff_stamp::contains_worktree(&main_dir),
            "main worktree must be evicted from diff_stamp"
        );
        assert!(
            !diff_stamp::contains_worktree(&linked_dir),
            "linked sibling worktree must be evicted from diff_stamp"
        );
    }

    #[test]
    fn move_and_repair_worktree_argv_parity() {
        let move_cmd = move_worktree_argv("/tmp/wt-src", "/tmp/wt-dst");
        assert!(move_cmd.vouched());
        assert_eq!(
            &*move_cmd.line(),
            &["git", "worktree", "move", "/tmp/wt-src", "/tmp/wt-dst"]
        );

        let repair_empty = repair_worktree_argv(&[]);
        assert!(repair_empty.vouched());
        assert_eq!(&*repair_empty.line(), &["git", "worktree", "repair"]);

        let repair_paths = vec!["/tmp/wt-a".to_string(), "/tmp/wt-b".to_string()];
        let repair_cmd = repair_worktree_argv(&repair_paths);
        assert!(repair_cmd.vouched());
        assert_eq!(
            &*repair_cmd.line(),
            &["git", "worktree", "repair", "/tmp/wt-a", "/tmp/wt-b"]
        );
    }
}
