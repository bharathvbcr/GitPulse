// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What an OS sandbox has to hold still so that a contained session cannot choose the
//! hooks and settings the next git command outside it reads.
//!
//! Protecting a file is not enough. A name that does not exist yet can be created, a folder
//! above it can be moved aside and another put in its place, and a link on the way can be
//! pointed elsewhere. [`plan`] answers all three for the sandboxes that build on it.

use crate::ipc_error::CommandError;
use crate::isolation::os_sandbox::canonicalize_for_sandbox;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// What to do about protected paths under the folders a session may write.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct GitGuard {
    /// Folders above a protected path and below a writable one, outermost first. Each must stay
    /// where it is, and so must that writable folder: bwrap holds it by its own mount, and the
    /// macOS profile names it.
    pub pins: Vec<PathBuf>,
    /// Protected paths that exist, outermost first.
    pub read_only: Vec<PathBuf>,
    /// Links a protected path goes through, by their own names.
    pub links: Vec<PathBuf>,
    /// Protected paths that do not exist, with what may stand in for them.
    pub absent: Vec<(PathBuf, StandIn)>,
}

/// What can be put at a protected name that is absent, so that it can be made read-only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StandIn {
    /// A file with this content.
    File(&'static str),
    Folder,
    /// Nothing: the caller has to refuse.
    None,
}

/// The stand-in for an absent `path`, or `None` when it may stay absent.
///
/// `commondir` holding `.` says the Git directory shares its own files, which is what its
/// absence says, as long as [`check_layout`] agrees. An empty one is an error to git.
fn stand_in(path: &Path, is_folder: bool, is_git_path: bool) -> Option<StandIn> {
    if is_folder {
        // The records store and its companions are files. An empty one is a database with
        // nothing in it; a folder would keep Waylode from ever making the store there.
        let is_store = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(crate::repo_records_store::REPO_RECORDS_DB_FILE));
        return Some(if is_store {
            StandIn::File("")
        } else {
            StandIn::Folder
        });
    }
    if !is_git_path {
        return Some(StandIn::None);
    }
    let git_dir = path.parent()?;
    if !has_head(git_dir) {
        // Not a Git directory yet. Where there is a folder, a session could make it one.
        return git_dir.is_dir().then_some(StandIn::None);
    }
    // A linked worktree's own directory: git reads hooks and config from the shared one, and
    // without a `commondir` the worktree is already broken.
    let linked = shared_dir_of_worktree(git_dir).is_some();
    match path.file_name()?.to_str()? {
        "commondir" if linked => Some(StandIn::None),
        "commondir" => Some(StandIn::File(".\n")),
        "config.worktree" => Some(StandIn::File("")),
        _ if linked => None,
        "hooks" | "modules" | "worktrees" => Some(StandIn::Folder),
        _ => Some(StandIn::None),
    }
}

/// Whether git takes `git_dir` for a Git directory. A `HEAD` that is a link counts even when
/// what it names does not exist: that is how git once wrote a branch with no commit.
fn has_head(git_dir: &Path) -> bool {
    std::fs::symlink_metadata(git_dir.join("HEAD")).is_ok_and(|meta| !meta.is_dir())
}

/// The shared Git directory of a linked worktree's own one, `<shared>/worktrees/<name>`. Told
/// by where it is, not by the `gitdir` file in it, which a session could have written.
fn shared_dir_of_worktree(git_dir: &Path) -> Option<PathBuf> {
    let holder = git_dir.parent()?;
    let shared = holder.parent()?;
    (holder.file_name()? == "worktrees" && has_head(shared)).then(|| shared.to_path_buf())
}

