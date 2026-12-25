// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

pub(super) fn profile() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workbench.sqlite");
    (dir, path)
}

fn untrusted_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    // `git_in` trusts a repository it `init`s; a leading global option keeps
    // this one untrusted, which is the state under test.
    crate::test_support::git_in(dir.path(), &["--no-pager", "init", "-q"]);
    dir
}

pub(super) fn git_repo() -> tempfile::TempDir {
    crate::test_support::git_repo()
}

pub(super) fn registered(store: &Store, repo: &tempfile::TempDir) -> Value {
    let local = resolve(repo.path().to_str().unwrap()).unwrap();
    register(store, &local, &fresh_id("repo"), &fresh_id("intake")).unwrap()["repository"].clone()
}

pub(super) fn task(key: &str, title: &str) -> ExternalTask {
    ExternalTask {
        key: key.into(),
        title: title.into(),
        ..ExternalTask::default()
    }
}

pub(super) fn items(store: &Store, repository: &Value) -> Vec<Value> {
    let page = query(
        store,
        "items.list",
        &json!({"repository_id": repository["id"], "limit": 200}).to_string(),
    )
    .unwrap();
    page["items"].as_array().unwrap().clone()
}

#[test]
fn item_ids_are_stable_distinct_and_valid_store_ids() {
    let a = item_id("repo-1", "gp-x");
    assert_eq!(a, item_id("repo-1", "gp-x"));
    assert_ne!(
        a,
        item_id("repo-2", "gp-x"),
        "the same key in another repository is another task"
    );
    assert_ne!(a, item_id("repo-1", "gp-y"));
    // The separator keeps (ab, c) and (a, bc) apart.
    assert_ne!(item_id("ab", "c"), item_id("a", "bc"));
    assert!(a.len() <= 128 && a.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
}

#[test]
fn already_exists_names_the_card_and_both_ways_forward() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = git_repo();
    let repo_path = repo.path().to_str().unwrap();
    let first = add_task(&store, repo_path, task("gp-dup", "Alpha card"), false, &[]).unwrap();
    let item_id = first["item_id"].as_str().unwrap().to_string();

    let error = add_task(&store, repo_path, task("gp-dup", "Alpha card"), false, &[]).unwrap_err();
    assert_eq!(error.code, "already_exists", "{}", error.message);
    let m = &error.message;
    assert!(m.contains("Alpha card"), "title: {m}");
    assert!(m.contains(&item_id), "item id: {m}");
    assert!(m.contains(first["status"].as_str().unwrap()), "status: {m}");
    assert!(m.contains("overwrite: true"), "{m}");
    assert!(m.contains("different task_id"), "{m}");
    assert_eq!(items(&store, &registered(&store, &repo)).len(), 1);
}

#[test]
fn due_dates_are_calendar_checked() {
    let noon = |days: i64| Some(days * 86_400 + 43_200);
    assert_eq!(parse_due(Some("1970-01-01")).unwrap(), noon(0));
    assert_eq!(parse_due(Some("2000-03-01")).unwrap(), noon(11_017));
    assert_eq!(parse_due(Some("2024-02-29")).unwrap(), noon(19_782));
    assert_eq!(parse_due(Some("1775000000")).unwrap(), Some(1_775_000_000));
    for absent in [None, Some(""), Some("none"), Some("None"), Some("  ")] {
        assert_eq!(parse_due(absent).unwrap(), None);
    }
    for bad in [
        "2025-02-29",
        "2026-13-01",
        "2026-00-10",
        "2026-04-31",
        "1969-12-31",
        "next week",
        "2026-4-1",
        "99999999999999999999",
        "-5",
    ] {
        assert!(parse_due(Some(bad)).is_err(), "{bad}");
    }
}

#[test]
fn placement_is_idempotent_and_replace_keeps_board_placement() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = git_repo();
    let repository = registered(&store, &repo);

    let first = place(&store, &repository, &task("gp-a", "Alpha"), false, 10).unwrap();
    assert_eq!(first.outcome, Outcome::Created);
    let again = place(
        &store,
        &repository,
        &task("gp-a", "Alpha renamed"),
        false,
        20,
    )
    .unwrap();
    assert_eq!(again.outcome, Outcome::AlreadyPresent);
    assert_eq!(items(&store, &repository).len(), 1);

    // Someone drags it to another column position on the board.
    let mut moved = again.item.unwrap();
    let mut write = moved.as_object().unwrap().clone();
    for key in ["revision", "updated_at", "completed_at", "locked_fields"] {
        write.remove(key);
    }
    write.insert("position".into(), json!(999));
    write.insert("expected_revision".into(), moved["revision"].clone());
    write.insert("request_id".into(), json!("move-1"));
    if write["due_at"].is_null() {
        write.remove("due_at");
    }
    moved = query(&store, "items.put", &Value::Object(write).to_string()).unwrap()["item"].clone();
    assert_eq!(moved["position"], 999);

    let replaced = place(
        &store,
        &repository,
        &task("gp-a", "Alpha renamed"),
        true,
        20,
    )
    .unwrap();
    assert_eq!(replaced.outcome, Outcome::Updated);
    let item = replaced.item.unwrap();
    assert_eq!(item["title"], "Alpha renamed");
    assert_eq!(
        item["position"], 999,
        "replace changes content, never where the card sits"
    );
    let same = place(
        &store,
        &repository,
        &task("gp-a", "Alpha renamed"),
        true,
        20,
    )
    .unwrap();
    assert_eq!(
        same.outcome,
        Outcome::Unchanged,
        "an identical replace writes nothing"
    );
}

#[test]
fn a_task_deleted_on_the_board_stays_deleted() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = git_repo();
    let repository = registered(&store, &repo);
    let placed = place(&store, &repository, &task("gp-gone", "Gone"), false, 1).unwrap();
    let revision = placed.item.unwrap()["revision"].as_i64().unwrap();
    query(
        &store,
        "items.delete",
        &json!({"id": placed.item_id, "expected_revision": revision, "request_id": "del"})
            .to_string(),
    )
    .unwrap();
    // This pins the store's wording that `place` relies on.
    let again = place(&store, &repository, &task("gp-gone", "Gone"), false, 1).unwrap();
    assert_eq!(again.outcome, Outcome::DeletedOnBoard);
    assert!(items(&store, &repository).is_empty());
}

