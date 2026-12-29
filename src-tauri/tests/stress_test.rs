// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use waylode_lib::procguard::LockedSpawn;
mod common;
use std::process::Command as StdCommand;
use std::time::Instant;
use waylode_lib::analyzer::LocCounter;
use waylode_lib::diff::{
    compute_word_diff, ConflictResolver, DiffLineType, FilePatch, IndexEntry, PatchBuilder,
    UnifiedDiffHunk, UnifiedDiffLine,
};
use waylode_lib::engine::{GitReader, GitWriter};
use waylode_lib::graph::{LaneSolver, RawCommitNode};

fn init_repo_with_base_file() -> tempfile::TempDir {
    common::unmetered_spawns();
    let dir = tempfile::TempDir::new().expect("tempdir");
    let git = |args: &[&str]| {
        let out = StdCommand::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .current_dir(dir.path())
            .output_locked()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    let _ = StdCommand::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(dir.path())
        .status_locked()
        .expect("git init");
    common::trust_repo(dir.path());
    git(&["config", "user.name", "t"]);
    git(&["config", "user.email", "t@t"]);
    git(&["config", "commit.gpgsign", "false"]);
    // Windows installs git with core.autocrlf=true in its system config, so a
    // fixture repo inherits it and git rewrites LF to CRLF on checkout --
    // silently breaking every assertion below that compares exact bytes.
    // These tests own their line endings; pin the policy rather than
    // inherit the host's.
    git(&["config", "core.autocrlf", "false"]);
    std::fs::write(dir.path().join("lib.rs"), "fn a() {}\nfn b() {}\n").unwrap();
    git(&["add", "--", "lib.rs"]);
    git(&["commit", "-m", "base"]);
    dir
}

fn addition(content: &str, selected: bool) -> UnifiedDiffLine {
    UnifiedDiffLine {
        line_type: DiffLineType::Addition,
        old_line_no: None,
        new_line_no: Some(2),
        content: content.to_string(),
        is_selected: selected,
        no_newline: false,
    }
}

/// End-to-end: a valid multi-hunk selection flows validate -> build ->
/// `git apply --cached` and lands staged in the index.
#[test]
fn selective_staging_applies_a_valid_patch_to_the_index() {
    let repo = init_repo_with_base_file();
    let file_patch = FilePatch {
        old_path: "lib.rs".to_string(),
        new_path: "lib.rs".to_string(),
        hunks: vec![UnifiedDiffHunk {
            old_start: 1,
            old_lines: 2,
            new_start: 1,
            new_lines: 3,
            header: String::new(),
            lines: vec![
                UnifiedDiffLine {
                    line_type: DiffLineType::Context,
                    old_line_no: Some(1),
                    new_line_no: Some(1),
                    content: "fn a() {}".to_string(),
                    is_selected: false,
                    no_newline: false,
                },
                addition("fn staged() {}", true),
                UnifiedDiffLine {
                    line_type: DiffLineType::Context,
                    old_line_no: Some(2),
                    new_line_no: Some(3),
                    content: "fn b() {}".to_string(),
                    is_selected: false,
                    no_newline: false,
                },
            ],
        }],
    };
    PatchBuilder::validate_file_patch(&file_patch).expect("patch must validate");
    let patch = PatchBuilder::build_selective_patch(&file_patch, true);
    // The id of the base file's content, as a diff would show it.
    let shown = IndexEntry::shown_by(&file_patch, true, "83021ca");
    GitWriter::apply_patch_to_index(repo.path().to_str().unwrap(), &patch, &shown)
        .expect("apply patch to index");

    let staged = StdCommand::new("git")
        .args(["show", ":lib.rs"])
        .current_dir(repo.path())
        .output_locked()
        .expect("read index");
    assert!(staged.status.success());
    let text = String::from_utf8_lossy(&staged.stdout);
    assert!(text.contains("fn staged() {}"), "staged: {text}");
    assert!(text.contains("fn a() {}") && text.contains("fn b() {}"));
    // The worktree never saw the addition.
    let worktree = std::fs::read_to_string(repo.path().join("lib.rs")).unwrap();
    assert!(!worktree.contains("fn staged() {}"));
}

/// The command layer's guard rail: hostile FilePatch values are rejected by
/// the builder validation before any git invocation happens.
#[test]
fn selective_staging_rejects_hostile_patches_before_git_runs() {
    let repo = init_repo_with_base_file();
    let mut header_smuggle = addition("fn ok() {}", true);
    header_smuggle.content =
        "fn ok() {}\n--- a/evil.rs\n+++ b/evil.rs\n@@ -0,0 +1,1 @@\n+pwned".into();
    let cases = vec![
        FilePatch {
            old_path: "../../outside.rs".to_string(),
            new_path: "../../outside.rs".to_string(),
            hunks: Vec::new(),
        },
        FilePatch {
            old_path: "/etc/passwd".to_string(),
            new_path: "/etc/passwd".to_string(),
            hunks: Vec::new(),
        },
        FilePatch {
            old_path: "lib.rs".to_string(),
            new_path: "lib.rs".to_string(),
            hunks: vec![UnifiedDiffHunk {
                old_start: 1,
                old_lines: 1,
                new_start: 1,
                new_lines: 1,
                header: String::new(),
                lines: vec![header_smuggle],
            }],
        },
    ];
    for case in &cases {
        let err =
            PatchBuilder::validate_file_patch(case).expect_err("hostile patch must be rejected");
        assert!(!err.is_empty());
        // And nothing was staged.
        let out = StdCommand::new("git")
            .args(["diff", "--cached", "--name-only"])
            .current_dir(repo.path())
            .output_locked()
            .expect("diff");
        assert!(out.status.success());
        assert!(String::from_utf8_lossy(&out.stdout).trim().is_empty());
    }
}

#[test]
fn test_100k_commit_graph_stress_and_throughput() {
    let mut commits = Vec::with_capacity(100_000);
    for i in (1..=100_000).rev() {
        let id = format!("commit_{:06}", i);
        let parents = if i == 100_000 {
            vec![]
        } else if i % 10 == 0 {
            vec![
                format!("commit_{:06}", i + 1),
                format!("commit_{:06}", i + 2),
            ]
        } else {
            vec![format!("commit_{:06}", i + 1)]
        };

        commits.push(RawCommitNode {
            id,
            parent_ids: parents,
            timestamp: 1700000000 + (100_000 - i) as i64,
            author_name: "Engineer".to_string(),
            author_email: "eng@example.com".to_string(),
            summary: format!("Commit message {}", i),
        });
    }

    let start = Instant::now();
    let mut solver = LaneSolver::new(12);
    let visual_rows = solver.solve(commits.to_vec());
    let duration = start.elapsed();

    assert_eq!(visual_rows.len(), 100_000);

    // Viewport slicing is plain slice arithmetic on the payload rows; no
    // side index is built or shipped.
    assert_eq!(visual_rows[50_000..50_050].len(), 50);
    assert!(visual_rows.iter().all(|row| !row.id.is_empty()));

    println!(
        "Processed 100,000 commits in {:?} ({:.0} commits/sec)",
        duration,
        100_000.0 / duration.as_secs_f64(),
    );
}

#[test]
fn test_extreme_octopus_merge_20_parents() {
    let mut solver = LaneSolver::new(12);
    let mut parents = Vec::new();
    let mut commits = Vec::new();

    for i in 1..=20 {
        parents.push(format!("parent_{:02}", i));
    }

    commits.push(RawCommitNode {
        id: "big_octopus".to_string(),
        parent_ids: parents.clone(),
        timestamp: 2000,
        author_name: "Architect".to_string(),
        author_email: "arch@example.com".to_string(),
        summary: "Octopus merge of 20 branches".to_string(),
    });

    for p in &parents {
        commits.push(RawCommitNode {
            id: p.clone(),
            parent_ids: vec!["root".to_string()],
            timestamp: 1000,
            author_name: "Dev".to_string(),
            author_email: "dev@example.com".to_string(),
            summary: format!("Branch {}", p),
        });
    }

    commits.push(RawCommitNode {
        id: "root".to_string(),
        parent_ids: vec![],
        timestamp: 500,
        author_name: "Root".to_string(),
        author_email: "root@example.com".to_string(),
        summary: "Initial commit".to_string(),
    });

    let visual_rows = solver.solve(commits.to_vec());
    assert_eq!(visual_rows.len(), 22);
    assert_eq!(visual_rows[0].connections.len(), 20);
}

#[test]
fn test_adversarial_word_diff_inputs() {
    let old_line = "const greeting = 'こんにちは世界 🚀'; // old comment";
    let new_line = "const greeting = 'こんばんは世界 🌟'; // new comment";

    let diff = compute_word_diff(old_line, new_line);
    assert!(!diff.original_segments.is_empty());
    assert!(!diff.modified_segments.is_empty());

    let empty_diff = compute_word_diff("", "new content added");
    assert_eq!(empty_diff.modified_segments[0].text, "new content added");
}

#[test]
fn test_massive_minified_line_diff_protection() {
    let huge_line_1 = "x".repeat(60_000);
    let huge_line_2 = "y".repeat(60_000);

    let start = Instant::now();
    let diff = compute_word_diff(&huge_line_1, &huge_line_2);
    let elapsed = start.elapsed();

    assert!(elapsed.as_millis() < 50);
    assert_eq!(diff.original_segments.len(), 1);
    assert_eq!(diff.modified_segments.len(), 1);
}

#[test]
fn test_extended_lanes_density_over_64() {
    let mut solver = LaneSolver::new(12);
    let mut commits = Vec::new();
    let mut merge_parents = Vec::new();

    // Create 70 distinct parent targets for an octopus merge
    for i in 1..=70 {
        let pid = format!("p_{:03}", i);
        merge_parents.push(pid);
    }

    // Top merge commit pointing to 70 distinct parents simultaneously
    commits.push(RawCommitNode {
        id: "mega_merge".to_string(),
        parent_ids: merge_parents.clone(),
        timestamp: 3000,
        author_name: "Architect".to_string(),
        author_email: "arch@example.com".to_string(),
        summary: "Mega merge 70".to_string(),
    });

    for p in &merge_parents {
        commits.push(RawCommitNode {
            id: p.clone(),
            parent_ids: vec!["root".to_string()],
            timestamp: 1000,
            author_name: "Dev".to_string(),
            author_email: "dev@example.com".to_string(),
            summary: format!("Branch {}", p),
        });
    }

    commits.push(RawCommitNode {
        id: "root".to_string(),
        parent_ids: vec![],
        timestamp: 500,
        author_name: "Root".to_string(),
        author_email: "root@example.com".to_string(),
        summary: "Root commit".to_string(),
    });

    let visual_rows = solver.solve(commits.to_vec());
    assert_eq!(visual_rows.len(), 72);

    // All 70 parents of mega_merge get discrete columns: the solver has no
    // 64-lane bitmask ceiling, so lanes past 64 are ordinary rows.
    assert!(
        visual_rows.iter().any(|row| row.lane >= 64),
        "70 distinct parents must spread past column 64"
    );
}

#[test]
fn test_conflict_resolver_diff3_with_base() {
    let raw = r#"def calculate():
<<<<<<< HEAD
    return 42 * 2
||||||| merged common ancestors
    return 42
=======
    return 42 * 100
>>>>>>> feature-calc
"#;

    let doc = ConflictResolver::parse("calc.py", raw);
    assert_eq!(doc.total_conflicts, 1);

    if let waylode_lib::diff::FileSegment::Conflict(ref chunk) = doc.segments[1] {
        assert_eq!(chunk.base_content.as_deref(), Some("    return 42"));
        assert_eq!(chunk.ours_content, "    return 42 * 2");
        assert_eq!(chunk.theirs_content, "    return 42 * 100");
    }
}

#[test]
fn test_large_file_loc_analyzer() {
    let mut large_code = String::with_capacity(1_000_000);
    for i in 0..20_000 {
        if i % 4 == 0 {
            large_code.push_str("// Comment line\n");
        } else if i % 4 == 1 {
            large_code.push('\n');
        } else {
            large_code.push_str("let x = calculate_val();\n");
        }
    }

    let counts = LocCounter::count(&large_code, Some("//"));
    assert_eq!(counts.total_lines, 20_000);
    assert_eq!(counts.comment_lines, 5_000);
    assert_eq!(counts.blank_lines, 5_000);
    assert_eq!(counts.code_lines, 10_000);
}

/// Adversarial line counting: inputs built to break the scanner's state
/// machine rather than to be counted correctly.
///
/// The counter carries state across lines (block-comment depth, open strings),
/// which is exactly what makes it correct and exactly what makes it attackable.
/// Every case here is a shape that could make it loop, panic, slice a
/// multi-byte character, or silently reclassify the rest of a file.
#[test]
fn loc_counter_survives_adversarial_content() {
    use waylode_lib::analyzer::LocCounter;

    let cases: Vec<(&str, String)> = vec![
        ("empty", String::new()),
        ("only newlines", "\n".repeat(50_000)),
        ("no trailing newline", "fn a() {}".to_string()),
        ("lone carriage returns", "a\rb\rc".to_string()),
        ("mixed line endings", "a\r\nb\nc\r\n".to_string()),
        ("one enormous line", "x".repeat(1_000_000)),
        // An unterminated block comment must not loop; the rest stays comment.
        ("unterminated block", format!("/*{}", "a".repeat(100_000))),
        // Alternating open/close hammers the depth counter both ways.
        ("nesting churn", "/*/**/".repeat(20_000)),
        // Deep nesting past the cap must saturate, never overflow.
        ("deep nesting", "/*".repeat(200_000)),
        // An unterminated string on every line: the single-line reset is what
        // stops this turning the whole file into one literal.
        ("quote storm", "let s = \"unclosed\n".repeat(20_000)),
        // A closing delimiter with nothing open.
        ("orphan close", "*/\n".repeat(20_000)),
        // Delimiters split across a line boundary must not join up.
        ("split delimiter", "/\n*\n".repeat(20_000)),
        // Multi-byte content beside every delimiter: the scanner walks bytes,
        // so a naive slice here would panic on a char boundary.
        ("multibyte soup", "日本//語/*テ*/ス\"ト\"\n".repeat(20_000)),
        ("emoji", "🙂// 🙃\n/* 🙂 */\n".repeat(10_000)),
        // Control bytes inside otherwise valid UTF-8.
        ("control bytes", "a\u{0}b\n\u{7}// c\n".repeat(10_000)),
        // A trailing backslash must not let the escape read past end of line.
        ("trailing escape", "let s = \"a\\\n".repeat(20_000)),
        ("bom only", "\u{feff}".to_string()),
        (
            "bom then comments",
            format!("\u{feff}{}", "// c\n".repeat(10_000)),
        ),
        // Every delimiter this table knows, interleaved.
        (
            "delimiter salad",
            "//#--;%!<!--/*(*{-#|;;*)-}*/-->\n".repeat(10_000),
        ),
    ];

    // Every language, because the syntax table picks different delimiters and a
    // panic in any one of them aborts a whole language-stats scan.
    let languages = [
        "Rust",
        "C",
        "C++",
        "Python",
        "JavaScript",
        "TypeScript",
        "Go",
        "YAML",
        "HTML",
        "CSS",
        "SQL",
        "Lua",
        "Haskell",
        "Clojure",
        "OCaml",
        "Ruby",
        "Julia",
        "Elixir",
        "Erlang",
        "WebAssembly",
        "Batchfile",
        "PHP",
        "Shell",
        "JSON",
        "Markdown",
        "Svelte",
        "D",
        "Fortran",
    ];

    for (label, content) in &cases {
        // Counted after the byte-order mark, because the counter strips it
        // first: a BOM is an encoding marker, not content. This matters only
        // for the degenerate BOM-only file, where `str::lines()` reports one
        // line and the counter — correctly — reports none. Every other input
        // sees the two agree, so this still catches a lost or invented line.
        let expected_lines = content.trim_prefix('\u{feff}').lines().count();
        for lang in languages {
            let counts = LocCounter::count_for_language(content, lang);
            // The one invariant that must hold for every input: each line is
            // counted exactly once, in exactly one bucket.
            assert_eq!(
                counts.code_lines + counts.comment_lines + counts.blank_lines,
                counts.total_lines,
                "{lang} did not partition lines for {label}"
            );
            assert_eq!(
                counts.total_lines, expected_lines,
                "{lang} lost or invented lines for {label}"
            );
        }
    }
}

/// An unbalanced quote must not change how anything after it is counted.
///
/// This is the bound that makes single-line strings reset at end of line. Its
/// absence is not a crash — it is a file where every comment below a stray
/// apostrophe silently becomes code.
#[test]
fn an_unbalanced_quote_cannot_change_the_rest_of_a_file() {
    use waylode_lib::analyzer::LocCounter;

    let tail = "# a real comment\nkey: value\n# another comment\n";
    let clean = LocCounter::count_for_language(tail, "YAML");
    assert_eq!(clean.comment_lines, 2, "fixture sanity");

    for prefix in [
        "name: it's fine\n",
        "quote: \"unclosed\n",
        "both: \"it's\n",
        "apostrophes: don't won't can't\n",
    ] {
        let combined = LocCounter::count_for_language(&format!("{prefix}{tail}"), "YAML");
        assert_eq!(
            combined.comment_lines, clean.comment_lines,
            "prefix {prefix:?} leaked string state into the rest of the file"
        );
    }
}

#[test]
fn test_ref_name_injection_adversarial_suite() {
    use waylode_lib::engine::git_writer::{
        validate_oid, validate_oid_or_revision, validate_ref_name,
    };

    // Names git itself refuses (`git help check-ref-format`), plus the two
    // rules this app keeps stricter than git: a leading `-` and the C1
    // controls U+0080-U+009F. Every one must stay rejected.
    let rejected_refs = vec![
        // A leading '-' would be read as an option.
        "-u",
        "-",
        "--",
        "--upload-pack=echo pwned",
        "--exec=calc",
        // Empty, and path components git cannot store.
        "",
        "refs/heads/../../etc/passwd",
        "foo..bar",
        "..",
        "foo//bar",
        "/foo",
        "branch/",
        "branch.lock",
        "a/b.lock/c",
        ".hidden",
        "a/.hidden",
        "foo.",
        "foo/bar.",
        // '@' forms.
        "@",
        "HEAD@{1}",
        "a@{b",
        "@{",
        // Control characters, whitespace, DEL and C1.
        "foo\0bar",
        "foo\nbar",
        "foo\tbar",
        "foo\u{1}bar",
        "foo\u{7f}bar",
        "foo\u{85}bar",
        "foo\u{9b}bar",
        "foo bar",
        "foo; rm -rf /",
        // The glob and revision-syntax characters git forbids.
        "foo*bar",
        "foo?bar",
        "foo[bar]",
        "foo[",
        "foo:bar",
        "foo^bar",
        "foo~bar",
        "foo\\bar",
    ];

    for bad_ref in rejected_refs {
        assert!(
            validate_ref_name(bad_ref).is_err(),
            "Expected bad ref {:?} to fail validation",
            bad_ref
        );
    }

    // Shell-dangerous but legal to git. These were on the old reject list;
    // git is exec'd with an argv and no shell, so refusing them bought
    // nothing and made real branches (`fix/a&b`) unusable. That they are inert
    // is proved by execution in
    // `shell_metacharacter_ref_names_are_inert_through_the_git_writer`.
    let accepted_shell_dangerous_refs = vec![
        "foo`calc`",
        "foo$BAR",
        "foo|bar",
        "foo&bar",
        "foo;bar",
        "fix/a&b",
        "a(b)",
        "x=y",
        "a<b>c",
        "a!b",
        "a'b",
        "a\"b",
        "a{b}",
        "a]b",
        "$(touch${IFS}PWNED)",
    ];

    for dangerous_ref in accepted_shell_dangerous_refs {
        assert!(
            validate_ref_name(dangerous_ref).is_ok(),
            "Expected {:?} to pass validation: git allows it and there is no shell",
            dangerous_ref
        );
    }

    let valid_refs = vec![
        "main",
        "master",
        "develop",
        "feature/auth-oauth2",
        "fix/issue-123_test",
        "release/v1.0.0",
        "chore/deps-update",
    ];

    for good_ref in valid_refs {
        assert!(
            validate_ref_name(good_ref).is_ok(),
            "Expected valid ref '{}' to pass validation",
            good_ref
        );
    }

    assert!(validate_oid("4b825dc642cb6eb9a060e54bf8d69288fbee4904").is_ok());
    assert!(validate_oid("4b825dc").is_ok());
    assert!(validate_oid("-u").is_err());
    assert!(validate_oid("4b825dc; rm -rf").is_err());

    assert!(validate_oid_or_revision("HEAD~5").is_ok());
    assert!(validate_oid_or_revision("HEAD^").is_ok());
    assert!(validate_oid_or_revision("main").is_ok());
    assert!(validate_oid_or_revision("-u").is_err());
    assert!(validate_oid_or_revision("HEAD; rm -rf").is_err());
}

/// Every entry named `name` anywhere under `root`, `.git` included.
fn entries_named(root: &std::path::Path, name: &str, found: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(root).expect("read_dir").flatten() {
        let path = entry.path();
        if entry.file_name() == name {
            found.push(path.clone());
        }
        if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
            entries_named(&path, name, found);
        }
    }
}