/// Refuses a repository that is bare or keeps its files somewhere else.
///
/// While there is a `commondir`, git ignores `core.bare` and `core.worktree` wherever they
/// are set: files kept elsewhere look deleted, and a bare repository stops being one. Git is
/// asked, because an include or a file outside the repository can set them.
fn check_layout(git_dir: &Path) -> Result<(), String> {
    let checkout = git_dir
        .parent()
        .filter(|_| git_dir.file_name().is_some_and(|name| name == ".git"))
        .ok_or_else(|| {
            format!(
                "{} is not the .git folder of a checkout, and git would ignore its core.worktree",
                git_dir.display()
            )
        })?;
    let set = crate::engine::git_reader::config_entries_with_origin(checkout).map_err(|error| {
        format!(
            "git could not say whether core.bare or core.worktree is set in {}: {}",
            checkout.display(),
            CommandError::into_message(error)
        )
    })?;
    // A bare `core.bare` line means true and reads as an empty value here.
    let ordinary = |key: &str, value: &str| {
        key == "core.bare"
            && ["false", "no", "off", "0"]
                .iter()
                .any(|off| value.eq_ignore_ascii_case(off))
    };
    match set
        .iter()
        .filter(|(entry, _)| matches!(entry.key.as_str(), "core.bare" | "core.worktree"))
        .find(|(entry, _)| !ordinary(&entry.key, &entry.value))
    {
        None => Ok(()),
        Some((entry, origin)) => Err(format!(
            "{} is set to \"{}\" in {}",
            entry.key, entry.value, origin
        )),
    }
}

/// Checks every `commondir` that is already there. Waylode's own says `.`, and the one git
/// writes for a linked worktree leads back to the shared directory. Any other sends git to a
/// folder of someone's choosing for its hooks and settings, so no session starts beside it.
/// `git_paths` are the ones Waylode derived from the repository.
pub(crate) fn check_commondirs(git_paths: &[PathBuf]) -> Result<(), String> {
    for path in git_paths {
        let Some(git_dir) = path
            .parent()
            .filter(|dir| path.ends_with("commondir") && has_head(dir))
        else {
            continue;
        };
        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(format!(
                    "Fail-closed: cannot check {}: {error}",
                    path.display()
                ))
            }
        };
        let text = (meta.is_file() && meta.len() <= 4096)
            .then(|| std::fs::read_to_string(path).ok())
            .flatten();
        let text = text
            .as_deref()
            .map(|text| text.strip_suffix('\n').unwrap_or(text));
        let real = |path: &Path| path.canonicalize().ok();
        let expected = match (text, shared_dir_of_worktree(git_dir)) {
            (Some(text), Some(shared)) => {
                !text.is_empty()
                    && real(&git_dir.join(text)).is_some()
                    && real(&git_dir.join(text)) == real(&shared)
            }
            (Some(text), None) => text == ".",
            (None, _) => false,
        };
        if !expected {
            return Err(format!(
                "Fail-closed: {} sends git to another folder for its hooks and settings, and neither git nor Waylode writes that there. Someone may have planted it. Look at it, and delete it if you did not make it, before running git here.",
                path.display()
            ));
        }
        if text == Some(".") {
            check_layout(git_dir).map_err(|reason| {
                format!(
                    "Fail-closed: {reason}, and git ignores that while {} exists. Waylode added that file for a contained session. Delete it when no contained session is running; until then git reads this repository the wrong way.",
                    path.display()
                )
            })?;
        }
    }
    Ok(())
}

/// Most files a chain of includes may have before it is refused as unreadable.
const MAX_CONFIG_FILES: usize = 64;

/// What `checkout`'s Git settings name inside `writable`.
#[derive(Debug, Default)]
pub(crate) struct Named {
    /// Files they include.
    pub files: Vec<PathBuf>,
    /// Folders they take hooks from (`core.hooksPath`).
    pub hooks: Vec<PathBuf>,
}

fn cannot_follow(checkout: &Path, what: &Path, why: &str) -> String {
    format!(
        "Fail-closed: cannot tell which files the Git settings of {} include: {}: {why}",
        checkout.display(),
        what.display()
    )
}

/// Where a path in `file`'s settings leads, `None` for one beside git's own program.
fn setting_path(
    checkout: &Path,
    file: &Path,
    base: &Path,
    raw: &str,
) -> Result<Option<PathBuf>, String> {
    if raw.starts_with("%(prefix)/") {
        return Ok(None);
    }
    if raw.starts_with('~') {
        return crate::isolation::policy::expand_tilde_path(raw)
            .map(Some)
            .ok_or_else(|| cannot_follow(checkout, file, &format!("cannot read the path {raw}")));
    }
    Ok(Some(base.join(raw)))
}

