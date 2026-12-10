use super::*;
use crate::engine::cow_clone::{clone_ignored_caches, CacheSelection};
use crate::test_support::git_in;
use std::fs;
use std::path::PathBuf;

/// A repository whose committed `.gitignore` holds `ignore` (one rule per
/// line), with one linked worktree checked out from that commit. Returns
/// the anchor (canonical) and the worktree.
fn repo(ignore: &str) -> (tempfile::TempDir, tempfile::TempDir, PathBuf, PathBuf) {
    let (main, parent, linked) = crate::test_support::repo_with_worktrees(0);
    crate::test_support::trust_repo(main.path());
    let anchor = main.path().canonicalize().unwrap();
    fs::write(anchor.join(".gitignore"), ignore).unwrap();
    git_in(&anchor, &["add", ".gitignore"]);
    git_in(&anchor, &["commit", "-q", "-m", "ignore rules"]);
    assert!(linked.is_empty());
    let worktree = parent.path().join("wt");
    git_in(
        &anchor,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "wt",
            worktree.to_str().unwrap(),
        ],
    );
    crate::test_support::trust_repo(&worktree);
    let worktree = worktree.canonicalize().unwrap();
    (main, parent, anchor, worktree)
}

fn write(root: &Path, relative: &str, text: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn sync(anchor: &Path, worktree: &Path) -> CacheReport {
    clone_ignored_caches(anchor, worktree, &CacheSelection::default()).expect("sync ran")
}

#[test]
fn only_files_both_listed_and_ignored_are_copied() {
    let (_main, _parent, anchor, worktree) = repo(".env.example\n.env.sample\nlocal.toml\n");
    write(
        &anchor,
        ".worktreeinclude",
        ".env.example\nconfig/*.json\nlocal.toml\n",
    );
    write(&anchor, ".env.example", "EXAMPLE=1");
    // Ignored, not listed.
    write(&anchor, ".env.sample", "SAMPLE=2");
    // Listed, not ignored: an untracked file a copy would show in git status.
    write(&anchor, "config/dev.json", "{}");
    // Listed and ignored.
    write(&anchor, "local.toml", "x = 1");

    let report = sync(&anchor, &worktree);

    assert_eq!(report.failures, Vec::<String>::new());
    assert_eq!(report.worktree_include_warnings, Vec::<String>::new());
    let mut included = report.included.clone();
    included.sort();
    assert_eq!(included, [".env.example", "local.toml"]);
    assert_eq!(
        fs::read_to_string(worktree.join(".env.example")).unwrap(),
        "EXAMPLE=1"
    );
    assert!(!worktree.join(".env.sample").exists());
    assert!(!worktree.join("config/dev.json").exists());
    // The copies are invisible to git in the worktree.
    let status = crate::engine::git_cli::git_text(&worktree, &["status", "--porcelain"]).unwrap();
    assert_eq!(status.trim(), "", "{status}");
}

#[test]
fn a_tracked_file_the_include_names_is_never_copied() {
    let (_main, _parent, anchor, worktree) = repo("*.env\n");
    // Tracked despite the rule (added with -f): it is in the checkout already.
    write(&anchor, "tracked.env", "committed");
    git_in(&anchor, &["add", "-f", "tracked.env"]);
    git_in(&anchor, &["commit", "-q", "-m", "tracked"]);
    fs::write(anchor.join("tracked.env"), "edited in the anchor").unwrap();
    write(&anchor, ".worktreeinclude", "*.env\n");

    let report = sync(&anchor, &worktree);

    assert!(report.included.is_empty(), "{report:?}");
    assert!(
        !worktree.join("tracked.env").exists(),
        "the worktree branched before it was committed"
    );
}

#[test]
fn a_negated_ignore_rule_is_gits_answer_not_a_copy() {
    let (_main, _parent, anchor, worktree) = repo("*.cfg\n!keep.cfg\n");
    write(&anchor, ".worktreeinclude", "*.cfg\n");
    write(&anchor, "a.cfg", "a");
    write(&anchor, "keep.cfg", "not ignored");

    let report = sync(&anchor, &worktree);

    assert_eq!(report.included, ["a.cfg"]);
    assert!(!worktree.join("keep.cfg").exists());
}

#[test]
fn a_file_under_an_ignored_directory_is_copied_with_its_parents() {
    let (_main, _parent, anchor, worktree) = repo("local-cfg/\n");
    write(&anchor, ".worktreeinclude", "local-cfg/*.toml\n");
    write(&anchor, "local-cfg/dev.toml", "mode = 'dev'");
    write(&anchor, "local-cfg/notes.txt", "not listed");

    let report = sync(&anchor, &worktree);

    assert_eq!(report.included, ["local-cfg/dev.toml"]);
    assert_eq!(
        fs::read_to_string(worktree.join("local-cfg/dev.toml")).unwrap(),
        "mode = 'dev'"
    );
    assert!(!worktree.join("local-cfg/notes.txt").exists());
}

#[test]
fn a_file_only_the_anchor_ignores_is_not_copied() {
    // The rule lives in an uncommitted .gitignore, so the worktree's checkout
    // does not have it and a copy would be an untracked file there.
    let (_main, _parent, anchor, worktree) = repo("");
    write(&anchor, "sub/.gitignore", "local.cfg\n");
    write(&anchor, ".worktreeinclude", "sub/local.cfg\n");
    write(&anchor, "sub/local.cfg", "x");

    let report = sync(&anchor, &worktree);

    assert!(report.included.is_empty(), "{report:?}");
    assert_eq!(report.failures, Vec::<String>::new());
    assert!(!worktree.join("sub/local.cfg").exists());
}

#[test]
fn an_existing_file_in_the_worktree_is_never_overwritten() {
    let (_main, _parent, anchor, worktree) = repo(".env\n");
    write(&anchor, ".worktreeinclude", ".env\n");
    write(&anchor, ".env", "anchor");
    write(&worktree, ".env", "worktree's own");

    let report = sync(&anchor, &worktree);

    assert!(report.included.is_empty());
    assert_eq!(
        fs::read_to_string(worktree.join(".env")).unwrap(),
        "worktree's own"
    );
}

#[test]
fn no_include_file_is_no_work_and_no_report() {
    let (_main, _parent, anchor, worktree) = repo(".env\n");
    write(&anchor, ".env", "anchor");

    let report = sync(&anchor, &worktree);

    assert!(report.included.is_empty());
    assert_eq!(report.failures, Vec::<String>::new());
    assert!(!worktree.join(".env").exists());
}

#[test]
fn cache_directories_are_left_to_the_cache_copy() {
    let (_main, _parent, anchor, worktree) = repo(".venv/\n");
    write(&anchor, ".worktreeinclude", ".venv/\n");
    write(&anchor, ".venv/bin/activate", "VIRTUAL_ENV=/the/anchor");

    let report = sync(&anchor, &worktree);

    assert!(report.included.is_empty(), "{report:?}");
    assert!(!worktree.join(".venv").exists());
}

#[test]
fn more_files_than_the_cap_copies_none_and_says_why() {
    let (_main, _parent, anchor, worktree) = repo("gen/\n");
    write(&anchor, ".worktreeinclude", "gen/\n");
    for i in 0..=MAX_INCLUDE_FILES {
        write(&anchor, &format!("gen/f{i}.txt"), "x");
    }

    let report = sync(&anchor, &worktree);

    assert!(report.included.is_empty());
    assert!(!worktree.join("gen").exists());
    let error = report.error().expect("the cap is a reported failure");
    assert!(error.contains(".worktreeinclude"), "{error}");
    assert!(error.contains(&MAX_INCLUDE_FILES.to_string()), "{error}");
}

#[cfg(unix)]
#[test]
fn a_link_is_never_followed_on_either_side() {
    let (_main, _parent, anchor, worktree) = repo("*.cfg\nlinked/\nout/\n");
    write(&anchor, ".worktreeinclude", "*.cfg\nout/*.cfg\n");
    let outside = tempfile::tempdir().unwrap();
    write(outside.path(), "real.cfg", "outside");
    // A link in the anchor: skipped, not copied as its target.
    std::os::unix::fs::symlink(outside.path().join("real.cfg"), anchor.join("link.cfg")).unwrap();
    // A listed file whose parent is a link in the worktree: refused.
    write(&anchor, "out/a.cfg", "a");
    std::os::unix::fs::symlink(outside.path(), worktree.join("out")).unwrap();

    let report = sync(&anchor, &worktree);

    assert!(!worktree.join("link.cfg").exists());
    assert!(
        !outside.path().join("a.cfg").exists(),
        "the copy followed a link out of the worktree"
    );
    assert!(
        report.failures.iter().any(|f| f.contains("out/a.cfg")),
        "{report:?}"
    );
}

#[test]
fn the_app_path_copies_the_include_even_with_build_caches_off() {
    // The repository owner's list of local files is not an optional cache.
    let (_main, parent, anchor, _worktree) = repo(".env.example\nnode_modules/\n");
    write(&anchor, ".worktreeinclude", ".env.example\n");
    write(&anchor, ".env.example", "EXAMPLE=1");
    write(&anchor, "node_modules/pkg/index.js", "x");
    let target = parent.path().join("no-caches");
    let created = crate::commands::add_worktree_guarded(
        anchor.to_str().unwrap(),
        target.to_str().unwrap(),
        Some("no-caches"),
        None,
        false,
        // Copy-on-Write dependency caches: off.
        false,
        false,
        crate::engine::worktree::DevmapMode::None,
        None,
        &|repo, argv| crate::harness::guard_command(repo, argv),
    )
    .expect("created");
    assert_eq!(created.output.cache_error, None);
    assert_eq!(
        fs::read_to_string(target.join(".env.example")).unwrap(),
        "EXAMPLE=1"
    );
    assert!(
        !target.join("node_modules").exists(),
        "caches were asked off"
    );
}

#[test]
fn the_app_add_worktree_path_honours_the_include() {
    let (_main, parent, anchor, _worktree) = repo(".env.example\n");
    write(&anchor, ".worktreeinclude", ".env.example\n");
    write(&anchor, ".env.example", "EXAMPLE=1");
    let target = parent.path().join("from-the-app");
    let created = crate::commands::add_worktree_guarded(
        anchor.to_str().unwrap(),
        target.to_str().unwrap(),
        Some("from-the-app"),
        None,
        false,
        true,
        false,
        crate::engine::worktree::DevmapMode::None,
        None,
        &|repo, argv| crate::harness::guard_command(repo, argv),
    )
    .expect("created");
    assert_eq!(created.output.cache_error, None);
    assert_eq!(
        fs::read_to_string(target.join(".env.example")).unwrap(),
        "EXAMPLE=1"
    );
}

#[test]
fn devmap_and_gitpulse_state_dirs_are_never_copied_by_worktreeinclude() {
    let (_main, _parent, anchor, worktree) =
        repo("local.toml\n.devcouncil/\n.devmap/\n.gitpulse/\n");
    write(&anchor, ".worktreeinclude", "*\n.*\n");
    write(&anchor, "local.toml", "ok = 1");
    write(&anchor, ".devcouncil/codeintel/devmap.sqlite", "donor-db");
    write(&anchor, ".devmap/codeintel/stack_lease.json", "{}");
    write(&anchor, ".gitpulse/state.json", "{}");

    let report = sync(&anchor, &worktree);
    assert_eq!(report.failures, Vec::<String>::new());
    assert_eq!(
        fs::read_to_string(worktree.join("local.toml")).unwrap(),
        "ok = 1"
    );
    assert!(
        !worktree.join(".devcouncil").exists()
            && !worktree.join(".devmap").exists()
            && !worktree.join(".gitpulse").exists(),
        ".worktreeinclude must never raw-copy sibling DevMap or GitPulse state"
    );
}

#[test]
fn secret_bearing_worktreeinclude_files_are_blocked_by_default_without_leaking_values() {
    let (_main, _parent, anchor, worktree) =
        repo(".env\n.env.example\n.env.sample\nkeys/\nlocal-dev.json\nlocal.toml\n");
    let token = format!("ghp_{}", "aB3dE5gH7jK9mN1pQ3sT5vW7yZ9bC1dE3fG5");
    write(
        &anchor,
        ".worktreeinclude",
        ".env\n.env.example\n.env.sample\nkeys/*.key\nlocal-dev.json\nlocal.toml\n",
    );
    write(&anchor, ".env", &format!("GH_TOKEN={token}\n"));
    write(&anchor, ".env.example", "GH_TOKEN=replace-me\n");
    write(&anchor, ".env.sample", "GH_TOKEN=sample\n");
    write(&anchor, "keys/prod.key", "not-real-key-material\n");
    write(
        &anchor,
        "local-dev.json",
        &format!("{{\"token\":\"{token}\"}}\n"),
    );
    write(&anchor, "local.toml", "port = 3000\n");

    let report = sync(&anchor, &worktree);

    assert_eq!(report.failures, Vec::<String>::new());
    // Safe templates and non-secret configs are still copied.
    let mut included = report.included.clone();
    included.sort();
    assert_eq!(included, [".env.example", ".env.sample", "local.toml"]);
    assert!(worktree.join(".env.example").is_file());
    assert!(worktree.join(".env.sample").is_file());
    assert!(worktree.join("local.toml").is_file());

    // Secret-bearing files are blocked by default.
    assert!(!worktree.join(".env").exists());
    assert!(!worktree.join("keys/prod.key").exists());
    assert!(!worktree.join("local-dev.json").exists());

    // Warnings name each blocked path and never leak the secret value.
    assert_eq!(
        report.worktree_include_warnings.len(),
        3,
        "{:?}",
        report.worktree_include_warnings
    );
    let joined = report.worktree_include_warnings.join("\n");
    assert!(joined.contains(".env"), "{joined}");
    assert!(joined.contains("keys/prod.key"), "{joined}");
    assert!(joined.contains("local-dev.json"), "{joined}");
    assert!(
        !joined.contains(&token) && !joined.contains(&token[..12]),
        "secret leaked in warnings: {joined}"
    );
}

#[test]
fn allow_secret_worktree_include_opt_in_copies_flagged_files() {
    let (_main, _parent, anchor, worktree) = repo(".env\n");
    write(&anchor, ".worktreeinclude", ".env\n");
    write(&anchor, ".env", "SECRET=1\n");

    let selection = CacheSelection {
        allow_secret_worktree_include: true,
        ..CacheSelection::default()
    };
    let report = clone_ignored_caches(&anchor, &worktree, &selection).expect("sync ran");

    assert_eq!(report.failures, Vec::<String>::new());
    assert_eq!(report.worktree_include_warnings, Vec::<String>::new());
    assert_eq!(report.included, [".env"]);
    assert_eq!(
        fs::read_to_string(worktree.join(".env")).unwrap(),
        "SECRET=1\n"
    );
}

#[cfg(unix)]
#[test]
fn symlinked_worktreeinclude_aborts_fail_closed_and_records_warning() {
    let (_main, _parent, anchor, worktree) = repo("local.toml\n");
    let outside = tempfile::tempdir().unwrap();
    write(outside.path(), "outside.include", "local.toml\n");
    std::os::unix::fs::symlink(
        outside.path().join("outside.include"),
        anchor.join(".worktreeinclude"),
    )
    .unwrap();
    write(&anchor, "local.toml", "ok = 1\n");

    let report = sync(&anchor, &worktree);

    assert!(report.included.is_empty());
    assert!(!worktree.join("local.toml").exists());
    assert!(
        report
            .failures
            .iter()
            .any(|f| f.contains(".worktreeinclude") && f.contains("symlink")),
        "{report:?}"
    );
    assert!(
        report
            .worktree_include_warnings
            .iter()
            .any(|w| w.contains(".worktreeinclude") && w.contains("symlink")),
        "{report:?}"
    );
}

#[test]
fn oversized_worktreeinclude_file_is_blocked_fail_closed_by_default() {
    let (_main, _parent, anchor, worktree) = repo("big.dat\nlocal.toml\n");
    write(&anchor, ".worktreeinclude", "big.dat\nlocal.toml\n");
    let oversized = vec![b'a'; (MAX_SCANNED_FILE_BYTES as usize) + 1];
    fs::write(anchor.join("big.dat"), oversized).unwrap();
    write(&anchor, "local.toml", "ok = 1\n");

    let report = sync(&anchor, &worktree);

    assert_eq!(report.included, ["local.toml"]);
    assert!(!worktree.join("big.dat").exists());
    assert!(
        report
            .worktree_include_warnings
            .iter()
            .any(|w| w.contains("big.dat") && w.contains("secret-scan limit")),
        "{report:?}"
    );
}
