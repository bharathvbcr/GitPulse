// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Nested repositories after a contained session.
//!
//! Git enters a repository inside a checkout when the index lists it and it has a `.git`,
//! and then uses that repository's own settings, outside any sandbox. A contained session
//! can write both. So the nested repositories that are there before the first contained
//! session are saved in the trust store, which no session can write, and every admission
//! ([`super::resolve`]) compares. One that is new or different makes the repository ask, and
//! the only thing that replaces the list is a person trusting it again.
//!
//! There are two records per repository: the list, and a mark that there has to be one. A
//! repository that never had a contained session has neither and costs one file lookup.

use super::{
    display_reason, fnv1a64, identity, persistent_root, publish_locked, stored, with_store_lock,
    CommandError, DirectoryIdentity, Identity,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const MARK: &str = ".contained";
const LIST: &str = ".contained-list";
const KIND: &str = "contained_nested";
const SCHEMA: u32 = 1;
/// Bounds on what one repository may nest. Past them it is refused, not sampled.
const MAX_NESTED: usize = 2048;
const MAX_DEPTH: usize = 8;
const MAX_FILE: u64 = 1024 * 1024;

/// A nested repository's path in the checkout, and what identified it.
type Nested = BTreeMap<String, String>;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Record {
    kind: String,
    schema: u32,
    /// The repository's common Git directory.
    repository: DirectoryIdentity,
    /// By checkout. One that is not here had none.
    nested: BTreeMap<String, Nested>,
}

/// Why a repository has to be looked at by a person, and what they are shown.
#[derive(Clone, Debug)]
pub(super) struct Review {
    /// One line, the paths first.
    pub reason: String,
    /// The whole notice.
    pub notice: String,
    /// What is there now, when it could be read: approving accepts this and nothing else.
    now: Option<Nested>,
}

fn record_path(root: &Path, repository: &Path, suffix: &str) -> PathBuf {
    let hash = fnv1a64(repository.as_os_str().as_encoded_bytes());
    root.join(format!("{hash:016x}{suffix}"))
}

pub(super) fn is_record(name: &str) -> bool {
    name.ends_with(MARK) || name.ends_with(LIST)
}

fn key(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// The repository's list, or `None` when there is none for this repository: the store names
/// records by path, and another repository may have been there before.
fn list(root: &Path, current: &Identity) -> Result<Option<Record>, CommandError> {
    let record: Option<Record> = stored(&record_path(root, &current.common_dir.path, LIST))?;
    match record {
        Some(record) if record.kind != KIND || record.schema != SCHEMA => {
            Err("the list is of a kind this version does not know".into())
        }
        record => Ok(record.filter(|r| r.repository.same_persisted_object(&current.common_dir))),
    }
}

/// What a person has to look at before Git runs in `current`, if anything.
pub(super) fn review(root: &Path, current: &Identity) -> Option<Review> {
    let mark = record_path(root, &current.common_dir.path, MARK);
    if matches!(fs::symlink_metadata(&mark), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    {
        return None;
    }
    if let Ok(Some(there)) = stored::<DirectoryIdentity>(&mark) {
        if !there.same_persisted_object(&current.common_dir) {
            return None;
        }
    }
    let now = nested_in(current);
    let why = match (list(root, current), &now) {
        (Err(error), _) => format!(
            "the list of nested repositories cannot be read ({})",
            error.message()
        ),
        (Ok(None), _) => "the list of nested repositories is missing".to_string(),
        (Ok(_), Err(error)) => format!("nested repositories cannot be checked: {error}"),
        (Ok(Some(before)), Ok(now)) => {
            let known = before.nested.get(&key(&current.checkout.path));
            let new: Vec<&str> = now
                .iter()
                .filter(|(path, print)| known.and_then(|k| k.get(*path)) != Some(*print))
                .map(|(path, _)| path.as_str())
                .collect();
            if new.is_empty() {
                return None;
            }
            let shown: Vec<String> = new.iter().take(10).map(|p| display_reason(p)).collect();
            let more = match new.len() - shown.len() {
                0 => String::new(),
                more => format!(" and {more} more"),
            };
            format!(
                "new or changed nested repository: {}{more}",
                shown.join(", ")
            )
        }
    };
    let notice = format!(
        "A contained session ran in this repository, and {why}. Git uses a nested repository's \
         own settings, which can start programs, so Waylode does not run Git here until a person \
         trusts the repository again. Trusting it accepts what is listed. Nothing was deleted. \
         This does not stop your own terminal: look before you run Git there."
    );
    Some(Review {
        reason: why,
        notice,
        now: now.ok(),
    })
}

/// Called before a contained session starts in `checkout`. The first time, saves what is
/// there. Later it only compares: a list taken after a session could hold what that session
/// left.
pub(crate) fn begin(checkout: &Path) -> Result<(), String> {
    let Some(checkout) = crate::isolation::policy::resolve_git_toplevel(checkout) else {
        return Ok(());
    };
    if fs::symlink_metadata(checkout.join(".git")).is_err() {
        return Ok(());
    }
    let refuse = |why: String| format!("A contained session cannot start here: {why}");
    let start = || -> Result<Option<Review>, CommandError> {
        let current = identity(checkout.to_str().ok_or("Repository path is not UTF-8")?)?;
        let root = persistent_root()?;
        fs::create_dir_all(&root).map_err(|e| format!("cannot open the trust store: {e}"))?;
        with_store_lock(&root, || {
            let repository = &current.common_dir;
            let mark = record_path(&root, &repository.path, MARK);
            let marked = fs::symlink_metadata(&mark).is_ok();
            // A list without a mark is a start that was interrupted. It still counts.
            if !marked && list(&root, &current)?.is_none() {
                let own = nested_in(&current)?;
                let mut nested = BTreeMap::new();
                for (path, git_dir) in checkouts(&current) {
                    // Another checkout that cannot be read is left out, so it asks.
                    let found = nested_at(&path, &git_dir, &repository.path);
                    nested.extend(found.ok().map(|found| (key(&path), found)));
                }
                nested.insert(key(&current.checkout.path), own);
                nested.retain(|_, found| !found.is_empty());
                let record = Record {
                    kind: KIND.into(),
                    schema: SCHEMA,
                    repository: repository.clone(),
                    nested,
                };
                publish_locked(&root, &record_path(&root, &repository.path, LIST), &record)?;
            }
            if !marked {
                publish_locked(&root, &mark, repository)?;
            }
            Ok(review(&root, &current))
        })
    };
    match start() {
        Ok(None) => Ok(()),
        Ok(Some(review)) => Err(refuse(review.notice)),
        Err(error) => Err(refuse(error.into_message())),
    }
}

/// What each repository's prompt last showed, so that approving cannot accept something that
/// appeared after the person looked.
fn prompts() -> &'static Mutex<HashMap<PathBuf, Review>> {
    static SHOWN: OnceLock<Mutex<HashMap<PathBuf, Review>>> = OnceLock::new();
    SHOWN.get_or_init(Default::default)
}

pub(super) fn show(current: &Identity, review: Option<Review>) {
    let mut shown = prompts().lock().unwrap_or_else(|p| p.into_inner());
    match review {
        Some(review) => shown.insert(current.checkout.path.clone(), review),
        None => shown.remove(&current.checkout.path),
    };
}

/// The notice last shown for the checkout at `path`.
pub(super) fn shown_notice(path: &str) -> Option<String> {
    let shown = prompts().lock().unwrap_or_else(|p| p.into_inner());
    shown.get(Path::new(path)).map(|r| r.notice.clone())
}

/// A person trusted the repository: accepts what they were shown in this checkout.
pub(super) fn accept(root: &Path, current: &Identity) -> Result<(), CommandError> {
    with_store_lock(root, || {
        let Some(review) = review(root, current) else {
            return Ok(());
        };
        let now = review.now.ok_or_else(|| {
            CommandError::from(format!(
                "Trust was recorded, but Git stays off here: {}",
                review.reason
            ))
        })?;
        let shown = prompts().lock().unwrap_or_else(|p| p.into_inner());
        if shown
            .get(&current.checkout.path)
            .and_then(|r| r.now.as_ref())
            != Some(&now)
        {
            return Err(
                "The nested repositories here changed while trust was being requested. Look at them and approve again."
                    .into(),
            );
        }
        // Without a readable list the other checkouts have none, so each asks for itself.
        let mut record = list(root, current).ok().flatten().unwrap_or(Record {
            kind: KIND.into(),
            schema: SCHEMA,
            repository: current.common_dir.clone(),
            nested: BTreeMap::new(),
        });
        record.nested.insert(key(&current.checkout.path), now);
        publish_locked(
            root,
            &record_path(root, &current.common_dir.path, LIST),
            &record,
        )?;
        publish_locked(
            root,
            &record_path(root, &current.common_dir.path, MARK),
            &current.common_dir,
        )
    })
}

/// The `.git` entries a sandbox has to hold: those of nested repositories, and the ones that
/// make each worktree of this repository what it is.
pub(crate) fn git_entries(checkout: &Path) -> Result<Vec<PathBuf>, String> {
    if fs::symlink_metadata(checkout.join(".git")).is_err() {
        return Ok(Vec::new());
    }
    let current = identity(checkout.to_str().ok_or("the path is not UTF-8")?)
        .map_err(CommandError::into_message)?;
    let own = nested_in(&current)?;
    let mut entries: Vec<PathBuf> = own
        .keys()
        .map(|path| current.checkout.path.join(path).join(".git"))
        .collect();
    for (path, git_dir) in checkouts(&current) {
        if git_dir != current.common_dir.path {
            entries.push(path.join(".git"));
        }
        for nested in nested_at(&path, &git_dir, &current.common_dir.path).unwrap_or_default() {
            entries.push(path.join(nested.0).join(".git"));
        }
    }
    entries.retain(|entry| fs::symlink_metadata(entry).is_ok());
    entries.sort();
    entries.dedup();
    Ok(entries)
}

/// Every checkout the repository has, with its own Git directory.
fn checkouts(current: &Identity) -> Vec<(PathBuf, PathBuf)> {
    let common = &current.common_dir.path;
    let mut found = Vec::new();
    if common.file_name().is_some_and(|name| name == ".git") {
        found.extend(
            common
                .parent()
                .map(|dir| (dir.to_path_buf(), common.clone())),
        );
    }
    for entry in fs::read_dir(common.join("worktrees"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let git_dir = entry.path();
        let pointer = read(&git_dir.join("gitdir"))
            .ok()
            .flatten()
            .unwrap_or_default();
        let dot_git = git_dir.join(String::from_utf8_lossy(&pointer).trim());
        if let Some(Ok(checkout)) = dot_git.parent().map(Path::canonicalize) {
            found.push((checkout, git_dir));
        }
    }
    found
}

fn nested_in(current: &Identity) -> Result<Nested, String> {
    nested_at(
        &current.checkout.path,
        &current.git_dir.path,
        &current.common_dir.path,
    )
}

/// The nested repositories Git would enter from `checkout`, those inside them included.
fn nested_at(checkout: &Path, git_dir: &Path, common: &Path) -> Result<Nested, String> {
    let mut found = Nested::new();
    collect(checkout, git_dir, common, "", 0, &mut found)?;
    Ok(found)
}

fn collect(
    folder: &Path,
    git_dir: &Path,
    common: &Path,
    prefix: &str,
    depth: usize,
    found: &mut Nested,
) -> Result<(), String> {
    for path in crate::storage::repo_tuning::index_file::gitlinks(git_dir, common)? {
        let nested = folder.join(&path);
        let dot_git = nested.join(".git");
        // The file system says what `.git` is, so another spelling of it counts where it
        // would for Git.
        let meta = match fs::symlink_metadata(&dot_git) {
            Ok(meta) => meta,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                continue
            }
            Err(error) => return Err(format!("{}: {error}", dot_git.display())),
        };
        if depth >= MAX_DEPTH || found.len() >= MAX_NESTED {
            return Err("there are too many nested repositories to check".into());
        }
        let name = format!("{prefix}{path}");
        let (print, inner) = fingerprint(&nested, &dot_git, &meta)?;
        found.insert(name.clone(), print);
        if let Some((git_dir, common)) = inner {
            collect(
                &nested,
                &git_dir,
                &common,
                &format!("{name}/"),
                depth + 1,
                found,
            )?;
        }
    }
    Ok(())
}

/// What tells one nested repository from another put in its place: the folder, its `.git`,
/// where that leads, and the settings Git reads there. With it, the Git directory and the
/// shared one, when they are there.
fn fingerprint(
    nested: &Path,
    dot_git: &Path,
    meta: &fs::Metadata,
) -> Result<(String, Option<(PathBuf, PathBuf)>), String> {
    let mut hash = Sha256::new();
    let mut add = |what: &str, bytes: &[u8]| {
        hash.update((what.len() as u64).to_le_bytes());
        hash.update(what);
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    };
    let real = nested
        .canonicalize()
        .map_err(|e| format!("{}: {e}", nested.display()))?;
    add("folder", real.as_os_str().as_encoded_bytes());
    add("folder is", object(&real)?.as_bytes());
    add("entry is", object(dot_git)?.as_bytes());
    let git_dir = if meta.is_file() {
        let pointer = read(dot_git)?.unwrap_or_default();
        add("pointer", &pointer);
        let text = String::from_utf8_lossy(&pointer).into_owned();
        nested.join(
            text.trim()
                .strip_prefix("gitdir:")
                .unwrap_or_default()
                .trim(),
        )
    } else {
        dot_git.to_path_buf()
    };
    let mut inner = None;
    if let Ok(git_dir) = git_dir.canonicalize() {
        add("leads to", git_dir.as_os_str().as_encoded_bytes());
        let shared = read(&git_dir.join("commondir"))?;
        let common = match &shared {
            Some(text) => git_dir.join(String::from_utf8_lossy(text).trim()),
            None => git_dir.clone(),
        };
        for dir in [&git_dir, &common] {
            if dir.exists() {
                add("directory is", object(dir)?.as_bytes());
            }
            for name in ["config", "config.worktree", "commondir"] {
                match read(&dir.join(name))? {
                    Some(bytes) => add(name, &bytes),
                    None => add("without", name.as_bytes()),
                }
            }
        }
        if git_dir.is_dir() {
            inner = Some((git_dir, common));
        }
    }
    let print = hash.finalize();
    Ok((print.iter().map(|b| format!("{b:02x}")).collect(), inner))
}

/// What the file system calls this object, itself and not what a link leads to.
fn object(path: &Path) -> Result<String, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    #[cfg(unix)]
    let number = std::os::unix::fs::MetadataExt::ino(&meta);
    #[cfg(not(unix))]
    let number = 0u64;
    let link = fs::read_link(path).map(|to| key(&to)).unwrap_or_default();
    Ok(format!(
        "{:?} {number} {:?} {link}",
        meta.file_type(),
        meta.created().ok()
    ))
}

/// A small file's bytes, `None` when it is not there.
fn read(path: &Path) -> Result<Option<Vec<u8>>, String> {
    use std::io::Read as _;
    let fail = |error: std::io::Error| format!("{}: {error}", path.display());
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(fail(error)),
    };
    if !meta.is_file() || meta.len() > MAX_FILE {
        return Err(format!("{} is not a small file", path.display()));
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_FILE).read_to_end(&mut bytes))
        .map_err(fail)?;
    Ok(Some(bytes))
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::{grant, inspect, TrustScope};
    use super::*;
    use crate::test_support::{git_in, trust_repo};

    /// `repo` with a nested repository `old` that its index lists, and a linked worktree.
    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, linked) = (tmp.path().join("repo"), tmp.path().join("linked"));
        fs::create_dir(&repo).unwrap();
        git_in(&repo, &["init", "-q", "-b", "main"]);
        fs::write(repo.join("f"), "1\n").unwrap();
        nest(&repo, "old");
        git_in(&repo, &["add", "."]);
        git_in(&repo, &["commit", "-q", "-m", "one"]);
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
        let (repo, linked) = (repo.canonicalize().unwrap(), linked.canonicalize().unwrap());
        trust_repo(&repo);
        (tmp, repo, linked)
    }

    fn nest(repo: &Path, name: &str) {
        let nested = repo.join(name);
        fs::create_dir_all(&nested).unwrap();
        git_in(&nested, &["init", "-q", "-b", "main"]);
        git_in(&nested, &["commit", "-q", "--allow-empty", "-m", "x"]);
    }

    fn git_runs(dir: &Path) -> Result<(), String> {
        let by_git = crate::engine::git_cli::git_text(dir, &["status", "--porcelain"]);
        let in_process = crate::engine::gix_pool::open_repo(dir, "test");
        assert_eq!(by_git.is_ok(), in_process.is_ok(), "{by_git:?}");
        by_git.map(|_| ()).map_err(CommandError::into_message)
    }

    fn approve(dir: &Path) -> Result<(), String> {
        let path = dir.to_str().unwrap();
        let preview = inspect(path).unwrap();
        grant(path, &preview.identity, true).map_err(CommandError::into_message)
    }

    #[test]
    fn what_a_session_adds_waits_for_a_person_and_nothing_else_does() {
        let (_tmp, repo, linked) = fixture();
        git_runs(&repo).unwrap();
        begin(&repo).expect("the first session finds a clean state");
        begin(&linked).expect("and so does one in a worktree");
        git_runs(&repo).expect("what was there before stays usable");
        nest(&repo, "loose");
        git_runs(&repo).expect("git does not enter one the index does not list");

        for checkout in [&repo, &linked] {
            nest(checkout, "added");
            git_in(checkout, &["add", "added"]);
            let error = git_runs(checkout).expect_err("a person has to look");
            for part in ["added", "Nothing was deleted", "your own terminal"] {
                assert!(error.contains(part), "{part}: {error}");
            }
            let preview = inspect(checkout.to_str().unwrap()).unwrap();
            assert_eq!(preview.scope, TrustScope::None);
            assert!(preview.not_inert.unwrap().contains("added"));
            // A second session does not make it part of the list.
            let refused = begin(checkout).unwrap_err();
            assert!(refused.contains("added"), "{refused}");
            assert!(git_runs(checkout).is_err());
            assert!(checkout.join("added/.git").exists());
        }
        approve(&repo).unwrap();
        git_runs(&repo).expect("approved");
        assert!(git_runs(&linked).is_err(), "each checkout is looked at");
        approve(&linked).unwrap();
        git_runs(&linked).unwrap();
        begin(&repo).unwrap();
    }

    #[test]
    fn approving_accepts_only_what_was_shown() {
        let (_tmp, repo, _) = fixture();
        begin(&repo).unwrap();
        nest(&repo, "shown");
        git_in(&repo, &["add", "shown"]);
        let path = repo.to_str().unwrap();
        let preview = inspect(path).unwrap();
        nest(&repo, "later");
        git_in(&repo, &["add", "later"]);
        let error = grant(path, &preview.identity, true).unwrap_err();
        assert!(error.message().contains("changed while"), "{error:?}");
        assert!(git_runs(&repo).unwrap_err().contains("later"));
        let asked = std::cell::RefCell::new(String::new());
        super::super::grant_confirmed(path, &preview.identity, &|_, text| {
            *asked.borrow_mut() = text.to_owned();
            true
        })
        .unwrap();
        for part in [
            "shown",
            "later",
            "accepts what is listed",
            "your own terminal",
        ] {
            assert!(asked.borrow().contains(part), "{part}: {}", asked.borrow());
        }
        git_runs(&repo).unwrap();
    }

    #[test]
    fn another_repository_in_the_place_of_a_known_one_is_new() {
        type Change = (&'static str, fn(&Path));
        let changes: [Change; 6] = [
            ("made again", |old| {
                fs::rename(old.join(".git"), old.parent().unwrap().join("kept")).unwrap();
                git_in(old, &["init", "-q", "-b", "main"]);
            }),
            ("a file", |old| {
                let kept = old.parent().unwrap().join("kept");
                fs::rename(old.join(".git"), &kept).unwrap();
                fs::write(old.join(".git"), format!("gitdir: {}\n", kept.display())).unwrap();
            }),
            ("a link", |old| {
                let kept = old.parent().unwrap().join("kept");
                fs::rename(old.join(".git"), &kept).unwrap();
                std::os::unix::fs::symlink(&kept, old.join(".git")).unwrap();
            }),
            ("the folder above", |old| {
                let kept = old.parent().unwrap().join("kept");
                fs::rename(old, &kept).unwrap();
                fs::create_dir(old).unwrap();
                fs::rename(kept.join(".git"), old.join(".git")).unwrap();
            }),
            ("its settings", |old| {
                git_in(old, &["config", "user.nickname", "n"]);
            }),
            ("one inside it", |old| {
                nest(old, "deeper");
                git_in(old, &["add", "deeper"]);
            }),
        ];
        for (what, change) in changes {
            let (_tmp, repo, _) = fixture();
            begin(&repo).unwrap();
            change(&repo.join("old"));
            let error = git_runs(&repo).expect_err(what);
            assert!(error.contains("old"), "{what}: {error}");
        }
        // One that is gone, or that comes back as it was, is not.
        let (_tmp, repo, _) = fixture();
        begin(&repo).unwrap();
        fs::rename(repo.join("old/.git"), repo.join("kept")).unwrap();
        git_runs(&repo).unwrap();
        fs::rename(repo.join("kept"), repo.join("old/.git")).unwrap();
        git_runs(&repo).unwrap();
    }

    /// A worktree has the folder and no `.git` until someone makes one, and macOS takes any
    /// spelling of it.
    #[test]
    fn an_empty_listed_folder_that_gets_a_git_entry_is_new() {
        for name in [".git", ".GIT"] {
            let (tmp, _repo, linked) = fixture();
            begin(&linked).unwrap();
            git_runs(&linked).unwrap();
            let elsewhere = tmp.path().join("elsewhere");
            fs::create_dir(&elsewhere).unwrap();
            fs::write(
                linked.join("old").join(name),
                format!("gitdir: {}", elsewhere.display()),
            )
            .unwrap();
            let same_to_the_file_system = linked.join("old/.git").exists();
            assert_eq!(
                git_runs(&linked).is_err(),
                same_to_the_file_system,
                "{name}"
            );
        }
    }

    #[test]
    fn what_cannot_be_checked_is_refused() {
        let store = persistent_root().unwrap();
        let list_of = |repo: &Path| record_path(&store, &repo.join(".git"), LIST);
        // An index that does not hold every entry, or is not one.
        for (what, hint) in [("split", "--no-split-index"), ("junk", "index")] {
            let (_tmp, repo, _) = fixture();
            begin(&repo).unwrap();
            match what {
                "split" => git_in(&repo, &["update-index", "--split-index"]),
                _ => fs::write(repo.join(".git/index"), "junk").unwrap(),
            }
            let error = git_runs(&repo).expect_err(what);
            assert!(error.contains(hint), "{what}: {error}");
            assert!(begin(&repo).is_err());
            assert!(approve(&repo).is_err(), "nothing to approve: {what}");
            assert!(git_runs(&repo).is_err());
        }
        // Paths outside a sparse checkout are in the index and are read.
        let (_tmp, repo, _) = fixture();
        git_in(&repo, &["update-index", "--skip-worktree", "f"]);
        begin(&repo).unwrap();
        git_runs(&repo).unwrap();
        // The list, after a session.
        for damage in ["", "{}", "gone"] {
            let (_tmp, repo, _) = fixture();
            begin(&repo).unwrap();
            match damage {
                "gone" => fs::remove_file(list_of(&repo)).unwrap(),
                text => fs::write(list_of(&repo), text).unwrap(),
            }
            let error = git_runs(&repo).expect_err(damage);
            assert!(error.contains("list of nested repositories"), "{error}");
            assert!(begin(&repo).is_err(), "a session does not write a new one");
            approve(&repo).unwrap();
            git_runs(&repo).unwrap();
        }
        // A session that cannot see the index does not start at all.
        let (_tmp, repo, _) = fixture();
        git_in(&repo, &["update-index", "--split-index"]);
        assert!(begin(&repo).is_err());
        git_runs(&repo).expect("a repository that had no session is left alone");
    }

    #[test]
    fn committing_everything_does_not_take_in_a_nested_repository() {
        let (_tmp, repo, _) = fixture();
        begin(&repo).unwrap();
        nest(&repo, "added");
        fs::write(repo.join("f"), "2\n").unwrap();
        let head = fs::read(repo.join(".git/refs/heads/main")).unwrap();
        let error = crate::engine::GitWriter::quick_commit_with_session(
            repo.to_str().unwrap(),
            "all",
            crate::engine::git_writer::SecretPolicy::Enforce,
            false,
            None,
        )
        .expect_err("it would add the nested repository");
        assert_eq!(
            fs::read(repo.join(".git/refs/heads/main")).unwrap(),
            head,
            "nothing is committed: {error:?}"
        );
        assert!(git_runs(&repo).unwrap_err().contains("added"));
    }
}
