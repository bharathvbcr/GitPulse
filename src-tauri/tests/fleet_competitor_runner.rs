// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Regression tests for the native Rust fleet competitor runner
//! (`src-tauri/benches/fleet_competitor/mod.rs`).
//!
//! Verifies:
//! 1. Local OSS tool discovery and selection (`jj` excluded, `auto` fallback to
//!    `plain-git`, explicit missing-tool error).
//! 2. Native Rust landing for `plain-git`, `wt`, `git-town`, and `gtr` on a
//!    10-branch seeded-conflict fixture (8 landed, 2 conflicts).
//! 3. True child-process CPU accounting via `RUSAGE_CHILDREN` (proving child
//!    CPU work is captured directly rather than masked by a parent-only Node.js
//!    wrapper).
//! 4. Schema-1 `fleet_competitor_oss.json` and `fleet_competitor_oss.md`
//!    generation, with a figure the platform cannot measure shown as such.

#[path = "../benches/common/mod.rs"]
mod common;
#[path = "../benches/fleet_competitor/mod.rs"]
mod fleet_competitor;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use common::fixture::{git, trust_repo};
use common::{host_snapshot, interleave, Case, Row, Sample, NOT_MEASURED};
use fleet_competitor::{
    build_competitor_report_json, discover_fleet_oss_tools, render_fleet_markdown,
    run_competitor_landing, select_competitor_tool, CompetitorTool, DetectedTool,
};
use waylode_lib::engine::git_cli::git_with_stdin;

const BASE_TIMESTAMP: i64 = 1_788_000_000;
const TARGET_BRANCH: &str = "fleet/target";

fn build_test_fleet_repo(branches: usize) -> (tempfile::TempDir, PathBuf, String) {
    let tmp = tempfile::Builder::new()
        .prefix("fleet-comp-test-")
        .tempdir()
        .expect("create temp dir");
    let main = tmp.path().join("main");
    std::fs::create_dir_all(&main).expect("create main dir");

    git(&main, &["init", "-q", "-b", "main"]);
    git(&main, &["config", "user.name", "Fleet Bench"]);
    git(&main, &["config", "user.email", "fleet@example.com"]);
    git(&main, &["config", "commit.gpgsign", "false"]);
    git(&main, &["config", "gc.auto", "0"]);
    trust_repo(&main);

    let conflict_count = (branches / 5).max(2);
    let clean_count = branches - conflict_count;
    let mut stream = String::new();
    let init_msg = "chore: fleet base\n";
    stream.push_str(&format!(
        "commit refs/heads/main\nmark :1\ncommitter Fleet Bench <fleet@example.com> {BASE_TIMESTAMP} +0000\ndata {}\n{init_msg}",
        init_msg.len()
    ));
    for hot in 0..2usize {
        let body = format!(
            "pub fn hot_symbol_{hot}() -> usize {{\n    let base = {hot};\n    base + 1\n}}\n"
        );
        stream.push_str(&format!(
            "M 100644 inline shared/hot_{hot}.rs\ndata {}\n{body}\n",
            body.len()
        ));
    }
    stream.push_str(&format!("\nreset refs/heads/{TARGET_BRANCH}\nfrom :1\n\n"));

    for i in 0..branches {
        let branch = format!("fleet/b{i:03}");
        let msg = format!("feat(lane-{i:03}): concurrent agent work\n");
        let file_body = format!("pub fn lane_{i:03}_work() -> usize {{\n    {i} * 17 + 3\n}}\n");
        stream.push_str(&format!(
            "commit refs/heads/{branch}\ncommitter Fleet Bench <fleet@example.com> {BASE_TIMESTAMP} +0000\ndata {}\n{msg}from :1\nM 100644 inline lanes/lane_{i:03}.rs\ndata {}\n{file_body}\n",
            msg.len(),
            file_body.len()
        ));
        if i == 0 || (i >= clean_count && i % 2 == 0) {
            let hot_body = format!(
                "pub fn hot_symbol_0() -> usize {{\n    let base = {};\n    base + 1\n}}\n",
                1_000 + i
            );
            stream.push_str(&format!(
                "M 100644 inline shared/hot_0.rs\ndata {}\n{hot_body}\n",
                hot_body.len()
            ));
        } else if i == 1 || (i >= clean_count && i % 2 == 1) {
            let hot_body = format!(
                "pub fn hot_symbol_1() -> usize {{\n    let base = {};\n    base + 1\n}}\n",
                2_000 + i
            );
            stream.push_str(&format!(
                "M 100644 inline shared/hot_1.rs\ndata {}\n{hot_body}\n",
                hot_body.len()
            ));
        }
        stream.push('\n');
    }

    git_with_stdin(&main, &["fast-import", "--quiet"], stream.as_bytes())
        .expect("fast-import test fleet fixture");
    git(&main, &["checkout", "-q", "-f", "main"]);
    let base_sha = git(&main, &["rev-parse", "main"]).trim().to_string();
    (tmp, main, base_sha)
}

