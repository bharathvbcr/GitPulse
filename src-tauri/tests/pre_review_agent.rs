//! Integration tests for the multi-pass read-only pre-review agent:
//! - multi-pass orchestration with mocked model responses
//! - read-only path-sandbox rejections (traversal, outside root, symlink, git flag injection)
//! - tool-call hard cap enforcement
//! - mid-run cancellation preserving already-verified findings without orphaned registry entries
//! - deduplication of overlapping findings and large multi-file diff partitioning

use std::collections::HashSet;
use std::fs;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use waylode_lib::ai::pre_review_agent::{
    deduplicate_findings, parse_diff_sections, partition_diff, registry, run_pre_review,
    ModelTurnOutput, PreReviewConfidence, PreReviewFinding, PreReviewModel, PreReviewRequest,
    PreReviewSeverity, PreReviewStage, ReadOnlyToolExecutor, RunGuard, VerificationStepRecord,
};

struct ScriptedModel {
    responses: Vec<String>,
    cursor: AtomicUsize,
    on_call: Option<Box<dyn Fn(usize) + Send + Sync>>,
}

impl ScriptedModel {
    fn new(responses: Vec<&str>) -> Self {
        Self {
            responses: responses.into_iter().map(str::to_string).collect(),
            cursor: AtomicUsize::new(0),
            on_call: None,
        }
    }

    fn with_hook(mut self, hook: impl Fn(usize) + Send + Sync + 'static) -> Self {
        self.on_call = Some(Box::new(hook));
        self
    }
}

impl PreReviewModel for ScriptedModel {
    fn complete(&self, _system: &str, _user: &str) -> Result<ModelTurnOutput, String> {
        let idx = self.cursor.fetch_add(1, Ordering::SeqCst);
        if let Some(ref hook) = self.on_call {
            hook(idx);
        }
        let text = self
            .responses
            .get(idx)
            .cloned()
            .unwrap_or_else(|| "[]".to_string());
        Ok(ModelTurnOutput {
            text,
            prompt_tokens: 150,
            completion_tokens: 60,
        })
    }
}

fn init_temp_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/parser.ts"),
        "export function parseConfig(raw: string) {\n\
         \x20\x20const parts = raw.split(',');\n\
         \x20\x20return parts[0].trim();\n\
         }\n",
    )
    .unwrap();
    fs::write(
        root.join("src/caller.ts"),
        "import { parseConfig } from './parser';\n\
         export function boot() {\n\
         \x20\x20return parseConfig('');\n\
         }\n",
    )
    .unwrap();
    fs::write(
        root.join("src/parser.test.ts"),
        "import { parseConfig } from './parser';\n\
         test('parses', () => expect(parseConfig('a')).toBe('a'));\n",
    )
    .unwrap();

    let status = Command::new("git")
        .args(["init", "-q"])
        .current_dir(root)
        .status()
        .expect("git init");
    assert!(status.success());
    Command::new("git")
        .args(["config", "user.email", "test@example.com"])
        .current_dir(root)
        .status()
        .unwrap();
    Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(root)
        .status()
        .unwrap();
    Command::new("git")
        .args(["add", "."])
        .current_dir(root)
        .status()
        .unwrap();
    Command::new("git")
        .args(["commit", "-q", "-m", "initial"])
        .current_dir(root)
        .status()
        .unwrap();
    dir
}

#[test]
fn sandbox_rejects_traversal_outside_root_symlinks_and_git_flag_injection() {
    let dir = init_temp_repo();
    let outside = tempfile::tempdir().unwrap();
    let secret = outside.path().join("secret.txt");
    fs::write(&secret, "top secret").unwrap();

    let mut exec = ReadOnlyToolExecutor::new(dir.path(), 16).unwrap();

    let err = exec.read_file_range("../secret.txt", 1, 5).unwrap_err();
    assert!(err.contains("sandbox"), "unexpected error: {err}");

    let err = exec
        .read_file_range(secret.to_str().unwrap(), 1, 5)
        .unwrap_err();
    assert!(err.contains("sandbox"), "unexpected error: {err}");

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&secret, dir.path().join("src/escape.txt")).unwrap();
        let err = exec.read_file_range("src/escape.txt", 1, 5).unwrap_err();
        assert!(err.contains("sandbox"), "unexpected error: {err}");
    }

    let err = exec
        .git_show_context("--exec=id", "src/parser.ts", None, None)
        .unwrap_err();
    assert!(err.contains("sandbox"), "unexpected error: {err}");

    let shown = exec
        .git_show_context("HEAD", "src/parser.ts", Some(1), Some(4))
        .unwrap();
    assert!(shown.content.contains("parseConfig"));

    let status_out = Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=no"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&status_out.stdout)
            .trim()
            .is_empty(),
        "read-only tools must never modify git state"
    );
}