/// The files that the settings files in `queue` include, whether or not the condition of an
/// include holds now, and the hooks folders all of them name. Reads files and starts nothing.
pub(crate) fn follow_settings(
    checkout: &Path,
    mut queue: Vec<PathBuf>,
) -> Result<(BTreeSet<PathBuf>, BTreeSet<PathBuf>), String> {
    let refuse = |what: &Path, why: String| cannot_follow(checkout, what, &why);
    let (mut seen, mut included, mut hooks) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    while let Some(file) = queue.pop() {
        if !seen.insert(file.clone()) || !file.exists() {
            continue;
        }
        if seen.len() > MAX_CONFIG_FILES {
            return Err(refuse(&file, format!("more than {MAX_CONFIG_FILES} files")));
        }
        let config =
            gix::config::File::from_path_no_includes(file.clone(), gix::config::Source::Local)
                .map_err(|error| refuse(&file, error.to_string()))?;
        for section in config.sections() {
            let name = section.header().name().to_ascii_lowercase();
            // In a file whose include is off now, too.
            if name == b"core" {
                for value in section.values("hooksPath") {
                    hooks.extend(setting_path(checkout, &file, checkout, &value.to_string())?);
                }
            }
            if name != b"include" && name != b"includeif" {
                continue;
            }
            for value in section.values("path") {
                let base = file.parent().unwrap_or(checkout);
                if let Some(target) = setting_path(checkout, &file, base, &value.to_string())? {
                    included.insert(target.clone());
                    queue.push(target);
                }
            }
        }
    }
    Ok((included, hooks))
}

/// The files that `checkout`'s Git settings include from inside `writable`, and the hooks
/// folders any of its settings name, whichever file sets them. A setting in an included file
/// counts like one in `.git/config`. An include that is off now (`includeIf`) counts
/// too, because what turns it on may be the session's to change. A file that is not there yet
/// is listed; one that cannot be read is an error.
pub(crate) fn named_by_settings(checkout: &Path, writable: &[PathBuf]) -> Result<Named, String> {
    let dot_git = checkout.join(".git");
    if !dot_git.is_file() && !has_head(&dot_git) {
        return Ok(Named::default());
    }
    let refuse = |what: &Path, why: String| cannot_follow(checkout, what, &why);
    let entries = crate::engine::git_reader::config_entries_with_origin(checkout)
        .map_err(|error| refuse(checkout, CommandError::into_message(error)))?;
    let mut hooks = BTreeSet::new();
    // The effective values, so one from the environment counts too.
    for (entry, _) in entries.iter().filter(|(e, _)| e.key == "core.hookspath") {
        // Git takes a relative one from the folder it runs hooks in, the checkout's.
        hooks.extend(setting_path(checkout, checkout, checkout, &entry.value)?);
    }
    let start: Vec<PathBuf> = entries
        .iter()
        .filter_map(|(_, origin)| Some(checkout.join(origin.strip_prefix("file:")?)))
        .collect();
    let followed = follow_settings(checkout, start)?;
    let mut included = followed.0;
    hooks.extend(followed.1);
    let writable: Vec<PathBuf> = writable
        .iter()
        .map(|root| canonicalize_for_sandbox(root))
        .collect();
    let inside = |file: &PathBuf| {
        let real = canonicalize_for_sandbox(file);
        let named = file
            .parent()
            .zip(file.file_name())
            .map(|(dir, name)| canonicalize_for_sandbox(dir).join(name));
        writable.iter().any(|root| {
            real.starts_with(root) || named.as_ref().is_some_and(|path| path.starts_with(root))
        })
    };
    included.retain(inside);
    hooks.retain(inside);
    Ok(Named {
        files: included.into_iter().collect(),
        hooks: hooks.into_iter().collect(),
    })
}

