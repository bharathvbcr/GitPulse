// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::storage::hygiene::{
    execute, execute_with_profile, prepare, prepare_with_activity, requires_user_confirmation,
};
use std::fs;

struct Repo {
    _temp: tempfile::TempDir,
    /// The folder the repository is in, as the cleaner's root.
    root: PathBuf,
    path: PathBuf,
    cache: PathBuf,
}

/// A repository with the cache folder as 0.2.0-beta.2 left it.
fn beta_repo() -> Repo {
    let temp = tempfile::tempdir().unwrap();
    let root = canonicalize_plain(temp.path()).unwrap();
    let path = root.join("app");
    fs::create_dir(&path).unwrap();
    crate::engine::git_cli::git_global(&["init", "-q", path.to_str().unwrap()]).unwrap();
    crate::test_support::trust_repo(&path);
    let cache = path.join(".git").join("gitpulse").join("build-cache");
    for (name, bytes) in [
        ("blobs/b3/b3_one", 4096),
        ("direct/ab/abcd.json", 100),
        ("stats.json", 2),
        ("compilers.json", 2),
    ] {
        let file = cache.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, vec![b' '; bytes]).unwrap();
    }
    fs::write(path.join(".git/gitpulse/campaign.json"), "{}").unwrap();
    Repo {
        _temp: temp,
        root,
        path,
        cache,
    }
}

fn target(cache: &Path) -> String {
    format!("{TARGET_PREFIX}{}", cache.display())
}

fn under(root: &Path) -> Selection {
    Selection {
        roots: vec![root.to_owned()],
        excludes: vec![],
    }
}

fn no_folders() -> Result<Selection, CommandError> {
    Ok(Selection::default())
}

#[test]
fn a_cache_left_by_a_beta_is_listed_once_with_its_size_and_only_for_a_person() {
    let _serial = crate::storage::hygiene::tests::serial();
    let repo = beta_repo();
    let own = repo.path.to_str().unwrap();

    // On screen, under the cleaner's folders, and both.
    for rows in [
        entries(Some(own), no_folders()),
        entries(None, Ok(under(&repo.root))),
        entries(Some(own), Ok(under(&repo.root))),
    ] {
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].id, target(&repo.cache));
        assert_eq!(rows[0].label, "Old compiler cache of app");
        assert_eq!(rows[0].bytes, Some(4200));
        // This version is itself a 0.2.0-beta.2 and keeps no such cache.
        assert!(rows[0].note.contains("an early build of 0.2.0-beta.2"));
        assert!(rows[0].confirm_only && rows[0].action.is_some() && rows[0].error.is_none());
        assert!(requires_user_confirmation(&rows[0].id));
    }
    assert!(repo.cache.is_dir(), "listing removes nothing");
}

#[test]
fn a_repository_without_an_old_cache_has_no_row_and_a_failed_look_has_one() {
    let _serial = crate::storage::hygiene::tests::serial();
    let repo = beta_repo();
    fs::remove_dir_all(&repo.cache).unwrap();
    assert!(entries(repo.path.to_str(), Ok(under(&repo.root))).is_empty());

    let rows = entries(None, Err(CommandError::from("no policy")));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].error.as_deref(), Some("no policy"));
    assert!(rows[0].action.is_none());
}

#[test]
fn a_confirmed_removal_takes_the_cache_and_nothing_beside_it() {
    let _serial = crate::storage::hygiene::tests::serial();
    let repo = beta_repo();
    let own = repo.path.to_str().unwrap();
    let plan = prepare(own, &target(&repo.cache), 30).unwrap();
    assert_eq!((plan.scope.as_str(), plan.bytes), (SCOPE, 4200));
    assert!(repo.cache.is_dir(), "a preview removes nothing");

    let asked = std::cell::RefCell::new(Vec::new());
    let mut gated = None;
    let (_, outcome) = execute_with_profile(
        own,
        &plan.id,
        |argv, path| {
            gated = Some((argv.is_none(), path.to_owned()));
            Ok(())
        },
        |_| Ok(()),
        || Err("no profile is needed".into()),
        |title, message| {
            asked.borrow_mut().push(format!("{title} {message}"));
            true
        },
    )
    .unwrap();

    assert!(outcome.success, "{}", outcome.message);
    assert_eq!((outcome.bytes_before, outcome.bytes_after), (4200, Some(0)));
    assert_eq!(
        gated,
        Some((true, repo.cache.to_string_lossy().into_owned()))
    );
    assert_eq!(asked.borrow().len(), 1);
    assert!(
        asked.borrow()[0].contains("build-cache") && asked.borrow()[0].contains(WARNING),
        "{asked:?}"
    );
    assert!(!repo.cache.exists());
    assert!(repo.path.join(".git/gitpulse/campaign.json").is_file());
    assert!(repo.path.join(".git/HEAD").is_file());
}

#[test]
fn without_the_persons_answer_nothing_is_removed() {
    let _serial = crate::storage::hygiene::tests::serial();
    let repo = beta_repo();
    let own = repo.path.to_str().unwrap();
    let plan = prepare_with_activity(own, &target(&repo.cache), 30, |_| Ok(())).unwrap();
    // The way the steward and every scheduled run take: they cannot ask.
    let refused = execute(own, &plan.id, |_, _| -> Result<(), CommandError> {
        panic!("the gate is not reached")
    });
    assert!(refused.err().unwrap().message().contains("declined"));
    assert!(repo.cache.join("blobs/b3/b3_one").is_file());
}

#[test]
fn only_an_old_cache_of_a_repository_the_person_chose_can_be_named() {
    let (repo, other) = (beta_repo(), beta_repo());
    let text = |path: &Path| path.to_string_lossy().into_owned();
    let asked = |target: &str, selection: Selection| resolve(&repo.path, target, || Ok(selection));

    assert_eq!(
        asked(&text(&repo.cache), Selection::default()).unwrap(),
        repo.cache
    );
    assert_eq!(
        asked(&text(&other.cache), under(&other.root)).unwrap(),
        other.cache
    );
    assert!(asked(&text(&other.cache), Selection::default()).is_err());
    let left_out = Selection {
        excludes: vec![other.path.clone()],
        ..under(&other.root)
    };
    assert!(asked(&text(&other.cache), left_out).is_err());

    // A folder of that name that is in no Git folder, and spellings around it.
    let plain = repo.root.join("gitpulse/build-cache");
    fs::create_dir_all(&plain).unwrap();
    for bad in [
        text(&plain),
        text(&repo.path.join(".git")),
        text(&repo.path.join(".git/gitpulse")),
        text(&repo.path.join(".git/x/../gitpulse/build-cache")),
        "gitpulse/build-cache".into(),
        String::new(),
    ] {
        assert!(asked(&bad, under(&repo.root)).is_err(), "{bad}");
    }
}

#[cfg(unix)]
#[test]
fn a_link_in_the_place_of_the_cache_is_neither_listed_nor_followed() {
    let _serial = crate::storage::hygiene::tests::serial();
    let (repo, other) = (beta_repo(), beta_repo());
    fs::remove_dir_all(&repo.cache).unwrap();
    std::os::unix::fs::symlink(&other.cache, &repo.cache).unwrap();
    assert!(entries(repo.path.to_str(), no_folders()).is_empty());
    let named = repo.cache.to_string_lossy();
    assert!(resolve(&repo.path, &named, || Ok(under(&repo.root))).is_err());
    assert!(other.cache.join("stats.json").is_file());
}
