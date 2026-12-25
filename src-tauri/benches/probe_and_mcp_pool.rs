// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Interleaved A/B min-of-N benchmarks for:
//! 1. `verified_store_binary()` stat-keyed caching vs uncached `dcstore --version`
//! 2. `ai::status` harness-status reuse + short-TTL discovery sweep vs duplicate probe
//! 3. Pooled `call_mcp_tool()` vs stateless spawn-per-call `call_mcp_tool_uncached()`
//!
//! Run with:
//! `cargo bench --manifest-path src-tauri/Cargo.toml --bench probe_and_mcp_pool`
//! (add `-- --smoke` for 3 samples per row, `-- --json out.json` for JSON output).

mod common;

use common::{interleave, Case, Report, Sample};
#[cfg(unix)]
use std::time::Duration;
use waylode_lib::ai::{self, discovery};
use waylode_lib::harness::manvi_use::ManviStatus;
use waylode_lib::harness::HarnessStatus;

const ROUNDS: usize = 9;
const WARMUP: usize = 2;
#[cfg(unix)]
const REPEAT_CALLS: usize = 5;

fn bench_ai_status_ab(rounds: usize, warmup: usize) -> Vec<common::Row> {
    let manvi = ManviStatus::default();
    let explicit = Some("http://127.0.0.1:1/v1");

    let cases = vec![
        Case::new("ai_status_before_duplicate_probe", || {
            discovery::clear_sweep_cache();
            let probes_before = HarnessStatus::probe_call_count();
            let sweeps_before = discovery::live_sweep_count();
            let _first = HarnessStatus::probe();
            let _status = ai::status_with_options(explicit, None, manvi.clone(), None, true);
            let probes = HarnessStatus::probe_call_count() - probes_before;
            let sweeps = discovery::live_sweep_count() - sweeps_before;
            Sample::default()
                .counter("harness_probes", probes)
                .counter("discovery_sweeps", sweeps)
        }),
        Case::new("ai_status_after_reused_harness_warm_sweep", || {
            // Prime the short-TTL discovery cache once before timing the warm path.
            let _ = discovery::sweep(explicit);
            let started = std::time::Instant::now();
            let probes_before = HarnessStatus::probe_call_count();
            let sweeps_before = discovery::live_sweep_count();
            let first = HarnessStatus::probe();
            let _status =
                ai::status_with_options(explicit, None, manvi.clone(), Some(first), false);
            let elapsed = started.elapsed();
            let probes = HarnessStatus::probe_call_count() - probes_before;
            let sweeps = discovery::live_sweep_count() - sweeps_before;
            Sample::default()
                .elapsed(elapsed)
                .counter("harness_probes", probes)
                .counter("discovery_sweeps", sweeps)
        }),
    ];

    let rows = interleave(cases, rounds, warmup);
    discovery::clear_sweep_cache();
    rows
}

