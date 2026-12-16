//! Study 003 paired benchmark runner.
//!
//! Run with:
//! `cargo run --no-default-features --features research-task-router --example research_task_router_bench -- /tmp/study003_results`

use std::path::PathBuf;
use waylode_lib::research_task_router::harness::write_study003_summaries;

fn main() {
    let out_dir = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp/study003_results"));

    let (written, aggregates) =
        write_study003_summaries(&out_dir).expect("failed to write Study 003 summary.json files");

    println!(
        "Wrote {} summary.json files to {}",
        written.len(),
        out_dir.display()
    );
    println!(
        "{:<24} {:>8} {:>12} {:>12} {:>10} {:>10} {:>6} {:>6}",
        "arm", "pass_%", "med_tokens", "tot_tokens", "med_wall_s", "cost_usd", "esc", "bon"
    );
    for agg in &aggregates {
        println!(
            "{:<24} {:>7.2}% {:>12.0} {:>12} {:>10.2} {:>10.2} {:>6} {:>6}",
            agg.arm,
            agg.pass_rate_pct,
            agg.median_tokens,
            agg.total_tokens,
            agg.median_wall_s,
            agg.total_cost_usd,
            agg.escalations,
            agg.selective_fanout_episodes
        );
    }
}