#[test]
fn an_exported_board_brief_imported_back_finds_its_original() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = git_repo();
    let repository = registered(&store, &repo);
    let original = place(&store, &repository, &task("gp-orig", "Original"), false, 1).unwrap();
    // Copy saved brief writes `Task: <item id>`; the key is the board's own id.
    let back = place(
        &store,
        &repository,
        &task(&original.item_id, "Original"),
        false,
        2,
    )
    .unwrap();
    assert_eq!(back.outcome, Outcome::AlreadyPresent);
    assert_eq!(back.item_id, original.item_id);
    assert_eq!(items(&store, &repository).len(), 1);

    // With replace, the board id is the task to update — never a twin of it.
    let replaced = place(
        &store,
        &repository,
        &task(&original.item_id, "Original, with the merged work"),
        true,
        3,
    )
    .unwrap();
    assert_eq!(replaced.outcome, Outcome::Updated);
    assert_eq!(replaced.item_id, original.item_id);
    assert_eq!(
        replaced.item.unwrap()["title"],
        "Original, with the merged work"
    );
    assert_eq!(items(&store, &repository).len(), 1);
}

#[test]
fn title_words_keep_what_a_title_is_about() {
    let words = super::title_words("Fix: the DevMap resolver drops calls into other crates");
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    assert_eq!(
        words,
        vec!["call", "crate", "devmap", "drop", "other", "resolver"]
    );
    // Too short, generic, or only digits-and-noise: nothing to match on.
    assert!(super::title_words("Task 12").is_empty());
    assert!(super::title_words("Add support for it").is_empty());
    // "status" and "class" keep their s; "process" is not "proces".
    let kept = super::title_words("status class process");
    assert!(kept.contains("status") && kept.contains("class") && kept.contains("process"));
}

#[test]
fn invalid_fields_are_named_and_bounds_include_folded_sections() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = git_repo();
    let repository = registered(&store, &repo);
    let cases: Vec<(ExternalTask, &str)> = vec![
        (
            ExternalTask {
                status: Some("someday".into()),
                ..task("k", "T")
            },
            "unknown status",
        ),
        (
            ExternalTask {
                severity: Some("apocalyptic".into()),
                ..task("k", "T")
            },
            "unknown severity",
        ),
        (
            ExternalTask {
                priority: Some(7),
                ..task("k", "T")
            },
            "out of range",
        ),
        (
            ExternalTask {
                due: Some("soon".into()),
                ..task("k", "T")
            },
            "YYYY-MM-DD",
        ),
        (task("k", "two\nlines"), "control character"),
        (task("../k", "T"), "task key"),
        (task("k", &"x".repeat(301)), "301 characters"),
        (
            ExternalTask {
                labels: vec!["l".repeat(129)],
                ..task("k", "T")
            },
            "labels",
        ),
        (
            ExternalTask {
                description: "d".repeat(file_tasks::MAX_TASK_DESCRIPTION - 10),
                planned_files: vec!["src/lib.rs".into()],
                ..task("k", "T")
            },
            "description with planned files",
        ),
    ];
    for (bad, needle) in cases {
        let error = place(&store, &repository, &bad, false, 1)
            .err()
            .expect(needle);
        assert_eq!(error.code, "invalid_input");
        assert!(
            error.message.contains(needle),
            "{needle}: {}",
            error.message
        );
    }
    assert!(items(&store, &repository).is_empty());
}

#[test]
fn add_refuses_an_untrusted_repository_and_a_bad_request_registers_nothing() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let untrusted = untrusted_repo();
    let error = add_task(
        &store,
        untrusted.path().to_str().unwrap(),
        task("gp-a", "A"),
        false,
        &[],
    )
    .unwrap_err();
    assert_eq!(error.code, "untrusted_repository");

    let trusted = git_repo();
    let error = add_task(
        &store,
        trusted.path().to_str().unwrap(),
        task("gp-a", ""),
        false,
        &[],
    )
    .unwrap_err();
    assert_eq!(error.code, "invalid_input");
    let repos: Value =
        serde_json::from_str(&store.workbench_request("repositories.list", "{}").unwrap()).unwrap();
    assert_eq!(
        repos["total"], 0,
        "neither refusal left a repository behind"
    );
}

#[test]
fn a_linked_worktree_files_under_the_same_repository() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = untrusted_repo();
    crate::test_support::git_in(
        repo.path(),
        &["commit", "-q", "--allow-empty", "-m", "init"],
    );
    crate::test_support::git_in(repo.path(), &["worktree", "add", "-q", "wt"]);
    crate::test_support::trust_repo(repo.path());
    let worktree = repo.path().join("wt");
    let from_worktree = add_task(
        &store,
        worktree.to_str().unwrap(),
        task("gp-wt", "From a worktree"),
        false,
        &[],
    )
    .unwrap();
    let main = registered(&store, &repo);
    assert_eq!(from_worktree["repository"]["id"], main["id"]);
    assert_eq!(items(&store, &main).len(), 1);
}

/// Many writers on one profile, each with its own connection — the shape of
/// several agents filing at once while the board is open.
#[test]
fn concurrent_writers_never_duplicate_or_lose_a_task() {
    let (_dir, path) = profile();
    let repo = git_repo();
    let repo_path = repo.path().to_str().unwrap().to_string();
    // The profile's tables are built, and migrated, by its first request. A
    // second handle arriving while that is under way meets a schema that is
    // not yet current and is refused (`schema_upgrade_required`), because a
    // reader never upgrades; that is dc-store's creation race and not what
    // this test is about, so the profile exists before the writers start.
    Store::open(&path)
        .unwrap()
        .workbench_request("repositories.list", "{}")
        .unwrap();
    let threads = 16;
    let keys = 25;
    let handles: Vec<_> = (0..threads)
        .map(|worker| {
            let path = path.clone();
            let repo_path = repo_path.clone();
            std::thread::spawn(move || {
                let store = Store::open(&path).unwrap();
                let mut outcomes = Vec::new();
                for i in 0..keys {
                    // Every worker races on every key, in a different order.
                    let k = (i * 7 + worker) % keys;
                    // `board_changed` is the store saying the board moved
                    // under this writer's scan, which sixteen writers filing
                    // at once make routine. The documented answer is to call
                    // again, so a writer does, a bounded number of times.
                    let mut tries = 0;
                    let outcome = loop {
                        tries += 1;
                        match add_task(
                            &store,
                            &repo_path,
                            task(&format!("gp-{k}"), &format!("Task {k}")),
                            false,
                            &[],
                        ) {
                            Ok(v) => break v["outcome"].as_str().unwrap().to_string(),
                            Err(e) if e.code == "board_changed" && tries < 200 => continue,
                            Err(e) => break e.code,
                        }
                    };
                    outcomes.push(outcome);
                }
                outcomes
            })
        })
        .collect();
    let outcomes: Vec<String> = handles
        .into_iter()
        .flat_map(|h| h.join().unwrap())
        .collect();
    let created = outcomes.iter().filter(|o| *o == "created").count();
    let refused = outcomes.iter().filter(|o| *o == "already_exists").count();
    assert_eq!(created, keys, "{outcomes:?}");
    assert_eq!(
        refused,
        threads * keys - keys,
        "every other attempt is a refusal, never an error: {outcomes:?}"
    );
    let store = Store::open(&path).unwrap();
    let repos: Value =
        serde_json::from_str(&store.workbench_request("repositories.list", "{}").unwrap()).unwrap();
    assert_eq!(
        repos["total"], 1,
        "racing first registrations converge on one repository"
    );
    assert_eq!(items(&store, &repos["items"][0]).len(), keys);
}