fn reset_target(main: &Path, base_sha: &str) {
    let target_ref = format!("refs/heads/{TARGET_BRANCH}");
    git(main, &["update-ref", &target_ref, base_sha]);
}

#[test]
fn discovers_oss_tools_and_enforces_plain_git_compatibility() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let discovered = discover_fleet_oss_tools();
    assert!(discovered
        .iter()
        .any(|t| t.id == "git" && t.version.is_some()));
    assert!(discovered.iter().all(|t| t.license.contains("OSS")));
    let jj = discovered
        .iter()
        .find(|t| t.id == "jj")
        .expect("jj entry present");
    assert!(!jj.plain_git_compatible);

    let with_jj_only = vec![
        DetectedTool {
            id: "git".into(),
            name: "Plain Git".into(),
            bin: "git".into(),
            license: "GPL-2.0 (OSS)".into(),
            plain_git_compatible: true,
            version: Some("git version 2.45.0".into()),
        },
        DetectedTool {
            id: "jj".into(),
            name: "Jujutsu (jj)".into(),
            bin: "jj".into(),
            license: "Apache-2.0 (OSS)".into(),
            plain_git_compatible: false,
            version: Some("jj 0.25.0".into()),
        },
        DetectedTool {
            id: "git-town".into(),
            name: "Git Town".into(),
            bin: "git-town".into(),
            license: "MIT (OSS)".into(),
            plain_git_compatible: true,
            version: None,
        },
        DetectedTool {
            id: "gtr".into(),
            name: "git-worktree-runner (gtr)".into(),
            bin: "gtr".into(),
            license: "MIT (OSS)".into(),
            plain_git_compatible: true,
            version: None,
        },
        DetectedTool {
            id: "wt".into(),
            name: "worktrunk (wt)".into(),
            bin: "wt".into(),
            license: "MIT (OSS)".into(),
            plain_git_compatible: true,
            version: None,
        },
    ];

    let jj_err = select_competitor_tool("jj", &with_jj_only).unwrap_err();
    assert!(jj_err.contains("non-Git VCS"), "unexpected error: {jj_err}");

    let missing_err = select_competitor_tool("git-town", &with_jj_only).unwrap_err();
    assert!(
        missing_err.contains("not installed on PATH"),
        "unexpected error: {missing_err}"
    );

    let auto = select_competitor_tool("auto", &with_jj_only).expect("auto fallback");
    assert_eq!(auto.tool, CompetitorTool::PlainGit);
    assert!(auto.fallback);
    assert_eq!(auto.missing_tools, vec!["git-town", "wt", "gtr"]);

    let explicit_plain =
        select_competitor_tool("plain-git", &with_jj_only).expect("explicit plain-git");
    assert_eq!(explicit_plain.tool, CompetitorTool::PlainGit);
    assert!(!explicit_plain.fallback);

    let mut with_git_town = with_jj_only;
    with_git_town[2].version = Some("Git Town 24.3.0".into());
    let picked = select_competitor_tool("auto", &with_git_town).expect("auto selects git-town");
    assert_eq!(picked.tool, CompetitorTool::GitTown);
    assert!(!picked.fallback);
}

