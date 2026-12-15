//! CLI runner for Stage 1 GPUI facade probes and microbenchmarks.

use std::path::PathBuf;

use waylode_gpui_terminal::bench::run_stage1_benchmark;
use waylode_gpui_terminal::pane::run_stage1_defect_probe;
use waylode_gpui_terminal::ptyd_client::probe_waylode_ptyd;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let json_output = args.iter().any(|a| a == "--json");
    let run_bench = args.iter().any(|a| a == "--bench");
    let run_probe = args.iter().any(|a| a == "--probe") || !run_bench;

    if run_probe {
        let report = run_stage1_defect_probe();
        let ptyd_candidate = PathBuf::from("../src-tauri/target/debug/waylode-ptyd");
        let ptyd_info = probe_waylode_ptyd(if ptyd_candidate.exists() {
            Some(ptyd_candidate.as_path())
        } else {
            None
        });

        if json_output {
            let payload = serde_json::json!({
                "probe": report,
                "waylode_ptyd": ptyd_info,
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&payload).expect("serialize probe json")
            );
        } else {
            println!(
                "Waylode Stage 1 GPUI Probe (gpui ={})\n\
                 Platform a11y gates: macos_baseline={}, windows_uia_parity={}, linux_atspi_parity={}\n\
                 Registered a11y nodes: {}, IME find guard: {}, Uncached view policy: {}\n\
                 waylode-ptyd reachable: {} ({:?})\n",
                report.gpui_version,
                report.platform_a11y_support.macos_baseline_enabled,
                report.platform_a11y_support.windows_uia_parity_enabled,
                report.platform_a11y_support.linux_atspi_parity_enabled,
                report.registered_a11y_nodes,
                report.ime_find_guard_verified,
                report.uncached_view_policy_verified,
                ptyd_info.reachable,
                ptyd_info.version_output,
            );
            for item in &report.results {
                println!(
                    "[{}] gpui#{} ({}) [{}]: {}",
                    item.status, item.issue_number, item.platform, item.feature_gate, item.detail
                );
            }
        }
    }

    if run_bench {
        let summary = run_stage1_benchmark(4_000, 500);
        if json_output {
            println!(
                "{}",
                serde_json::to_string_pretty(&summary).expect("serialize bench json")
            );
        } else {
            println!(
                "\nWaylode Stage 1 Benchmark ({} chunks x {} B = {:.2} MiB)\n\
                 - Direct waylode-vt feed: {:.2} ms ({:.2} MiB/s)\n\
                 - Simulated JSON IPC + vt feed: {:.2} ms (JSON IPC overhead: {:.2} ms)\n\
                 - Facade a11y subtree build ({} frames): {:.2} us/frame",
                summary.chunks,
                summary.bytes_per_chunk,
                summary.total_bytes as f64 / (1024.0 * 1024.0),
                summary.direct_vt_feed_ms,
                summary.direct_vt_throughput_mib_s,
                summary.json_ipc_roundtrip_ms,
                summary.json_ipc_overhead_ms,
                summary.a11y_tree_builds,
                summary.a11y_tree_build_avg_us,
            );
        }
    }
}
