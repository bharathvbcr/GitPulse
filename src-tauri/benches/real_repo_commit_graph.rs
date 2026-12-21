//! End-to-end commit-graph pipeline benchmark on REAL repositories:
//!   1. `gitpulse` — this repository checkout (`CARGO_MANIFEST_DIR/..`), and
//!   2. `oss_100k` — a pinned 100k-commit open-source repository checkout
//!      (`python/cpython` at `PINNED_OSS_SHA`, fetched outside the git tree so
//!      repository clone size never grows).
//!
//! Measures every stage of the commit-graph pipeline separately in interleaved
//! A/B rounds:
//!   - `walk`:       `GitReader::read_commit_history_paged`
//!   - `lane_solve`: `LaneSolver::new(12).solve_with_mainline`
//!   - `assemble`:   `assemble_commit_graph` (mainline hint + lane solve + payload)
//!   - `serialize`:  `serde_json::to_vec` (IPC wire encoding)
//!   - `decode`:     `serde_json::from_slice::<serde_json::Value>` (WebView parse stand-in)
//!
//! Also runs an interleaved null A/A pair (`noise_floor A` vs `noise_floor B`)
//! to report an explicit host noise floor (`noise_floor_ns`) alongside min-of-N,
//! p50, p95, and spread (`spread_ns = p95_ns - min_ns`).
//!
//! Run with:
//!   cargo bench --manifest-path src-tauri/Cargo.toml --no-default-features \
//!     --bench real_repo_commit_graph -- --smoke --json /tmp/real_repo_commit_graph.json
//!
//! Environment variables:
//!   - `WAYLODE_BENCH_100K_REPO`: path to the pinned 100k-commit bare/working repo
//!     (defaults to `<TMPDIR>/waylode-bench-repos/cpython-100k.git`).
//!   - `WAYLODE_BENCH_FETCH_100K=1`: fetch the pinned repo outside the git tree if
//!     the path does not exist yet.

mod common;

use std::path::{Path, PathBuf};
use std::time::Instant;

use common::fixture::{git, trust_repo};
use common::{interleave, Case, Report, Sample};
use waylode_lib::analyzer::CommitFilter;
use waylode_lib::engine::git_cli::git_text;
use waylode_lib::engine::git_reader::GitReader;
use waylode_lib::graph::{
    assemble_commit_graph, encode_graph_binary, encode_solved_graph_binary, CommitGraphPayload,
    GraphNotes, GraphPayloadMeta, LaneSolver, MainlineHint, RawCommitNode, RefScope,
};

const PINNED_OSS_REPO_URL: &str = "https://github.com/python/cpython.git";
const PINNED_OSS_SHA: &str = "15127ca74f5ccb458382a539979896c88fc92340";
const OSS_WINDOW_ROWS: usize = 100_000;
const GITPULSE_WINDOW_ROWS: usize = 5_000;

fn default_oss_repo_path() -> PathBuf {
    if let Ok(path) = std::env::var("WAYLODE_BENCH_100K_REPO") {
        if !path.trim().is_empty() {
            return PathBuf::from(path);
        }
    }
    std::env::temp_dir()
        .join("waylode-bench-repos")
        .join("cpython-100k.git")
}

fn ensure_oss_repo(dest: &Path) -> PathBuf {
    if dest.exists() {
        trust_repo(dest);
        return dest.to_path_buf();
    }
    let allow_fetch = std::env::var("WAYLODE_BENCH_FETCH_100K")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(true);
    assert!(
        allow_fetch,
        "pinned 100k-commit repo not found at {} (set WAYLODE_BENCH_100K_REPO or WAYLODE_BENCH_FETCH_100K=1)",
        dest.display()
    );
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).expect("create external bench repo cache dir");
    }
    let parent = dest.parent().unwrap_or_else(|| Path::new("/tmp"));
    git(
        parent,
        &[
            "clone",
            "-q",
            "--bare",
            "--filter=tree:0",
            "--depth=100005",
            PINNED_OSS_REPO_URL,
            dest.to_str().expect("utf-8"),
        ],
    );
    trust_repo(dest);
    dest.to_path_buf()
}

fn rev_for_repo(repo: &Path, preferred_sha: Option<&str>) -> String {
    if let Some(sha) = preferred_sha {
        if git_text(repo, &["cat-file", "-e", &format!("{sha}^{{commit}}")]).is_ok() {
            return sha.to_string();
        }
    }
    git_text(repo, &["rev-parse", "HEAD"])
        .expect("rev-parse HEAD")
        .trim()
        .to_string()
}

