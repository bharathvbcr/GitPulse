// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Re-exports the workflow-agnostic local diff-deduplication engine
//! ([`crate::engine::diff_dedup`]) for GitHub PR clustering callers.

pub use crate::engine::diff_dedup::*;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::Path;
    use tempfile::TempDir;

    fn run_git(repo: &Path, args: &[&str]) -> String {
        crate::test_support::git_stdout(repo, args)
            .trim()
            .to_string()
    }

    fn init_repo_with_file(rel_path: &str, content: &str) -> (TempDir, String) {
        let dir = TempDir::new().expect("tempdir");
        run_git(dir.path(), &["init", "-b", "main"]);
        crate::test_support::trust_repo(dir.path());
        run_git(dir.path(), &["config", "user.email", "test@example.com"]);
        run_git(dir.path(), &["config", "user.name", "Test User"]);
        let full = dir.path().join(rel_path);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&full, content).expect("write base file");
        run_git(dir.path(), &["add", rel_path]);
        run_git(dir.path(), &["commit", "-m", "base"]);
        let base_sha = run_git(dir.path(), &["rev-parse", "HEAD"]);
        (dir, base_sha)
    }

    fn commit_variant(
        repo: &Path,
        base_sha: &str,
        branch: &str,
        rel_path: &str,
        content: &str,
    ) -> String {
        run_git(repo, &["checkout", "-B", branch, base_sha]);
        fs::write(repo.join(rel_path), content).expect("write variant");
        run_git(repo, &["add", rel_path]);
        run_git(repo, &["commit", "-m", branch]);
        let sha = run_git(repo, &["rev-parse", "HEAD"]);
        run_git(repo, &["checkout", "main"]);
        sha
    }

    #[test]
    fn type1_matches_equivalent_edits_across_drifted_base_commits() {
        let base_v1 = r#"pub fn unrelated(a: i64) -> i64 {
    a + 10
}

pub fn target(x: i64) -> i64 {
    x + 1
}
"#;
        let (dir, base1_sha) = init_repo_with_file("lib.rs", base_v1);

        // Branch 1 applies the fix against base_v1.
        let branch1_src = r#"pub fn unrelated(a: i64) -> i64 {
    a + 10
}

pub fn target(x: i64) -> i64 {
    x * 2 + 1
}
"#;
        let branch1_sha = commit_variant(dir.path(), &base1_sha, "branch-1", "lib.rs", branch1_src);

        // Main drifts: unrelated symbol changes and a new helper is added.
        let base_v2 = r#"pub fn unrelated(a: i64) -> i64 {
    a + 999
}

pub fn extra_helper() -> bool {
    true
}

pub fn target(x: i64) -> i64 {
    x + 1
}
"#;
        run_git(dir.path(), &["checkout", "main"]);
        fs::write(dir.path().join("lib.rs"), base_v2).expect("write drifted base");
        run_git(dir.path(), &["add", "lib.rs"]);
        run_git(dir.path(), &["commit", "-m", "drift unrelated symbol"]);
        let base2_sha = run_git(dir.path(), &["rev-parse", "HEAD"]);

        // Branch 2 applies the exact same fix against drifted base_v2, with comments & formatting differences.
        let branch2_src = r#"pub fn unrelated(a: i64) -> i64 {
    a + 999
}

pub fn extra_helper() -> bool {
    true
}

