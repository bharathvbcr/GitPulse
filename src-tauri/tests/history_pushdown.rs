// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

mod common;

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

use waylode_lib::analyzer::CommitFilter;
use waylode_lib::engine::{GitReader, HistoryWalkFilter};
use waylode_lib::graph::{
    assemble_commit_graph_full, CoarsenOptions, GraphNotes, LinearRunCollapseOptions, RefScope,
};
use waylode_lib::procguard::LockedSpawn;

fn git_in(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output_locked()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn init_repo() -> tempfile::TempDir {
    common::unmetered_spawns();
    let dir = tempfile::tempdir().expect("tempdir");
    git_in(dir.path(), &["init", "-q", "-b", "main"]);
    common::trust_repo(dir.path());
    git_in(dir.path(), &["config", "user.name", "Current Dev"]);
    git_in(dir.path(), &["config", "user.email", "current@example.com"]);
    git_in(dir.path(), &["config", "commit.gpgsign", "false"]);
    dir
}

#[test]
fn parse_quoted_author_grep_modes_and_pickaxe() {
    let filter = CommitFilter::parse(
        r#"author:"Jane Doe" grep:"Auth Token" grep-regex grep-case invert-grep since:2026-01-01 until:"2026-06-30" no-merges first-parent -S:"foo bar" -G:"fn\s+login" path:"src/auth/" fix: extra"#,
    );
    assert_eq!(filter.author.as_deref(), Some("jane doe"));
    assert_eq!(filter.grep.as_deref(), Some("Auth Token"));
    assert!(filter.grep_regex);
    assert!(filter.grep_case_sensitive);
    assert!(filter.invert_grep);
    assert_eq!(filter.since.as_deref(), Some("2026-01-01"));
    assert_eq!(filter.until.as_deref(), Some("2026-06-30"));
    assert!(filter.no_merges);
    assert!(filter.first_parent);
    assert_eq!(filter.pickaxe_string.as_deref(), Some("foo bar"));
    assert_eq!(filter.pickaxe_regex.as_deref(), Some(r"fn\s+login"));
    assert_eq!(filter.path.as_deref(), Some("src/auth/"));
    assert_eq!(filter.commit_type.as_deref(), Some("fix"));
    assert_eq!(filter.text, "extra");
    assert!(!filter.is_empty());

    let post = filter.for_post_filter();
    assert!(post.author.is_none());
    assert!(post.grep.is_none());
    assert!(post.pickaxe_string.is_none());
    assert!(post.pickaxe_regex.is_none());
    assert_eq!(post.commit_type.as_deref(), Some("fix"));
    assert_eq!(post.text, "extra");
}

#[test]
fn author_pushdown_recovers_commit_deeper_than_max_commits() {
    let dir = init_repo();
    for n in 0..30 {
        let author = if n == 5 {
            "legacy-dev <legacy-dev@example.com>"
        } else {
            "Current Dev <current@example.com>"
        };
        git_in(
            dir.path(),
            &[
                "commit",
                "--allow-empty",
                "--author",
                author,
                "-m",
                &format!("commit {n}"),
            ],
        );
    }

    let repo = dir.path().canonicalize().unwrap();
    let path = repo.to_str().unwrap();
    let filter = CommitFilter::parse("author:legacy-dev");
    let walk_filter = HistoryWalkFilter::from_commit_filter(&filter);

    let raw = GitReader::read_commit_history_paged_with_refs(
        path,
        0,
        11,
        None,
        &walk_filter,
        RefScope::Named,
        None,
    )
    .expect("paged history walk should succeed");

    let payload = assemble_commit_graph_full(
        raw,
        10,
        &filter.for_post_filter(),
        Vec::new(),
        Some("main"),
        None,
        GraphNotes::default(),
        &HashMap::new(),
        &CoarsenOptions::default(),
        &LinearRunCollapseOptions::disabled(),
    );

    assert_eq!(payload.rows.len(), 1);
    assert_eq!(payload.rows[0].author_name, "legacy-dev");
    assert_eq!(payload.rows[0].summary, "commit 5");
    assert!(!payload.has_more);
}

#[test]
fn grep_modes_fixed_regex_case_and_invert() {
    let dir = init_repo();
    for msg in [
        "feat: OAuth2 token refresh",
        "fix: oauth fallback for legacy clients",
        "chore: update dependencies",
        "feat(api): add rate-limit [v2]",
    ] {
        git_in(dir.path(), &["commit", "--allow-empty", "-m", msg]);
    }
    let repo = dir.path().canonicalize().unwrap();
    let path = repo.to_str().unwrap();

    // Fixed-string ignore-case (default): `[v2]` matches literally.
    let f_fixed = CommitFilter::parse(r#"grep:"[v2]""#);
    let rows = GitReader::read_commit_history_paged_with_refs(
        path,
        0,
        50,
        None,
        &HistoryWalkFilter::from_commit_filter(&f_fixed),
        RefScope::Named,
        None,
    )
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].summary, "feat(api): add rate-limit [v2]");

    // Extended regex (`grep-regex`).
    let f_regex = CommitFilter::parse(r#"grep:"OAuth[0-9]+" grep-regex"#);
    let rows = GitReader::read_commit_history_paged_with_refs(
        path,
        0,
        50,
        None,
        &HistoryWalkFilter::from_commit_filter(&f_regex),
        RefScope::Named,
        None,
    )
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].summary, "feat: OAuth2 token refresh");

    // Case-sensitive (`grep-case`).
    let f_case = CommitFilter::parse("grep:OAuth grep-case");
    let rows = GitReader::read_commit_history_paged_with_refs(
        path,
        0,
        50,
        None,
        &HistoryWalkFilter::from_commit_filter(&f_case),
        RefScope::Named,
        None,
    )
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].summary, "feat: OAuth2 token refresh");

    // Inverted (`invert-grep`).
    let f_invert = CommitFilter::parse("grep:oauth invert-grep");
    let rows = GitReader::read_commit_history_paged_with_refs(
        path,
        0,
        50,
        None,
        &HistoryWalkFilter::from_commit_filter(&f_invert),
        RefScope::Named,
        None,
    )
    .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows
        .iter()
        .all(|r| !r.summary.to_lowercase().contains("oauth")));
}