/// The injection guarantee for ref names, proved by execution rather than by a
/// reject list. `validate_ref_name` follows git's own rules, so a name made of
/// shell syntax is legal; what keeps it harmless is that every writer hands it
/// to git as one argv element and no shell reads it. Here each such name is
/// made, checked out, renamed, tagged and deleted through the real
/// `GitWriter`, with a command in the name that would drop a `PWNED` file if
/// any layer ever ran it through a shell.
#[test]
fn shell_metacharacter_ref_names_are_inert_through_the_git_writer() {
    common::unmetered_spawns();
    let repo = init_repo_with_base_file();
    let path = repo
        .path()
        .to_str()
        .expect("utf-8 fixture path")
        .to_string();
    let canary = "PWNED";
    // A shell started by git would run in the repository, but a layer that
    // forgot the working directory would run in ours; watch both.
    let process_dir = std::env::current_dir().expect("cwd");
    assert!(
        !process_dir.join(canary).exists(),
        "{canary} already exists in the process directory, so it cannot witness anything"
    );

    // `${IFS}` stands in for the space git forbids in a ref name.
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut names = vec![
        "x;touch${IFS}PWNED",
        "`touch${IFS}PWNED`",
        "$(touch${IFS}PWNED)",
        "a&&touch${IFS}PWNED",
        "a&touch${IFS}PWNED&",
        "fix/a&b",
        "feat(ui)=x",
    ];
    // Legal on every platform git runs on, but not as file names on Windows,
    // where a ref is a file under .git/refs.
    #[cfg(unix)]
    names.extend(["a|touch${IFS}PWNED", "x>PWNED", "a\"b", "a<b>c"]);

    // A control that can fail: the same text IS dangerous when a shell reads
    // it, so an absent canary below means something.
    #[cfg(unix)]
    {
        let control = tempfile::TempDir::new().expect("tempdir");
        let status = StdCommand::new("sh")
            .arg("-c")
            .arg(format!("true {}", names[0]))
            .current_dir(control.path())
            .status_locked()
            .expect("sh");
        assert!(status.success());
        assert!(
            control.path().join(canary).exists(),
            "the canary command is not dangerous under a shell, so this test proves nothing"
        );
    }

    let git_text = |args: &[&str]| -> String {
        let out = StdCommand::new("git")
            .args(args)
            .current_dir(repo.path())
            .output_locked()
            .expect("spawn git");
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let branches = || -> Vec<String> {
        git_text(&["for-each-ref", "--format=%(refname:short)", "refs/heads"])
            .lines()
            .map(str::to_string)
            .collect()
    };
    let tags = || -> Vec<String> {
        git_text(&["for-each-ref", "--format=%(refname:short)", "refs/tags"])
            .lines()
            .map(str::to_string)
            .collect()
    };

    for name in names {
        GitWriter::create_branch(&path, name, None)
            .unwrap_or_else(|e| panic!("create {name:?}: {e}", e = e.message()));
        assert!(
            branches().iter().any(|b| b == name),
            "{name:?} not created as named"
        );

        GitWriter::checkout_branch(&path, name)
            .unwrap_or_else(|e| panic!("checkout {name:?}: {e}", e = e.message()));
        assert_eq!(git_text(&["symbolic-ref", "--short", "HEAD"]).trim(), name);

        GitWriter::checkout_branch(&path, "main").expect("back to main");
        let renamed = format!("{name}-renamed");
        GitWriter::rename_branch(&path, name, &renamed)
            .unwrap_or_else(|e| panic!("rename {name:?}: {e}", e = e.message()));
        let listed = branches();
        assert!(listed.contains(&renamed), "{renamed:?} missing: {listed:?}");
        assert!(
            !listed.iter().any(|b| b == name),
            "{name:?} should be gone: {listed:?}"
        );
        GitWriter::delete_branch(&path, &renamed, false)
            .unwrap_or_else(|e| panic!("delete {renamed:?}: {e}", e = e.message()));
        assert!(!branches().contains(&renamed));

        GitWriter::create_tag(&path, name, None, None, false, None)
            .unwrap_or_else(|e| panic!("tag {name:?}: {e}", e = e.message()));
        assert!(
            tags().iter().any(|t| t == name),
            "tag {name:?} not created as named"
        );
        GitWriter::delete_tag(&path, name)
            .unwrap_or_else(|e| panic!("untag {name:?}: {e}", e = e.message()));
        assert!(!tags().iter().any(|t| t == name));
    }

    let mut found = Vec::new();
    entries_named(repo.path(), canary, &mut found);
    assert!(found.is_empty(), "a ref name was executed: {found:?}");
    assert!(
        !process_dir.join(canary).exists(),
        "a ref name was executed in the process directory"
    );
}

#[test]
fn test_corrupt_dag_cycle_and_disconnected_subgraphs() {
    let mut solver = LaneSolver::new(12);

    // Create a cyclic graph: c1 -> c2 -> c1 (simulating corrupt or circular git graph)
    let cyclic_commits = [
        RawCommitNode {
            id: "c1".to_string(),
            parent_ids: vec!["c2".to_string()],
            timestamp: 2000,
            author_name: "Dev".to_string(),
            author_email: "dev@example.com".to_string(),
            summary: "Commit 1".to_string(),
        },
        RawCommitNode {
            id: "c2".to_string(),
            parent_ids: vec!["c1".to_string()],
            timestamp: 1000,
            author_name: "Dev".to_string(),
            author_email: "dev@example.com".to_string(),
            summary: "Commit 2".to_string(),
        },
    ];

    let rows = solver.solve(cyclic_commits.to_vec());
    assert_eq!(rows.len(), 2);
    assert!(!rows[0].connections.is_empty());
}

#[test]
fn test_unclosed_conflict_markers_resilience() {
    let broken_conflict = r#"
line 1
<<<<<<< HEAD
ours line
=======
theirs line without end marker
"#;

    let doc = ConflictResolver::parse("broken.txt", broken_conflict);
    // Recovery keeps all source bytes, while malformed markers cannot be
    // finalized as a successfully resolved file.
    assert_eq!(doc.total_conflicts, 0);
    assert!(ConflictResolver::render_resolved(&doc).is_err());
    assert_eq!(
        ConflictResolver::render_preview(&doc).unwrap(),
        broken_conflict
    );
}

#[test]
fn test_stack_tree_cyclic_ancestry_safety() {
    use std::collections::HashMap;
    use waylode_lib::stack::StackTreeEngine;

    let mut branch_tips = HashMap::new();
    branch_tips.insert("feat-a".to_string(), "c1".to_string());
    branch_tips.insert("feat-b".to_string(), "c2".to_string());

    let mut commit_parents = HashMap::new();
    // Circular link in commit graph
    commit_parents.insert("c1".to_string(), vec!["c2".to_string()]);
    commit_parents.insert("c2".to_string(), vec!["c1".to_string()]);

    let nodes = StackTreeEngine::build_stack_hierarchy(&branch_tips, &commit_parents, "main");
    assert_eq!(nodes.len(), 2);

    let breadcrumbs = StackTreeEngine::get_ancestry_breadcrumbs(&nodes, "feat-a");
    assert!(!breadcrumbs.breadcrumb_chain.is_empty());
}

/// Path-scoped commit diffs must stay bounded when one commit touches thousands
/// of files: transferring the full `git show` over IPC is the bottleneck this
/// command exists to avoid.
#[test]
fn commit_file_diff_stays_scoped_on_a_5000_file_commit() {
    common::unmetered_spawns();
    let dir = tempfile::TempDir::new().expect("tempdir");
    let git = |args: &[&str]| {
        let out = StdCommand::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .current_dir(dir.path())
            .output_locked()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    let _ = StdCommand::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(dir.path())
        .status_locked()
        .expect("git init");
    common::trust_repo(dir.path());
    // Windows installs git with core.autocrlf=true in its system config, so a
    // fixture repo inherits it and git rewrites LF to CRLF on checkout --
    // silently breaking every assertion below that compares exact bytes.
    // These tests own their line endings; pin the policy rather than
    // inherit the host's.
    git(&["config", "core.autocrlf", "false"]);
    let files_dir = dir.path().join("bulk");
    std::fs::create_dir_all(&files_dir).unwrap();
    const N: usize = 5_000;
    for i in 0..N {
        std::fs::write(files_dir.join(format!("f{i}.txt")), format!("v0-{i}\n")).unwrap();
    }
    git(&["add", "-A"]);
    git(&["commit", "-m", "bulk v0"]);
    std::fs::write(files_dir.join("f0.txt"), "v1-target\n").unwrap();
    std::fs::write(files_dir.join("f4999.txt"), "v1-other\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-m", "bulk v1"]);
    let head = String::from_utf8(
        StdCommand::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(dir.path())
            .output_locked()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    let path = dir.path().to_string_lossy().into_owned();
    let scoped = GitReader::get_commit_file_diff(&path, &head, "bulk/f0.txt")
        .expect("scoped")
        .text;
    assert!(
        scoped.contains("v1-target"),
        "must contain the requested file: {scoped}"
    );
    assert!(
        !scoped.contains("v1-other"),
        "must not carry a sibling file from the 5000-file commit"
    );
    assert!(
        scoped.len() < 64 * 1024,
        "path-scoped diff must stay small, got {} bytes",
        scoped.len()
    );
}

// ---------------------------------------------------------------------------
// discard_changes under a held .git/index.lock
// ---------------------------------------------------------------------------

/// Deterministic clean-failure trigger for discard_changes: holding
/// `.git/index.lock` makes BOTH underlying commands fail (restore and clean
/// each need the index), so the call must surface a proper Err naming the
/// lock — never a silent Ok — leave the working tree untouched, keep working
/// once the lock is released, and not leak the stale lock itself.
#[test]
fn discard_changes_reports_err_while_index_lock_is_held_and_recovers() {
    common::unmetered_spawns();
    let dir = init_repo_with_base_file();
    let path = dir.path().to_str().unwrap().to_string();

    // A tracked modification that the discard is supposed to revert.
    std::fs::write(dir.path().join("lib.rs"), "fn mutated() {}\n").unwrap();

    let lock = dir.path().join(".git").join("index.lock");
    std::fs::write(&lock, b"held by a concurrent git process").unwrap();

    let result = GitWriter::discard_changes(&path, "lib.rs");
    let err = match result {
        Err(err) => err,
        Ok(()) => panic!(
            "discard under a held index.lock reported success; \
             a check that could not run must not read as a pass"
        ),
    };
    assert!(
        err.contains("index.lock"),
        "error should name the actual obstruction, got: {err}",
        err = err.message()
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("lib.rs")).unwrap(),
        "fn mutated() {}\n",
        "working tree must be untouched while the lock is held"
    );
    assert!(lock.exists(), "the test harness's own lock must survive");

    // Release: the identical call now succeeds and reverts the file.
    std::fs::remove_file(&lock).unwrap();
    GitWriter::discard_changes(&path, "lib.rs")
        .expect("discard must succeed once the lock is gone");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("lib.rs")).unwrap(),
        "fn a() {}\nfn b() {}\n",
        "discard after lock release must restore tracked content"
    );
}

