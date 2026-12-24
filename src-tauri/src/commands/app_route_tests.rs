// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a click asks the harness: a command Waylode built goes there as its own.
//! The stand-in refuses the same words when they come without that mark, as
//! `manvi` does.

use super::*;
use crate::harness::host_route::tests::sent::{
    recorder_unless, requests, HOST_ACTION, NOT_AN_AGENTS,
};
use crate::harness::sidecar::{bind_test_binary, test_serial};
use crate::test_support::git_in;

#[test]
fn stashing_asks_as_the_app_and_keeps_the_changes() {
    let serial = test_serial();
    let dir = crate::test_support::git_repo();
    let repo = dir.path();
    std::fs::write(repo.join("tracked.txt"), "before\n").unwrap();
    git_in(repo, &["add", "tracked.txt"]);
    git_in(repo, &["commit", "-q", "-m", "tracked"]);
    std::fs::write(repo.join("tracked.txt"), "after\n").unwrap();
    std::fs::write(repo.join("new.txt"), "new\n").unwrap();
    crate::test_support::trust_repo(repo);
    let harness = tempfile::tempdir().unwrap();
    let _bound = bind_test_binary(
        &serial,
        recorder_unless(harness.path(), NOT_AN_AGENTS, "\"host_argv\"", HOST_ACTION),
    );

    tauri::async_runtime::block_on(cmd_stash_save(
        repo.to_string_lossy().into_owned(),
        Some("half done".to_string()),
        Some(StashSaveOptions {
            include_untracked: true,
            ..Default::default()
        }),
    ))
    .expect("the person's own stash");

    let sent: Vec<_> = requests(harness.path())
        .into_iter()
        .filter(|r| {
            r["command"]
                .as_str()
                .is_some_and(|c| c.starts_with("git stash "))
        })
        .collect();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(
        sent[0]["host_argv"],
        serde_json::json!(["git", "stash", "push", "-u", "-m", "half done"]),
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("tracked.txt")).unwrap(),
        "before\n"
    );
    assert!(!repo.join("new.txt").exists());
    let entries = crate::engine::stash::list(&repo.to_string_lossy()).unwrap();
    assert_eq!(entries.entries.len(), 1);
}

#[test]
fn clearing_the_stash_list_and_bringing_it_back_asks_as_the_app() {
    let serial = test_serial();
    let dir = crate::test_support::git_repo();
    let repo = dir.path();
    git_in(repo, &["config", "user.name", "Tester"]);
    git_in(repo, &["config", "user.email", "tester@example.com"]);
    std::fs::write(repo.join("tracked.txt"), "before\n").unwrap();
    git_in(repo, &["add", "tracked.txt"]);
    git_in(repo, &["commit", "-q", "-m", "tracked"]);
    std::fs::write(repo.join("tracked.txt"), "after\n").unwrap();
    git_in(repo, &["stash", "push", "-q", "-m", "half done"]);
    crate::test_support::trust_repo(repo);
    let path = repo.to_string_lossy().into_owned();
    let before = crate::engine::stash::list(&path).unwrap().entries;
    let harness = tempfile::tempdir().unwrap();
    let _bound = bind_test_binary(
        &serial,
        recorder_unless(harness.path(), NOT_AN_AGENTS, "\"host_argv\"", HOST_ACTION),
    );

    let oids = vec![before[0].oid.clone()];
    let cleared = tauri::async_runtime::block_on(cmd_stash_clear(path.clone(), oids))
        .expect("the clearing")
        .output;
    assert!(crate::engine::stash::list(&path)
        .unwrap()
        .entries
        .is_empty());
    tauri::async_runtime::block_on(cmd_stash_bring_back(path.clone(), cleared.backup))
        .expect("bringing it back");
    assert_eq!(crate::engine::stash::list(&path).unwrap().entries, before);

    let marked: Vec<String> = requests(harness.path())
        .iter()
        .filter_map(|r| r["host_argv"].as_array())
        .map(|argv| format!("{} {}", argv[1], argv[2]).replace('"', ""))
        .collect();
    assert!(marked[0].starts_with("commit-tree "), "{marked:?}");
    assert!(marked[1].starts_with("update-ref refs/gitpulse/stash-backup/"));
    assert_eq!(marked[2..], ["update-ref --no-deref", "stash store"]);
}