#[test]
fn import_places_briefs_in_priority_order_and_accounts_for_every_file() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = git_repo();
    let tasks = repo.path().join("tasks");
    std::fs::create_dir(&tasks).unwrap();
    for (name, priority) in [("c-low", 3), ("a-urgent", 0), ("b-high", 1)] {
        std::fs::write(
            tasks.join(format!("{name}.md")),
            format!("---\ntitle: {name}\npriority: {priority}\n---\n"),
        )
        .unwrap();
    }
    std::fs::write(tasks.join("z-bad.md"), "no title").unwrap();
    let report = import_briefs(&store, repo.path().to_str().unwrap(), None, false).unwrap();
    assert!(!report.ok);
    assert_eq!(
        (report.found, report.read, report.created, report.invalid),
        (4, 4, 3, 1)
    );
    let repository = registered(&store, &repo);
    let mut board = items(&store, &repository);
    board.sort_by_key(|i| i["position"].as_i64().unwrap());
    let order: Vec<&str> = board.iter().map(|i| i["title"].as_str().unwrap()).collect();
    assert_eq!(order, ["a-urgent", "b-high", "c-low"]);

    // A file edit is not applied without replace, and is with it.
    std::fs::write(
        tasks.join("b-high.md"),
        "---\ntitle: b-high edited\npriority: 1\n---\n",
    )
    .unwrap();
    std::fs::remove_file(tasks.join("z-bad.md")).unwrap();
    let report = import_briefs(&store, repo.path().to_str().unwrap(), None, false).unwrap();
    assert!(report.ok);
    assert_eq!((report.created, report.already_present), (0, 3));
    let report = import_briefs(&store, repo.path().to_str().unwrap(), None, true).unwrap();
    assert_eq!((report.updated, report.unchanged), (1, 2));
}

#[test]
fn importing_an_empty_or_missing_folder_registers_nothing() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = git_repo();
    let report = import_briefs(&store, repo.path().to_str().unwrap(), None, false).unwrap();
    assert!(!report.directory_exists && report.ok && report.repository.is_null());
    let repos: Value =
        serde_json::from_str(&store.workbench_request("repositories.list", "{}").unwrap()).unwrap();
    assert_eq!(repos["total"], 0);
}

/// The board opening a repository while an agent files into it: both see no
/// record and both register. Released together by a barrier so the window
/// between the read and the write is actually hit, round after round.
#[test]
fn racing_first_registrations_converge_on_one_record() {
    let (_dir, path) = profile();
    Store::open(&path).unwrap();
    for _round in 0..12 {
        let repo = git_repo();
        let repo_path = repo.path().to_str().unwrap().to_string();
        let threads = 8;
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(threads));
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                let (path, repo_path, barrier) = (path.clone(), repo_path.clone(), barrier.clone());
                std::thread::spawn(move || {
                    let store = Store::open(&path).unwrap();
                    let local = resolve(&repo_path).unwrap();
                    barrier.wait();
                    register(&store, &local, &fresh_id("repo"), &fresh_id("intake"))
                        .map(|v| v["repository"]["id"].clone())
                })
            })
            .collect();
        let ids: Vec<Value> = handles
            .into_iter()
            .map(|h| h.join().unwrap().expect("every racer gets the record"))
            .collect();
        assert!(ids.windows(2).all(|w| w[0] == w[1]), "{ids:?}");
    }
}

/// An item already sitting at this repository's derived id but linked to
/// another repository is not this task, whatever made it collide.
#[test]
fn an_item_at_the_derived_id_that_belongs_elsewhere_is_never_replaced() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let (mine, theirs) = (git_repo(), git_repo());
    let (mine, theirs) = (registered(&store, &mine), registered(&store, &theirs));
    let squatted = item_id(mine["id"].as_str().unwrap(), "gp-k");
    let input = json!({
        "id": squatted, "request_id": "squat", "expected_revision": 0, "title": "Not yours",
        "repository_ids": [theirs["id"]], "primary_repository_id": theirs["id"], "position": 0,
    });
    query(&store, "items.put", &input.to_string()).unwrap();
    for replace in [false, true] {
        let error = place(&store, &mine, &task("gp-k", "Mine"), replace, 1)
            .err()
            .expect("refused");
        assert_eq!(error.code, "key_collision");
    }
    let kept = query(&store, "items.get", &json!({"id": squatted}).to_string()).unwrap();
    assert_eq!(kept["item"]["title"], "Not yours");
}

// --- Audit: what an agent is told, what it may overwrite, what it may delete --

pub(super) fn live(store: &Store, id: &str) -> Option<Value> {
    get_item(store, id).unwrap()
}

/// A person's edit on the board: the item as read, `change` applied on top,
/// saved at the revision it was read at. Returns the saved item.
pub(super) fn person_edits(
    store: &Store,
    id: &str,
    change: impl FnOnce(&mut Map<String, Value>),
) -> Value {
    let item = live(store, id).expect("live item");
    let mut input = resend(&item, id, item["revision"].as_i64().unwrap(), "person");
    change(&mut input);
    query(store, "items.put", &Value::Object(input).to_string()).unwrap()["item"].clone()
}

