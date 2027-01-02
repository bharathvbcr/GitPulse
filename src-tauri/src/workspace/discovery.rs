// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Finds Git repositories on this computer for the welcome screen, when the
//! person asks for it.
//!
//! The walk reads folder listings and the `.git` marker, and nothing else: it
//! starts no program (no `git`, no hook, no configured filter), follows no link
//! below a scanned folder, and grants no trust. Opening a repository it found
//! goes through the usual trust prompt. It is bounded in depth, results,
//! entries read and time, and says which bound stopped it. On macOS it never
//! lists the folders the system asks the person about before an app reads them.

use crate::engine::process::canonicalize_plain;
use serde::Serialize;
use std::collections::VecDeque;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Folders below a scanned folder that are looked into (the folder itself is 0).
const MAX_DEPTH: usize = 3;
const MAX_REPOSITORIES: usize = 200;
const MAX_ENTRIES: usize = 10_000;
pub(crate) const SCAN_TIMEOUT: Duration = Duration::from_secs(15);

/// The folders in the home folder that "common code folders" means.
const COMMON_FOLDERS: [&str; 7] = [
    "code",
    "dev",
    "Developer",
    "projects",
    "src",
    "workspace",
    "repos",
];

/// Folders in the home folder that macOS guards with a permission question, or
/// that hold other apps' data.
const PROTECTED_HOME_FOLDERS: [&str; 8] = [
    "Desktop",
    "Documents",
    "Downloads",
    "Library",
    "Movies",
    "Music",
    "Pictures",
    ".Trash",
];

#[derive(Debug, Clone, Serialize)]
pub struct FoundRepository {
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct LocalRepositoryScan {
    /// The folders that were looked through.
    pub roots: Vec<String>,
    pub repositories: Vec<FoundRepository>,
    /// How far below each root the walk looks.
    pub max_depth: usize,
    /// The result limit stopped the walk with folders left to read.
    pub repository_limit_reached: bool,
    /// The entry limit stopped the walk with folders left to read.
    pub entry_limit_reached: bool,
    pub timed_out: bool,
    /// Folders that could not be listed.
    pub unreadable: usize,
    /// Protected folders that were left out.
    pub skipped_protected: usize,
    /// Common code folders that are links, which are not followed.
    pub skipped_links: Vec<String>,
}

#[derive(Debug, Clone, Copy)]
struct Limits {
    depth: usize,
    repositories: usize,
    entries: usize,
    deadline: Instant,
}

impl Limits {
    fn standard() -> Self {
        Self {
            depth: MAX_DEPTH,
            repositories: MAX_REPOSITORIES,
            entries: MAX_ENTRIES,
            deadline: Instant::now() + SCAN_TIMEOUT,
        }
    }
}

/// What the walk must not enter. Empty off macOS, which asks no such question.
#[derive(Debug, Default)]
struct Fence {
    /// Never entered, whichever folder the scan started from.
    protected: Vec<Vec<String>>,
    /// Entered only when the scan started inside them (external and network
    /// drives, which have a permission question of their own).
    mounts: Vec<Vec<String>>,
}

impl Fence {
    fn new(homes: &[&Path], macos: bool) -> Self {
        if !macos {
            return Self::default();
        }
        Self {
            protected: homes
                .iter()
                .flat_map(|home| PROTECTED_HOME_FOLDERS.map(|name| folded(&home.join(name))))
                .collect(),
            mounts: ["/Volumes", "/Network"]
                .map(|mount| folded(Path::new(mount)))
                .to_vec(),
        }
    }