// ---------------------------------------------------------------------------
// worktree roundtrip through the command layer's engine seam
// ---------------------------------------------------------------------------

/// list/add/remove roundtrip over linked worktrees.
///
/// NOTE: written as a plain `#[test]`, not `#[tokio::test]`: this crate has
/// NO direct tokio dependency (it arrives transitively via tauri) and the
/// hardening budget forbids adding one, so the async command wrappers cannot
/// be awaited here. The commands themselves are one-line off_thread hops over
/// exactly these engine functions, so exercising them exercises everything
/// the command layer adds beyond scheduling.
#[test]
fn worktree_list_add_remove_roundtrip_on_a_temp_repo() {
    use waylode_lib::engine::worktree::{add_worktree, list_worktrees, remove_worktree};

    let dir = init_repo_with_base_file();
    let repo = dir.path().to_str().unwrap().to_string();
    let parent = tempfile::TempDir::new().unwrap();
    let target = parent.path().join("wt-feature");
    let target_str = target.to_str().unwrap();

    // Baseline listing: exactly the main worktree, not bare, on main.
    let before = list_worktrees(&repo).expect("initial list");
    assert_eq!(before.len(), 1, "fresh repo has only its main worktree");
    assert!(before[0].is_main);

    // Add a linked worktree on a new branch.
    add_worktree(&repo, target_str, Some("feature/wt"), None, false).expect("worktree add");
    common::trust_repo(&target);
    assert!(
        target.join(".git").is_file(),
        "linked worktree uses a gitfile"
    );

    // Listing sees both, main first, with branch names resolved.
    let listed = list_worktrees(&repo).expect("list after add");
    assert_eq!(listed.len(), 2);
    assert!(listed[0].is_main);
    assert!(!listed[0].branch.as_deref().unwrap_or("").is_empty());
    let linked = listed
        .iter()
        .find(|w| !w.is_main)
        .expect("linked entry present");
    assert_eq!(linked.branch.as_deref(), Some("feature/wt"));
    assert!(!linked.is_locked);
    assert!(!linked.is_detached);

    // Remove it; listing collapses back to one, and the directory is gone.
    remove_worktree(
        &repo,
        target_str,
        false,
        waylode_lib::engine::HookCaller::Person,
    )
    .expect("worktree remove");
    let after = list_worktrees(&repo).expect("list after remove");
    assert_eq!(after.len(), 1);
    assert!(
        !target.exists(),
        "removed worktree directory must not linger"
    );

    // Removing an already-removed worktree is refused, not silently Ok.
    assert!(
        remove_worktree(
            &repo,
            target_str,
            false,
            waylode_lib::engine::HookCaller::Person
        )
        .is_err(),
        "double remove must surface as an error"
    );
}

