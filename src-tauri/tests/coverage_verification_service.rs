use std::collections::BTreeMap;
use std::process::Command;
use std::sync::{mpsc, Arc};
use std::time::Duration;
use tempfile::TempDir;
use waylode_lib::analyzer::coverage::{
    CoverageLanguageSplit, CoverageReport, CoverageTotals, FileCoverageSummary,
};
use waylode_lib::analyzer::coverage_verification::{
    CoverageVerificationState, MAX_VERIFICATION_RUNS,
};
use waylode_lib::watcher::{CoverageWatcherState, MAX_WATCHES};

fn init_git_repo_with_js_file() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(dir.path())
            .args(args)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.email", "test@example.com"]);
    run(&["config", "user.name", "Test"]);
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/index.ts"),
        "export const a = 1;\nexport const b = 2;\n",
    )
    .unwrap();
    std::fs::write(dir.path().join(".gitignore"), "coverage/\nlcov.info\n").unwrap();
    run(&["add", "."]);
    run(&["commit", "-m", "init"]);
    dir
}

fn make_report(files: Vec<(&str, &str, usize, usize)>) -> CoverageReport {
    let mut total_found = 0;
    let mut total_hit = 0;
    let mut lang_map: BTreeMap<String, (usize, usize, usize)> = BTreeMap::new();
    let round_tenths = |v: f64| (v * 10.0).round() / 10.0;
    let file_summaries: Vec<FileCoverageSummary> = files
        .into_iter()
        .map(|(path, lang, found, hit)| {
            total_found += found;
            total_hit += hit;
            let entry = lang_map.entry(lang.to_string()).or_insert((0, 0, 0));
            entry.0 += 1;
            entry.1 += found;
            entry.2 += hit;
            let pct = if found == 0 {
                0.0
            } else {
                round_tenths((hit as f64 / found as f64) * 100.0)
            };
            FileCoverageSummary {
                path: path.to_string(),
                language: lang.to_string(),
                color_hex: "#3178c6".to_string(),
                lines_found: found,
                lines_hit: hit,
                percentage: pct,
            }
        })
        .collect();
    let overall_pct = if total_found == 0 {
        0.0
    } else {
        round_tenths((total_hit as f64 / total_found as f64) * 100.0)
    };
    let languages = lang_map
        .into_iter()
        .map(
            |(language, (file_count, found, hit))| CoverageLanguageSplit {
                language,
                color_hex: "#3178c6".to_string(),
                files: file_count,
                lines_found: found,
                lines_hit: hit,
                percentage: if found == 0 {
                    0.0
                } else {
                    round_tenths((hit as f64 / found as f64) * 100.0)
                },
            },
        )
        .collect();
    CoverageReport {
        families: Vec::new(),
        languages,
        artifacts: Vec::new(),
        files: file_summaries,
        overall: CoverageTotals {
            lines_found: total_found,
            lines_hit: total_hit,
            percentage: overall_pct,
        },
        truncated: false,
        limit_notices: Vec::new(),
        go_modules: Vec::new(),
        go_modules_partial: false,
    }
}

