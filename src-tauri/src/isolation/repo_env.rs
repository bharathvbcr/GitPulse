// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The repository's own `.env` files, hidden from Contained sessions when the
//! person asked for it (`IsolationPolicy::protect_repo_env`, off by default).

use crate::engine::process::canonicalize_plain;
use crate::isolation::policy::IsolationPolicy;
use std::borrow::Cow;
use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

/// Folders below the root that are looked into. Links to folders are not
/// followed, so this only bounds a pathological tree.
const MAX_DEPTH: usize = 16;
/// Folders read per checkout. The walk is part of every launch it applies to.
const MAX_DIRS: usize = 4096;
/// Files hidden per checkout. Each becomes several rules in Claude Code's
/// `--settings`, which is one argument, and Linux caps one argument at 128 KiB.
const MAX_FILES: usize = 64;

/// Folders of dependencies and build output, which are not looked into.
const SKIPPED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    ".next",
    "vendor",
    ".venv",
    "__pycache__",
];

/// Said by a session whose own sandbox cannot hide a file.
pub(crate) const NOT_HIDDEN_BY_PROVIDER: &str =
    "; .env files in the repository are not hidden from this session, because its own sandbox cannot do it";
pub(crate) const NOT_HIDDEN_IN_CONTAINER: &str =
    "The setting that hides .env files does not apply to container sessions.";
const INCOMPLETE: &str =
    "Some .env files may stay readable: this repository has more folders or .env files than Waylode checks.";

/// Whether `name` is a dotenv file that may hold a secret: `.env` or `.env.*`
/// in any case, except the templates people commit.
pub(crate) fn is_protected_dotenv_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower == ".env" {
        return true;
    }
    lower.starts_with(".env.")
        && ![".example", ".sample", ".template"]
            .iter()
            .any(|template| lower.ends_with(template))
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct RepoEnv {
    pub paths: BTreeSet<PathBuf>,
    /// True when a limit stopped the walk or a file could not be named.
    pub truncated: bool,
}

/// The dotenv files under `root`, nearest first when a limit cuts the list.
///
/// `root/.env` is always there, so a rule covers one made later, except when a
/// folder has that name (some virtual environments do). For a link both the
/// link and the file it leads to are listed.
pub(crate) fn discover(root: &Path) -> RepoEnv {
    let mut found = RepoEnv::default();
    if !root.join(".env").is_dir() {
        found.paths.insert(root.join(".env"));
    }
    let mut queue = VecDeque::from([(root.to_path_buf(), 0_usize)]);
    let mut read = 0_usize;
    while let Some((dir, depth)) = queue.pop_front() {
        if read >= MAX_DIRS || depth > MAX_DEPTH {
            found.truncated = true;
            break;
        }
        read += 1;
        // A folder this user cannot list, the session cannot list either.
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if kind.is_dir() {
                if !SKIPPED_DIRS.contains(&name.as_ref()) {
                    queue.push_back((entry.path(), depth + 1));
                }
                continue;
            }
            let path = entry.path();
            if !is_protected_dotenv_name(&name) || (kind.is_symlink() && path.is_dir()) {
                continue;
            }
            // Every rule is text, so a path that is not cannot have one.
            if path.to_str().is_none()
                || (found.paths.len() >= MAX_FILES && !found.paths.contains(&path))
            {
                found.truncated = true;
                continue;
            }
            if kind.is_symlink() {
                if let Ok(target) = canonicalize_plain(&path) {
                    found.paths.insert(target);
                }
            }
            found.paths.insert(path);
        }
    }
    found
}

/// Whether `.env` files are to be hidden here: the switch is on and the
/// repository, known by its shared Git directory, is not one the person let
/// sessions read them in.
pub(crate) fn applies(policy: &IsolationPolicy, git_common_dir: Option<&Path>) -> bool {
    if !policy.protect_repo_env {
        return false;
    }
    let real = |path: &Path| canonicalize_plain(path).unwrap_or_else(|_| path.to_path_buf());
    let Some(common) = git_common_dir.map(real) else {
        return true;
    };
    !policy
        .repo_env_readable
        .iter()
        .any(|excepted| real(Path::new(excepted)) == common)
}

/// `policy` with the `.env` files to hide added to `deny_read`, and what to
/// tell the person when some may be missing. Unchanged when [`applies`] says no.
///
/// A linked worktree's main checkout is searched too: its `.env` is the one
/// that usually holds the secrets, and the session can read that folder.
pub(crate) fn with_hidden_env<'a>(
    policy: &'a IsolationPolicy,
    repo_root: &Path,
    git_common_dir: Option<&Path>,
) -> (Cow<'a, IsolationPolicy>, Option<String>) {
    if !applies(policy, git_common_dir) {
        return (Cow::Borrowed(policy), None);
    }
    let mut found = discover(repo_root);
    let main = git_common_dir
        .filter(|common| common.file_name().is_some_and(|name| name == ".git"))
        .and_then(Path::parent)
        .filter(|main| *main != repo_root);
    if let Some(main) = main {
        let there = discover(main);
        found.paths.extend(there.paths);
        found.truncated |= there.truncated;
    }
    let mut policy = policy.clone();
    policy.deny_read.extend(
        found
            .paths
            .iter()
            .map(|path| path.to_string_lossy().into_owned()),
    );
    (
        Cow::Owned(policy),
        found.truncated.then(|| INCOMPLETE.to_owned()),
    )
}