#[test]
fn runs_plain_git_landing_and_renders_json_and_markdown_reports() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let (_tmp, main, base_sha) = build_test_fleet_repo(10);
    reset_target(&main, &base_sha);

    let outcome = run_competitor_landing(&main, 10, TARGET_BRANCH, CompetitorTool::PlainGit);
    assert_eq!(outcome.landed_branches, 8);
    assert_eq!(outcome.lost_or_conflicting_work, 2);
    assert_eq!(outcome.collisions_caught_before_landing, 0);
    // Windows has no RUSAGE_CHILDREN: there both are unmeasured, never zero.
    for (name, value) in [("cpu_ms", outcome.cpu_ms), ("rss_kib", outcome.rss_kib)] {
        if cfg!(unix) {
            assert!(value.is_some_and(|v| v > 0.0), "{name}: {value:?}");
        } else {
            assert_eq!(value, None, "{name}");
        }
    }
    assert!(outcome.disk_bytes > 0, "expected positive disk_bytes");

    let discovered = discover_fleet_oss_tools();
    let selection = select_competitor_tool("plain-git", &discovered).expect("plain-git");
    let sample_row = Row {
        name: "competitor_plain_git_10_branches".to_string(),
        time_gated: false,
        ns: vec![45_000_000, 48_000_000, 52_000_000],
        counters: BTreeMap::from([
            ("branches", 10),
            ("setup_steps", outcome.setup_steps),
            ("landed_branches", outcome.landed_branches),
            ("lost_or_conflicting_work", outcome.lost_or_conflicting_work),
            ("collisions_caught_before_landing", 0),
        ]),
        metrics: BTreeMap::from([
            ("cpu_ms", outcome.cpu_ms.unwrap_or(NOT_MEASURED)),
            ("rss_kib", outcome.rss_kib.unwrap_or(NOT_MEASURED)),
            ("disk_bytes", outcome.disk_bytes as f64),
            ("noise_floor_ns", 120_000.0),
        ]),
        metric_ranges: BTreeMap::new(),
    };
    let report = build_competitor_report_json(
        &[10],
        true,
        0.5,
        &selection,
        &discovered,
        &[],
        &[&sample_row],
        host_snapshot(),
    );
    assert_eq!(report["schema"], 1);
    assert_eq!(report["bench"], "fleet_competitor");
    assert_eq!(report["methodology"]["selected_tool"], "plain-git");
    assert_eq!(report["methodology"]["paid_accounts_required"], 0);
    assert!(report["rows"]["competitor_plain_git_10_branches"].is_object());

    let md = render_fleet_markdown(&report);
    assert!(md.contains("Paid accounts required**: `0`"));
    assert!(md.contains("Selected competitor tool**: `plain-git`"));
    assert!(md.contains("competitor_plain_git_10_branches"));
}

#[test]
fn a_figure_that_was_not_measured_is_not_reported_as_zero() {
    let reading = std::cell::Cell::new(Some(12.5));
    let rows = interleave(
        vec![
            Case::new("competitor_blind", || {
                Sample::default()
                    .metric_if_measured("cpu_ms", None)
                    .metric_if_measured("rss_kib", Some(64_000.0))
            }),
            // One sample without a reading leaves the row without one.
            Case::new("competitor_partly", || {
                Sample::default().metric_if_measured("cpu_ms", reading.take())
            }),
        ],
        3,
        0,
    );
    let selection =
        select_competitor_tool("plain-git", &discover_fleet_oss_tools()).expect("plain-git");
    let report = build_competitor_report_json(
        &[10],
        true,
        0.5,
        &selection,
        &[],
        &[],
        &rows.iter().collect::<Vec<_>>(),
        host_snapshot(),
    );
    for name in ["competitor_blind", "competitor_partly"] {
        let row = &report["rows"][name];
        let metrics = row["metrics"].as_object().unwrap();
        assert!(metrics["cpu_ms"].is_null(), "{name}: {row}");
        assert!(row["metric_ranges"].get("cpu_ms").is_none(), "{name}");
    }
    assert_eq!(
        report["rows"]["competitor_blind"]["metrics"]["rss_kib"],
        64_000.0
    );
    let md = render_fleet_markdown(&report);
    let line = |name: &str| md.lines().find(|l| l.contains(name)).unwrap().to_string();
    assert!(line("competitor_blind").contains("| not measured | 64000 |"));
    assert!(line("competitor_partly").contains("| not measured | not measured |"));
}

