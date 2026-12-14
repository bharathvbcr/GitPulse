//! End-to-end `cmd_get_commit_graph` benchmark against a pinned open-source
//! repository fixture with >=100,000 commits (`GITPULSE_BENCH_REAL_REPO_DIR`).
//!
//! Run on the dedicated quiet Apple Silicon runner with:
//!   GITPULSE_BENCH_REAL_REPO_DIR=/path/to/cpython \
//!   GITPULSE_BENCH_MIN_SAMPLES=25 \
//!   cargo bench --manifest-path src-tauri/Cargo.toml --bench real_repo_graph
//!
//! When `GITPULSE_BENCH_REAL_REPO_DIR` is not set (e.g., local smoke check),
//! falls back to a small generated repository fixture so the binary remains
//! hermetic and verifiable offline.

mod common;

use std::path::PathBuf;
use std::time::Instant;

use common::fixture::{build_chain, trust_repo};
use common::{interleave, Case, Report, Sample};

const FULL_WINDOW: usize = 100_000;
const SMOKE_COMMITS: usize = 1_500;
const DEFAULT_SAMPLES: usize = 25;

fn resolve_repo(smoke: bool) -> (PathBuf, Option<tempfile::TempDir>, usize, String) {
    if let Ok(dir) = std::env::var("GITPULSE_BENCH_REAL_REPO_DIR") {
        let path = PathBuf::from(&dir);
        if path.join(".git").exists() || path.join("HEAD").exists() {
            let window = if smoke { 5_000 } else { FULL_WINDOW };
            return (path, None, window, format!("pinned real repo ({dir})"));
        }
    }
    let tmp = tempfile::tempdir().expect("tempdir for real_repo_graph fallback");
    let count = if smoke { SMOKE_COMMITS } else { 10_000 };
    build_chain(tmp.path(), count, 8);
    let path = tmp.path().to_path_buf();
    (
        path,
        Some(tmp),
        count,
        format!("fallback generated fixture ({count} commits; set GITPULSE_BENCH_REAL_REPO_DIR for 100k real repo)"),
    )
}

fn main() {
    let mut report = Report::new("real_repo_graph");
    let opts = &report.opts;
    let (repo_path, _guard, window, fixture_desc) = resolve_repo(opts.smoke);
    trust_repo(&repo_path);
    let repo_str = repo_path.to_string_lossy().into_owned();

    // Warm up one call to capture a valid revision token for the warm hit path.
    let initial = tauri::async_runtime::block_on(waylode_lib::commands::cmd_get_commit_graph(
        repo_str.clone(),
        window,
        None,
        None,
        None,
        None,
        None,
        None,
    ))
    .expect("initial cmd_get_commit_graph");
    let warm_token = initial.graph_token.clone();
    let expected_rows = initial.rows.len() as u64;

    let repo_cold = repo_str.clone();
    let repo_warm = repo_str.clone();
    let token_warm = warm_token.clone();

    let cases = vec![
        Case::new("cmd_get_commit_graph cold_100k", move || {
            let started = Instant::now();
            let payload =
                tauri::async_runtime::block_on(waylode_lib::commands::cmd_get_commit_graph(
                    repo_cold.clone(),
                    window,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                ))
                .expect("cold cmd_get_commit_graph");
            let wire = serde_json::to_vec(&payload).expect("serialize payload");
            let elapsed = started.elapsed();
            std::hint::black_box(&wire);
            Sample::default()
                .elapsed(elapsed)
                .counter("rows", payload.rows.len() as u64)
                .counter("payload_bytes", wire.len() as u64)
        }),
        Case::new("cmd_get_commit_graph warm_token_hit", move || {
            let started = Instant::now();
            let payload =
                tauri::async_runtime::block_on(waylode_lib::commands::cmd_get_commit_graph(
                    repo_warm.clone(),
                    window,
                    None,
                    None,
                    None,
                    None,
                    None,
                    token_warm.clone(),
                ))
                .expect("warm cmd_get_commit_graph");
            let wire = serde_json::to_vec(&payload).expect("serialize payload");
            let elapsed = started.elapsed();
            std::hint::black_box(&wire);
            Sample::default()
                .elapsed(elapsed)
                .counter("rows", payload.rows.len() as u64)
                .counter("unchanged", u64::from(payload.unchanged))
                .counter("payload_bytes", wire.len() as u64)
        }),
    ];

    let rows = interleave(cases, opts.samples(DEFAULT_SAMPLES), opts.warmup(2));
    report.note(format!(
        "end-to-end cmd_get_commit_graph + IPC serialize on {fixture_desc}; window={window}, initial_rows={expected_rows}"
    ));
    report.extend(rows);
    report.finish();
}