// ---------------------------------------------------------------------------
// Stack hierarchy stress: adversarial grids over StackTreeEngine
// ---------------------------------------------------------------------------

use std::collections::{HashMap, HashSet};
use waylode_lib::stack::{StackTreeEngine, StackedBranchNode};

/// Invariants every build_stack_hierarchy output must satisfy, applied across
/// the whole adversarial grid.
fn expect_stack_invariants(
    nodes: &[StackedBranchNode],
    tips: &HashMap<String, String>,
    default_branch: &str,
) {
    let mut seen = HashSet::new();
    let mut parent_edges = HashSet::new();
    for node in nodes {
        // Every input branch appears exactly once.
        assert!(
            seen.insert(node.branch_name.clone()),
            "duplicate node for {}",
            node.branch_name
        );
        let expected_tip = tips
            .get(&node.branch_name)
            .unwrap_or_else(|| panic!("branch {} missing from input", node.branch_name));
        assert_eq!(&node.tip_commit_id, expected_tip);
        // A parent must be a real branch and never the branch itself.
        if let Some(ref parent) = node.parent_branch_name {
            assert!(tips.contains_key(parent), "phantom parent {parent}");
            assert_ne!(parent, &node.branch_name, "self-parent");
            // Zero-ahead is legal only when the two branches share a tip.
            let zero_ahead_ok = tips.get(parent) == Some(&node.tip_commit_id);
            assert!(
                node.commit_count_ahead_of_parent > 0 || zero_ahead_ok,
                "inflated/zero count for {}",
                node.branch_name
            );
            assert!(
                parent_edges.insert((node.branch_name.clone(), parent.clone())),
                "duplicate edge"
            );
        } else {
            // Parentless nodes report zero ahead — never an invented depth.
            assert_eq!(node.commit_count_ahead_of_parent, 0);
        }
    }
    // The default branch is always root-designated.
    let def = nodes.iter().find(|n| n.branch_name == default_branch);
    if let Some(def) = def {
        assert!(def.parent_branch_name.is_none());
        assert_eq!(def.commit_count_ahead_of_parent, 0);
    }
    // Child lists mirror parent edges exactly.
    let mut expected_children: HashMap<&str, Vec<&str>> = HashMap::new();
    for n in nodes {
        if let Some(ref p) = n.parent_branch_name {
            expected_children
                .entry(p.as_str())
                .or_default()
                .push(&n.branch_name);
        }
    }
    for n in nodes {
        let got = expected_children
            .get(n.branch_name.as_str())
            .cloned()
            .unwrap_or_default();
        let mut sorted_got = n
            .child_branch_names
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        sorted_got.sort();
        let mut sorted_expected = got;
        sorted_expected.sort();
        assert_eq!(
            sorted_got, sorted_expected,
            "child list drift for {}",
            n.branch_name
        );
    }
}