#[cfg(unix)]
#[test]
fn native_competitor_runners_capture_child_process_cpu_via_rusage_children() {
    use std::os::unix::fs::PermissionsExt;

    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();

    let (_tmp, main, base_sha) = build_test_fleet_repo(10);
    let shim_dir = tempfile::Builder::new()
        .prefix("fleet-comp-shims-")
        .tempdir()
        .expect("create shim dir");

    let write_shim = |name: &str, body: &str| {
        let p = shim_dir.path().join(name);
        std::fs::write(&p, body).expect("write shim");
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).expect("chmod shim");
    };

    // `wt` shim: burns measurable child CPU via a small shell arithmetic loop on
    // `list` and merges each branch so we verify RUSAGE_CHILDREN captures child
    // process CPU (which the old Node.js parent-only harness completely missed).
    write_shim(
        "wt",
        r#"#!/usr/bin/env bash
set -euo pipefail
if [[ "${1:-}" == "--version" ]]; then
  echo "wt 0.9.0-test"
  exit 0
fi
if [[ "${1:-}" == "list" ]]; then
  # Burn real child CPU (~20-50ms) so RUSAGE_CHILDREN accounting is unmistakable.
  i=0
  while (( i < 25000 )); do
    i=$((i + 1))
  done
  git worktree list
  exit 0
fi
if [[ "${1:-}" == "merge" ]]; then
  shift
  target="$1"; shift
  branch=""
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --branch) branch="$2"; shift 2 ;;
      *) shift ;;
    esac
  done
  git merge --no-ff --no-edit "$branch"
  exit $?
fi
exit 1
"#,
    );

    write_shim(
        "git-town",
        r#"#!/usr/bin/env bash
set -euo pipefail
if [[ "${1:-}" == "--version" ]]; then
  echo "Git Town 24.3.0-test"
  exit 0
fi
if [[ "${1:-}" == "status" && "${2:-}" == "reset" ]]; then
  exit 0
fi
if [[ "${1:-}" == "ship" ]]; then
  branch="$2"
  git merge --no-ff --no-edit "$branch"
  exit $?
fi
exit 1
"#,
    );

    write_shim(
        "gtr",
        r#"#!/usr/bin/env bash
set -euo pipefail
if [[ "${1:-}" == "--version" ]]; then
  echo "gtr 1.0.0-test"
  exit 0
fi
if [[ "${1:-}" == "list" ]]; then
  git worktree list
  exit 0
fi
if [[ "${1:-}" == "run" ]]; then
  shift 2
  "$@"
  exit $?
fi
exit 1
"#,
    );

    let orig_path = std::env::var_os("PATH").unwrap_or_default();
    let new_path = format!(
        "{}:{}",
        shim_dir.path().display(),
        orig_path.to_string_lossy()
    );
    let serial = common::env::env_serial();
    let _env = common::env::bind_env(&serial).set("PATH", &new_path);

    {
        let discovered = discover_fleet_oss_tools();
        for tool_id in ["wt", "git-town", "gtr"] {
            let sel = select_competitor_tool(tool_id, &discovered)
                .unwrap_or_else(|e| panic!("failed to select {tool_id}: {e}"));
            assert!(!sel.fallback);
        }

        // 1. `wt`: verify landed/conflict counts AND substantial child-process CPU accounting.
        reset_target(&main, &base_sha);
        let wt_out = run_competitor_landing(&main, 10, TARGET_BRANCH, CompetitorTool::Wt);
        assert_eq!(wt_out.landed_branches, 8);
        assert_eq!(wt_out.lost_or_conflicting_work, 2);
        assert!(
            wt_out.cpu_ms.is_some_and(|ms| ms >= 5.0),
            "expected RUSAGE_CHILDREN to capture child CPU work (>= 5ms), got {:?}ms",
            wt_out.cpu_ms
        );
        assert!(wt_out.rss_kib.is_some_and(|kib| kib > 0.0));
        assert!(wt_out.disk_bytes > 0);

        // 2. `git-town`: verify scratch clone + ship orchestration.
        reset_target(&main, &base_sha);
        let gt_out = run_competitor_landing(&main, 10, TARGET_BRANCH, CompetitorTool::GitTown);
        assert_eq!(gt_out.landed_branches, 8);
        assert_eq!(gt_out.lost_or_conflicting_work, 2);
        assert!(gt_out.cpu_ms.is_some_and(|ms| ms > 0.0));
        assert!(gt_out.rss_kib.is_some_and(|kib| kib > 0.0));
        assert!(gt_out.disk_bytes > 0);

        // 3. `gtr`: verify scratch clone + gtr run + merge orchestration.
        reset_target(&main, &base_sha);
        let gtr_out = run_competitor_landing(&main, 10, TARGET_BRANCH, CompetitorTool::Gtr);
        assert_eq!(gtr_out.landed_branches, 8);
        assert_eq!(gtr_out.lost_or_conflicting_work, 2);
        assert!(gtr_out.cpu_ms.is_some_and(|ms| ms > 0.0));
        assert!(gtr_out.rss_kib.is_some_and(|kib| kib > 0.0));
        assert!(gtr_out.disk_bytes > 0);
    }
}