// Equivalent fix with comments and multi-line formatting
pub fn target(
    x: i64
) -> i64 {
    x * 2 /* double */ + 1
}
"#;
        let branch2_sha = commit_variant(dir.path(), &base2_sha, "branch-2", "lib.rs", branch2_src);

        let fp1 = compute_diff_fingerprint(dir.path(), &base1_sha, &branch1_sha).expect("fp1");
        let fp2 = compute_diff_fingerprint(dir.path(), &base2_sha, &branch2_sha).expect("fp2");

        assert!(fp1.complete && fp2.complete);
        assert!(!fp1.type1_hash.is_empty());
        assert_eq!(
            fp1.type1_hash, fp2.type1_hash,
            "delta-scoped Type-1 hash must match across drifted base commits"
        );
        let cmp = compare_diff_fingerprints(&fp1, &fp2, DEFAULT_TYPE3_THRESHOLD);
        assert_eq!(cmp.kind, AstMatchKind::Type1Exact);
        assert!(cmp.non_ast_match);
    }

    #[test]
    fn type1_distinguishes_top_level_declarations_attributes_and_modifiers() {
        let base = "pub fn compute(x: i64) -> i64 {\n    x + 1\n}\n";
        let (dir, base_sha) = init_repo_with_file("lib.rs", base);

        let variants: &[(&str, &str)] = &[
            (
                "import_a",
                "use std::collections::BTreeMap;\npub fn compute(x: i64) -> i64 {\n    x + 2\n}\n",
            ),
            (
                "import_b",
                "use std::collections::HashMap;\npub fn compute(x: i64) -> i64 {\n    x + 2\n}\n",
            ),
            (
                "const_a",
                "const LIMIT: i64 = 10;\npub fn compute(x: i64) -> i64 {\n    x + 2\n}\n",
            ),
            (
                "const_b",
                "const LIMIT: i64 = 20;\npub fn compute(x: i64) -> i64 {\n    x + 2\n}\n",
            ),
            (
                "enum_a",
                "enum Mode { Fast, Safe }\npub fn compute(x: i64) -> i64 {\n    x + 2\n}\n",
            ),
            (
                "enum_b",
                "enum Mode { Fast, Strict }\npub fn compute(x: i64) -> i64 {\n    x + 2\n}\n",
            ),
            (
                "attr_a",
                "#[inline]\npub fn compute(x: i64) -> i64 {\n    x + 2\n}\n",
            ),
            (
                "attr_b",
                "#[cold]\npub fn compute(x: i64) -> i64 {\n    x + 2\n}\n",
            ),
            ("vis_pub", "pub fn compute(x: i64) -> i64 {\n    x + 2\n}\n"),
            ("vis_priv", "fn compute(x: i64) -> i64 {\n    x + 2\n}\n"),
            (
                "mod_async",
                "pub async fn compute(x: i64) -> i64 {\n    x + 2\n}\n",
            ),
            (
                "mod_unsafe",
                "pub unsafe fn compute(x: i64) -> i64 {\n    x + 2\n}\n",
            ),
        ];

        let mut seen_hashes = BTreeSet::new();
        for (name, src) in variants {
            let sha = commit_variant(dir.path(), &base_sha, name, "lib.rs", src);
            let fp = compute_diff_fingerprint(dir.path(), &base_sha, &sha).expect("fingerprint");
            assert!(fp.complete, "variant {name} should be complete");
            assert!(!fp.type1_hash.is_empty());
            assert!(
                seen_hashes.insert(fp.type1_hash.clone()),
                "variant {name} collided on type1_hash"
            );
        }
    }

    #[test]
    fn type1_matches_comment_and_formatting_only_duplicates_in_rust_with_lifetimes_and_raw_strings()
    {
        let base = "pub fn greet<'a>(name: &'a str) -> &'static str {\n    \"hi\"\n}\n";
        let (dir, base_sha) = init_repo_with_file("lib.rs", base);

        let v1 = r##"pub fn greet<'a>(name: &'a str) -> &'static str {
    let _raw = r#"hello "world""#;
    let _ch = '\n';
    let _ = name;
    "hello"
}
"##;
        let v2 = r##"// Top-level comment