#[test]
fn tool_call_hard_cap_is_enforced() {
    let dir = init_temp_repo();
    let mut exec = ReadOnlyToolExecutor::new(dir.path(), 2).unwrap();
    assert!(exec.read_file_range("src/parser.ts", 1, 4).is_ok());
    assert!(exec
        .search_symbol("parseConfig", Some("src/parser.ts"))
        .is_ok());
    let err = exec.list_related_tests("src/parser.ts").unwrap_err();
    assert!(
        err.contains("cap reached"),
        "expected cap error, got: {err}"
    );
}

#[test]
fn multi_pass_orchestration_verifies_discards_and_deduplicates() {
    let dir = init_temp_repo();
    let diff = "\
diff --git a/src/parser.ts b/src/parser.ts
--- a/src/parser.ts
+++ b/src/parser.ts
@@ -1,4 +1,4 @@
 export function parseConfig(raw: string) {
-  const parts = raw.split(',');
+  const parts = raw.split(';');
   return parts[0].trim();
 }
";
    let model = ScriptedModel::new(vec![
        r#"[
          {"file_path":"src/parser.ts","start_line":2,"end_line":3,"severity":"high","category":"correctness","title":"Delimiter change breaks callers","description":"Changing comma to semicolon breaks callers.","symbol":"parseConfig","snippet":"const parts = raw.split(';');"},
          {"file_path":"src/parser.ts","start_line":3,"end_line":3,"severity":"critical","category":"correctness","title":"Empty input risk","description":"Overlapping defect on same hunk.","symbol":"parseConfig"},
          {"file_path":"src/parser.ts","start_line":1,"end_line":1,"severity":"low","category":"style","title":"Spurious warning","description":"False positive candidate."}
        ]"#,
        r#"{"verified":true,"confidence":"verified","severity":"high","title":"Delimiter change breaks callers","description":"Verified against caller.ts","evidence_summary":"Called by src/caller.ts:3"}"#,
        r#"{"verified":true,"confidence":"likely","severity":"critical","title":"Delimiter change breaks callers","description":"Confirmed overlapping critical issue","evidence_summary":"src/parser.ts:3"}"#,
        r#"{"verified":false,"confidence":"likely","evidence_summary":"Not an actual defect"}"#,
    ]);

    let mut events = Vec::new();
    let cancel = Arc::new(AtomicBool::new(false));
    let report = run_pre_review(
        "int-run-1".into(),
        PreReviewRequest {
            repo_path: dir.path().to_string_lossy().to_string(),
            diff_text: Some(diff.into()),
            max_tool_calls: Some(16),
            ..Default::default()
        },
        &model,
        cancel,
        |ev| events.push(ev),
    )
    .unwrap();

    assert!(!report.cancelled);
    assert_eq!(report.files_scanned, 1);
    assert_eq!(report.candidates_found, 3);
    assert_eq!(report.false_positives_filtered, 1);
    assert_eq!(report.findings.len(), 1);
    assert_eq!(report.findings[0].severity, PreReviewSeverity::Critical);
    assert_eq!(report.findings[0].confidence, PreReviewConfidence::Verified);
    assert!(report.findings[0]
        .verification_trace
        .iter()
        .any(|t| t.tool == "search_symbol"));
    assert!(report.findings[0]
        .verification_trace
        .iter()
        .any(|t| t.tool == "list_related_tests"));
    assert!(events.iter().any(|e| e.stage == PreReviewStage::Completed));
    assert!(report.tool_calls_used > 0);
    assert!(report.prompt_tokens > 0);
}