/// An agent attempt prepared on `id`, as a launch leaves it before it starts:
/// live for the next five minutes.
pub(super) fn prepare_run(store: &Store, repo: &tempfile::TempDir, id: &str, run: &str) {
    let item = live(store, id).unwrap();
    let repository_id = item["primary_repository_id"].as_str().unwrap();
    let repository = query(
        store,
        "repositories.get",
        &json!({"id": repository_id}).to_string(),
    )
    .unwrap()["item"]
        .clone();
    let root = repo.path().canonicalize().unwrap();
    let git = root.join(".git");
    query(
        store,
        "runs.prepare",
        &json!({
            "id": run, "request_id": format!("prepare-{run}"), "expected_revision": 0,
            "task_id": id, "source_revision": item["revision"], "repository_id": repository_id,
            "repository_revision": repository["revision"], "provider": "claude",
            "permission_mode": "ask", "cwd": root, "git_dir": git, "git_common_dir": git,
        })
        .to_string(),
    )
    .unwrap();
}

/// A task on the board, placed directly: these tests are not about the
/// related-task gate, and their titles deliberately overlap.
pub(super) fn filed(store: &Store, repo: &tempfile::TempDir, key: &str, title: &str) -> String {
    filed_with(store, repo, task(key, title))
}

pub(super) fn filed_with(store: &Store, repo: &tempfile::TempDir, task: ExternalTask) -> String {
    let repository = registered(store, repo);
    place(store, &repository, &task, false, now_millis())
        .unwrap()
        .item_id
}

/// A summary is "already recorded" only when it is the body of the last
/// block this tool wrote. A person's note that merely ends with the same
/// words used to make a retry report `summary_recorded: true` for a summary
/// that was never written.
#[test]
fn a_summary_is_recorded_unless_it_is_the_last_block_this_tool_wrote() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = git_repo();
    let repo_path = repo.path().to_str().unwrap();
    let id = filed(&store, &repo, "gp-ship", "Ship the exporter");
    // An agent's `done` needs Manvi's passed verdict for the current head.
    crate::test_support::git_in(
        repo.path(),
        &["commit", "-q", "--allow-empty", "-m", "init"],
    );
    gate_tests::verified(&store, &repo, &id);
    complete_task(
        &store,
        repo_path,
        &id,
        "done",
        None,
        Some("Exporter shipped"),
        None,
    )
    .unwrap();
    person_edits(&store, &id, |input| {
        let logs = input["logs"].as_str().unwrap().to_owned();
        input.insert(
            "logs".into(),
            json!(format!("{logs}\n\nChecked by hand: release notes shipped")),
        );
    });

    let again = complete_task(
        &store,
        repo_path,
        &id,
        "done",
        None,
        Some("release notes shipped"),
        None,
    )
    .unwrap();
    assert_eq!(again["outcome"], "updated", "{again}");
    assert_eq!(again["summary_recorded"], true);
    let logs = live(&store, &id).unwrap()["logs"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        logs.trim_end().ends_with("---\nrelease notes shipped"),
        "the summary is its own block: {logs}"
    );
    // And the genuine retry is still recognised: no third block.
    let retry = complete_task(
        &store,
        repo_path,
        &id,
        "done",
        None,
        Some("release notes shipped"),
        None,
    )
    .unwrap();
    assert_eq!(retry["outcome"], "unchanged");
    assert_eq!(
        logs.matches("--- Agent moved this task to done (").count(),
        2
    );
}

/// The same for a deletion reason: one that merely ends the logs was
/// skipped, so the task was deleted with no deletion block at all.
#[test]
fn a_deletion_reason_is_written_as_its_own_block() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = git_repo();
    let repo_path = repo.path().to_str().unwrap();
    let id = filed(&store, &repo, "gp-dup", "Duplicate exporter card");
    person_edits(&store, &id, |input| {
        input.insert(
            "logs".into(),
            json!("--- Agent is deleting this task (2026-01-01T00:00:00Z) ---\nOlder attempt\n\nNote: duplicate of gp-ship"),
        );
    });
    let deleted = delete_task(
        &store,
        repo_path,
        &id,
        None,
        "duplicate of gp-ship",
        false,
        None,
    )
    .unwrap();
    assert_eq!(deleted["outcome"], "deleted");
    let last = last_revision(&store, &id).unwrap().unwrap();
    assert!(
        last["logs"]
            .as_str()
            .unwrap()
            .trim_end()
            .ends_with("---\nduplicate of gp-ship"),
        "{last}"
    );
}

/// A field the person locked is theirs. An agent's overwrite used to replace
/// it wholesale; it is now refused, and a write that leaves it as it is still
/// goes through.
#[test]
fn an_overwrite_never_rewrites_a_field_the_person_locked() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = git_repo();
    let repo_path = repo.path().to_str().unwrap();
    let mut first = task("gp-lock", "Locked card");
    first.description = "Exactly as the person wrote it".into();
    add_task(&store, repo_path, first.clone(), false, &[]).unwrap();
    let id = item_id(
        find(&store, &resolve(repo_path).unwrap().identity)
            .unwrap()
            .unwrap()["id"]
            .as_str()
            .unwrap(),
        "gp-lock",
    );
    person_edits(&store, &id, |input| {
        input.insert("locked_fields".into(), json!(["description"]));
    });

    let mut rewrite = first.clone();
    rewrite.description = "An agent's rewrite".into();
    let error = add_task(&store, repo_path, rewrite, true, &[]).expect_err("refused");
    assert_eq!(error.code, "field_locked", "{}", error.message);
    assert_eq!(
        live(&store, &id).unwrap()["description"],
        "Exactly as the person wrote it"
    );

    let mut other = first.clone();
    other.priority = Some(0);
    let saved = add_task(&store, repo_path, other, true, &[]).unwrap();
    assert_eq!(saved["outcome"], "updated");
    assert_eq!(saved["priority"], 0);
    assert_eq!(
        live(&store, &id).unwrap()["description"],
        "Exactly as the person wrote it"
    );
}