    fn excludes(&self, path: &Path, root: &Path) -> bool {
        let path = folded(path);
        let root = folded(root);
        self.protected.iter().any(|dir| path.starts_with(dir))
            || self
                .mounts
                .iter()
                .any(|dir| path.starts_with(dir) && !root.starts_with(dir))
    }
}

/// A path's parts as macOS compares them: without case, and with the data
/// volume's second name (`/System/Volumes/Data/…`) removed.
fn folded(path: &Path) -> Vec<String> {
    let mut parts: Vec<String> = path
        .components()
        .map(|part| part.as_os_str().to_string_lossy().to_lowercase())
        .collect();
    if parts.len() > 4 && parts[1..4] == ["system", "volumes", "data"] {
        parts.drain(1..4);
    }
    parts
}

fn home_folder() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|home| !home.as_os_str().is_empty())
}

/// Looks through one folder the person chose.
pub(crate) fn scan_folder(folder: &Path) -> Result<LocalRepositoryScan, String> {
    scan_chosen(folder, home_folder().as_deref(), cfg!(target_os = "macos"))
}

/// Looks through the usual places code is kept in the home folder. The home
/// folder itself is never listed.
pub(crate) fn scan_common_folders() -> Result<LocalRepositoryScan, String> {
    let home = home_folder().ok_or("The home folder could not be found.")?;
    Ok(scan_common(
        &home,
        cfg!(target_os = "macos"),
        Limits::standard(),
    ))
}

fn scan_chosen(
    folder: &Path,
    home: Option<&Path>,
    macos: bool,
) -> Result<LocalRepositoryScan, String> {
    // The plain spelling: these paths are shown, and handed back to be opened.
    let root = canonicalize_plain(folder)
        .map_err(|error| format!("Cannot open '{}': {error}", folder.display()))?;
    if !root.is_dir() {
        return Err(format!("'{}' is not a folder.", root.display()));
    }
    let canonical_home = home.map(|home| canonicalize_plain(home).unwrap_or_else(|_| home.into()));
    let homes: Vec<&Path> = home.into_iter().chain(canonical_home.as_deref()).collect();
    Ok(walk(
        vec![root],
        &Fence::new(&homes, macos),
        Limits::standard(),
        LocalRepositoryScan::default(),
    ))
}

fn scan_common(home: &Path, macos: bool, limits: Limits) -> LocalRepositoryScan {
    let canonical_home = canonicalize_plain(home).unwrap_or_else(|_| home.into());
    let fence = Fence::new(&[home, &canonical_home], macos);
    let mut scan = LocalRepositoryScan::default();
    let mut roots: Vec<PathBuf> = Vec::new();
    for name in COMMON_FOLDERS {
        let candidate = canonical_home.join(name);
        let Ok(metadata) = fs::symlink_metadata(&candidate) else {
            continue;
        };
        if metadata.file_type().is_symlink() {
            scan.skipped_links.push(candidate.display().to_string());
        } else if metadata.is_dir() {
            // A case-insensitive disk answers to a name in any case; keep the
            // folder's own spelling once.
            let Ok(canonical) = canonicalize_plain(&candidate) else {
                continue;
            };
            if !roots.contains(&canonical) {
                roots.push(canonical);
            }
        }
    }
    walk(roots, &fence, limits, scan)
}

