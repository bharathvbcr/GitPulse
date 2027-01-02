// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The push gate against real repositories and a real bare remote: what a
//! push is refused for, what it is let through with, and that a scan which
//! could not read everything the push sends never reads as clean.

use super::super::staged::Policy;
use super::super::tests::{aws_key_id, github_pat, go_on_past};
use super::super::{scans_completed, SkipReason};
use super::{
    guard_land, guard_land_within, guard_push_within, lands_clean, resolve_push, scan_range,
    LandScan, PushRefs, RangeLimits,
};
use crate::engine::git_writer::GitWriter;
use crate::ipc_error::IpcErrorKind;
use crate::procguard::LockedSpawn;
use crate::test_support::{git_in, git_repo, write};
use std::path::Path;
use std::process::Command;
use std::time::Duration;
use tempfile::TempDir;

/// A working repository with one pushed commit on `main`, and its bare
/// remote `origin`.
struct Pair {
    work: TempDir,
    origin: TempDir,
}

impl Pair {
    fn new() -> Self {
        let origin = TempDir::new().expect("temp dir");
        git_in(origin.path(), &["init", "-q", "--bare", "-b", "main"]);
        let work = git_repo();
        for (key, value) in [
            ("user.name", "Push Scan Test"),
            ("user.email", "push@example.com"),
            ("commit.gpgsign", "false"),
            ("tag.gpgsign", "false"),
        ] {
            git_in(work.path(), &["config", key, value]);
        }
        git_in(
            work.path(),
            &["remote", "add", "origin", origin.path().to_str().unwrap()],
        );
        let pair = Self { work, origin };
        pair.commit("README.md", "hello\n", "init");
        git_in(
            pair.work.path(),
            &["push", "-q", "-u", "origin", "HEAD:main"],
        );
        pair
    }

    fn path(&self) -> String {
        self.work.path().to_str().unwrap().to_string()
    }

    /// Commit `content` to `file` with plain git, which no gate stands in front of.
    fn commit(&self, file: &str, content: &str, message: &str) -> String {
        write(self.work.path(), file, content);
        git_in(self.work.path(), &["add", "--", file]);
        git_in(self.work.path(), &["commit", "-q", "-m", message]);
        self.head()
    }

    fn head(&self) -> String {
        out(self.work.path(), &["rev-parse", "HEAD"])
    }

    fn remote_main(&self) -> String {
        out(self.origin.path(), &["rev-parse", "refs/heads/main"])
    }
}