/// A revision the caller holds an overwrite to is checked at the owner, not
/// only by the MCP schema: the desktop path and any future caller get the same
/// refusals, and a refused call leaves nothing behind, not even a registered
/// repository.
#[test]
fn a_held_overwrite_is_refused_at_the_owner_and_leaves_nothing_behind() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = git_repo();
    let repo_path = repo.path().to_str().unwrap();
    let identity = resolve(repo_path).unwrap().identity;

    let unknown = add_task_guarded(&store, repo_path, task("gp-x", "X"), true, &[], Some(1))
        .expect_err("no task to hold");
    assert_eq!(unknown.code, "not_found", "{}", unknown.message);
    assert!(
        find(&store, &identity).unwrap().is_none(),
        "the refusal registered the repository"
    );

    let first = add_task(&store, repo_path, task("gp-x", "X"), false, &[]).unwrap();
    let id = first["item_id"].as_str().unwrap();
    for bad in [0, -1, i64::MIN] {
        let error = add_task_guarded(&store, repo_path, task("gp-x", "Y"), true, &[], Some(bad))
            .expect_err("below the first revision");
        assert_eq!(error.code, "invalid_input", "{bad}: {}", error.message);
    }
    let error = add_task_guarded(&store, repo_path, task("gp-x", "Y"), false, &[], Some(1))
        .expect_err("only an overwrite can be held");
    assert_eq!(error.code, "invalid_input", "{}", error.message);
    assert_eq!(live(&store, id).unwrap()["title"], "X");

    let ahead = add_task_guarded(&store, repo_path, task("gp-x", "Y"), true, &[], Some(2))
        .expect_err("the card is at revision 1");
    assert_eq!(ahead.code, "revision_conflict", "{}", ahead.message);
    assert!(ahead.message.contains("revision 1"), "{}", ahead.message);
    assert_eq!(live(&store, id).unwrap()["revision"], 1);

    let held = add_task_guarded(&store, repo_path, task("gp-x", "Y"), true, &[], Some(1)).unwrap();
    assert_eq!(held["outcome"], "updated");
    assert_eq!(held["revision"], 2);
}

/// Another agent's attempt on the task is live: deleting it would pull the
/// task out from under that agent. Refused unless the caller says so.
#[test]
fn a_task_another_agent_is_running_is_not_deleted_by_default() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = git_repo();
    let repo_path = repo.path().to_str().unwrap();
    // A finished attempt does not hold its task. (One live attempt per
    // checkout, so it is prepared and cancelled first.)
    let other = filed(&store, &repo, "gp-idle", "Card whose attempt was cancelled");
    prepare_run(&store, &repo, &other, "run-idle");
    query(
        &store,
        "runs.cancel",
        &json!({"id": "run-idle", "request_id": "cancel-idle", "expected_revision": 1}).to_string(),
    )
    .unwrap();

    let id = filed(&store, &repo, "gp-busy", "Card an agent is working on");
    prepare_run(&store, &repo, &id, "run-busy");
    let error =
        delete_task(&store, repo_path, &id, None, "duplicate", false, None).expect_err("refused");
    assert_eq!(error.code, "task_in_use", "{}", error.message);
    assert!(error.message.contains("run-busy"), "{}", error.message);
    assert!(live(&store, &id).is_some());

    assert_eq!(
        delete_task(&store, repo_path, &other, None, "duplicate", false, None).unwrap()["outcome"],
        "deleted"
    );

    // The caller who is that agent, or was asked by the person, says so.
    let forced = delete_task(&store, repo_path, &id, None, "duplicate", true, None).unwrap();
    assert_eq!(forced["outcome"], "deleted");
}

/// A launched agent whose task was deleted under it was told only that no
/// such task exists. It is now told it was deleted, and why.
#[test]
fn an_agent_whose_task_was_deleted_is_told_so_and_why() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = git_repo();
    let repo_path = repo.path().to_str().unwrap();
    let id = filed(&store, &repo, "gp-gone", "Card that will be deleted");
    delete_task(
        &store,
        repo_path,
        &id,
        None,
        "Folded into the exporter card",
        false,
        None,
    )
    .unwrap();

    for error in [
        complete_task(&store, repo_path, &id, "done", None, Some("did it"), None)
            .expect_err("deleted"),
        get_task(&store, repo_path, &id).expect_err("deleted"),
    ] {
        assert_eq!(error.code, "task_deleted", "{}", error.message);
        assert!(
            error.message.contains("Folded into the exporter card"),
            "{}",
            error.message
        );
    }
}

// --- Archived is its own flag (workbench schema 11) -------------------------

/// `items.list` without `archived` reads both sides of the board. An agent's
/// list is the board: an archived task never shows up on it as live work,
/// and a Done task still on the board does.
#[test]
fn an_agent_lists_the_board_without_the_archive() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = git_repo();
    let repo_path = repo.path().to_str().unwrap();
    let open = filed(&store, &repo, "gp-open", "Still to do");
    let done = filed(&store, &repo, "gp-done", "Finished, still on the board");
    let archived = filed(&store, &repo, "gp-archived", "Put away, never finished");
    person_edits(&store, &done, |input| {
        input.insert("status".into(), json!("done"));
    });
    person_edits(&store, &archived, |input| {
        input.insert("archived".into(), json!(true));
    });

    let board = list_tasks(
        &store,
        repo_path,
        None,
        false,
        200,
        None,
        TaskFilter::default(),
    )
    .unwrap();
    let ids: Vec<&str> = board["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["item_id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&open.as_str()), "{board}");
    assert!(
        ids.contains(&done.as_str()),
        "Done is on the board: {board}"
    );
    assert!(!ids.contains(&archived.as_str()), "{board}");
    assert_eq!(board["total"], 2, "{board}");
    // Each task says which side it is on, and when it was finished.
    for task in board["tasks"].as_array().unwrap() {
        assert_eq!(task["archived"], false, "{task}");
        let finished = task["item_id"] == done.as_str();
        assert_eq!(task["completed_at"].is_i64(), finished, "{task}");
    }

    // The archive is asked for by name, and holds only the archived task.
    let archive = list_tasks(
        &store,
        repo_path,
        None,
        true,
        200,
        None,
        TaskFilter::default(),
    )
    .unwrap();
    assert_eq!(archive["total"], 1, "{archive}");
    assert_eq!(archive["tasks"][0]["item_id"], archived.as_str());
    assert_eq!(archive["tasks"][0]["archived"], true);
    assert_eq!(archive["tasks"][0]["completed_at"], Value::Null);

    // An agent can search: every word as a prefix of a title or description
    // word, and one exact label.
    person_edits(&store, &open, |input| {
        input.insert("labels".into(), json!(["ui"]));
    });
    let ids_of = |page: &Value| -> Vec<String> {
        page["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["item_id"].as_str().unwrap().to_owned())
            .collect()
    };
    let found = list_tasks(
        &store,
        repo_path,
        None,
        false,
        200,
        None,
        TaskFilter {
            query: Some("fini boar"),
            label: None,
        },
    )
    .unwrap();
    assert_eq!(ids_of(&found), vec![done.clone()], "{found}");
    let labelled = list_tasks(
        &store,
        repo_path,
        None,
        false,
        200,
        None,
        TaskFilter {
            query: None,
            label: Some("ui"),
        },
    )
    .unwrap();
    assert_eq!(ids_of(&labelled), vec![open.clone()], "{labelled}");
    let blank = list_tasks(
        &store,
        repo_path,
        None,
        false,
        200,
        None,
        TaskFilter {
            query: Some("  "),
            label: Some(" "),
        },
    )
    .unwrap();
    assert_eq!(
        blank["total"], 2,
        "a blank query or label is not given: {blank}"
    );
    let none = list_tasks(
        &store,
        repo_path,
        None,
        false,
        200,
        None,
        TaskFilter {
            query: Some("never"),
            label: None,
        },
    )
    .unwrap();
    assert_eq!(none["total"], 0, "{none}");
}