#[test]
fn author_is_regex_escaped_when_grep_regex_is_active() {
    let dir = init_repo();
    git_in(
        dir.path(),
        &[
            "commit",
            "--allow-empty",
            "--author",
            "Alice CI <alice+ci@example.com>",
            "-m",
            "feat: issue #421 fix",
        ],
    );
    git_in(
        dir.path(),
        &[
            "commit",
            "--allow-empty",
            "--author",
            "Bob <bob@example.com>",
            "-m",
            "feat: issue #422 fix",
        ],
    );
    let repo = dir.path().canonicalize().unwrap();
    let path = repo.to_str().unwrap();

    let filter = CommitFilter::parse(r##"author:alice+ci@example.com grep:"#[0-9]+" grep-regex"##);
    let rows = GitReader::read_commit_history_paged_with_refs(
        path,
        0,
        50,
        None,
        &HistoryWalkFilter::from_commit_filter(&filter),
        RefScope::Named,
        None,
    )
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].author_email, "alice+ci@example.com");
}

#[test]
fn pickaxe_string_and_regex_search_across_multiple_files() {
    let dir = init_repo();
    std::fs::write(dir.path().join("alpha.rs"), "pub fn init() {}\n").unwrap();
    git_in(dir.path(), &["add", "alpha.rs"]);
    git_in(dir.path(), &["commit", "-m", "initial alpha"]);

    std::fs::write(
        dir.path().join("alpha.rs"),
        "pub fn init() {}\npub const MAGIC_TOKEN: &str = \"v1\";\n",
    )
    .unwrap();
    git_in(dir.path(), &["add", "alpha.rs"]);
    git_in(dir.path(), &["commit", "-m", "add magic token in alpha"]);

    std::fs::write(
        dir.path().join("beta.rs"),
        "pub fn compute_42() -> i32 { 42 }\n",
    )
    .unwrap();
    git_in(dir.path(), &["add", "beta.rs"]);
    git_in(dir.path(), &["commit", "-m", "add compute_42 in beta"]);

    let repo = dir.path().canonicalize().unwrap();
    let path = repo.to_str().unwrap();

    let f_s = CommitFilter::parse("-S:MAGIC_TOKEN");
    let rows_s = GitReader::read_commit_history_paged_with_refs(
        path,
        0,
        50,
        None,
        &HistoryWalkFilter::from_commit_filter(&f_s),
        RefScope::Named,
        None,
    )
    .unwrap();
    assert_eq!(rows_s.len(), 1);
    assert_eq!(rows_s[0].summary, "add magic token in alpha");

    let f_g = CommitFilter::parse(r#"-G:"compute_[0-9]+""#);
    let rows_g = GitReader::read_commit_history_paged_with_refs(
        path,
        0,
        50,
        None,
        &HistoryWalkFilter::from_commit_filter(&f_g),
        RefScope::Named,
        None,
    )
    .unwrap();
    assert_eq!(rows_g.len(), 1);
    assert_eq!(rows_g[0].summary, "add compute_42 in beta");
}

#[test]
fn nul_byte_and_empty_pickaxe_are_rejected() {
    let dir = init_repo();
    git_in(dir.path(), &["commit", "--allow-empty", "-m", "init"]);
    let repo = dir.path().canonicalize().unwrap();
    let path = repo.to_str().unwrap();

    let nul_author = HistoryWalkFilter {
        author: Some("alice\0bob"),
        ..HistoryWalkFilter::default()
    };
    let err = GitReader::read_commit_history_paged_with_refs(
        path,
        0,
        10,
        None,
        &nul_author,
        RefScope::Named,
        None,
    )
    .expect_err("NUL byte must be rejected");
    assert!(err.message().contains("NUL"), "{}", err.message());

    let empty_pickaxe = HistoryWalkFilter {
        pickaxe_string: Some(""),
        ..HistoryWalkFilter::default()
    };
    assert!(GitReader::read_commit_history_paged_with_refs(
        path,
        0,
        10,
        None,
        &empty_pickaxe,
        RefScope::Named,
        None,
    )
    .is_err());
}

#[test]
fn no_merges_and_first_parent_pushdown() {
    let dir = init_repo();
    std::fs::write(dir.path().join("base.txt"), "base\n").unwrap();
    git_in(dir.path(), &["add", "base.txt"]);
    git_in(dir.path(), &["commit", "-m", "base commit"]);

    git_in(dir.path(), &["checkout", "-b", "feature"]);
    std::fs::write(dir.path().join("feat.txt"), "feat\n").unwrap();
    git_in(dir.path(), &["add", "feat.txt"]);
    git_in(dir.path(), &["commit", "-m", "feature branch commit"]);

    git_in(dir.path(), &["checkout", "main"]);
    std::fs::write(dir.path().join("main.txt"), "main\n").unwrap();
    git_in(dir.path(), &["add", "main.txt"]);
    git_in(dir.path(), &["commit", "-m", "main commit"]);

    git_in(
        dir.path(),
        &["merge", "--no-ff", "feature", "-m", "merge feature"],
    );

    let repo = dir.path().canonicalize().unwrap();
    let path = repo.to_str().unwrap();

    let no_merges = CommitFilter::parse("no-merges");
    let rows = GitReader::read_commit_history_paged_with_refs(
        path,
        0,
        50,
        Some("main"),
        &HistoryWalkFilter::from_commit_filter(&no_merges),
        RefScope::Named,
        None,
    )
    .unwrap();
    assert!(
        rows.iter().all(|c| c.parent_ids.len() <= 1),
        "no-merges must exclude merge commits"
    );
    assert!(rows.iter().all(|c| c.summary != "merge feature"));

    let first_parent = CommitFilter::parse("first-parent");
    let fp_rows = GitReader::read_commit_history_paged_with_refs(
        path,
        0,
        50,
        Some("main"),
        &HistoryWalkFilter::from_commit_filter(&first_parent),
        RefScope::Named,
        None,
    )
    .unwrap();
    assert!(
        fp_rows.iter().all(|c| c.summary != "feature branch commit"),
        "first-parent must exclude side-branch commits"
    );
    assert!(fp_rows.iter().any(|c| c.summary == "merge feature"));
    assert!(fp_rows.iter().any(|c| c.summary == "main commit"));
}

#[test]
fn leading_dash_values_are_passed_as_attached_values_not_flags() {
    let dir = init_repo();
    std::fs::write(dir.path().join("flag.txt"), "--exec=bad\n").unwrap();
    git_in(dir.path(), &["add", "flag.txt"]);
    git_in(dir.path(), &["commit", "-m", "--format=evil"]);

    let repo = dir.path().canonicalize().unwrap();
    let path = repo.to_str().unwrap();

    let grep_dash = CommitFilter::parse("grep:--format=evil");
    let rows = GitReader::read_commit_history_paged_with_refs(
        path,
        0,
        50,
        None,
        &HistoryWalkFilter::from_commit_filter(&grep_dash),
        RefScope::Named,
        None,
    )
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].summary, "--format=evil");

    let pickaxe_dash = CommitFilter::parse("-S:--exec=bad");
    let rows_s = GitReader::read_commit_history_paged_with_refs(
        path,
        0,
        50,
        None,
        &HistoryWalkFilter::from_commit_filter(&pickaxe_dash),
        RefScope::Named,
        None,
    )
    .unwrap();
    assert_eq!(rows_s.len(), 1);
    assert_eq!(rows_s[0].summary, "--format=evil");
}