#[cfg(unix)]
fn bench_verified_store_binary_ab(rounds: usize, warmup: usize) -> Vec<common::Row> {
    use std::os::unix::fs::PermissionsExt;
    use waylode_lib::tool_install::components::{
        clear_verified_store_binary_cache, verified_store_binary, verified_store_binary_uncached,
    };

    let dir = tempfile::TempDir::new().expect("tempdir");
    let counter_path = dir.path().join("dcstore_spawns.log");
    let shim_path = dir.path().join("dcstore");
    let payload = serde_json::json!({
        "id": "dcstore",
        "version": "0.2.5",
        "schema_version": dc_store::SCHEMA_VERSION as i64,
        "workbench_schema": dc_store::workbench::WORKBENCH_SCHEMA,
    })
    .to_string();
    let script = format!(
        "#!/bin/sh\nprintf 'x\\n' >> \"{}\"\nprintf '%s\\n' '{}'\n",
        counter_path.display(),
        payload
    );
    std::fs::write(&shim_path, script).expect("write dcstore shim");
    let mut perms = std::fs::metadata(&shim_path).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&shim_path, perms).expect("chmod");

    let shim_str = shim_path.to_str().expect("utf8").to_string();
    let serial = common::env::env_serial();
    let _bind = common::env::bind_env(&serial).set("MANVI_STORE_BINARY", &shim_str);

    let count_spawns = |path: &std::path::Path| -> u64 {
        std::fs::read_to_string(path)
            .map(|s| s.lines().count() as u64)
            .unwrap_or(0)
    };

    let counter_uncached = counter_path.clone();
    let counter_cached = counter_path.clone();
    let expected = shim_str.clone();

    let cases = vec![
        Case::new(
            format!("verified_store_binary_before_uncached_x{REPEAT_CALLS}"),
            move || {
                let _ = std::fs::remove_file(&counter_uncached);
                let started = std::time::Instant::now();
                for _ in 0..REPEAT_CALLS {
                    assert_eq!(
                        verified_store_binary_uncached().as_deref(),
                        Some(expected.as_str())
                    );
                }
                let elapsed = started.elapsed();
                let spawns = count_spawns(&counter_uncached);
                Sample::default()
                    .elapsed(elapsed)
                    .counter("dcstore_spawns", spawns)
            },
        ),
        Case::new(
            format!("verified_store_binary_after_cached_x{REPEAT_CALLS}"),
            move || {
                clear_verified_store_binary_cache();
                let _ = std::fs::remove_file(&counter_cached);
                let started = std::time::Instant::now();
                for _ in 0..REPEAT_CALLS {
                    assert_eq!(verified_store_binary().as_deref(), Some(shim_str.as_str()));
                }
                let elapsed = started.elapsed();
                let spawns = count_spawns(&counter_cached);
                Sample::default()
                    .elapsed(elapsed)
                    .counter("dcstore_spawns", spawns)
            },
        ),
    ];

    let rows = interleave(cases, rounds, warmup);
    clear_verified_store_binary_cache();
    rows
}

#[cfg(unix)]
fn bench_call_mcp_tool_ab(rounds: usize, warmup: usize) -> Vec<common::Row> {
    use std::os::unix::fs::PermissionsExt;
    use waylode_lib::devmap::serve::{
        call_mcp_tool, call_mcp_tool_uncached, clear_mcp_client_pool,
    };

    let dir = tempfile::TempDir::new().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("repo dir");
    let spawn_log = dir.path().join("mcp_spawns.log");
    let mock_bin = dir.path().join("mock-devmap");

    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$$" >> "{log}"
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":"2025-11-25"}}}}\n'
      ;;
    *'"method":"notifications/initialized"'*)
      ;;
    *'"method":"tools/call"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"structuredContent":{{"status":"clean","request_id":%s}}}}}}\n' "$id" "$id"
      ;;
  esac
