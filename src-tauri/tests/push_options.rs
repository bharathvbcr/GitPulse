// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration tests for `PushOptions` (`--follow-tags` and `--atomic`),
//! push argv planning, adversarial flag validation, and bare-repo delivery.

use std::path::Path;
use std::process::Command;
use waylode_lib::engine::git_writer::{GitWriter, PushOptions};
use waylode_lib::procguard::LockedSpawn;

fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output_locked()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn trust_repo(dir: &Path) {
    let path = dir.to_str().expect("fixture path");
    let preview = waylode_lib::repository_trust::inspect(path).expect("inspect fixture");
    waylode_lib::repository_trust::grant(path, &preview.identity, false).expect("approve fixture");
}

fn init_bare_and_work() -> (tempfile::TempDir, tempfile::TempDir) {
    let origin = tempfile::TempDir::new().unwrap();
    run_git(origin.path(), &["init", "-q", "--bare"]);
    trust_repo(origin.path());

    let work = tempfile::TempDir::new().unwrap();
    run_git(work.path(), &["init", "-q", "-b", "main"]);
    trust_repo(work.path());
    std::fs::write(work.path().join("README.md"), "hello\n").unwrap();
    run_git(work.path(), &["add", "README.md"]);
    run_git(
        work.path(),
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "commit",
            "-q",
            "-m",
            "Initial commit",
        ],
    );
    run_git(
        work.path(),
        &["remote", "add", "origin", origin.path().to_str().unwrap()],
    );
    (origin, work)
}

#[test]
fn push_options_serde_defaults_and_rejects_unknown_fields() {
    let default: PushOptions = serde_json::from_str("{}").unwrap();
    assert_eq!(default, PushOptions::default());
    assert!(!default.follow_tags);
    assert!(!default.atomic);

    let full: PushOptions = serde_json::from_str(r#"{"follow_tags":true,"atomic":true}"#).unwrap();
    assert_eq!(
        full,
        PushOptions {
            follow_tags: true,
            atomic: true,
        }
    );
    assert!(serde_json::from_str::<PushOptions>(r#"{"unknown":true}"#).is_err());
}

#[test]
fn plan_push_orders_force_safe_flags_and_upstream() {
    let (_origin, work) = init_bare_and_work();
    let path = work.path().to_str().unwrap();
    let both = PushOptions {
        follow_tags: true,
        atomic: true,
    };

    assert_eq!(
        GitWriter::plan_push_with_options(path, None, None, false, both).unwrap(),
        vec!["push", "--follow-tags", "--atomic", "-u", "origin", "main"]
    );
    assert_eq!(
        GitWriter::plan_push_with_options(path, None, None, true, both).unwrap(),
        vec![
            "push",
            "--force-with-lease",
            "--force-if-includes",
            "--follow-tags",
            "--atomic",
            "-u",
            "origin",
            "main",
        ]
    );
    assert_eq!(
        GitWriter::plan_push_with_options(
            path,
            Some("origin"),
            Some("main"),
            false,
            PushOptions {
                follow_tags: true,
                atomic: false,
            }
        )
        .unwrap(),
        vec!["push", "--follow-tags", "origin", "main"]
    );
    assert_eq!(
        GitWriter::plan_push_with_options(
            path,
            Some("origin"),
            Some("main"),
            false,
            PushOptions {
                follow_tags: false,
                atomic: true,
            }
        )
        .unwrap(),
        vec!["push", "--atomic", "origin", "main"]
    );
}

#[test]
fn push_planned_rejects_duplicate_negated_and_unsafe_flags() {
    let (_origin, work) = init_bare_and_work();
    let path = work.path().to_str().unwrap();
    let bad_cases: &[&[&str]] = &[
        &["push", "--no-atomic", "origin", "main"],
        &["push", "--no-follow-tags", "origin", "main"],
        &["push", "--follow-tags", "--follow-tags", "origin", "main"],
        &["push", "--atomic", "--atomic", "origin", "main"],
        &["push", "--follow-tags=1", "origin", "main"],
        &["push", "--atomic=1", "origin", "main"],
        &["push", "--tags", "origin", "main"],
        &["push", "--force", "origin", "main"],
        &["push", "--force-with-lease", "--atomic", "origin", "main"],
    ];
    for case in bad_cases {
        let args: Vec<String> = case.iter().map(|s| s.to_string()).collect();
        assert!(
            GitWriter::push_planned(path, &args).is_err(),
            "{case:?} must be refused"
        );
    }
}

#[test]
fn push_follow_tags_and_atomic_delivers_reachable_annotated_tags() {
    let (origin, work) = init_bare_and_work();
    let path = work.path().to_str().unwrap();

    run_git(
        work.path(),
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "tag",
            "-a",
            "v1.0.0",
            "-m",
            "Release 1.0.0",
        ],
    );
    run_git(work.path(), &["tag", "lightweight-tag"]);

    let args = GitWriter::plan_push_with_options(
        path,
        None,
        None,
        false,
        PushOptions {
            follow_tags: true,
            atomic: true,
        },
    )
    .unwrap();
    GitWriter::push_planned(path, &args).expect("push --follow-tags --atomic should succeed");

    let remote_tags = run_git(origin.path(), &["tag", "--list"]);
    let tags: Vec<&str> = remote_tags.lines().collect();
    assert!(tags.contains(&"v1.0.0"), "annotated tag missing: {tags:?}");
    assert!(
        !tags.contains(&"lightweight-tag"),
        "lightweight tag must not be pushed: {tags:?}"
    );
}