fn out(dir: &Path, args: &[&str]) -> String {
    let mut command = Command::new("git");
    crate::test_support::pin_git(&mut command);
    let output = command
        .args(args)
        .current_dir(dir)
        .output_locked()
        .expect("git runs");
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn short(oid: &str) -> &str {
    &oid[..12]
}

const ENFORCE: Policy = Policy::Enforce;

fn scan_limits(commits: usize, patch_bytes: u64, time: Duration) -> RangeLimits {
    RangeLimits {
        commits,
        patch_bytes,
        time,
    }
}

#[test]
fn a_pushed_commit_carrying_a_key_is_refused_and_the_remote_is_unchanged() {
    let pair = Pair::new();
    let remote_before = pair.remote_main();
    let token = github_pat();
    let leaked = pair.commit(
        "ci/deploy.sh",
        &format!("#!/bin/sh\n\nexport GH={token}\n"),
        "ci: deploy",
    );
    pair.commit("notes.md", "nothing here\n", "docs");

    let err = GitWriter::push(&pair.path(), None, None, false).expect_err("refused");
    assert_eq!(err.kind(), IpcErrorKind::SecretScanBlocked);
    let at = format!("{}:ci/deploy.sh:3", short(&leaked));
    assert!(err.message().contains(&at), "{}", err.message());
    assert!(
        err.message()
            .starts_with("Push blocked by the secret scan."),
        "{}",
        err.message()
    );
    let ipc = crate::ipc_error::run_command(|| Err::<(), _>(err)).expect_err("refused");
    let wire = serde_json::to_string(&ipc).unwrap();
    assert!(!wire.contains(&token[..10]), "the token leaked: {wire}");
    let detail = ipc.detail.expect("detail");
    assert_eq!(detail["gate"], "push");
    assert_eq!(detail["hits_total"], 1);
    assert_eq!(
        pair.remote_main(),
        remote_before,
        "nothing reached the remote"
    );
}

#[test]
fn a_clean_range_pushes_and_the_scan_is_counted() {
    let pair = Pair::new();
    pair.commit("src/lib.rs", "pub fn one() -> u8 { 1 }\n", "feat: one");
    let tip = pair.commit("src/lib.rs", "pub fn one() -> u8 { 2 }\n", "fix: two");
    let before = scans_completed();
    GitWriter::push(&pair.path(), None, None, false).expect("a clean range pushes");
    assert!(scans_completed() > before, "the in-house scan ran");
    assert_eq!(pair.remote_main(), tip);
}

#[test]
fn removing_a_key_the_remote_already_has_is_allowed() {
    let pair = Pair::new();
    pair.commit("config.env", &format!("AWS={}\n", aws_key_id()), "oops");
    // Already on the remote: pushed with plain git, past any gate.
    git_in(pair.work.path(), &["push", "-q", "origin", "HEAD:main"]);
    let tip = pair.commit("config.env", "AWS=\n", "remove the key");
    GitWriter::push(&pair.path(), None, None, false)
        .expect("a push that only deletes a key the remote has is not refused");
    assert_eq!(pair.remote_main(), tip);
}

#[test]
fn a_key_added_and_removed_inside_the_unpushed_range_is_still_refused() {
    let pair = Pair::new();
    let added = pair.commit("config.env", &format!("AWS={}\n", aws_key_id()), "oops");
    pair.commit("config.env", "AWS=\n", "remove the key");
    let err = GitWriter::push(&pair.path(), None, None, false)
        .expect_err("the key is in a commit the push sends");
    assert_eq!(err.kind(), IpcErrorKind::SecretScanBlocked);
    assert!(
        err.message()
            .contains(&format!("{}:config.env:1", short(&added))),
        "{}",
        err.message()
    );
}

#[test]
fn a_missing_object_fails_closed() {
    let pair = Pair::new();
    let remote_before = pair.remote_main();
    pair.commit("data.txt", "an ordinary line\n", "data");
    let blob = out(pair.work.path(), &["rev-parse", "HEAD:data.txt"]);
    let object = pair
        .work
        .path()
        .join(".git/objects")
        .join(&blob[..2])
        .join(&blob[2..]);
    std::fs::remove_file(&object).expect("the blob is a loose object");

    let err = GitWriter::push(&pair.path(), None, None, false).expect_err("fails closed");
    assert_eq!(err.kind(), IpcErrorKind::SecretScanBlocked);
    assert!(
        err.message().contains("could not be scanned"),
        "{}",
        err.message()
    );
    assert_eq!(pair.remote_main(), remote_before);
}

#[test]
fn every_bound_is_a_counted_skip_that_refuses() {
    let pair = Pair::new();
    for n in 0..3 {
        pair.commit("count.txt", &format!("{n}\n"), &format!("c{n}"));
    }
    let repo = pair.work.path();
    let generous = RangeLimits::DEFAULT;
    guard_push_within(repo, None, PushRefs::Branch(None), ENFORCE, generous)
        .expect("within the default limits the range is clean");

    for (limits, reason, skipped) in [
        (
            scan_limits(2, generous.patch_bytes, generous.time),
            SkipReason::CommitLimit,
            1,
        ),
        (
            scan_limits(generous.commits, generous.patch_bytes, Duration::ZERO),
            SkipReason::TimeLimit,
            3,
        ),
        (
            scan_limits(generous.commits, 0, generous.time),
            SkipReason::BudgetExhausted,
            3,
        ),
    ] {
        let range = resolve_push(repo, None, PushRefs::Branch(None)).expect("resolves");
        let scan = scan_range(repo, &range, limits).expect("a bound is a skip, not a failure");
        assert!(!scan.tally.is_clean(), "{reason:?}");
        assert_eq!(scan.tally.skipped_total, skipped, "{reason:?}");
        assert_eq!(scan.tally.skipped[0].reason, reason);
        let err = guard_push_within(repo, None, PushRefs::Branch(None), ENFORCE, limits)
            .expect_err("a skip refuses the push");
        assert_eq!(err.kind(), IpcErrorKind::SecretScanBlocked, "{reason:?}");
        assert!(
            err.message().contains(reason.describe()),
            "{}",
            err.message()
        );
    }
}

#[test]
fn a_new_branch_reads_only_what_the_remote_does_not_have() {
    let pair = Pair::new();
    // A key already published on main is not this push's to refuse.
    pair.commit("old.env", &format!("AWS={}\n", aws_key_id()), "old");
    git_in(pair.work.path(), &["push", "-q", "origin", "HEAD:main"]);
    git_in(pair.work.path(), &["checkout", "-q", "-b", "feature"]);
    let tip = pair.commit("feature.rs", "fn feature() {}\n", "feature");

    let range = resolve_push(
        pair.work.path(),
        Some("origin"),
        PushRefs::Branch(Some("feature")),
    )
    .expect("resolves");
    let scan = scan_range(pair.work.path(), &range, RangeLimits::DEFAULT).expect("scans");
    assert_eq!(scan.commits_scanned, 1, "only the branch's own commit");
    assert!(scan.tally.is_clean());

    // The unpublished branch is pushed as `push -u origin feature`.
    GitWriter::push(&pair.path(), None, None, false).expect("pushes");
    assert_eq!(
        out(pair.origin.path(), &["rev-parse", "refs/heads/feature"]),
        tip
    );
}

#[test]
fn a_merge_is_read_for_what_it_added_not_for_its_parents() {
    let pair = Pair::new();
    let base = pair.commit("app.cfg", "mode=a\n", "base");
    git_in(pair.work.path(), &["push", "-q", "origin", "HEAD:main"]);
    // Main moves on with a key, published.
    pair.commit(
        "vendor.env",
        &format!("AWS={}\n", aws_key_id()),
        "upstream key",
    );
    pair.commit("app.cfg", "mode=main\n", "main side");
    git_in(pair.work.path(), &["push", "-q", "origin", "HEAD:main"]);
    // A topic branch from before that merges main back in, resolving a conflict.
    git_in(pair.work.path(), &["checkout", "-q", "-b", "topic", &base]);
    pair.commit("app.cfg", "mode=topic\n", "topic side");
    let merged = Command::new("git")
        .args(["merge", "-q", "--no-edit", "main"])
        .current_dir(pair.work.path())
        .output_locked()
        .expect("git runs");
    assert!(!merged.status.success(), "the merge conflicts");

    // A clean resolution: main's published key is not read again.
    write(pair.work.path(), "app.cfg", "mode=both\n");
    git_in(pair.work.path(), &["add", "app.cfg"]);
    git_in(pair.work.path(), &["commit", "-q", "--no-edit"]);
    let range = resolve_push(
        pair.work.path(),
        Some("origin"),
        PushRefs::Branch(Some("topic")),
    )
    .expect("resolves");
    let scan = scan_range(pair.work.path(), &range, RangeLimits::DEFAULT).expect("scans");
    assert!(scan.tally.is_clean(), "{:?}", scan.tally);
    assert_eq!(scan.commits_scanned, 2, "the topic commit and the merge");

    // A resolution that slips a key in is refused, at the merge.
    let token = github_pat();
    write(
        pair.work.path(),
        "app.cfg",
        &format!("mode=both\ntoken={token}\n"),
    );
    git_in(pair.work.path(), &["add", "app.cfg"]);
    git_in(pair.work.path(), &["commit", "-q", "--amend", "--no-edit"]);
    let evil = pair.head();
    let err = guard_push_within(
        pair.work.path(),
        Some("origin"),
        PushRefs::Branch(Some("topic")),
        ENFORCE,
        RangeLimits::DEFAULT,
    )
    .expect_err("refused");
    assert!(
        err.message()
            .contains(&format!("{}:app.cfg:2", short(&evil))),
        "{}",
        err.message()
    );
}

#[test]
fn an_octopus_merge_is_a_skip_never_a_pass() {
    let pair = Pair::new();
    let base = pair.head();
    for side in ["p1", "p2"] {
        git_in(pair.work.path(), &["checkout", "-q", "-b", side, &base]);
        pair.commit(&format!("{side}.txt"), &format!("{side}\n"), side);
    }
    git_in(pair.work.path(), &["checkout", "-q", "main"]);
    pair.commit("m.txt", "m\n", "m");
    git_in(pair.work.path(), &["merge", "-q", "--no-edit", "p1", "p2"]);
    let octopus = pair.head();
    let range = resolve_push(pair.work.path(), None, PushRefs::Branch(None)).expect("resolves");
    let scan = scan_range(pair.work.path(), &range, RangeLimits::DEFAULT).expect("scans");
    assert_eq!(scan.tally.skipped_total, 1, "{:?}", scan.tally);
    assert_eq!(scan.tally.skipped[0].reason, SkipReason::Unsupported);
    assert_eq!(scan.tally.skipped[0].path, short(&octopus));
}

#[test]
fn a_binary_file_in_range_is_read_whole() {
    let pair = Pair::new();
    let mut bytes = vec![0u8, 1, 2, 3];
    bytes.extend_from_slice(format!("\nkey={}\n", aws_key_id()).as_bytes());
    std::fs::write(pair.work.path().join("blob.bin"), &bytes).unwrap();
    git_in(pair.work.path(), &["add", "blob.bin"]);
    git_in(pair.work.path(), &["commit", "-q", "-m", "binary"]);
    let tip = pair.head();
    let err = GitWriter::push(&pair.path(), None, None, false).expect_err("refused");
    assert!(
        err.message()
            .contains(&format!("{}:blob.bin:2", short(&tip))),
        "{}",
        err.message()
    );
}

#[test]
fn only_the_human_override_pushes_past_a_refusal() {
    let pair = Pair::new();
    let tip = pair.commit("k.env", &format!("AWS={}\n", aws_key_id()), "key");
    let args = GitWriter::plan_push(&pair.path(), None, None, false).unwrap();
    let refused = GitWriter::push_planned_with_policy(&pair.path(), &args, Policy::Enforce)
        .expect_err("enforced");
    GitWriter::push_planned_with_policy(&pair.path(), &args, go_on_past(refused))
        .expect("a person chose to push anyway");
    assert_eq!(pair.remote_main(), tip);
}

#[test]
fn an_override_does_not_push_a_secret_committed_after_the_refusal() {
    let pair = Pair::new();
    let pushed = pair.remote_main();
    let plant = format!("AWS={}\n", aws_key_id());
    pair.commit("k.env", &plant, "key");
    let args = GitWriter::plan_push(&pair.path(), None, None, false).unwrap();
    let push = |policy| GitWriter::push_planned_with_policy(&pair.path(), &args, policy);
    let approved = go_on_past(push(Policy::Enforce).expect_err("enforced"));

    let late = pair.commit("late.env", &plant, "another key");
    let again = push(approved).expect_err("not what was shown");
    assert_eq!(again.kind(), IpcErrorKind::SecretScanBlocked);
    assert!(again.message().contains("you were not shown"));
    assert!(again
        .message()
        .contains(&format!("{}:late.env:1", short(&late))));
    assert_eq!(pair.remote_main(), pushed, "nothing was pushed");
    push(go_on_past(again)).expect("shown both, a person can still push");
    assert_eq!(pair.remote_main(), late);
}

#[test]
fn a_push_whose_scan_ran_out_of_time_can_still_be_pushed_past() {
    let pair = Pair::new();
    pair.commit("a.txt", "one\n", "one");
    let guard = |policy| {
        guard_push_within(
            pair.work.path(),
            None,
            PushRefs::Branch(None),
            policy,
            RangeLimits {
                time: Duration::ZERO,
                ..RangeLimits::DEFAULT
            },
        )
    };
    let approved = go_on_past(guard(Policy::Enforce).expect_err("nothing was read"));
    // The scan stops at another commit now; the person already accepted that.
    pair.commit("b.txt", "two\n", "two");
    guard(approved).expect("the same unread push");
}

#[test]
fn a_tag_push_reads_the_commits_the_tag_sends() {
    let pair = Pair::new();
    let tagged = pair.commit("k.env", &format!("AWS={}\n", aws_key_id()), "key");
    git_in(pair.work.path(), &["tag", "-a", "v1", "-m", "v1"]);
    let err = GitWriter::push_tag(&pair.path(), "origin", "v1").expect_err("refused");
    assert!(
        err.message()
            .contains(&format!("{}:k.env:1", short(&tagged))),
        "{}",
        err.message()
    );
    assert!(out(pair.origin.path(), &["tag", "--list"]).is_empty());
}

#[test]
fn pushing_the_current_branch_does_not_read_other_branches_unless_git_would_send_them() {
    let pair = Pair::new();
    git_in(pair.work.path(), &["checkout", "-q", "-b", "side"]);
    pair.commit("k.env", &format!("AWS={}\n", aws_key_id()), "key on side");
    git_in(pair.work.path(), &["checkout", "-q", "main"]);
    pair.commit("ok.txt", "ok\n", "clean on main");
    guard_push_within(
        pair.work.path(),
        None,
        PushRefs::Branch(None),
        ENFORCE,
        RangeLimits::DEFAULT,
    )
    .expect("the side branch is not sent");
    // `matching` sends every branch the remote has a namesake for; the scan
    // reads every local branch, which is never less.
    git_in(pair.work.path(), &["config", "push.default", "matching"]);
    guard_push_within(
        pair.work.path(),
        None,
        PushRefs::Branch(None),
        ENFORCE,
        RangeLimits::DEFAULT,
    )
    .expect_err("matching may send the side branch");
}

#[test]
fn a_mirror_or_a_configured_refspec_is_read_beyond_branches_and_tags() {
    // A backup or snapshot ref is neither a branch nor a tag, and git pushes
    // it all the same under `--mirror` or a refspec such as `refs/*:refs/*`.
    let pair = Pair::new();
    git_in(pair.work.path(), &["checkout", "-q", "-b", "scratch"]);
    pair.commit("k.env", &format!("AWS={}\n", aws_key_id()), "key");
    git_in(
        pair.work.path(),
        &["update-ref", "refs/backup/keep", "HEAD"],
    );
    git_in(pair.work.path(), &["checkout", "-q", "main"]);
    git_in(pair.work.path(), &["branch", "-q", "-D", "scratch"]);
    let guard = || {
        guard_push_within(
            pair.work.path(),
            None,
            PushRefs::Branch(None),
            ENFORCE,
            RangeLimits::DEFAULT,
        )
    };
    guard().expect("a plain push sends only main");

    git_in(
        pair.work.path(),
        &["config", "remote.origin.mirror", "true"],
    );
    let sent = out(
        pair.work.path(),
        &["push", "--dry-run", "--porcelain", "origin"],
    );
    assert!(sent.contains("refs/backup/keep"), "git sends it: {sent}");
    let err = guard().expect_err("a mirror push sends the backup ref");
    assert_eq!(err.kind(), IpcErrorKind::SecretScanBlocked);

    git_in(
        pair.work.path(),
        &["config", "--unset", "remote.origin.mirror"],
    );
    git_in(
        pair.work.path(),
        &["config", "remote.origin.push", "refs/*:refs/*"],
    );
    let sent = out(
        pair.work.path(),
        &["push", "--dry-run", "--porcelain", "origin"],
    );
    assert!(sent.contains("refs/backup/keep"), "git sends it: {sent}");
    let err = guard().expect_err("refs/*:refs/* sends the backup ref");
    assert_eq!(err.kind(), IpcErrorKind::SecretScanBlocked);

    // A refspec that names one branch reads that branch, not every ref: the
    // snapshot refs GitPulse keeps must not block a push that leaves them.
    git_in(
        pair.work.path(),
        &[
            "config",
            "--replace-all",
            "remote.origin.push",
            "refs/heads/main:refs/heads/main",
        ],
    );
    let sent = out(
        pair.work.path(),
        &["push", "--dry-run", "--porcelain", "origin"],
    );
    assert!(!sent.contains("refs/backup/keep"), "git leaves it: {sent}");
    guard().expect("a one-branch refspec does not send the backup ref");
}

#[test]
fn a_remote_nested_under_another_name_does_not_lend_it_its_refs() {
    let pair = Pair::new();
    let fork = TempDir::new().unwrap();
    git_in(fork.path(), &["init", "-q", "--bare", "-b", "main"]);
    // `git remote add` refuses a name nested under another remote's, but the
    // configuration can still hold one (written by hand, or by an older git).
    git_in(
        pair.work.path(),
        &[
            "config",
            "remote.origin/fork.url",
            fork.path().to_str().unwrap(),
        ],
    );
    git_in(
        pair.work.path(),
        &[
            "config",
            "remote.origin/fork.fetch",
            "+refs/heads/*:refs/remotes/origin/fork/*",
        ],
    );
    pair.commit("k.env", &format!("AWS={}\n", aws_key_id()), "key");
    // The key's commit is on `origin/fork`, not on `origin`.
    git_in(
        pair.work.path(),
        &["push", "-q", "origin/fork", "HEAD:main"],
    );
    git_in(pair.work.path(), &["fetch", "-q", "origin/fork"]);
    guard_push_within(
        pair.work.path(),
        Some("origin"),
        PushRefs::Branch(Some("main")),
        ENFORCE,
        RangeLimits::DEFAULT,
    )
    .expect_err("origin does not have what origin/fork has");
}

#[test]
fn the_users_diff_and_log_configuration_cannot_hide_a_key() {
    let pair = Pair::new();
    for (key, value) in [
        ("diff.external", "false"),
        ("diff.noprefix", "true"),
        ("diff.mnemonicPrefix", "true"),
        ("diff.renames", "copies"),
        ("diff.suppressBlankEmpty", "true"),
        ("diff.interHunkContext", "10"),
        ("diff.context", "8"),
        ("diff.relative", "true"),
        ("color.ui", "always"),
        ("color.diff", "always"),
        ("log.showRoot", "false"),
        ("log.showSignature", "true"),
        ("log.diffMerges", "first-parent"),
        ("core.quotePath", "true"),
    ] {
        git_in(pair.work.path(), &["config", key, value]);
    }
    std::fs::write(pair.work.path().join(".gitattributes"), "*.env diff=hide\n").unwrap();
    git_in(pair.work.path(), &["config", "diff.hide.textconv", "true"]);
    // Blank lines between nearby edits: merged hunks would carry them as
    // context, and `suppressBlankEmpty` would print them as empty lines.
    let lines: String = (0..30).map(|n| format!("line {n}\n\n")).collect();
    pair.commit("big.txt", &lines, "spacing");
    let changed = lines
        .replace("line 7\n", &format!("line 7 AWS={}\n", aws_key_id()))
        .replace("line 9\n", "line nine\n");
    write(pair.work.path(), "big.txt", &changed);
    // A textconv filter that prints nothing, on a path git has to quote.
    write(
        pair.work.path(),
        "s p a c e.env",
        &format!("GH={}\n", github_pat()),
    );
    git_in(pair.work.path(), &["add", "-A"]);
    git_in(pair.work.path(), &["commit", "-q", "-m", "hide"]);
    let err = guard_push_within(
        pair.work.path(),
        None,
        PushRefs::Branch(None),
        ENFORCE,
        RangeLimits::DEFAULT,
    )
    .expect_err("the keys are found whatever the configuration says");
    assert_eq!(
        err.kind(),
        IpcErrorKind::SecretScanBlocked,
        "{}",
        err.message()
    );
    assert!(err.message().contains("big.txt:15"), "{}", err.message());
    assert!(
        err.message().contains("s p a c e.env:1"),
        "{}",
        err.message()
    );
}

/// Commit `name` as a symlink to `target`, replacing whatever was there, with
/// plain git.
#[cfg(unix)]
fn commit_symlink(pair: &Pair, name: &str, target: &str, message: &str) -> String {
    let path = pair.work.path().join(name);
    if path.symlink_metadata().is_ok() {
        std::fs::remove_file(&path).unwrap();
    }
    std::os::unix::fs::symlink(target, &path).unwrap();
    git_in(pair.work.path(), &["add", "--", name]);
    git_in(pair.work.path(), &["commit", "-q", "-m", message]);
    pair.head()
}

/// Commit `name` as a regular file of `content`, replacing a symlink there.
#[cfg(unix)]
fn commit_file_over_symlink(pair: &Pair, name: &str, content: &str, message: &str) -> String {
    std::fs::remove_file(pair.work.path().join(name)).unwrap();
    pair.commit(name, content, message)
}

#[cfg(unix)]
#[test]
fn a_push_carrying_a_type_change_either_way_is_scanned_and_goes() {
    let pair = Pair::new();
    commit_symlink(&pair, "link", "README.md", "add link");
    pair.commit("cfg.txt", "mode=plain\n", "add cfg");
    git_in(pair.work.path(), &["push", "-q", "origin", "HEAD:main"]);
    // One raw entry and two patch sections per type change, in two commits.
    commit_file_over_symlink(&pair, "link", "now a plain file\n", "link becomes a file");
    let tip = commit_symlink(&pair, "cfg.txt", "README.md", "file becomes a link");
    let range =
        resolve_push(pair.work.path(), Some("origin"), PushRefs::Branch(None)).expect("resolves");
    let scan = scan_range(pair.work.path(), &range, RangeLimits::DEFAULT)
        .expect("a type change is scannable");
    assert!(scan.tally.is_clean(), "{:?}", scan.tally);
    assert_eq!(scan.commits_scanned, 2);
    assert_eq!(scan.tally.inputs_scanned, 2, "{:?}", scan.tally);
    GitWriter::push(&pair.path(), None, None, false).expect("a clean type change pushes");
    assert_eq!(pair.remote_main(), tip);
}

#[cfg(unix)]
#[test]
fn a_secret_in_the_new_file_of_a_pushed_type_change_is_found() {
    let pair = Pair::new();
    commit_symlink(&pair, "link", "README.md", "add link");
    git_in(pair.work.path(), &["push", "-q", "origin", "HEAD:main"]);
    let remote_before = pair.remote_main();
    let token = github_pat();
    let leaked =
        commit_file_over_symlink(&pair, "link", &format!("{token}\n"), "link becomes a file");
    let err = GitWriter::push(&pair.path(), None, None, false).expect_err("refused");
    assert_eq!(err.kind(), IpcErrorKind::SecretScanBlocked);
    let at = format!("{}:link:1", short(&leaked));
    assert!(err.message().contains(&at), "{}", err.message());
    assert!(
        !err.message().contains("could not be scanned"),
        "{}",
        err.message()
    );
    assert_eq!(
        pair.remote_main(),
        remote_before,
        "nothing reached the remote"
    );
}

#[test]
fn a_merge_conflict_note_with_no_change_pairs_and_scans_clean() {
    let pair = Pair::new();
    let base = pair.commit("keep.txt", "v1\n", "base");
    git_in(pair.work.path(), &["push", "-q", "origin", "HEAD:main"]);
    git_in(pair.work.path(), &["rm", "-q", "keep.txt"]);
    git_in(pair.work.path(), &["commit", "-q", "-m", "main deletes"]);
    git_in(pair.work.path(), &["push", "-q", "origin", "HEAD:main"]);
    git_in(pair.work.path(), &["checkout", "-q", "-b", "topic", &base]);
    pair.commit("keep.txt", "v2\n", "topic modifies");
    let merged = Command::new("git")
        .args(["merge", "-q", "--no-edit", "main"])
        .current_dir(pair.work.path())
        .output_locked()
        .expect("git runs");
    assert!(!merged.status.success(), "modify/delete conflicts");
    // Keep the modified file: the merge records no change to it, and
    // `--remerge-diff` prints only its conflict note, with no `--raw` entry.
    git_in(pair.work.path(), &["add", "keep.txt"]);
    git_in(pair.work.path(), &["commit", "-q", "--no-edit"]);
    let range = resolve_push(
        pair.work.path(),
        Some("origin"),
        PushRefs::Branch(Some("topic")),
    )
    .expect("resolves");
    let scan = scan_range(pair.work.path(), &range, RangeLimits::DEFAULT).expect("scans");
    assert!(scan.tally.is_clean(), "{:?}", scan.tally);
    assert_eq!(scan.commits_scanned, 2, "the topic commit and the merge");
}

#[test]
fn a_secret_in_a_pushed_commit_message_is_refused() {
    let pair = Pair::new();
    let remote_before = pair.remote_main();
    let token = github_pat();
    let bad = pair.commit(
        "clean.txt",
        "nothing here\n",
        &format!("chore: tidy\n\nworks with {token}"),
    );
    pair.commit("clean.txt", "still nothing\n", "docs");
    let err = GitWriter::push(&pair.path(), None, None, false)
        .expect_err("the message is part of what the push sends");
    assert_eq!(err.kind(), IpcErrorKind::SecretScanBlocked);
    assert!(err
        .message()
        .contains(&format!("{}:commit-message:3", short(&bad))));
    assert!(!err.message().contains(&token[..10]));
    assert_eq!(pair.remote_main(), remote_before);

    // A message the remote already has is not this push's to refuse.
    git_in(pair.work.path(), &["push", "-q", "origin", "HEAD:main"]);
    let tip = pair.commit("clean.txt", "more\n", "after");
    GitWriter::push(&pair.path(), None, None, false).expect("only the new commit is read");
    assert_eq!(pair.remote_main(), tip);
}

#[test]
fn commit_messages_past_the_time_limit_are_skips() {
    let pair = Pair::new();
    for n in 0..3 {
        pair.commit("count.txt", &format!("{n}\n"), &format!("c{n}"));
    }
    let repo = pair.work.path();
    let range = resolve_push(repo, None, PushRefs::Branch(None)).expect("resolves");
    let (commits, _) = super::commits_in(repo, &range, 10).expect("lists");
    let mut tally = super::Tally::default();
    super::scan_commit_messages(repo, &commits, std::time::Instant::now(), &mut tally)
        .expect("a bound is a skip, not a failure");
    assert_eq!(tally.skipped_total, 3, "{tally:?}");
    assert_eq!(tally.skipped[0].reason, SkipReason::TimeLimit);
    assert_eq!(tally.lines_scanned, 0);
}

#[test]
fn a_secret_in_a_pushed_tag_message_is_refused() {
    let pair = Pair::new();
    let repo = pair.work.path();
    let token = github_pat();
    let guard = |refs| guard_push_within(repo, Some("origin"), refs, ENFORCE, RangeLimits::DEFAULT);
    let refused = |refs, at: &str| {
        let err = guard(refs).expect_err("the tag message is part of what the push sends");
        assert_eq!(err.kind(), IpcErrorKind::SecretScanBlocked);
        assert!(err.message().contains(at));
        assert!(!err.message().contains(&token[..10]));
    };
    git_in(repo, &["tag", "light"]);
    git_in(repo, &["tag", "-a", "clean", "-m", "release\n\nall good"]);
    for tag in ["light", "clean"] {
        guard(PushRefs::Tag(tag)).expect("nothing to find");
    }

    let message = format!("release\n\nkey {token}");
    git_in(repo, &["tag", "-a", "leaky", "-m", &message]);
    refused(PushRefs::Tag("leaky"), "tag:leaky:3");
    // The same tag, sent by a push that names it as a revision.
    refused(PushRefs::Branch(Some("leaky")), "tag:leaky:3");
    // And by one that sends every tag.
    git_in(repo, &["config", "push.default", "matching"]);
    refused(PushRefs::Branch(None), "tag:leaky:3");
}

#[test]
fn a_push_that_follows_tags_reads_the_messages_of_the_tags_it_adds() {
    let pair = Pair::new();
    let repo = pair.work.path();
    let message = format!("release\n\nkey {}", github_pat());
    let push = |args: &[&str]| {
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        GitWriter::push_planned(&pair.path(), &args)
    };
    let refused = |args: &[&str], at: &str| {
        let err = push(args).expect_err("the tag is part of what the push sends");
        assert_eq!(err.kind(), IpcErrorKind::SecretScanBlocked);
        assert!(err.message().contains(at), "expected {at}");
        assert!(out(pair.origin.path(), &["tag", "--list"]).is_empty());
    };
    let follow = ["push", "--follow-tags", "origin", "main"];

    // A tag on a branch this push does not send is not sent, so not read.
    git_in(repo, &["checkout", "-q", "-b", "side"]);
    pair.commit("side.txt", "side\n", "side");
    git_in(repo, &["tag", "-a", "aside", "-m", &message]);
    git_in(repo, &["checkout", "-q", "main"]);
    push(&follow).expect("the tag is not reachable from main");

    // Git also follows tags on what the remote's other branches hold.
    git_in(repo, &["push", "-q", "origin", "side"]);
    refused(&follow, "tag:aside:3");
    git_in(repo, &["tag", "-d", "aside"]);

    // A tag on a commit the remote already has, named and by default.
    git_in(repo, &["tag", "-a", "leaky", "-m", &message]);
    refused(&follow, "tag:leaky:3");
    refused(&["push", "--follow-tags"], "tag:leaky:3");
    push(&["push", "origin", "main"]).expect("without the flag no tag is sent");
    git_in(repo, &["tag", "-a", "outer", "-m", "outer", "leaky"]);
    git_in(repo, &["tag", "-d", "leaky"]);
    refused(&follow, "tag:outer:3");
    git_in(repo, &["tag", "-d", "outer"]);

    git_in(repo, &["tag", "-a", "clean", "-m", "release"]);
    git_in(repo, &["tag", "-a", "nested", "-m", "nested", "clean"]);
    push(&follow).expect("nothing to find");
    assert_eq!(out(pair.origin.path(), &["tag", "--list"]), "clean\nnested");
}

#[test]
fn a_tag_of_a_tag_is_read_through_to_the_inner_message() {
    let pair = Pair::new();
    let repo = pair.work.path();
    let message = format!("key {}", github_pat());
    git_in(repo, &["tag", "-a", "inner", "-m", &message]);
    git_in(repo, &["tag", "-a", "outer", "-m", "outer", "inner"]);
    let outer = out(repo, &["rev-parse", "outer"]);
    let mut tally = super::Tally::default();
    super::scan_tag_messages(repo, &[("refs/tags/outer".into(), outer)], &mut tally)
        .expect("scans");
    assert_eq!(tally.hits_total, 1);
    assert_eq!(tally.hits[0].path, "tag:outer");
}

#[test]
fn a_missing_tag_object_fails_closed() {
    let pair = Pair::new();
    let absent = "1".repeat(40);
    super::scan_tag_messages(
        pair.work.path(),
        &[("refs/tags/gone".into(), absent)],
        &mut super::Tally::default(),
    )
    .expect_err("a tag that cannot be read is not clean");
}

#[test]
fn a_landing_is_refused_for_a_finding_and_not_for_what_was_not_read() {
    let pair = Pair::new();
    let repo = pair.work.path();
    let onto = pair.head();
    let secret = pair.commit("k.env", &format!("AWS={}\n", aws_key_id()), "key");
    let gone = pair.commit("k.env", "AWS=\n", "key deleted");

    for (source, squash) in [(&secret, false), (&secret, true), (&gone, false)] {
        let err = guard_land(repo, source, &onto, squash).expect_err("the branch adds a key");
        assert_eq!(err.kind(), IpcErrorKind::SecretScanBlocked);
        assert!(!err.message().contains(&aws_key_id()));
    }
    let squashed =
        guard_land(repo, &gone, &onto, true).expect("a squash lands the net change only");
    assert_eq!(squashed, LandScan::Clean);
    let known = guard_land(repo, &gone, &secret, false).expect("the target already has the key");
    assert_eq!(known, LandScan::Clean);

    let newest_only = RangeLimits {
        commits: 1,
        ..RangeLimits::LAND
    };
    let bounded = guard_land_within(repo, &gone, &onto, false, newest_only)
        .expect("a bound that is reached does not refuse a landing");
    assert_eq!(bounded, LandScan::PartlyUnscanned(1));
    let failed = guard_land(repo, &"0".repeat(40), &onto, false)
        .expect("a scan that fails does not refuse a landing");
    assert!(matches!(failed, LandScan::NotScanned(_)), "{failed:?}");
}

#[test]
fn a_landing_says_what_its_scan_did_not_read() {
    let pair = Pair::new();
    let repo = pair.work.path();
    let onto = pair.head();
    let lane = pair.commit("a.txt", "a\n", "a");

    let clean = guard_land(repo, &lane, &onto, false).unwrap();
    assert_eq!(clean.note(), None);

    for limits in [
        RangeLimits {
            time: Duration::ZERO,
            ..RangeLimits::LAND
        },
        RangeLimits {
            patch_bytes: 0,
            ..RangeLimits::LAND
        },
    ] {
        let partial = guard_land_within(repo, &lane, &onto, false, limits).unwrap();
        assert_eq!(partial, LandScan::PartlyUnscanned(1), "{limits:?}");
        assert!(partial.note().unwrap().contains("could not read 1 input"));
    }

    for squash in [false, true] {
        let failed = guard_land(repo, &"0".repeat(40), &onto, squash).unwrap();
        assert!(
            failed
                .note()
                .is_some_and(|note| note.starts_with("This landing was not scanned for secrets: ")),
            "{failed:?}"
        );
    }
}

/// The finding is in the first batch read and the failure in the second.
#[test]
fn a_finding_refuses_a_landing_even_when_reading_fails_after_it() {
    let pair = Pair::new();
    let repo = pair.work.path();
    let onto = pair.head();
    pair.commit("lost.txt", "lost\n", "lost");
    let lost = out(repo, &["rev-parse", "HEAD:lost.txt"]);
    for n in 0..super::BATCH_COMMITS - 1 {
        git_in(
            repo,
            &["commit", "-q", "--allow-empty", "-m", &format!("c{n}")],
        );
    }
    let lane = pair.commit("k.env", &format!("AWS={}\n", aws_key_id()), "key");
    let (dir, file) = lost.split_at(2);
    std::fs::remove_file(repo.join(".git/objects").join(dir).join(file)).unwrap();

    let err = guard_land(repo, &lane, &onto, false).expect_err("a finding refuses");
    assert_eq!(err.kind(), IpcErrorKind::SecretScanBlocked);
}

#[test]
fn a_batch_is_clean_only_when_every_source_was_read_and_none_has_a_finding() {
    let pair = Pair::new();
    let repo = pair.work.path();
    let onto = pair.head();
    let secret = pair.commit("k.env", &format!("AWS={}\n", aws_key_id()), "key");
    let gone = pair.commit("k.env", "AWS=\n", "key deleted");
    let first = pair.commit("a.txt", "a\n", "a");
    let second = pair.commit("b.txt", "b\n", "b");
    let absent = "0".repeat(40);

    assert!(lands_clean(repo, &[&first, &second], &gone));
    assert!(!lands_clean(repo, &[&second, &secret], &onto));
    assert!(!lands_clean(repo, &[&first, &absent], &gone));
}