#[test]
fn gitignored_coverage_artifact_triggers_event_and_cleans_up() {
    let repo = init_git_repo_with_js_file();
    let watcher = CoverageWatcherState::default();
    let (tx, rx) = mpsc::channel();
    let repo_str = repo.path().to_string_lossy().into_owned();

    watcher
        .start_watch_with_emitter(
            repo_str.clone(),
            Arc::new(move |payload| {
                let _ = tx.send(payload);
            }),
        )
        .expect("start coverage watch");
    assert_eq!(watcher.watch_count(), 1);

    std::fs::create_dir_all(repo.path().join("coverage")).unwrap();
    let lcov_v1 = "SF:src/index.ts\nDA:1,1\nDA:2,0\nLF:2\nLH:1\nend_of_record\n";
    std::fs::write(repo.path().join("coverage/lcov.info"), lcov_v1).unwrap();

    let ev1 = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("first coverage-artifact-changed event within 2s");
    assert!(ev1
        .artifacts
        .iter()
        .any(|a| a.path == "coverage/lcov.info" && !a.hash.is_empty()));

    // Identical write is deduplicated.
    std::fs::write(repo.path().join("coverage/lcov.info"), lcov_v1).unwrap();
    assert!(rx.recv_timeout(Duration::from_millis(500)).is_err());

    // Modified content triggers a second event with a different hash.
    let lcov_v2 = "SF:src/index.ts\nDA:1,1\nDA:2,1\nLF:2\nLH:2\nend_of_record\n";
    std::fs::write(repo.path().join("coverage/lcov.info"), lcov_v2).unwrap();
    let ev2 = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("second coverage-artifact-changed event within 2s");
    let h1 = &ev1
        .artifacts
        .iter()
        .find(|a| a.path == "coverage/lcov.info")
        .unwrap()
        .hash;
    let h2 = &ev2
        .artifacts
        .iter()
        .find(|a| a.path == "coverage/lcov.info")
        .unwrap()
        .hash;
    assert_ne!(h1, h2);

    watcher.stop_watch(&repo_str).expect("stop watch");
    assert_eq!(watcher.watch_count(), 0);
}

#[test]
fn verification_ring_buffer_deltas_session_exit_and_persistence() {
    let repo = init_git_repo_with_js_file();
    let storage = TempDir::new().expect("storage");
    let repo_str = repo.path().to_string_lossy().into_owned();
    let store = CoverageVerificationState::with_storage_dir(storage.path().to_path_buf());

    // Start an interactive agent session.
    let started = store
        .notify_session(
            &repo_str,
            "term-101".to_string(),
            Some("claude".to_string()),
            "running".to_string(),
        )
        .expect("session start");
    assert_eq!(started.active_session_id.as_deref(), Some("term-101"));
    assert_eq!(started.runs.len(), 1);
    assert_eq!(started.runs[0].trigger, "session_started");

    // Record 11 more runs to verify ring buffer cap of 10.
    for hit in 1..=11 {
        let report = make_report(vec![
            ("src/index.ts", "TypeScript", 20, hit),
            ("src/lib.rs", "Rust", 10, hit.min(10)),
        ]);
        store
            .record_report(&repo_str, &report, "artifact_changed", None, None, None)
            .expect("record");
    }

    let mid = store.get_history(&repo_str).expect("mid history");
    assert_eq!(mid.runs.len(), MAX_VERIFICATION_RUNS);
    assert_eq!(mid.runs[0].session_id.as_deref(), Some("term-101"));

    // Write real lcov.info and exit the agent session.
    std::fs::create_dir_all(repo.path().join("coverage")).unwrap();
    std::fs::write(
        repo.path().join("coverage/lcov.info"),
        "SF:src/index.ts\nDA:1,1\nDA:2,1\nLF:2\nLH:2\nend_of_record\n",
    )
    .unwrap();

    let exited = store
        .notify_session(
            &repo_str,
            "term-101".to_string(),
            Some("claude".to_string()),
            "exited".to_string(),
        )
        .expect("session exit");
    assert_eq!(exited.active_session_id, None);
    assert_eq!(exited.runs.len(), MAX_VERIFICATION_RUNS);
    assert_eq!(exited.runs[0].trigger, "session_exited");
    assert_eq!(exited.runs[0].overall.percentage, 100.0);
    let delta = exited.runs[0].delta.as_ref().expect("exit delta");
    assert!(delta.total_changed_files >= 1);

    // Reload from disk in a brand-new store instance (simulating app restart).
    let restarted = CoverageVerificationState::with_storage_dir(storage.path().to_path_buf());
    let persisted = restarted.get_history(&repo_str).expect("persisted history");
    assert_eq!(persisted.runs.len(), MAX_VERIFICATION_RUNS);
    assert_eq!(persisted.runs[0].id, exited.runs[0].id);
    assert_eq!(
        persisted.runs[0]
            .delta
            .as_ref()
            .unwrap()
            .overall_percentage_delta,
        delta.overall_percentage_delta
    );
    assert_eq!(MAX_WATCHES, 32);
}