/// Plans the protection of `protected` against a session that may write inside `writable`.
/// `git_paths` are the ones Waylode derived from the repository, and `folders` those that an
/// empty folder, or for the records store an empty file, can stand in for: what
/// `core.hooksPath` names and Waylode's own records. Any other is the person's own setting.
pub(crate) fn plan(
    protected: &[PathBuf],
    git_paths: &[PathBuf],
    folders: &[PathBuf],
    writable: &[PathBuf],
) -> GitGuard {
    let writable: Vec<PathBuf> = writable
        .iter()
        .map(|root| canonicalize_for_sandbox(root))
        .collect();
    let inside = |path: &Path| {
        writable
            .iter()
            .any(|root| path != root && path.starts_with(root))
    };
    let by_depth = |paths: BTreeSet<PathBuf>| {
        let mut paths: Vec<PathBuf> = paths.into_iter().collect();
        paths.sort_by_key(|path| path.components().count());
        paths
    };
    let (mut pins, mut read_only, mut links) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    let mut absent: Vec<(PathBuf, StandIn)> = Vec::new();
    for raw in protected {
        for step in raw.ancestors() {
            let is_link =
                std::fs::symlink_metadata(step).is_ok_and(|meta| meta.file_type().is_symlink());
            if let (true, Some(holder), Some(name)) = (is_link, step.parent(), step.file_name()) {
                let link = canonicalize_for_sandbox(holder).join(name);
                if inside(&link) {
                    links.insert(link);
                }
            }
        }
        let path = canonicalize_for_sandbox(raw);
        if path.exists() {
            read_only.insert(path.clone());
        } else if inside(&path) {
            match stand_in(&path, folders.contains(raw), git_paths.contains(raw)) {
                Some(kind) if !absent.iter().any(|(known, _)| *known == path) => {
                    absent.push((path.clone(), kind));
                }
                Some(_) => {}
                None => continue,
            }
        }
        pins.extend(
            path.ancestors()
                .skip(1)
                .filter(|above| inside(above))
                .map(Path::to_path_buf),
        );
    }
    GitGuard {
        pins: by_depth(pins),
        read_only: by_depth(read_only),
        links: by_depth(links),
        absent,
    }
}

impl GitGuard {
    /// Whether a sandbox that can only allow whole folders leaves something unprotected.
    pub(crate) fn is_needed(&self, writable: &[PathBuf]) -> bool {
        let writable: Vec<PathBuf> = writable
            .iter()
            .map(|root| canonicalize_for_sandbox(root))
            .collect();
        !self.links.is_empty()
            || !self.absent.is_empty()
            || self
                .read_only
                .iter()
                .any(|path| writable.iter().any(|root| path.starts_with(root)))
    }