/// An archived task is off the board in any column, so it is not open work
/// an agent must read before filing: it never trips `related_tasks_exist`.
#[test]
fn an_archived_task_is_not_open_work_for_the_related_task_gate() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = git_repo();
    let repo_path = repo.path().to_str().unwrap();
    let title = "DevMap: cross-crate calls get no caller edge";
    let shelved = filed(&store, &repo, "dm-shelved", title);
    person_edits(&store, &shelved, |input| {
        input.insert("archived".into(), json!(true));
    });

    let added = add_task(&store, repo_path, task("dm-again", title), false, &[])
        .unwrap_or_else(|e| panic!("{}: {}", e.code, e.message));
    assert_eq!(added["related_check"]["related_open_tasks"], 0, "{added}");

    // The same title on the board is still open work, and is refused.
    let error = add_task(&store, repo_path, task("dm-third", title), false, &[]).unwrap_err();
    assert_eq!(error.code, "related_tasks_exist", "{}", error.message);
    assert!(!error.message.contains(&shelved), "{}", error.message);
}

/// The identical call, retried after its response was lost, must be `unchanged`.
#[test]
fn complete_retry_with_expected_revision_is_unchanged() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = git_repo();
    let repo_path = repo.path().to_str().unwrap();
    let id = filed(&store, &repo, "gp-retry", "Retry me");
    let rev = live(&store, &id).unwrap()["revision"].as_i64().unwrap();
    let first = complete_task(
        &store,
        repo_path,
        &id,
        "done",
        Some(rev),
        Some("did it"),
        None,
    )
    .unwrap();
    assert_eq!(first["outcome"], "updated", "{first}");
    let retry = complete_task(
        &store,
        repo_path,
        &id,
        "done",
        Some(rev),
        Some("did it"),
        None,
    );
    assert!(
        retry.as_ref().is_ok_and(|v| v["outcome"] == "unchanged"),
        "identical retry: {:?}",
        retry.map_err(|e| (e.code, e.message))
    );
}

/// A stale revision on a call that would change something is still refused.
#[test]
fn complete_with_a_stale_revision_that_would_change_the_task_is_refused() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = git_repo();
    let repo_path = repo.path().to_str().unwrap();
    let id = filed(&store, &repo, "gp-stale", "Stale");
    let rev = live(&store, &id).unwrap()["revision"].as_i64().unwrap();
    person_edits(&store, &id, |input| {
        input.insert("title".into(), json!("Edited by a person"));
    });
    let error = complete_task(&store, repo_path, &id, "review", Some(rev), None, None).unwrap_err();
    assert_eq!(error.code, "revision_conflict");
}

#[test]
fn delete_retry_after_success_is_unchanged() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = git_repo();
    let repo_path = repo.path().to_str().unwrap();
    let id = filed(&store, &repo, "gp-del", "Delete me");
    let rev = live(&store, &id).unwrap()["revision"].as_i64().unwrap();
    let first = delete_task(&store, repo_path, &id, Some(rev), "duplicate", false, None).unwrap();
    assert_eq!(first["outcome"], "deleted", "{first}");
    let retry = delete_task(&store, repo_path, &id, Some(rev), "duplicate", false, None);
    assert!(
        retry.as_ref().is_ok_and(|v| v["outcome"] == "unchanged"),
        "identical retry: {:?}",
        retry.map_err(|e| (e.code, e.message))
    );
}

/// The state `Removal::Interrupted` leaves (reason block recorded, revision
/// bumped, item still live), whose error says "Run the same call again".
#[test]
fn delete_retry_after_interrupted_delete_finishes() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = git_repo();
    let repo_path = repo.path().to_str().unwrap();
    let id = filed(&store, &repo, "gp-int", "Interrupted delete");
    let rev = live(&store, &id).unwrap()["revision"].as_i64().unwrap();
    // Exactly what record_and_delete writes before its items.delete.
    person_edits(&store, &id, |input| {
        let logs = input["logs"].as_str().unwrap_or_default().to_owned();
        let joined = append_log(&logs, &deletion_block("duplicate", now_millis())).unwrap();
        input.insert("logs".into(), json!(joined));
    });
    let retry = delete_task(&store, repo_path, &id, Some(rev), "duplicate", false, None);
    assert!(
        retry.as_ref().is_ok_and(|v| v["outcome"] == "deleted"),
        "'run the same call again' after Interrupted: {:?}",
        retry.map_err(|e| (e.code, e.message))
    );
}

/// A reason block with someone else's edit on top is not the call's own work.
#[test]
fn delete_retry_after_an_unrelated_edit_is_still_a_conflict() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = git_repo();
    let repo_path = repo.path().to_str().unwrap();
    let id = filed(&store, &repo, "gp-edit", "Edited");
    let rev = live(&store, &id).unwrap()["revision"].as_i64().unwrap();
    person_edits(&store, &id, |input| {
        input.insert("title".into(), json!("Edited by a person"));
    });
    let error =
        delete_task(&store, repo_path, &id, Some(rev), "duplicate", false, None).unwrap_err();
    assert_eq!(error.code, "revision_conflict");
}

/// This feature's own card lists its planned files with annotations and, for
/// one of them, backticks. A declared claim has to land on the file, not on the
/// annotated spelling nobody will ever edit.
#[test]
fn planned_paths_reads_an_annotated_card_the_way_the_planner_does() {
    let description = "One mechanism.\n\n## Planned files\n\
        - src-tauri/src/hooks/mod.rs\n\
        - src-tauri/src/insights/claims.rs (new, bounded store)\n\
        - plugins/gitpulse/skills/gitpulse-collisions/SKILL.md\n\
        - src-tauri/src/workbench/intake.rs (read planned_files of live runs)\n\
        - `src/lib/workbench/waveLaunch.ts` (planBatch reads claims)\n\
        - the hook, wherever it ends up\n\
        - /etc/passwd\n\
        - ../outside\n\n## Related repositories\n- other";
    assert_eq!(
        planned_paths(description),
        [
            "src-tauri/src/hooks/mod.rs",
            "src-tauri/src/insights/claims.rs",
            "plugins/gitpulse/skills/gitpulse-collisions/SKILL.md",
            "src-tauri/src/workbench/intake.rs",
            "src/lib/workbench/waveLaunch.ts",
        ]
    );
}