/// Breadth first, so that when a bound stops the walk the repositories nearest
/// the scanned folders are the ones already found.
fn walk(
    roots: Vec<PathBuf>,
    fence: &Fence,
    limits: Limits,
    mut scan: LocalRepositoryScan,
) -> LocalRepositoryScan {
    scan.max_depth = limits.depth;
    let mut queue: VecDeque<(PathBuf, PathBuf, usize)> = VecDeque::new();
    for root in roots {
        if fence.excludes(&root, &root) {
            scan.skipped_protected += 1;
            continue;
        }
        scan.roots.push(root.display().to_string());
        queue.push_back((root.clone(), root, 0));
    }
    let mut entries_read = 0;
    while let Some((dir, root, depth)) = queue.pop_front() {
        if Instant::now() >= limits.deadline {
            scan.timed_out = true;
            break;
        }
        if holds_git_marker(&dir) {
            if scan.repositories.len() >= limits.repositories {
                scan.repository_limit_reached = true;
                break;
            }
            // A path that is not text cannot be handed back to be opened.
            let Some(path) = dir.to_str() else {
                scan.unreadable += 1;
                continue;
            };
            let name = dir
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(path);
            scan.repositories.push(FoundRepository {
                name: name.to_owned(),
                path: path.to_owned(),
            });
            // A repository's own folders are its source, not more places to look.
            continue;
        }
        if depth >= limits.depth {
            continue;
        }
        let Ok(listing) = fs::read_dir(&dir) else {
            scan.unreadable += 1;
            continue;
        };
        let mut children = Vec::new();
        for entry in listing {
            // Stops further listing; a folder already queued is still checked
            // for a repository, which reads no listing entry.
            if entries_read >= limits.entries {
                scan.entry_limit_reached = true;
                break;
            }
            if Instant::now() >= limits.deadline {
                scan.timed_out = true;
                break;
            }
            entries_read += 1;
            let Ok(entry) = entry else {
                continue;
            };
            // The entry's own type: a link is never a folder here.
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') || name == "node_modules" || name == "target" {
                continue;
            }
            let child = entry.path();
            if fence.excludes(&child, &root) {
                scan.skipped_protected += 1;
                continue;
            }
            children.push(child);
        }
        children.sort();
        queue.extend(
            children
                .into_iter()
                .map(|child| (child, root.clone(), depth + 1)),
        );
        if scan.timed_out {
            break;
        }
    }
    scan.repositories.sort_by(|a, b| a.path.cmp(&b.path));
    scan
}