    /// Puts the stand-ins in place, so that a sandbox which can only protect what exists
    /// protects these names too. Nothing that is there is replaced, no link is followed, and
    /// they are left afterwards: another session may be relying on them.
    pub(crate) fn place_stand_ins(&mut self) -> Result<(), String> {
        // Refusals come first, so that a session which does not start leaves nothing.
        self.absent
            .sort_by_key(|(_, kind)| !matches!(kind, StandIn::None));
        for (path, kind) in &self.absent {
            if let (StandIn::File(_), true, Some(git_dir)) =
                (kind, path.ends_with("commondir"), path.parent())
            {
                check_layout(git_dir).map_err(|reason| {
                    format!(
                        "Fail-closed: {reason}. A contained session on Linux needs {} held in place, and git would then ignore that setting, so none can start here.",
                        path.display()
                    )
                })?;
            }
        }
        for (path, kind) in std::mem::take(&mut self.absent) {
            // The nearest folder that exists; the write below follows no link beneath it.
            let folder = path
                .ancestors()
                .skip(1)
                .find(|above| above.is_dir())
                .ok_or_else(|| format!("{} has no folder above it", path.display()))?;
            match kind {
                StandIn::File(content) => crate::fs_entry::create_inside(
                    folder,
                    &path,
                    &mut content.as_bytes(),
                    Some(0o644),
                )?,
                StandIn::Folder => crate::fs_entry::make_dir_inside(folder, &path)?,
                StandIn::None => {
                    return Err(format!(
                        "Fail-closed: {} must stay as it is during a contained session, but it does not exist, so the sandbox cannot protect it. Create it, or take it out of the protected paths.",
                        path.display()
                    ))
                }
            }
            self.read_only.push(path);
        }
        self.read_only.sort_by_key(|path| path.components().count());
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn as _;
    use crate::test_support::git_in;

    fn repo_with_everything(root: &Path) -> (PathBuf, PathBuf) {
        let (inner, repo, linked) = (root.join("inner"), root.join("repo"), root.join("linked"));
        for dir in [&inner, &repo] {
            std::fs::create_dir_all(dir).unwrap();
            git_in(dir, &["init", "-q", "-b", "main"]);
            std::fs::write(dir.join("f"), "1\n").unwrap();
            git_in(dir, &["add", "."]);
            git_in(dir, &["commit", "-q", "-m", "one"]);
        }
        git_in(
            &repo,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                inner.to_str().unwrap(),
                "sub",
            ],
        );
        git_in(&repo, &["commit", "-q", "-m", "sub"]);
        git_in(&repo, &["config", "user.nickname", "n"]);
        git_in(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "side",
                linked.to_str().unwrap(),
            ],
        );
        std::fs::write(repo.join("f"), "2\n").unwrap();
        git_in(&repo, &["stash", "push", "-q"]);
        std::fs::write(repo.join("f"), "3\n").unwrap();
        let repo = repo.canonicalize().unwrap();
        crate::test_support::trust_repo(&repo);
        (repo, linked.canonicalize().unwrap())
    }

    fn git_says(dir: &Path, args: &[&str]) -> String {
        let mut command = std::process::Command::new("git");
        crate::test_support::pin_git(&mut command);
        let output = command.current_dir(dir).args(args).output_locked().unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    /// What git, gix and Waylode each make of a checkout.
    fn seen(dir: &Path) -> Vec<String> {
        crate::engine::gix_pool::reset_for_tests();
        let path = dir.to_str().unwrap();
        let mut out = vec![];
        for args in [
            &["status", "--porcelain=v2", "--branch"][..],
            &["worktree", "list", "--porcelain"],
            &["stash", "list"],
            &["submodule", "status"],
            &["for-each-ref"],
            &["log", "--format=%H %s", "--all"],
            &["config", "--list", "--local"],
            &["rev-parse", "--absolute-git-dir", "--show-toplevel"],
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-common-dir",
                "--git-path",
                "hooks",
            ],
            &["fsck"],
        ] {
            out.push(format!("git {args:?}: {}", git_says(dir, args)));
        }
        let repo = crate::engine::gix_pool::open_repo(dir, "test")
            .unwrap()
            .unwrap();
        let real = |path: &Path| path.canonicalize().unwrap();
        out.push(format!(
            "gix: {:?} {:?} {:?} main={} head={:?}",
            repo.kind(),
            real(repo.git_dir()),
            real(repo.common_dir()),
            repo.worktree().unwrap().is_main(),
            repo.head_id().unwrap()
        ));
        let mut worktrees: Vec<_> = repo
            .worktrees()
            .unwrap()
            .iter()
            .map(|proxy| format!("{:?} {:?}", proxy.id(), proxy.base().unwrap()))
            .collect();
        worktrees.sort();
        out.push(format!("gix worktrees: {worktrees:?}"));
        let references = repo.references().unwrap();
        out.push(format!(
            "gix refs: {:?}",
            references
                .all()
                .unwrap()
                .map(|r| r.unwrap().name().as_bstr().to_string())
                .collect::<Vec<_>>()
        ));
        out.push(format!(
            "gix stash: {:?}",
            repo.try_find_reference("refs/stash")
                .unwrap()
                .map(|stash| stash.id())
        ));
        out.push(format!(
            "gix config: {:?} {:?}",
            repo.config_snapshot().string("user.nickname"),
            repo.config_snapshot().string("core.hooksPath")
        ));
        let preview = crate::repository_trust::inspect(path).unwrap();
        out.push(format!("trust: {} {:?}", preview.identity, preview.scope));
        out.push(format!(
            "waylode: {:?} {:?} {:?} {:?}",
            crate::engine::git_cli::resolve_git_common_dir(dir).unwrap(),
            crate::portable_repo_id::resolve_common_git_dir_fs(dir).map(|p| real(&p)),
            devmap_extract::paths::registered_common_git_dir(dir),
            crate::isolation::policy::resolve_core_hooks_path(dir, None),
        ));
        let mut listed: Vec<_> = crate::engine::worktree::list_worktrees(path)
            .unwrap()
            .into_iter()
            .map(|w| {
                format!(
                    "{} {:?} main={} {}",
                    w.path, w.branch, w.is_main, w.is_prunable
                )
            })
            .collect();
        listed.sort();
        out.push(format!("waylode worktrees: {listed:?}"));
        out
    }

    fn guard_for(repo: &Path, writable: &[PathBuf]) -> GitGuard {
        let git = crate::isolation::policy::expand_protected_git_paths(repo, None);
        let hooks = crate::isolation::policy::resolve_core_hooks_path(repo, None);
        plan(&git, &git, hooks.as_slice(), writable)
    }

    /// The stand-ins go into someone's repository, so everything has to read it as before.
    #[test]
    fn stand_ins_change_nothing_git_gix_or_waylode_sees() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, linked) = repo_with_everything(tmp.path());
        let sub = repo.join("sub");
        crate::test_support::trust_repo(&sub);
        let checkouts = [&repo, &linked, &sub];
        let before: Vec<_> = checkouts.iter().map(|dir| seen(dir)).collect();
        assert!(before[0].iter().any(|line| line.contains("main=true")));

        let mut guard = guard_for(&repo, std::slice::from_ref(&repo));
        assert!(guard
            .absent
            .iter()
            .any(|(p, _)| p.ends_with(".git/commondir")));
        guard.place_stand_ins().unwrap();
        let git = repo.join(".git");
        assert_eq!(
            std::fs::read_to_string(git.join("commondir")).unwrap(),
            ".\n"
        );
        assert_eq!(
            std::fs::read_to_string(git.join("config.worktree")).unwrap(),
            ""
        );
        let after: Vec<_> = checkouts.iter().map(|dir| seen(dir)).collect();
        assert_eq!(after, before);

        // And everything still works: a commit, a worktree, a stash, per-worktree settings.
        git_in(&repo, &["commit", "-q", "-am", "two"]);
        let another = tmp.path().join("another");
        git_in(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "third",
                another.to_str().unwrap(),
            ],
        );
        git_in(&another, &["commit", "-q", "--allow-empty", "-m", "x"]);
        git_in(&repo, &["worktree", "remove", another.to_str().unwrap()]);
        git_in(&repo, &["config", "extensions.worktreeConfig", "true"]);
        git_in(&repo, &["config", "--worktree", "user.nickname", "w"]);
        assert_eq!(git_says(&repo, &["config", "user.nickname"]), "w\n");
        assert_eq!(git_says(&linked, &["config", "user.nickname"]), "n\n");
        git_in(&repo, &["gc", "-q"]);
        git_in(&repo, &["fsck"]);

        // Again, nothing is left to place and nothing is replaced.
        let mut again = guard_for(&repo, std::slice::from_ref(&repo));
        again.place_stand_ins().unwrap();
        assert_eq!(git_says(&repo, &["config", "user.nickname"]), "w\n");
    }

    /// git ignores `core.bare` and `core.worktree` once there is a `commondir`, wherever
    /// they are set.
    #[test]
    fn a_repository_whose_layout_a_stand_in_would_change_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, _) = repo_with_everything(tmp.path());
        let git = repo.join(".git");
        let own = std::fs::read_to_string(git.join("config")).unwrap();
        let included = tmp.path().canonicalize().unwrap().join("included");
        std::fs::write(&included, "[core]\n\tworktree = /elsewhere\n").unwrap();
        let include = format!("path = {}\n", included.display());
        let start = |setting: &str, value: &str| {
            std::fs::write(git.join("config"), format!("{own}{setting}")).unwrap();
            let error = guard_for(&repo, std::slice::from_ref(&repo))
                .place_stand_ins()
                .expect_err(setting);
            assert!(error.contains(value), "{setting}: {error}");
            for name in ["commondir", "config.worktree"] {
                assert!(!git.join(name).exists(), "{setting}: {name} was left");
            }
            error
        };
        start("[core]\n\tbare = true\n", "core.bare");
        start("[CORE]\n\tWorkTree = /elsewhere\n", "core.worktree");
        start("[core\n", "git could not say");
        for section in [
            "[include]".to_string(),
            format!("[includeIf \"gitdir:{}/\"]", repo.display()),
        ] {
            let error = start(&format!("{section}\n\t{include}"), "core.worktree");
            assert!(error.contains("included"), "names the file: {error}");
        }
        // Set in the worktree's own settings.
        std::fs::write(
            git.join("config"),
            format!("{own}[extensions]\n\tworktreeConfig = true\n"),
        )
        .unwrap();
        std::fs::write(git.join("config.worktree"), "[core]\n\tbare = true\n").unwrap();
        let error = guard_for(&repo, std::slice::from_ref(&repo))
            .place_stand_ins()
            .unwrap_err();
        assert!(error.contains("config.worktree"), "{error}");
        assert!(!git.join("commondir").exists());
        std::fs::remove_file(git.join("config.worktree")).unwrap();

        // Set later, while Waylode's own file is there: the message says what to delete.
        std::fs::write(git.join("config"), &own).unwrap();
        guard_for(&repo, std::slice::from_ref(&repo))
            .place_stand_ins()
            .unwrap();
        let paths = crate::isolation::policy::expand_protected_git_paths(&repo, None);
        check_commondirs(&paths).unwrap();
        for setting in ["[core]\n\tbare = true\n", "[core]\n\tworktree = /x\n"] {
            std::fs::write(git.join("config"), format!("{own}{setting}")).unwrap();
            let error = check_commondirs(&paths).expect_err(setting);
            assert!(
                error.contains("Delete it") && error.contains("commondir"),
                "{error}"
            );
        }

        // A submodule's own Git directory names the folder its files are in.
        std::fs::write(git.join("config"), own).unwrap();
        let sub = repo.join("sub");
        let error = guard_for(&sub, std::slice::from_ref(&repo))
            .place_stand_ins()
            .unwrap_err();
        assert!(error.contains("modules/sub"), "{error}");
        assert!(!git.join("modules/sub/commondir").exists());
    }

    #[test]
    fn a_commondir_nobody_should_have_written_is_named_and_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, linked) = repo_with_everything(tmp.path());
        let git = repo.join(".git");
        let evil = tmp.path().canonicalize().unwrap().join("evil");
        std::fs::create_dir(&evil).unwrap();
        for checkout in [&repo, &linked] {
            let paths = crate::isolation::policy::expand_protected_git_paths(checkout, Some(&git));
            check_commondirs(&paths).expect("what git wrote is accepted");
            for folder in [git.clone(), git.join("worktrees/linked")] {
                let file = folder.join("commondir");
                let own = std::fs::read(&file).ok();
                for planted in [evil.to_str().unwrap(), "", "./.", ".\n\n", "../../../evil"] {
                    std::fs::write(&file, planted).unwrap();
                    let error = check_commondirs(&paths).expect_err(planted);
                    assert!(error.contains(file.to_str().unwrap()), "{error}");
                }
                std::fs::remove_file(&file).unwrap();
                std::fs::write(evil.join("dot"), ".\n").unwrap();
                std::os::unix::fs::symlink(evil.join("dot"), &file).unwrap();
                assert!(check_commondirs(&paths).is_err(), "a link");
                std::fs::remove_file(&file).unwrap();
                if let Some(own) = own {
                    std::fs::write(&file, own).unwrap();
                }
            }
        }
    }

    #[test]
    fn a_plan_covers_absent_names_folders_above_and_links() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, linked) = repo_with_everything(tmp.path());
        let git = repo.join(".git");
        let guard = guard_for(&repo, std::slice::from_ref(&repo));
        for pin in ["", "worktrees", "worktrees/linked"] {
            assert!(
                guard.pins.contains(&git.join(pin)),
                "{pin}: {:?}",
                guard.pins
            );
        }
        assert!(
            !guard.pins.contains(&repo),
            "bwrap holds a root by its own mount, and the macOS profile adds it"
        );
        assert!(guard.links.is_empty());

        // From a linked worktree, with the shared directory under a writable folder.
        let above = tmp.path().canonicalize().unwrap();
        let guard = guard_for(&linked, &[linked.clone(), above.clone()]);
        for pin in [&repo, &linked] {
            assert!(guard.pins.contains(pin), "{pin:?}: {:?}", guard.pins);
        }
        // Nothing to protect where the session cannot write.
        let elsewhere = guard_for(&repo, std::slice::from_ref(&linked));
        assert!(elsewhere.pins.is_empty() && elsewhere.absent.is_empty());

        // `.git` as a link: the link can be replaced whatever its target allows.
        let other = above.join("other");
        std::fs::create_dir(&other).unwrap();
        std::os::unix::fs::symlink(&git, other.join(".git")).unwrap();
        let guard = guard_for(&other, std::slice::from_ref(&other));
        assert_eq!(guard.links, vec![other.join(".git")]);

        // A folder that is not a repository is left alone.
        let plain = above.join("plain");
        std::fs::create_dir(&plain).unwrap();
        let mut guard = guard_for(&plain, std::slice::from_ref(&plain));
        assert!(!guard.is_needed(std::slice::from_ref(&plain)));
        guard.place_stand_ins().unwrap();
        assert_eq!(std::fs::read_dir(&plain).unwrap().count(), 0);

        // The person's own protected path cannot be guessed at.
        let own = repo.join("not-yet");
        let mut guard = plan(
            std::slice::from_ref(&own),
            &[],
            &[],
            std::slice::from_ref(&repo),
        );
        let error = guard.place_stand_ins().unwrap_err();
        assert!(error.contains("not-yet"), "{error}");
        assert!(!own.exists());
    }

    /// The records store is a file: a folder in its place could never be opened again.
    #[test]
    fn an_absent_records_store_is_held_by_an_empty_file() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().canonicalize().unwrap();
        let store = state.join(crate::repo_records_store::REPO_RECORDS_DB_FILE);
        let records = [store.clone(), state.join("campaigns")];
        let mut guard = plan(&records, &[], &records, std::slice::from_ref(&state));
        guard.place_stand_ins().unwrap();
        assert!(store.is_file() && state.join("campaigns").is_dir());
        crate::repo_records_store::open_db(&store).unwrap();
    }

    /// Git once wrote `HEAD` as a link to the branch, and the branch need not exist.
    #[test]
    fn a_head_that_is_a_link_to_nothing_is_still_a_repository() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git_in(&repo, &["init", "-q", "-b", "main"]);
        let repo = repo.canonicalize().unwrap();
        let git = repo.join(".git");
        std::fs::remove_file(git.join("HEAD")).unwrap();
        let writable = std::slice::from_ref(&repo);
        assert!(
            guard_for(&repo, writable).place_stand_ins().is_err(),
            "a folder that lacks only a HEAD is refused"
        );
        std::os::unix::fs::symlink("refs/heads/main", git.join("HEAD")).unwrap();
        assert!(!git.join("commondir").exists());
        // Git takes this for a repository, and so does Waylode: its files are held.
        let mut guard = guard_for(&repo, writable);
        guard.place_stand_ins().unwrap();
        assert!(guard.read_only.contains(&git.join("commondir")));
        git_in(&repo, &["symbolic-ref", "HEAD"]);
        std::fs::write(git.join("commondir"), "/elsewhere").unwrap();
        let paths = crate::isolation::policy::expand_protected_git_paths(&repo, None);
        assert!(check_commondirs(&paths).is_err());
    }

    #[test]
    fn files_the_settings_include_are_found_wherever_they_are_named() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, linked) = repo_with_everything(tmp.path());
        let above = tmp.path().canonicalize().unwrap();
        let config = repo.join(".git/config");
        let own = std::fs::read_to_string(&config).unwrap();
        std::fs::write(
            &config,
            format!(
                "{own}[include]\n\tpath = ../team.cfg\n\tpath = {}\n[includeIf \"onbranch:x\"]\n\tpath = ../later.cfg\n[INCLUDE]\n\tPath = ../absent.cfg\n",
                above.join("outside.cfg").display()
            ),
        )
        .unwrap();
        std::fs::write(repo.join("team.cfg"), "[core]\n\thooksPath = tools/hooks\n").unwrap();
        std::fs::write(
            repo.join("later.cfg"),
            format!(
                "[include]\n\tpath = sub.cfg\n[Core]\n\tHooksPath = {}\n",
                repo.join("later-hooks").display()
            ),
        )
        .unwrap();
        std::fs::write(
            above.join("outside.cfg"),
            format!("[include]\n\tpath = {}\n", repo.join("deep.cfg").display()),
        )
        .unwrap();
        for checkout in [&repo, &linked] {
            let named = named_by_settings(checkout, std::slice::from_ref(&repo)).unwrap();
            assert_eq!(
                named.hooks,
                [checkout.join("tools/hooks"), repo.join("later-hooks")]
                    .into_iter()
                    .filter(|path| path.starts_with(&repo))
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>()
            );
            let found = named.files;
            let names: Vec<_> = found
                .iter()
                .map(|path| path.file_name().unwrap().to_str().unwrap())
                .collect();
            assert_eq!(names.len(), 5, "{names:?}");
            for name in ["team.cfg", "later.cfg", "absent.cfg", "sub.cfg", "deep.cfg"] {
                assert!(names.contains(&name), "{name}: {names:?}");
            }
        }
        std::fs::write(repo.join("team.cfg"), "[broken\n").unwrap();
        assert!(named_by_settings(&repo, std::slice::from_ref(&repo)).is_err());
    }
}