/// One source of planned files: the structured scope the wave planner reads.
/// The Markdown list is only the fallback for a card with no structured scope.
#[test]
fn declared_paths_prefer_the_structured_scope_and_fall_back_to_the_card() {
    let repo = git_repo();
    let repo_path = repo.path().to_str().unwrap();
    let description = "## Planned files\n- from_card.rs";
    assert_eq!(
        declared_paths(repo_path, "TASK-1", description),
        ["from_card.rs"],
        "no store: the card's list"
    );
    let db = crate::tasks::store_path(repo_path);
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    let store = dc_store::Store::open(&db).unwrap();
    crate::tasks::plant_task::plant(
        &store,
        "TASK-1",
        "in_progress",
        r#"{"planned_files":[{"path":"src/scoped.rs","allowed_change":"modify"}]}"#,
    );
    assert_eq!(
        declared_paths(repo_path, "TASK-1", description),
        ["src/scoped.rs"],
        "the structured scope is the source when there is one"
    );
}

/// What Waylode keeps on the cards of a wave it runs is its own to write: a
/// task filed or imported with it is refused, and the refusal says what to
/// leave out. Text that only talks about waves is a task like any other.
#[test]
fn filing_a_task_leaves_the_wave_label_and_record_to_waylode() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = git_repo();
    let repo_path = repo.path().to_str().unwrap();
    for label in ["wave:w1", "Wave:w1", " wave:w1", "wave:"] {
        let mut labelled = task("gp-labelled", "Labelled");
        labelled.labels = vec!["import".into(), label.into()];
        let error = add_task(&store, repo_path, labelled, false, &[]).unwrap_err();
        assert_eq!(error.code, "invalid_input", "{label}");
        assert!(
            error.message.contains(label.trim()) && error.message.contains("Waylode"),
            "{}",
            error.message
        );
    }
    for logs in [
        "[gitpulse-wave] {}",
        "a trace\n[gitpulse-wave] {}",
        "a trace\r\n  [gitpulse-wave] {}\nmore",
    ] {
        let mut logged = task("gp-logged", "Logged");
        logged.logs = Some(logs.into());
        let error = add_task(&store, repo_path, logged, false, &[]).unwrap_err();
        assert_eq!(error.code, "invalid_input", "{logs:?}");
        assert!(
            error.message.contains("leave that line out"),
            "{}",
            error.message
        );
    }
    let repos: Value =
        serde_json::from_str(&store.workbench_request("repositories.list", "{}").unwrap()).unwrap();
    assert_eq!(repos["total"], 0, "a refused task leaves no trace");

    let mut plain = task("gp-plain", "Waves");
    plain.labels = vec!["wave".into(), "wave-2".into(), "microwave:1".into()];
    plain.logs = Some("the log says [gitpulse-wave] in the middle of a line".into());
    let plain = filed_with(&store, &repo, plain);

    // Filing it again over the card is held to the same.
    let mut again = task("gp-plain", "Waves");
    again.labels = vec!["wave:w1".into()];
    let error = add_task(&store, repo_path, again, true, &[]).unwrap_err();
    assert!(error.message.contains("wave:w1"), "{}", error.message);
    assert_eq!(
        live(&store, &plain).unwrap()["labels"],
        json!(["wave", "wave-2", "microwave:1"])
    );

    let tasks = repo.path().join("tasks");
    std::fs::create_dir(&tasks).unwrap();
    std::fs::write(
        tasks.join("a-good.md"),
        "---\ntitle: a-good\nlabels: import\n---\n",
    )
    .unwrap();
    std::fs::write(
        tasks.join("b-wave.md"),
        "---\ntitle: b-wave\nlabels: wave:w1\n---\n",
    )
    .unwrap();
    let report = import_briefs(&store, repo_path, None, false).unwrap();
    assert_eq!((report.read, report.created, report.invalid), (2, 1, 1));
}

/// The cases the page's test reads too (`src/lib/workbench/waveStore.test.ts`):
/// what the page takes for a wave's label or record is always refused here.
#[test]
fn every_label_and_line_the_page_reads_as_a_waves_is_refused() {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Case {
        name: String,
        field: String,
        text: String,
        page: bool,
        refused: bool,
    }
    let cases: Vec<Case> = serde_json::from_str(include_str!("fixtures/wave_marks.json")).unwrap();
    assert!(cases.iter().any(|case| case.page && case.field == "labels"));
    assert!(cases.iter().any(|case| case.page && case.field == "logs"));
    for case in &cases {
        let mut filed = task("gp-case", "A case");
        let refused = match case.field.as_str() {
            "labels" => {
                filed.labels = vec![case.text.clone()];
                is_wave_label(&case.text)
            }
            "logs" => {
                filed.logs = Some(case.text.clone());
                let refused = has_wave_record(&case.text);
                let quoted = append_log("", &case.text).unwrap();
                assert!(!has_wave_record(&quoted), "{}: {quoted:?}", case.name);
                assert_eq!(refused, quoted != case.text, "{}", case.name);
                refused
            }
            other => panic!("unknown field {other}"),
        };
        assert_eq!(refused, case.refused, "{}", case.name);
        assert!(case.refused || !case.page, "{}", case.name);
        assert_eq!(
            filed.item_fields("repo", &WaveMarks::default()).is_err(),
            refused,
            "{}",
            case.name
        );
    }
}

/// A card a wave is working on, as the board has it: a label of its own, a
/// trace, and the wave's label and line.
fn card_in_a_wave(store: &Store, repo: &tempfile::TempDir) -> (String, &'static str) {
    const RECORD: &str = r#"[gitpulse-wave] {"v":1,"id":"w1"}"#;
    let mut filed = task("gp-export", "Ship the exporter");
    filed.labels = vec!["export".into()];
    filed.logs = Some("first trace".into());
    let id = filed_with(store, repo, filed);
    person_edits(store, &id, |input| {
        input["labels"] = json!(["export", "wave:w1"]);
        input["logs"] = json!(format!("first trace\n{RECORD}"));
    });
    (id, RECORD)
}