/// `policy` as Manvi is sent it. Its contract has no field for the switches of
/// this module, so the files to hide go in as ordinary `deny_read` paths.
pub(crate) fn for_manvi(policy: &IsolationPolicy, cwd: &Path) -> IsolationPolicy {
    let common = crate::isolation::provider_sandbox::detect_git_common_dir_best_effort(cwd);
    let root = crate::isolation::policy::resolve_git_toplevel(cwd);
    let root = root.as_deref().unwrap_or(cwd);
    let mut sent = with_hidden_env(policy, root, common.as_deref())
        .0
        .into_owned();
    sent.protect_repo_env = false;
    sent.repo_env_readable = Vec::new();
    sent.scrub_agent_credentials = false;
    sent
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "A=1\n").unwrap();
    }

    fn on() -> IsolationPolicy {
        IsolationPolicy {
            protect_repo_env: true,
            ..Default::default()
        }
    }

    #[test]
    fn dotenv_names_are_protected_and_templates_are_not() {
        for name in [
            ".env",
            ".ENV",
            ".env.local",
            ".Env.Production",
            ".env.example.local",
        ] {
            assert!(is_protected_dotenv_name(name), "{name}");
        }
        for name in [
            ".env.example",
            ".env.SAMPLE",
            ".env.local.template",
            ".envrc",
            "env",
            "x.env",
        ] {
            assert!(!is_protected_dotenv_name(name), "{name}");
        }
    }

    #[test]
    fn nested_files_are_found_and_dependency_folders_are_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(&root.join("apps/web/.env.local"));
        write(&root.join("apps/web/.env.example"));
        write(&root.join("node_modules/pkg/.env"));
        let found = discover(root);
        assert_eq!(
            found.paths,
            BTreeSet::from([root.join(".env"), root.join("apps/web/.env.local")])
        );
        assert!(!found.truncated);
    }

    #[test]
    fn a_folder_named_dotenv_is_not_hidden() {
        let tmp = tempfile::tempdir().unwrap();
        write(&tmp.path().join(".env/bin/python"));
        assert_eq!(discover(tmp.path()), RepoEnv::default());
    }

    #[test]
    fn more_files_than_the_limit_is_said() {
        let tmp = tempfile::tempdir().unwrap();
        for n in 0..=MAX_FILES {
            write(&tmp.path().join(format!("app{n}/.env")));
        }
        let found = discover(tmp.path());
        assert!(found.truncated);
        assert_eq!(found.paths.len(), MAX_FILES);
        let policy = on();
        let (_, note) = with_hidden_env(&policy, tmp.path(), None);
        assert_eq!(note.as_deref(), Some(INCOMPLETE));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_hides_its_target_too_and_linked_folders_are_not_entered() {
        let tmp = tempfile::tempdir().unwrap();
        let tmp = tmp.path().canonicalize().unwrap();
        let (root, outside) = (tmp.join("repo"), tmp.join("outside"));
        write(&outside.join("shared-settings"));
        write(&outside.join("more/.env"));
        std::fs::create_dir_all(&root).unwrap();
        std::os::unix::fs::symlink(outside.join("shared-settings"), root.join(".env")).unwrap();
        std::os::unix::fs::symlink(outside.join("more"), root.join("more")).unwrap();
        assert_eq!(
            discover(&root).paths,
            BTreeSet::from([root.join(".env"), outside.join("shared-settings")])
        );
    }

    #[test]
    fn nothing_is_hidden_until_it_is_turned_on_or_where_it_was_excepted() {
        let tmp = tempfile::tempdir().unwrap();
        let common = tmp.path().join(".git");
        std::fs::create_dir_all(&common).unwrap();
        let off = IsolationPolicy::default();
        let (same, note) = with_hidden_env(&off, tmp.path(), Some(&common));
        assert_eq!(*same, off);
        assert_eq!(note, None);

        let mut policy = on();
        let (hidden, _) = with_hidden_env(&policy, tmp.path(), Some(&common));
        assert_eq!(
            hidden.deny_read,
            [tmp.path().join(".env").to_string_lossy()]
        );

        policy.repo_env_readable = vec!["/another/.git".into()];
        assert!(applies(&policy, Some(&common)));
        policy
            .repo_env_readable
            .push(common.to_string_lossy().into_owned());
        assert!(!applies(&policy, Some(&common)));
        let (same, _) = with_hidden_env(&policy, tmp.path(), Some(&common));
        assert!(same.deny_read.is_empty());
    }

    #[test]
    fn a_worktree_hides_the_main_checkouts_files_as_well() {
        let tmp = tempfile::tempdir().unwrap();
        let (main, lane) = (tmp.path().join("main"), tmp.path().join("lane"));
        std::fs::create_dir_all(main.join(".git")).unwrap();
        std::fs::create_dir_all(&lane).unwrap();
        // Joined part by part: a listed path has the platform's own separators.
        let nested = main.join("api").join(".env");
        write(&nested);
        let policy = on();
        let (hidden, _) = with_hidden_env(&policy, &lane, Some(&main.join(".git")));
        for path in [lane.join(".env"), main.join(".env"), nested] {
            let path = path.to_string_lossy().into_owned();
            assert!(hidden.deny_read.contains(&path), "{path}");
        }
    }

    #[test]
    fn manvi_is_sent_paths_and_none_of_the_switches() {
        let tmp = tempfile::tempdir().unwrap();
        let policy = IsolationPolicy {
            scrub_agent_credentials: true,
            repo_env_readable: vec!["/another/.git".into()],
            ..on()
        };
        let sent = for_manvi(&policy, tmp.path());
        assert!(!sent.deny_read.is_empty());
        let wire = serde_json::to_value(&sent).unwrap();
        for key in [
            "protect_repo_env",
            "repo_env_readable",
            "scrub_agent_credentials",
        ] {
            assert!(wire.get(key).is_none(), "{key}");
        }
        assert_eq!(
            for_manvi(&IsolationPolicy::default(), tmp.path()),
            IsolationPolicy::default()
        );
    }
}