/// 400 branches over a lattice of shared tips, cycles, orphans, twins, and
/// deep chains. The engine must stay total, deterministic, and invariant-clean
/// within a wall-clock budget.
#[test]
fn stack_engine_survives_adversarial_lattice() {
    let started = std::time::Instant::now();

    // Deterministic pseudo-random lattice.
    let mut seed: u64 = 0x5eed;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };

    let mut tips: HashMap<String, String> = HashMap::new();
    let mut parents: HashMap<String, Vec<String>> = HashMap::new();

    // One long spine c0 <- c1 <- ... <- c1999.
    parents.insert("c0".to_string(), vec![]);
    for i in 1..2000usize {
        parents.insert(format!("c{i}"), vec![format!("c{}", i - 1)]);
    }
    tips.insert("main".to_string(), "c1999".to_string());

    // 400 branches: some stacked on spine nodes, some twins sharing a tip,
    // some orphans on private lines, some pointing at the same tip as main.
    for b in 0..400usize {
        match b % 5 {
            0 => {
                // Stacked onto a random spine node.
                let at = format!("c{}", next() % 2000);
                tips.insert(format!("feat-{b}"), at);
            }
            1 => {
                // Twin pair: even/odd share one private tip.
                let id = format!("twin-{}", b / 2);
                tips.insert(format!("feat-{b}"), id.clone());
                parents.entry(id).or_insert_with(|| vec!["c0".to_string()]);
            }
            2 => {
                // Orphan line: tip -> orphan-parent -> nothing.
                let tip = format!("orph-{b}");
                parents.insert(tip.clone(), vec![format!("orphp-{b}")]);
                parents.insert(format!("orphp-{b}"), vec![]);
                tips.insert(format!("feat-{b}"), tip);
            }
            3 => {
                // Same tip as main (twin of the default branch).
                tips.insert(format!("feat-{b}"), "c1999".to_string());
            }
            _ => {
                // Hostile-ish names still resolve safely.
                let name = format!("feat-ünïcode-{b}/nested/deep");
                tips.insert(name, format!("c{}", next() % 2000));
            }
        }
    }

    // A parent cycle somewhere off to the side.
    parents.insert("x1".to_string(), vec!["x2".to_string()]);
    parents.insert("x2".to_string(), vec!["x1".to_string()]);
    tips.insert("feat-cycle".to_string(), "x1".to_string());

    let first = StackTreeEngine::build_stack_hierarchy(&tips, &parents, "main");
    expect_stack_invariants(&first, &tips, "main");

    // Determinism: byte-identical rebuild from identical inputs.
    let second = StackTreeEngine::build_stack_hierarchy(&tips, &parents, "main");
    assert_eq!(first, second);

    // Every node resolvable by breadcrumbs stays finite and acyclic.
    for node in &first {
        let chain = StackTreeEngine::get_ancestry_breadcrumbs(&first, &node.branch_name);
        assert!(chain.breadcrumb_chain.len() <= 256);
        let unique: HashSet<&String> = chain.breadcrumb_chain.iter().collect();
        assert_eq!(unique.len(), chain.breadcrumb_chain.len(), "cycle in trail");
    }

    let elapsed = started.elapsed().as_millis();
    assert!(
        elapsed < 2_000,
        "adversarial lattice ({}) nodes must resolve fast, took {}ms",
        first.len(),
        elapsed
    );
}

/// Twin fan-out at scale: N branches all sitting on ONE commit collapse into
/// a single owner plus N-1 zero-ahead children of that owner.
#[test]
fn massive_twin_fanout_resolves_to_owner_plus_zero_ahead_children() {
    let mut tips: HashMap<String, String> = HashMap::new();
    let mut parents: HashMap<String, Vec<String>> = HashMap::new();
    parents.insert("root".to_string(), vec![]);
    tips.insert("main".to_string(), "root".to_string());
    for i in 0..500usize {
        tips.insert(format!("twin-{i:03}"), "root".to_string());
    }

    let nodes = StackTreeEngine::build_stack_hierarchy(&tips, &parents, "main");
    expect_stack_invariants(&nodes, &tips, "main");

    let main = nodes.iter().find(|n| n.branch_name == "main").unwrap();
    assert!(main.parent_branch_name.is_none());
    // Every twin stacks directly on main (or whatever won ownership) at +0.
    let twins: Vec<_> = nodes.iter().filter(|n| n.branch_name != "main").collect();
    assert_eq!(twins.len(), 500);
    for t in &twins {
        assert_eq!(t.parent_branch_name.as_deref(), Some("main"));
        assert_eq!(t.commit_count_ahead_of_parent, 0);
    }
}
