//! Integration tests for scoped content search (word_regexp, include/exclude globs,
//! match limits up to MAX_MATCHES_CEILING) and staged repository-wide find-and-replace.
mod common;

use waylode_lib::engine::content_search::{
    replace_content, search, ContentReplaceFileSpec, ContentReplaceOptions, ContentSearchOptions,
    DEFAULT_MAX_MATCHES, MAX_MATCHES_CEILING,
};

fn init_repo() -> tempfile::TempDir {
    common::unmetered_spawns();
    let dir = tempfile::tempdir().unwrap();
    common::run_git(dir.path(), &["init", "-q"]);
    common::run_git(dir.path(), &["config", "user.email", "test@example.com"]);
    common::run_git(dir.path(), &["config", "user.name", "Test User"]);
    dir
}

#[test]
fn scoped_search_filters_by_whole_word_and_include_exclude_globs() {
    let dir = init_repo();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::create_dir_all(dir.path().join("docs")).unwrap();
    std::fs::write(
        dir.path().join("src/app.ts"),
        "const token = 1;\nconst tokenValue = 2;\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/app.test.ts"),
        "expect(token).toBe(1);\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("docs/readme.md"), "token docs\n").unwrap();
    common::run_git(dir.path(), &["add", "."]);
    common::run_git(dir.path(), &["commit", "-q", "-m", "init"]);

    let root = dir.path().to_str().unwrap();
    let report = search(
        root,
        "token",
        &ContentSearchOptions {
            fixed_strings: true,
            word_regexp: true,
            include_globs: vec!["src/**".into()],
            exclude_globs: vec!["**/*.test.ts".into()],
            ..Default::default()
        },
        &|| false,
    )
    .unwrap();

    assert_eq!(report.matches.len(), 1);
    assert_eq!(report.matches[0].path, "src/app.ts");
    assert_eq!(report.matches[0].line, 1);
    assert!(!report.truncated);
}

#[test]
fn search_respects_raised_max_matches_above_default_up_to_ceiling() {
    let dir = init_repo();
    let body = "needle line\n".repeat(DEFAULT_MAX_MATCHES + 50);
    std::fs::write(dir.path().join("many.txt"), &body).unwrap();
    common::run_git(dir.path(), &["add", "."]);
    common::run_git(dir.path(), &["commit", "-q", "-m", "many"]);

    let root = dir.path().to_str().unwrap();
    let default_report = search(
        root,
        "needle",
        &ContentSearchOptions {
            fixed_strings: true,
            ..Default::default()
        },
        &|| false,
    )
    .unwrap();
    assert_eq!(default_report.matches.len(), DEFAULT_MAX_MATCHES);
    assert!(default_report.truncated);
    assert_eq!(
        default_report.truncated_reason.as_deref(),
        Some("match_limit")
    );

    let expanded = search(
        root,
        "needle",
        &ContentSearchOptions {
            fixed_strings: true,
            max_matches: Some(MAX_MATCHES_CEILING),
            ..Default::default()
        },
        &|| false,
    )
    .unwrap();
    assert_eq!(expanded.matches.len(), DEFAULT_MAX_MATCHES + 50);
    assert!(!expanded.truncated);
}

#[test]
fn replace_content_supports_dry_run_per_line_opt_out_crlf_and_safety_skips() {
    let dir = init_repo();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/clean.ts"),
        "const foo = 1;\r\nconst foo = 2;\r\nconst foobar = 3;\r\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/mixed.txt"),
        b"foo line 1\r\nfoo line 2\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/invalid_utf8.txt"),
        b"foo \xff\xfe bar\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("src/blocked.ts"), "const foo = 9;\n").unwrap();

    let root = dir.path().to_str().unwrap();
    let targets = vec![
        ContentReplaceFileSpec {
            path: "src/clean.ts".into(),
            lines: Some(vec![2, 3]),
        },
        ContentReplaceFileSpec {
            path: "src/mixed.txt".into(),
            lines: None,
        },
        ContentReplaceFileSpec {
            path: "src/invalid_utf8.txt".into(),
            lines: None,
        },
        ContentReplaceFileSpec {
            path: "src/blocked.ts".into(),
            lines: None,
        },
    ];

    // Dry-run previews exact counts and safety skips without modifying disk.
    let preview = replace_content(
        root,
        "foo",
        "baz",
        &ContentReplaceOptions {
            fixed_strings: true,
            word_regexp: true,
            dry_run: true,
            ..Default::default()
        },
        &targets,
        |_| Ok(()),
    )
    .unwrap();
    assert!(preview.dry_run);
    assert_eq!(preview.files_matched, 2);
    assert_eq!(preview.files_modified, 0);
    assert_eq!(preview.replacements, 2);
    assert_eq!(preview.skipped.len(), 2);
    assert!(preview.skipped.iter().any(|s| s.path == "src/mixed.txt"));
    assert!(preview
        .skipped
        .iter()
        .any(|s| s.path == "src/invalid_utf8.txt"));

    // Apply replaces only selected line 2 in clean.ts (preserving CRLF and line 1 + foobar),
    // skips mixed-EOL and invalid UTF-8, and respects policy rejection for blocked.ts.
    let applied = replace_content(
        root,
        "foo",
        "baz",
        &ContentReplaceOptions {
            fixed_strings: true,
            word_regexp: true,
            dry_run: false,
            ..Default::default()
        },
        &targets,
        |path| {
            if path == "src/blocked.ts" {
                Err("Blocked by test policy".into())
            } else {
                Ok(())
            }
        },
    )
    .unwrap();
    assert!(!applied.dry_run);
    assert_eq!(applied.files_matched, 2);
    assert_eq!(applied.files_modified, 1);
    assert_eq!(applied.replacements, 2);
    assert_eq!(applied.skipped.len(), 3);

    let clean_bytes = std::fs::read(dir.path().join("src/clean.ts")).unwrap();
    assert_eq!(
        clean_bytes,
        b"const foo = 1;\r\nconst baz = 2;\r\nconst foobar = 3;\r\n"
    );
    assert_eq!(
        std::fs::read(dir.path().join("src/mixed.txt")).unwrap(),
        b"foo line 1\r\nfoo line 2\n"
    );
    assert_eq!(
        std::fs::read(dir.path().join("src/invalid_utf8.txt")).unwrap(),
        b"foo \xff\xfe bar\n"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("src/blocked.ts")).unwrap(),
        "const foo = 9;\n"
    );
}