fn assemble(commits: &[RawCommitNode]) -> CommitGraphPayload {
    assemble_commit_graph(
        commits.to_vec(),
        commits.len(),
        &CommitFilter::default(),
        Vec::new(),
        Some("main"),
        commits.first().map(|c| c.id.clone()),
        GraphNotes::default(),
    )
}

fn main() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let mut report = Report::new("real_repo_commit_graph");

    let gitpulse_repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .canonicalize()
        .expect("canonical repo root");
    trust_repo(&gitpulse_repo);
    let gitpulse_path = gitpulse_repo.to_str().expect("utf-8").to_string();
    let gitpulse_rev = rev_for_repo(&gitpulse_repo, None);

    let oss_repo = ensure_oss_repo(&default_oss_repo_path());
    let oss_path = oss_repo.to_str().expect("utf-8").to_string();
    let oss_rev = rev_for_repo(&oss_repo, Some(PINNED_OSS_SHA));

    // Pre-walk once for parity + downstream stage inputs.
    let gp_commits = GitReader::read_commit_history_paged(
        &gitpulse_path,
        0,
        GITPULSE_WINDOW_ROWS,
        Some(&gitpulse_rev),
        None,
        RefScope::Named,
    )
    .expect("walk GitPulse commits");
    assert!(!gp_commits.is_empty(), "GitPulse walk must return commits");
    let oss_commits = GitReader::read_commit_history_paged(
        &oss_path,
        0,
        OSS_WINDOW_ROWS,
        Some(&oss_rev),
        None,
        RefScope::Named,
    )
    .expect("walk pinned 100k OSS commits");
    assert!(
        oss_commits.len() >= OSS_WINDOW_ROWS,
        "pinned 100k OSS repo returned only {} commits (expected >= {OSS_WINDOW_ROWS})",
        oss_commits.len()
    );

    let gp_payload = assemble(&gp_commits);
    let gp_bytes = serde_json::to_vec(&gp_payload).expect("serialize GitPulse payload");
    let gp_hint = MainlineHint {
        branch_tips: gp_commits
            .first()
            .map(|c| c.id.clone())
            .into_iter()
            .collect(),
        fallback_tip: gp_commits.first().map(|c| c.id.clone()),
    };
    let gp_solved = LaneSolver::new(12).solve_sparse_with_mainline(gp_commits.clone(), &gp_hint);
    let gp_meta = GraphPayloadMeta {
        head_id: gp_commits.first().map(|c| c.id.clone()),
        ..Default::default()
    };
    assert_eq!(
        encode_solved_graph_binary(&gp_solved, &gp_meta),
        encode_graph_binary(&gp_payload.rows, &gp_meta),
        "gitpulse sparse binary encoding parity check failed"
    );

    let oss_payload = assemble(&oss_commits);
    let oss_bytes = serde_json::to_vec(&oss_payload).expect("serialize 100k OSS payload");
    let oss_hint = MainlineHint {
        branch_tips: oss_commits
            .first()
            .map(|c| c.id.clone())
            .into_iter()
            .collect(),
        fallback_tip: oss_commits.first().map(|c| c.id.clone()),
    };
    let oss_solved = LaneSolver::new(12).solve_sparse_with_mainline(oss_commits.clone(), &oss_hint);
    let oss_dense_rows = oss_solved.to_visual_rows();
    let oss_meta = GraphPayloadMeta {
        head_id: oss_commits.first().map(|c| c.id.clone()),
        ..Default::default()
    };
    assert_eq!(
        encode_solved_graph_binary(&oss_solved, &oss_meta),
        encode_graph_binary(&oss_dense_rows, &oss_meta),
        "oss_100k sparse binary encoding parity check failed"
    );

    // Interleaved null A/A pair to establish the host noise floor in nanoseconds.
    let null_cases = vec![
        Case::new("noise_floor null A (gitpulse lane_solve)", || {
            let solved = LaneSolver::new(12).solve_with_mainline(gp_commits.clone(), &gp_hint);
            std::hint::black_box(&solved);
            Sample::default().counter("rows", solved.len() as u64)
        }),
        Case::new("noise_floor null B (gitpulse lane_solve)", || {
            let solved = LaneSolver::new(12).solve_with_mainline(gp_commits.clone(), &gp_hint);
            std::hint::black_box(&solved);
            Sample::default().counter("rows", solved.len() as u64)
        }),
    ];
    let null_rows = interleave(null_cases, report.opts.samples(5), report.opts.warmup(1));
    let noise_floor_ns = null_rows[0]
        .min()
        .as_nanos()
        .abs_diff(null_rows[1].min().as_nanos()) as f64;
    report.note(format!(
        "real_repo_commit_graph: interleaved A/B across GitPulse ({} rows @ {}) and pinned 100k OSS repo python/cpython ({} rows @ {}); null A/A noise_floor_ns={noise_floor_ns:.0}",
        gp_commits.len(),
        &gitpulse_rev[..12.min(gitpulse_rev.len())],
        oss_commits.len(),
        &oss_rev[..12.min(oss_rev.len())],
    ));
    report.extend(null_rows);

    let mut cases: Vec<Case> = Vec::new();
    let gp_path_c = gitpulse_path.clone();
    let gp_rev_c = gitpulse_rev.clone();
    let oss_path_c = oss_path.clone();
    let oss_rev_c = oss_rev.clone();

    // Interleaved A (GitPulse) / B (100k OSS) for all 5 pipeline stages.
    cases.push(Case::new("gitpulse walk", move || {
        let commits = GitReader::read_commit_history_paged(
            &gp_path_c,
            0,
            GITPULSE_WINDOW_ROWS,
            Some(&gp_rev_c),
            None,
            RefScope::Named,
        )
        .expect("gitpulse walk");
        std::hint::black_box(&commits);
        Sample::default()
            .counter("rows", commits.len() as u64)
            .metric("noise_floor_ns", noise_floor_ns)
            .metric("ab_interleaved", 1.0)
    }));
    cases.push(Case::new("oss_100k walk", move || {
        let commits = GitReader::read_commit_history_paged(
            &oss_path_c,
            0,
            OSS_WINDOW_ROWS,
            Some(&oss_rev_c),
            None,
            RefScope::Named,
        )
        .expect("oss_100k walk");
        std::hint::black_box(&commits);
        Sample::default()
            .counter("rows", commits.len() as u64)
            .metric("noise_floor_ns", noise_floor_ns)
            .metric("ab_interleaved", 1.0)
    }));

    cases.push(Case::new("gitpulse lane_solve", || {
        let owned = gp_commits.clone();
        let started = Instant::now();
        let rows = LaneSolver::new(12).solve_with_mainline(owned, &gp_hint);
        let elapsed = started.elapsed();
        let connections: usize = rows.iter().map(|r| r.connections.len()).sum();
        std::hint::black_box(&rows);
        Sample::default()
            .elapsed(elapsed)
            .counter("rows", rows.len() as u64)
            .counter("connections", connections as u64)
            .metric("noise_floor_ns", noise_floor_ns)
            .metric("ab_interleaved", 1.0)
    }));
    cases.push(Case::new("oss_100k lane_solve", || {
        let owned = oss_commits.clone();
        let started = Instant::now();
        let rows = LaneSolver::new(12).solve_with_mainline(owned, &oss_hint);
        let elapsed = started.elapsed();
        let connections: usize = rows.iter().map(|r| r.connections.len()).sum();
        std::hint::black_box(&rows);
        Sample::default()
            .elapsed(elapsed)
            .counter("rows", rows.len() as u64)
            .counter("connections", connections as u64)
            .metric("noise_floor_ns", noise_floor_ns)
            .metric("ab_interleaved", 1.0)
    }));
    cases.push(Case::new("gitpulse lane_solve_sparse", || {
        let owned = gp_commits.clone();
        let started = Instant::now();
        let solved = LaneSolver::new(12).solve_sparse_with_mainline(owned, &gp_hint);
        let elapsed = started.elapsed();
        let connections: usize = solved.rows.iter().map(|r| r.connections.len()).sum();
        std::hint::black_box(&solved);
        Sample::default()
            .elapsed(elapsed)
            .counter("rows", solved.rows.len() as u64)
            .counter("segments", solved.segments.len() as u64)
            .counter("connections", connections as u64)
            .metric("noise_floor_ns", noise_floor_ns)
            .metric("ab_interleaved", 1.0)
    }));
    cases.push(Case::new("oss_100k lane_solve_sparse", || {
        let owned = oss_commits.clone();
        let started = Instant::now();
        let solved = LaneSolver::new(12).solve_sparse_with_mainline(owned, &oss_hint);
        let elapsed = started.elapsed();
        let connections: usize = solved.rows.iter().map(|r| r.connections.len()).sum();
        std::hint::black_box(&solved);
        Sample::default()
            .elapsed(elapsed)
            .counter("rows", solved.rows.len() as u64)
            .counter("segments", solved.segments.len() as u64)
            .counter("connections", connections as u64)
            .metric("noise_floor_ns", noise_floor_ns)
            .metric("ab_interleaved", 1.0)
    }));
    cases.push(Case::new("gitpulse binary_encode_dense", || {
        let out = encode_graph_binary(&gp_payload.rows, &gp_meta);
        std::hint::black_box(&out);
        Sample::default()
            .counter("rows", gp_payload.rows.len() as u64)
            .counter("payload_bytes", out.len() as u64)
            .metric("noise_floor_ns", noise_floor_ns)
            .metric("ab_interleaved", 1.0)
    }));
    cases.push(Case::new("gitpulse binary_encode_sparse", || {
        let out = encode_solved_graph_binary(&gp_solved, &gp_meta);
        std::hint::black_box(&out);
        Sample::default()
            .counter("rows", gp_solved.rows.len() as u64)
            .counter("payload_bytes", out.len() as u64)
            .metric("noise_floor_ns", noise_floor_ns)
            .metric("ab_interleaved", 1.0)
    }));
    cases.push(Case::new("oss_100k binary_encode_dense", || {
        let out = encode_graph_binary(&oss_dense_rows, &oss_meta);
        std::hint::black_box(&out);
        Sample::default()
            .counter("rows", oss_dense_rows.len() as u64)
            .counter("payload_bytes", out.len() as u64)
            .metric("noise_floor_ns", noise_floor_ns)
            .metric("ab_interleaved", 1.0)
    }));
    cases.push(Case::new("oss_100k binary_encode_sparse", || {
        let out = encode_solved_graph_binary(&oss_solved, &oss_meta);
        std::hint::black_box(&out);
        Sample::default()
            .counter("rows", oss_solved.rows.len() as u64)
            .counter("payload_bytes", out.len() as u64)
            .metric("noise_floor_ns", noise_floor_ns)
            .metric("ab_interleaved", 1.0)
    }));

    cases.push(Case::new("gitpulse assemble", || {
        let payload = assemble(&gp_commits);
        let connections: usize = payload.rows.iter().map(|r| r.connections.len()).sum();
        std::hint::black_box(&payload);
        Sample::default()
            .counter("rows", payload.rows.len() as u64)
            .counter("connections", connections as u64)
            .metric("noise_floor_ns", noise_floor_ns)
            .metric("ab_interleaved", 1.0)
    }));
    cases.push(Case::new("oss_100k assemble", || {
        let payload = assemble(&oss_commits);
        let connections: usize = payload.rows.iter().map(|r| r.connections.len()).sum();
        std::hint::black_box(&payload);
        Sample::default()
            .counter("rows", payload.rows.len() as u64)
            .counter("connections", connections as u64)
            .metric("noise_floor_ns", noise_floor_ns)
            .metric("ab_interleaved", 1.0)
    }));

    cases.push(Case::new("gitpulse serialize", || {
        let out = serde_json::to_vec(&gp_payload).expect("serialize gitpulse");
        std::hint::black_box(&out);
        Sample::default()
            .counter("rows", gp_payload.rows.len() as u64)
            .counter("payload_bytes", out.len() as u64)
            .metric("noise_floor_ns", noise_floor_ns)
            .metric("ab_interleaved", 1.0)
    }));
    cases.push(Case::new("oss_100k serialize", || {
        let out = serde_json::to_vec(&oss_payload).expect("serialize oss_100k");
        std::hint::black_box(&out);
        Sample::default()
            .counter("rows", oss_payload.rows.len() as u64)
            .counter("payload_bytes", out.len() as u64)
            .metric("noise_floor_ns", noise_floor_ns)
            .metric("ab_interleaved", 1.0)
    }));

    cases.push(Case::new("gitpulse decode", || {
        let value: serde_json::Value = serde_json::from_slice(&gp_bytes).expect("decode gitpulse");
        std::hint::black_box(&value);
        Sample::default()
            .counter("payload_bytes", gp_bytes.len() as u64)
            .metric("noise_floor_ns", noise_floor_ns)
            .metric("ab_interleaved", 1.0)
    }));
    cases.push(Case::new("oss_100k decode", || {
        let value: serde_json::Value = serde_json::from_slice(&oss_bytes).expect("decode oss_100k");
        std::hint::black_box(&value);
        Sample::default()
            .counter("payload_bytes", oss_bytes.len() as u64)
            .metric("noise_floor_ns", noise_floor_ns)
            .metric("ab_interleaved", 1.0)
    }));

    let rows = interleave(cases, report.opts.samples(5), report.opts.warmup(1));
    report.extend(rows);
    report.finish();
}