#[test]
fn cancellation_mid_run_halts_and_preserves_partial_findings() {
    let dir = init_temp_repo();
    let diff = "\
diff --git a/src/parser.ts b/src/parser.ts
--- a/src/parser.ts
+++ b/src/parser.ts
@@ -1,4 +1,4 @@
 export function parseConfig(raw: string) {
   const parts = raw.split(',');
   return parts[0].trim();
 }
";
    let (run_id, cancel) = registry().register();
    let _guard = RunGuard::new(run_id.clone());
    let run_id_for_hook = run_id.clone();

    let model = ScriptedModel::new(vec![
        r#"[
          {"file_path":"src/parser.ts","start_line":2,"end_line":3,"severity":"high","category":"correctness","title":"First defect","description":"Desc 1"},
          {"file_path":"src/parser.ts","start_line":4,"end_line":4,"severity":"medium","category":"correctness","title":"Second defect","description":"Desc 2"}
        ]"#,
        r#"{"verified":true,"confidence":"verified","evidence_summary":"Confirmed line 2"}"#,
        r#"{"verified":true,"confidence":"verified","evidence_summary":"Should never run"}"#,
    ])
    .with_hook(move |call_idx| {
        if call_idx == 1 {
            assert!(registry().cancel(&run_id_for_hook));
        }
    });

    let mut events = Vec::new();
    let report = run_pre_review(
        run_id.clone(),
        PreReviewRequest {
            repo_path: dir.path().to_string_lossy().to_string(),
            diff_text: Some(diff.into()),
            ..Default::default()
        },
        &model,
        cancel,
        |ev| events.push(ev),
    )
    .unwrap();

    assert!(report.cancelled);
    assert_eq!(report.findings.len(), 1);
    assert_eq!(report.findings[0].title, "First defect");
    assert!(events.iter().any(|e| e.stage == PreReviewStage::Cancelled));

    drop(_guard);
    assert!(!registry().cancel(&run_id));
}

#[test]
fn deduplication_merges_overlapping_findings_and_partitions_large_diffs() {
    let mut diff = String::new();
    for i in 0..12 {
        diff.push_str(&format!(
            "diff --git a/src/mod_{i}.rs b/src/mod_{i}.rs\n\
             --- a/src/mod_{i}.rs\n\
             +++ b/src/mod_{i}.rs\n\
             @@ -1,3 +1,3 @@\n\
             +pub fn item_{i}() {{ /* {} */ }}\n",
            "a".repeat(350)
        ));
    }
    let sections = parse_diff_sections(&diff);
    let parts = partition_diff(&sections, 1_200);
    assert!(parts.len() > 2);
    let covered: HashSet<String> = parts.into_iter().flat_map(|p| p.files).collect();
    assert_eq!(covered.len(), 12);

    let merged = deduplicate_findings(vec![
        PreReviewFinding {
            id: "a".into(),
            file_path: "src/mod_0.rs".into(),
            start_line: 10,
            end_line: 12,
            severity: PreReviewSeverity::High,
            confidence: PreReviewConfidence::Likely,
            category: "correctness".into(),
            title: "First".into(),
            description: "Desc".into(),
            snippet: String::new(),
            evidence_summary: "Evidence A".into(),
            verification_trace: vec![VerificationStepRecord {
                tool: "read_file_range".into(),
                summary: "Step A".into(),
                file_path: Some("src/mod_0.rs".into()),
                line_range: Some("10-12".into()),
                snippet: None,
            }],
        },
        PreReviewFinding {
            id: "b".into(),
            file_path: "src/mod_0.rs".into(),
            start_line: 12,
            end_line: 14,
            severity: PreReviewSeverity::Critical,
            confidence: PreReviewConfidence::Verified,
            category: "correctness".into(),
            title: "Second".into(),
            description: "Desc 2".into(),
            snippet: String::new(),
            evidence_summary: "Evidence B".into(),
            verification_trace: vec![VerificationStepRecord {
                tool: "search_symbol".into(),
                summary: "Step B".into(),
                file_path: Some("src/caller.rs".into()),
                line_range: Some("4".into()),
                snippet: None,
            }],
        },
    ]);
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].severity, PreReviewSeverity::Critical);
    assert_eq!(merged[0].confidence, PreReviewConfidence::Verified);
    assert_eq!(merged[0].start_line, 10);
    assert_eq!(merged[0].end_line, 14);
    assert_eq!(merged[0].verification_trace.len(), 2);
}