pub fn greet<'a>(
    name: &'a str /* inline /* nested */ comment */
) -> &'static str {
    let _raw = r#"hello "world""#;
    let _ch = '\n';
    let _ = name;
    "hello" // trailing comment
}
"##;

        let sha1 = commit_variant(dir.path(), &base_sha, "v1", "lib.rs", v1);
        let sha2 = commit_variant(dir.path(), &base_sha, "v2", "lib.rs", v2);
        let fp1 = compute_diff_fingerprint(dir.path(), &base_sha, &sha1).expect("fp1");
        let fp2 = compute_diff_fingerprint(dir.path(), &base_sha, &sha2).expect("fp2");

        assert!(fp1.complete && fp2.complete);
        assert_eq!(fp1.type1_hash, fp2.type1_hash);
        assert_eq!(
            compare_diff_fingerprints(&fp1, &fp2, DEFAULT_TYPE3_THRESHOLD).kind,
            AstMatchKind::Type1Exact
        );
    }

    #[test]
    fn type1_js_distinguishes_top_level_imports_and_arrow_functions_and_matches_comments() {
        let base = "import { a } from './a.js';\nfunction helper(x) { return x + 1; }\n";
        let (dir, base_sha) = init_repo_with_file("app.js", base);

        let v1 = "import { a } from './a.js';\nexport const run = (x) => x + 2;\nfunction helper(x) { return x + 2; }\n";
        let v1_commented = "// comment\nimport { a } from './a.js';\n/* arrow */\nexport const run = (x) => x + 2;\nfunction helper(x) {\n  return x + 2;\n}\n";
        let v_diff_import = "import { b } from './a.js';\nexport const run = (x) => x + 2;\nfunction helper(x) { return x + 2; }\n";
        let v_diff_arrow = "import { a } from './a.js';\nexport const run = (x) => x - 2;\nfunction helper(x) { return x + 2; }\n";

        let s1 = commit_variant(dir.path(), &base_sha, "v1", "app.js", v1);
        let s1c = commit_variant(dir.path(), &base_sha, "v1c", "app.js", v1_commented);
        let s_imp = commit_variant(dir.path(), &base_sha, "simp", "app.js", v_diff_import);
        let s_arr = commit_variant(dir.path(), &base_sha, "sarr", "app.js", v_diff_arrow);

        let fp1 = compute_diff_fingerprint(dir.path(), &base_sha, &s1).expect("fp1");
        let fp1c = compute_diff_fingerprint(dir.path(), &base_sha, &s1c).expect("fp1c");
        let fp_imp = compute_diff_fingerprint(dir.path(), &base_sha, &s_imp).expect("fp_imp");
        let fp_arr = compute_diff_fingerprint(dir.path(), &base_sha, &s_arr).expect("fp_arr");

        assert!(fp1.complete && fp1c.complete && fp_imp.complete && fp_arr.complete);
        assert_eq!(fp1.type1_hash, fp1c.type1_hash);
        assert_eq!(
            compare_diff_fingerprints(&fp1, &fp1c, DEFAULT_TYPE3_THRESHOLD).kind,
            AstMatchKind::Type1Exact
        );
        assert_ne!(fp1.type1_hash, fp_imp.type1_hash);
        assert_ne!(fp1.type1_hash, fp_arr.type1_hash);
    }

    #[test]
    fn js_parse_error_fails_closed_without_lexical_fallback() {
        let base = "function ok() { return 1; }\n";
        let (dir, base_sha) = init_repo_with_file("broken.js", base);

        let broken1 = "function broken( { return 2; }\n";
        let broken2 = "// comment\nfunction broken( { return 2; }\n";

        let s1 = commit_variant(dir.path(), &base_sha, "b1", "broken.js", broken1);
        let s2 = commit_variant(dir.path(), &base_sha, "b2", "broken.js", broken2);

        let fp1 = compute_diff_fingerprint(dir.path(), &base_sha, &s1).expect("fp1");
        let fp2 = compute_diff_fingerprint(dir.path(), &base_sha, &s2).expect("fp2");

        assert!(!fp1.complete, "JS parse error must set complete = false");
        assert!(!fp2.complete, "JS parse error must set complete = false");
        assert_ne!(fp1.non_ast_digest, fp2.non_ast_digest);
        assert_eq!(
            compare_diff_fingerprints(&fp1, &fp2, DEFAULT_TYPE3_THRESHOLD).kind,
            AstMatchKind::None
        );
    }

    #[test]
    fn lexical_unclosed_string_and_block_comment_fail_closed() {
        let base = "pub fn ok() -> i32 { 1 }\n";
        let (dir, base_sha) = init_repo_with_file("bad.rs", base);

        let unclosed_str = "pub fn ok() -> &'static str { \"unclosed }\n";
        let unclosed_comment = "pub fn ok() -> i32 { /* unclosed comment\n 2 }\n";

        let s_str = commit_variant(dir.path(), &base_sha, "ustr", "bad.rs", unclosed_str);
        let s_cmt = commit_variant(dir.path(), &base_sha, "ucmt", "bad.rs", unclosed_comment);

        let fp_str = compute_diff_fingerprint(dir.path(), &base_sha, &s_str).expect("fp_str");
        let fp_cmt = compute_diff_fingerprint(dir.path(), &base_sha, &s_cmt).expect("fp_cmt");

        assert!(
            !fp_str.complete,
            "unclosed string must set complete = false"
        );
        assert!(
            !fp_cmt.complete,
            "unclosed block comment must set complete = false"
        );
        assert_ne!(fp_str.non_ast_digest, fp_cmt.non_ast_digest);
    }

    #[test]
    fn python_indentation_scoping_and_floor_division_are_preserved() {
        let base = "def calc(x):\n    return x\n";
        let (dir, base_sha) = init_repo_with_file("calc.py", base);

        let scoped_inside = r#"def calc(x):
    if x > 0:
        x = x // 2
        return x
    return 0
"#;
        let scoped_inside_commented = r#"# header comment
def calc(x):
  # 2-space reindent + blank lines
  if x > 0:
    x = x // 2  # floor div
    return x

  return 0
"#;
        let scoped_outside = r#"def calc(x):
    if x > 0:
        x = x // 2
    return x
    return 0
"#;
        let diff_floor_div = r#"def calc(x):
    if x > 0:
        x = x // 3
        return x
    return 0
"#;
        let bad_dedent = "def calc(x):\n    if x > 0:\n        x = 1\n  return x\n";

        let s_in = commit_variant(dir.path(), &base_sha, "py_in", "calc.py", scoped_inside);
        let s_in_c = commit_variant(
            dir.path(),
            &base_sha,
            "py_in_c",
            "calc.py",
            scoped_inside_commented,
        );
        let s_out = commit_variant(dir.path(), &base_sha, "py_out", "calc.py", scoped_outside);
        let s_div = commit_variant(dir.path(), &base_sha, "py_div", "calc.py", diff_floor_div);
        let s_bad = commit_variant(dir.path(), &base_sha, "py_bad", "calc.py", bad_dedent);

        let fp_in = compute_diff_fingerprint(dir.path(), &base_sha, &s_in).expect("fp_in");
        let fp_in_c = compute_diff_fingerprint(dir.path(), &base_sha, &s_in_c).expect("fp_in_c");
        let fp_out = compute_diff_fingerprint(dir.path(), &base_sha, &s_out).expect("fp_out");
        let fp_div = compute_diff_fingerprint(dir.path(), &base_sha, &s_div).expect("fp_div");
        let fp_bad = compute_diff_fingerprint(dir.path(), &base_sha, &s_bad).expect("fp_bad");

        assert!(fp_in.complete && fp_in_c.complete && fp_out.complete && fp_div.complete);
        assert_eq!(fp_in.type1_hash, fp_in_c.type1_hash);
        assert_eq!(
            compare_diff_fingerprints(&fp_in, &fp_in_c, DEFAULT_TYPE3_THRESHOLD).kind,
            AstMatchKind::Type1Exact
        );
        assert_ne!(
            fp_in.type1_hash, fp_out.type1_hash,
            "indentation scoping change must produce distinct type1_hash"
        );
        assert_ne!(
            fp_in.type1_hash, fp_div.type1_hash,
            "Python // floor division must not be stripped as a comment"
        );
        assert!(
            !fp_bad.complete,
            "inconsistent Python dedent must fail closed with complete = false"
        );
    }
}