/// Overwriting a card, and importing its file over it, replace the task's own
/// content; what Waylode keeps there for a running wave stays.
#[test]
fn replacing_a_card_keeps_the_wave_it_is_in() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = git_repo();
    let repo_path = repo.path().to_str().unwrap();
    let (id, record) = card_in_a_wave(&store, &repo);

    let mut new = task("gp-export", "Ship the exporter and its docs");
    new.labels = vec!["docs".into()];
    new.logs = Some("second trace".into());
    let placed = add_task(&store, repo_path, new, true, &[]).unwrap();
    assert_eq!(placed["outcome"], "updated", "{placed:#}");
    let card = live(&store, &id).unwrap();
    assert_eq!(card["title"], "Ship the exporter and its docs");
    assert_eq!(card["labels"], json!(["docs", "wave:w1"]));
    assert_eq!(card["logs"], json!(format!("second trace\n{record}")));

    // The file has neither labels nor logs: the task's own are cleared.
    let tasks = repo.path().join("tasks");
    std::fs::create_dir(&tasks).unwrap();
    std::fs::write(
        tasks.join("gp-export.md"),
        "---\ntitle: Ship the exporter, from a file\n---\n",
    )
    .unwrap();
    let report = import_briefs(&store, repo_path, None, true).unwrap();
    assert_eq!((report.updated, report.invalid), (1, 0));
    let card = live(&store, &id).unwrap();
    assert_eq!(card["title"], "Ship the exporter, from a file");
    assert_eq!(card["labels"], json!(["wave:w1"]));
    assert_eq!(card["logs"], json!(record));
    let report = import_briefs(&store, repo_path, None, true).unwrap();
    assert_eq!((report.updated, report.unchanged), (0, 1));

    // A card named by its board id keeps what is not sent, the wave included.
    let folded = add_task(&store, repo_path, task(&id, "Ship it"), true, &[]).unwrap();
    assert_eq!(folded["outcome"], "updated");
    let card = live(&store, &id).unwrap();
    assert_eq!(card["labels"], json!(["wave:w1"]));
    assert_eq!(card["logs"], json!(record));
}

/// A label or a line of another wave is refused on a card that is in one, as
/// it is anywhere else, and nothing is written.
#[test]
fn replacing_a_card_in_a_wave_adds_no_other_wave() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = git_repo();
    let repo_path = repo.path().to_str().unwrap();
    let (id, record) = card_in_a_wave(&store, &repo);
    let before = live(&store, &id).unwrap();
    for label in ["wave:w2", "Wave:w1", "wave:"] {
        let mut new = task("gp-export", "Ship the exporter");
        new.labels = vec!["wave:w1".into(), label.into()];
        let error = add_task(&store, repo_path, new, true, &[]).unwrap_err();
        assert_eq!(error.code, "invalid_input", "{label}");
        assert!(error.message.contains(label), "{}", error.message);
    }
    for line in [
        r#"[gitpulse-wave] {"v":1,"id":"w2"}"#.to_owned(),
        format!(" {record}"),
        format!("{record} "),
        format!("{record}\u{2028}{record}"),
    ] {
        let mut new = task("gp-export", "Ship the exporter");
        new.logs = Some(format!("{record}\n{line}\nmore"));
        let error = add_task(&store, repo_path, new, true, &[]).unwrap_err();
        assert_eq!(error.code, "invalid_input", "{line:?}");
        assert!(
            error.message.contains("leave that line out"),
            "{}",
            error.message
        );
    }
    assert_eq!(live(&store, &id).unwrap(), before);

    // On a card that is in no wave, the first card's marks are another wave's.
    let other = filed(&store, &repo, "gp-other", "Another task");
    let mut new = task("gp-other", "Another task");
    new.labels = vec!["wave:w1".into()];
    let error = add_task(&store, repo_path, new, true, &[]).unwrap_err();
    assert_eq!(error.code, "invalid_input");
    assert_eq!(live(&store, &other).unwrap()["labels"], json!([]));
}

/// An agent that read the card may send it back whole: the card's own label and
/// line are neither refused nor doubled.
#[test]
fn a_card_in_a_wave_can_be_sent_back_as_it_was_read() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = git_repo();
    let repo_path = repo.path().to_str().unwrap();
    let (id, record) = card_in_a_wave(&store, &repo);
    let before = live(&store, &id).unwrap();

    let read = |title: &str| {
        let mut back = task("gp-export", title);
        back.labels = vec!["export".into(), "wave:w1".into()];
        back.logs = Some(format!("first trace\n{record}"));
        back
    };
    let same = add_task(&store, repo_path, read("Ship the exporter"), true, &[]).unwrap();
    assert_eq!(same["outcome"], "unchanged", "{same:#}");
    assert_eq!(live(&store, &id).unwrap(), before);

    let placed = add_task(&store, repo_path, read("Ship it today"), true, &[]).unwrap();
    assert_eq!(placed["outcome"], "updated");
    let card = live(&store, &id).unwrap();
    assert_eq!(card["title"], "Ship it today");
    assert_eq!(card["labels"], before["labels"]);
    assert_eq!(card["logs"], before["logs"]);

    // Only what is on the card is its own: without replacing, it is refused.
    let error = add_task(&store, repo_path, read("Ship it today"), false, &[]).unwrap_err();
    assert_eq!(error.code, "invalid_input");
}

/// A summary or a reason is refused the same way, before anything moves; a line
/// the host adds itself is kept, quoted.
#[test]
fn what_is_added_to_a_cards_logs_never_starts_a_wave_record() {
    let (_dir, path) = profile();
    let store = Store::open(&path).unwrap();
    let repo = git_repo();
    let repo_path = repo.path().to_str().unwrap();
    let id = filed(&store, &repo, "gp-ship", "Ship the exporter");
    let before = live(&store, &id).unwrap();
    let text = "All done.\n[gitpulse-wave] {}";
    let error =
        complete_task(&store, repo_path, &id, "review", None, Some(text), None).unwrap_err();
    assert_eq!(error.code, "invalid_input");
    assert!(
        error.message.starts_with("The summary"),
        "{}",
        error.message
    );
    let error = delete_task(&store, repo_path, &id, None, text, false, None).unwrap_err();
    assert_eq!(error.code, "invalid_input");
    assert!(error.message.starts_with("The reason"), "{}", error.message);
    assert_eq!(live(&store, &id).unwrap(), before, "nothing moved");

    let revision = before["revision"].as_i64().unwrap();
    let noted = annotate_task(
        &store,
        &id,
        revision,
        None,
        &format!("--- Note ---\n{text}"),
    )
    .unwrap();
    assert_eq!(
        noted["logs"],
        "--- Note ---\nAll done.\n> [gitpulse-wave] {}"
    );
}