/// Whether `dir` is a working tree: a `.git` folder or link, or the `.git` file
/// a linked worktree and a submodule have. The link is not followed.
fn holds_git_marker(dir: &Path) -> bool {
    let marker = dir.join(".git");
    let Ok(metadata) = fs::symlink_metadata(&marker) else {
        return false;
    };
    if metadata.is_dir() || metadata.file_type().is_symlink() {
        return true;
    }
    if !metadata.is_file() {
        return false;
    }
    let mut start = [0; 7];
    fs::File::open(&marker)
        .and_then(|mut file| file.read_exact(&mut start))
        .is_ok()
        && &start == b"gitdir:"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repository(at: &Path) {
        fs::create_dir_all(at.join(".git")).expect("repository fixture");
    }

    fn names(scan: &LocalRepositoryScan) -> Vec<&str> {
        scan.repositories
            .iter()
            .map(|found| found.name.as_str())
            .collect()
    }

    fn chosen(root: &Path) -> LocalRepositoryScan {
        scan_chosen(root, None, false).expect("scan")
    }

    #[test]
    fn finds_repositories_and_worktrees_and_passes_over_the_rest() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        repository(&root.join("app"));
        repository(&root.join("app/inner"));
        repository(&root.join(".hidden/secret"));
        repository(&root.join("node_modules/dep"));
        repository(&root.join("target/built"));
        fs::create_dir_all(root.join("lane")).expect("dir");
        fs::write(
            root.join("lane/.git"),
            "gitdir: ../app/.git/worktrees/lane\n",
        )
        .expect("file");
        fs::create_dir_all(root.join("note")).expect("dir");
        fs::write(root.join("note/.git"), "not a pointer\n").expect("file");

        let scan = chosen(root);

        assert_eq!(names(&scan), ["app", "lane"]);
        // Windows resolves to `\\?\C:\…`, which git refuses as an argument.
        for path in scan
            .roots
            .iter()
            .chain(scan.repositories.iter().map(|found| &found.path))
        {
            assert!(!path.starts_with(r"\\?\"), "verbatim path: {path}");
        }
        assert_eq!(scan.max_depth, MAX_DEPTH);
        assert!(!scan.timed_out && !scan.entry_limit_reached);
    }

    #[test]
    fn looks_no_deeper_than_the_depth_limit() {
        let tmp = tempfile::tempdir().expect("tempdir");
        repository(&tmp.path().join("a/b/within"));
        repository(&tmp.path().join("a/b/c/beyond"));

        assert_eq!(names(&chosen(tmp.path())), ["within"]);
    }

    #[cfg(unix)]
    #[test]
    fn follows_no_link_below_a_scanned_folder() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let outside = tempfile::tempdir().expect("outside");
        repository(&outside.path().join("elsewhere"));
        std::os::unix::fs::symlink(outside.path(), tmp.path().join("linked")).expect("link");

        assert!(chosen(tmp.path()).repositories.is_empty());
    }

    #[test]
    fn says_which_bound_stopped_it() {
        let tmp = tempfile::tempdir().expect("tempdir");
        for name in ["one", "two", "three"] {
            repository(&tmp.path().join(name));
        }
        let walk_with = |limits| {
            walk(
                vec![tmp.path().to_path_buf()],
                &Fence::default(),
                limits,
                LocalRepositoryScan::default(),
            )
        };

        let capped = walk_with(Limits {
            repositories: 2,
            ..Limits::standard()
        });
        assert_eq!(capped.repositories.len(), 2);
        assert!(capped.repository_limit_reached);

        let short = walk_with(Limits {
            entries: 1,
            ..Limits::standard()
        });
        assert!(short.entry_limit_reached);
        assert!(short.repositories.len() <= 1);

        let late = walk_with(Limits {
            deadline: Instant::now(),
            ..Limits::standard()
        });
        assert!(late.timed_out);
        assert!(late.repositories.is_empty());
    }

    #[test]
    fn never_enters_a_protected_folder_even_from_the_home_folder() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path();
        repository(&home.join("code/kept"));
        for name in PROTECTED_HOME_FOLDERS {
            repository(&home.join(name).join("private"));
        }

        let from_home = scan_chosen(home, Some(home), true).expect("scan");
        assert_eq!(names(&from_home), ["kept"]);
        // `.Trash` is passed over as a hidden folder before the fence sees it.
        assert_eq!(
            from_home.skipped_protected,
            PROTECTED_HOME_FOLDERS.len() - 1
        );

        let chosen_inside = scan_chosen(&home.join("Documents"), Some(home), true).expect("scan");
        assert!(chosen_inside.repositories.is_empty());
        assert!(chosen_inside.roots.is_empty());
        assert_eq!(chosen_inside.skipped_protected, 1);

        // Elsewhere than macOS these are ordinary folders.
        let elsewhere = scan_chosen(&home.join("Documents"), Some(home), false).expect("scan");
        assert_eq!(names(&elsewhere), ["private"]);
    }

    #[test]
    fn the_fence_ignores_case_and_the_data_volume_name_and_guards_mounts_from_above() {
        let fence = Fence::new(&[Path::new("/Users/me")], true);
        let root = Path::new("/Users/me");
        assert!(fence.excludes(Path::new("/users/ME/documents/x"), root));
        assert!(fence.excludes(
            Path::new("/System/Volumes/Data/Users/me/Desktop"),
            Path::new("/")
        ));
        assert!(fence.excludes(Path::new("/Volumes/Disk"), Path::new("/")));
        assert!(!fence.excludes(Path::new("/Volumes/Disk/code"), Path::new("/Volumes/Disk")));
        assert!(!fence.excludes(Path::new("/Users/me/code"), root));
    }

    #[test]
    fn common_folders_are_the_only_ones_read_in_the_home_folder() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path();
        repository(&home.join("code/one"));
        repository(&home.join("src/two"));
        repository(&home.join("unlisted/three"));

        let scan = scan_common(home, true, Limits::standard());

        assert_eq!(names(&scan), ["one", "two"]);
        assert_eq!(scan.roots.len(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn a_common_folder_that_is_a_link_is_named_and_not_followed() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path();
        repository(&home.join("Documents/code/private"));
        std::os::unix::fs::symlink(home.join("Documents/code"), home.join("code")).expect("link");

        let scan = scan_common(home, true, Limits::standard());

        assert!(scan.repositories.is_empty());
        assert_eq!(scan.skipped_links.len(), 1);
    }
}