done
"#,
        log = spawn_log.display()
    );
    std::fs::write(&mock_bin, script).expect("write mock devmap");
    let mut perms = std::fs::metadata(&mock_bin).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&mock_bin, perms).expect("chmod");

    let mock_str = mock_bin.to_str().expect("utf8").to_string();
    let serial = common::env::env_serial();
    let _bind = common::env::bind_env(&serial).set("WAYLODE_DEVMAP_BIN", &mock_str);

    let count_spawns = |path: &std::path::Path| -> u64 {
        std::fs::read_to_string(path)
            .map(|s| s.lines().count() as u64)
            .unwrap_or(0)
    };

    let repo_uncached = repo.clone();
    let log_uncached = spawn_log.clone();
    let repo_pooled = repo.clone();
    let log_pooled = spawn_log.clone();
    let repo_warm = repo.clone();

    let cases = vec![
        Case::new(
            format!("call_mcp_tool_before_uncached_x{REPEAT_CALLS}"),
            move || {
                let _ = std::fs::remove_file(&log_uncached);
                let started = std::time::Instant::now();
                for i in 0..REPEAT_CALLS {
                    let res = call_mcp_tool_uncached(
                        &repo_uncached,
                        "devmap_merge_queue_plan",
                        serde_json::json!({ "iter": i }),
                        Duration::from_secs(5),
                    )
                    .expect("uncached call");
                    assert_eq!(res["status"], "clean");
                }
                let elapsed = started.elapsed();
                let spawns = count_spawns(&log_uncached);
                Sample::default()
                    .elapsed(elapsed)
                    .counter("devmap_mcp_spawns", spawns)
            },
        ),
        Case::new(
            format!("call_mcp_tool_after_pooled_cold_plus_warm_x{REPEAT_CALLS}"),
            move || {
                clear_mcp_client_pool();
                let _ = std::fs::remove_file(&log_pooled);
                let started = std::time::Instant::now();
                for i in 0..REPEAT_CALLS {
                    let res = call_mcp_tool(
                        &repo_pooled,
                        "devmap_merge_queue_plan",
                        serde_json::json!({ "iter": i }),
                        Duration::from_secs(5),
                    )
                    .expect("pooled call");
                    assert_eq!(res["status"], "clean");
                }
                let elapsed = started.elapsed();
                let spawns = count_spawns(&log_pooled);
                Sample::default()
                    .elapsed(elapsed)
                    .counter("devmap_mcp_spawns", spawns)
            },
        ),
        Case::new(
            format!("call_mcp_tool_after_pooled_warm_only_x{REPEAT_CALLS}"),
            move || {
                // Ensure the client is already warm before timing.
                let _ = call_mcp_tool(
                    &repo_warm,
                    "devmap_merge_queue_plan",
                    serde_json::json!({ "warm": true }),
                    Duration::from_secs(5),
                )
                .expect("warm prime");
                let _ = std::fs::remove_file(&spawn_log);
                let started = std::time::Instant::now();
                for i in 0..REPEAT_CALLS {
                    let res = call_mcp_tool(
                        &repo_warm,
                        "devmap_merge_queue_plan",
                        serde_json::json!({ "iter": i }),
                        Duration::from_secs(5),
                    )
                    .expect("warm pooled call");
                    assert_eq!(res["status"], "clean");
                }
                let elapsed = started.elapsed();
                let spawns = count_spawns(&spawn_log);
                Sample::default()
                    .elapsed(elapsed)
                    .counter("devmap_mcp_spawns", spawns)
            },
        ),
    ];

    let rows = interleave(cases, rounds, warmup);
    clear_mcp_client_pool();
    rows
}

fn summarize_ab_noise_floor(
    report: &mut Report,
    label: &str,
    before: &common::Row,
    after: &common::Row,
) {
    let before_min = before.min().as_secs_f64() * 1_000.0;
    let after_min = after.min().as_secs_f64() * 1_000.0;
    let before_spread = (before.p95().saturating_sub(before.min())).as_secs_f64() * 1_000.0;
    let after_spread = (after.p95().saturating_sub(after.min())).as_secs_f64() * 1_000.0;
    let noise_floor = before_spread.max(after_spread);
    let delta = before_min - after_min;
    let speedup = if after_min > 0.0 {
        before_min / after_min
    } else {
        f64::INFINITY
    };
    report.note(format!(
        "{label}: min {before_min:.3}ms -> {after_min:.3}ms ({speedup:.2}x), \
         delta={delta:.3}ms, spread(p95-min) before={before_spread:.3}ms after={after_spread:.3}ms, \
         noise_floor={noise_floor:.3}ms"
    ));
}

fn main() {
    let mut report = Report::new("probe_and_mcp_pool");
    let rounds = report.opts.samples(ROUNDS);
    let warmup = report.opts.warmup(WARMUP);

    let ai_rows = bench_ai_status_ab(rounds, warmup);
    summarize_ab_noise_floor(&mut report, "ai_status", &ai_rows[0], &ai_rows[1]);
    report.extend(ai_rows);

    #[cfg(unix)]
    {
        let store_rows = bench_verified_store_binary_ab(rounds, warmup);
        summarize_ab_noise_floor(
            &mut report,
            "verified_store_binary",
            &store_rows[0],
            &store_rows[1],
        );
        report.extend(store_rows);

        let mcp_rows = bench_call_mcp_tool_ab(rounds, warmup);
        summarize_ab_noise_floor(
            &mut report,
            "call_mcp_tool_cold_plus_warm",
            &mcp_rows[0],
            &mcp_rows[1],
        );
        summarize_ab_noise_floor(
            &mut report,
            "call_mcp_tool_warm_only",
            &mcp_rows[0],
            &mcp_rows[2],
        );
        report.extend(mcp_rows);
    }

    report.finish();
}
