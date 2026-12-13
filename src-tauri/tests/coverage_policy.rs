mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use waylode_lib::procguard::LockedSpawn;

use waylode_lib::analyzer::coverage::CoverageScanner;
use waylode_lib::analyzer::coverage_policy::glob_matches;

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempRepo {
    dir: PathBuf,
}

impl TempRepo {
    fn new(tag: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "waylode-cov-policy-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let status = Command::new("git")
            .args(["init", "-q"])
            .current_dir(&dir)
            .status_locked()
            .expect("git init");
        assert!(status.success());
        // The coverage scan writes Waylode's own state, which needs the
        // repository approved.
        common::trust_repo(&dir);
        Self { dir }
    }

    fn write(&self, rel: &str, content: &str) {
        let full = self.dir.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&full, content).unwrap();
    }

    fn git_add_all(&self) {
        let status = Command::new("git")
            .args(["add", "."])
            .current_dir(&self.dir)
            .status_locked()
            .expect("git add");
        assert!(status.success());
    }

    fn path_str(&self) -> String {
        self.dir.to_string_lossy().into_owned()
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn make_source_lines(count: usize, line_text: &str) -> String {
    (0..count).map(|_| line_text).collect::<Vec<_>>().join("\n") + "\n"
}

fn make_lcov_record(sf: &str, found: usize, hit: usize) -> String {
    let mut out = format!("TN:\nSF:{sf}\n");
    for line_no in 1..=found {
        let hits = if line_no <= hit { 1 } else { 0 };
        out.push_str(&format!("DA:{line_no},{hits}\n"));
    }
    out.push_str(&format!("LF:{found}\nLH:{hit}\nend_of_record\n"));
    out
}

fn setup_multi_lang_repo(tag: &str) -> TempRepo {
    let repo = TempRepo::new(tag);
    // 1000-line TS file with 882 hits => 88.2%
    repo.write(
        "src/app.ts",
        &make_source_lines(1000, "export const x = 1;"),
    );
    // 100-line security TS file with 90 hits => 90.0%
    repo.write(
        "src/security/auth.ts",
        &make_source_lines(100, "export const s = 1;"),
    );
    // 1000-line Rust file with 813 hits => 81.3%
    repo.write(
        "src-tauri/src/lib.rs",
        &make_source_lines(1000, "fn f() {}"),
    );
    repo.write("package.json", r#"{"name": "demo"}"#);
    repo.write(
        "Cargo.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    );
    repo.git_add_all();

    // Sleep briefly or write LCOV after sources so artifacts are not stale.
    let ts_lcov = format!(
        "{}{}",
        make_lcov_record("src/app.ts", 1000, 882),
        make_lcov_record("src/security/auth.ts", 100, 90),
    );
    repo.write("coverage/lcov.info", &ts_lcov);
    repo.write(
        "lcov.info",
        &make_lcov_record("src-tauri/src/lib.rs", 1000, 813),
    );
    repo
}

#[test]
fn policy_file_evaluates_typescript_rust_and_path_gates_with_exact_deltas() {
    common::unmetered_spawns();
    let repo = setup_multi_lang_repo("policy");
    repo.write(
        ".waylode/coverage-policy.json",
        r#"{
            "version": 1,
            "families": {
                "typescript": { "lines": 90 },
                "rust": { "lines": 80 }
            },
            "paths": [
                { "glob": "src/security/**", "lines": 95 }
            ]
        }"#,
    );

    let report = CoverageScanner::scan(&repo.path_str()).expect("scan succeeds");
    let eval = report
        .gate_evaluation
        .as_ref()
        .expect("gate_evaluation present");

    assert_eq!(eval.source_kind, "policy");
    assert_eq!(eval.sources, vec![".waylode/coverage-policy.json"]);
    assert!(eval.notice.is_none());
    assert!(!eval.passed);
    assert_eq!(eval.failing_family_count, 1);
    assert_eq!(eval.failing_file_count, 2);

    let ts = eval
        .families
        .iter()
        .find(|g| g.family == "javascript")
        .expect("javascript family gate");
    assert_eq!(ts.label, "TypeScript");
    assert_eq!(ts.required, 90.0);
    // 972 / 1100 = 88.4%
    assert_eq!(ts.actual, 88.4);
    assert_eq!(ts.delta, -1.6);
    assert!(!ts.passed);
    assert_eq!(ts.failing_files, 2);

    let rust = eval
        .families
        .iter()
        .find(|g| g.family == "rust")
        .expect("rust family gate");
    assert_eq!(rust.label, "Rust");
    assert_eq!(rust.actual, 81.3);
    assert_eq!(rust.required, 80.0);
    assert_eq!(rust.delta, 1.3);
    assert!(rust.passed);
    assert_eq!(rust.failing_files, 0);

    let sec = eval
        .files
        .iter()
        .find(|f| f.path == "src/security/auth.ts")
        .expect("security file gate");
    assert_eq!(sec.rule_scope, "path");
    assert_eq!(sec.rule_target, "src/security/**");
    assert_eq!(sec.required, 95.0);
    assert_eq!(sec.delta, -5.0);
    assert!(!sec.passed);

    // Editing the policy file must refresh gates on cached scan immediately.
    repo.write(
        ".waylode/coverage-policy.json",
        r#"{
            "version": 1,
            "families": {
                "typescript": { "lines": 85 },
                "rust": { "lines": 80 }
            }
        }"#,
    );
    let refreshed = CoverageScanner::scan(&repo.path_str()).expect("cached rescan succeeds");
    let eval2 = refreshed.gate_evaluation.as_ref().unwrap();
    assert!(eval2.passed);
    assert_eq!(eval2.failing_family_count, 0);
    assert_eq!(eval2.failing_file_count, 0);
}

#[test]
fn malformed_policy_surfaces_non_fatal_notice_and_falls_back() {
    common::unmetered_spawns();
    let repo = setup_multi_lang_repo("malformed");
    repo.write(".waylode/coverage-policy.json", "{ broken json");

    let report = CoverageScanner::scan(&repo.path_str()).expect("scan must not fail");
    let eval = report.gate_evaluation.as_ref().unwrap();
    assert_eq!(eval.source_kind, "none");
    assert!(eval.sources.is_empty());
    assert!(eval
        .notice
        .as_deref()
        .unwrap_or("")
        .contains("malformed JSON"));
    // Coverage data itself is still intact.
    assert!(report.overall.lines_found > 0);
}

#[test]
fn discovers_floor_script_and_vitest_and_pyproject_without_policy_file() {
    common::unmetered_spawns();
    let repo = setup_multi_lang_repo("discover-floor");
    repo.write(
        "scripts/check-coverage-floor.mjs",
        r#"
        export const DEFAULT_THRESHOLDS = Object.freeze({
          frontend: Object.freeze({ lines: 90, branches: 85 }),
          rust: Object.freeze({ lines: 80 }),
        });
        "#,
    );
    let report = CoverageScanner::scan(&repo.path_str()).expect("scan succeeds");
    let eval = report.gate_evaluation.as_ref().unwrap();
    assert_eq!(eval.source_kind, "discovered");
    assert_eq!(eval.sources, vec!["scripts/check-coverage-floor.mjs"]);
    assert!(eval.sources.iter().all(|s| !Path::new(s).is_absolute()));
    assert_eq!(
        eval.families
            .iter()
            .find(|g| g.family == "javascript")
            .unwrap()
            .required,
        90.0
    );
    assert_eq!(
        eval.families
            .iter()
            .find(|g| g.family == "rust")
            .unwrap()
            .required,
        80.0
    );

    // Repository with only vitest.config.ts and pyproject.toml
    let repo2 = setup_multi_lang_repo("discover-vitest-py");
    repo2.write(
        "vitest.config.ts",
        "export default { test: { coverage: { thresholds: { lines: 92 } } } };\n",
    );
    repo2.write(
        "pyproject.toml",
        "[tool.coverage.report]\nfail_under = 85\n",
    );
    let report2 = CoverageScanner::scan(&repo2.path_str()).expect("scan succeeds");
    let eval2 = report2.gate_evaluation.as_ref().unwrap();
    assert_eq!(eval2.source_kind, "discovered");
    assert_eq!(eval2.sources, vec!["vitest.config.ts", "pyproject.toml"]);
    assert_eq!(
        eval2
            .families
            .iter()
            .find(|g| g.family == "javascript")
            .unwrap()
            .required,
        92.0
    );
    assert_eq!(
        eval2
            .families
            .iter()
            .find(|g| g.family == "python")
            .unwrap()
            .required,
        85.0
    );
}

#[test]
fn glob_matching_handles_nested_paths_and_single_segment_wildcards() {
    common::unmetered_spawns();
    assert!(glob_matches("src/**/*.ts", "src/lib/coverage/format.ts"));
    assert!(!glob_matches("src/*.ts", "src/lib/coverage/format.ts"));
    assert!(glob_matches("src/lib/?.ts", "src/lib/a.ts"));
}
