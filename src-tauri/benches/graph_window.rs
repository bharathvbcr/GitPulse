//! What one graph window costs once git has answered: assembling and
//! lane-solving it, serializing it, decoding it, and the size of the
//! `unchanged` answer that replaces the payload when a revision token still
//! names the state.
//!
//! Run with `cargo bench --manifest-path src-tauri/Cargo.toml --bench graph_window`
//! (`-- --smoke` for 3 samples, `-- --json <path>` for the report).
//!
//! The performance audit of 2026-11-09 could not say what a 100,000-row
//! "load more" window costs after the walk: how long the lane solve takes and
//! how many bytes cross the IPC boundary. Its estimate (45-60 MB) was inferred
//! from a row's key count. These rows measure it.
//!
//! Rows, at 5k / 30k / 100k commits:
//!
//! * `assemble`: `assemble_commit_graph` on generated history, which is the
//!   lane solve (`LaneSolver::solve_with_mainline`) plus the mainline lookup
//!   and the payload around it. Counters: rows, connections.
//! * `serialize`: `serde_json::to_vec` of that payload, as the IPC layer does
//!   before it hands the bytes to the WebView. Counter: `payload_bytes`.
//! * `decode`: `serde_json::from_slice` into a `Value`, a stand-in for the
//!   WebView's `JSON.parse` (same bytes, same allocation shape; the real parse
//!   is not measured here).
//! * `unchanged payload serialize`: serializing a hand-built `unchanged`
//!   struct, nothing else. Its counter, `payload_bytes`, is the O(1) the token
//!   buys on the wire. Its time is NOT the cost of an unchanged reload, which
//!   also stats every ref file and runs the HEAD, refs, default-branch and
//!   hidden-ref probes; that path is not measured here.
//!
//! # Fixture
//!
//! Generated in process, no repository, newest first. A mainline with a
//! two-parent merge every 12th commit joining a three-commit side branch, so
//! the solver allocates and frees columns as a real history does. Subjects
//! are ~55 characters and the author a normal name and address: the
//! audit measured GitPulse's real rows at about 1.7x the size of the
//! `git log` fixture's. This is a synthetic shape; a real repository's width
//! and subject lengths move the byte counts, which is why they are counters
//! of THIS fixture and not a prediction for another.

mod common;

use std::path::Path;

use common::{interleave, Case, Report, Sample};
use waylode_lib::analyzer::CommitFilter;
use waylode_lib::commands::{assemble_commit_graph, CommitGraphPayload, GraphNotes};
use waylode_lib::graph::RawCommitNode;
use waylode_lib::procguard::LockedSpawn;

const SIZES: [(&str, usize); 3] = [("5k", 5_000), ("30k", 30_000), ("100k", 100_000)];
const MONOREPO_MAX_COMMITS: usize = 30_000;

fn load_monorepo_commits(repo_dir: &Path, max_commits: usize) -> Option<Vec<RawCommitNode>> {
    let limit = max_commits.to_string();
    let output = std::process::Command::new("git")
        .args([
            "-C",
            repo_dir.to_str()?,
            "log",
            "--topo-order",
            "--parents",
            "-n",
            &limit,
            "--format=%H%x1f%P%x1f%at%x1f%s",
        ])
        .output_locked()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut commits = Vec::new();
    for line in stdout.lines() {
        let mut fields = line.split('\x1f');
        let Some(id) = fields.next().filter(|s| !s.is_empty()) else {
            continue;
        };
        let parent_ids = fields
            .next()
            .unwrap_or_default()
            .split_whitespace()
            .map(ToString::to_string)
            .collect();
        let timestamp = fields
            .next()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        let summary = fields.next().unwrap_or_default().to_string();
        commits.push(RawCommitNode {
            id: id.to_string(),
            parent_ids,
            timestamp,
            author_name: "Bench".to_string(),
            author_email: "bench@example.com".to_string(),
            summary,
        });
    }
    (!commits.is_empty()).then_some(commits)
}

fn node(n: usize, parents: Vec<String>) -> RawCommitNode {
    RawCommitNode {
        id: format!("{n:040x}"),
        parent_ids: parents,
        timestamp: 1_700_000_000 + n as i64,
        author_name: "Ada Lovelace".to_string(),
        author_email: "ada.lovelace@example.com".to_string(),
        summary: format!("fix(graph): keep lane {n} straight across the merge window"),
    }
}

/// Newest first, `count` commits: ids count down from `count`, parents are the
/// next lower id (first parent the mainline), and every 12th mainline commit
/// is a merge of a three-commit side branch.
fn history(count: usize) -> Vec<RawCommitNode> {
    let mut commits = Vec::with_capacity(count);
    let mut next = count;
    while next > 0 && commits.len() < count {
        // A merge at `next`: first parent next-4, second parent the tip of a
        // side branch next-3 -> next-2 -> next-1 whose root is next-4.
        if next > 5 && next.is_multiple_of(12) {
            commits.push(node(
                next,
                vec![format!("{:040x}", next - 4), format!("{:040x}", next - 1)],
            ));
            commits.push(node(next - 1, vec![format!("{:040x}", next - 2)]));
            commits.push(node(next - 2, vec![format!("{:040x}", next - 3)]));
            commits.push(node(next - 3, vec![format!("{:040x}", next - 4)]));
            next -= 4;
        } else {
            let parents = if next > 1 {
                vec![format!("{:040x}", next - 1)]
            } else {
                Vec::new()
            };
            commits.push(node(next, parents));
            next -= 1;
        }
    }
    commits.truncate(count);
    commits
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
    let mut report = Report::new("graph_window");
    let opts = &report.opts;

    let mut fixtures: Vec<(String, Vec<RawCommitNode>)> = SIZES
        .iter()
        .map(|(label, count)| ((*label).to_string(), history(*count)))
        .collect();
    if let Some(monorepo_dir) = std::env::var_os("GITPULSE_BENCH_MONOREPO_DIR")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
    {
        if let Some(monorepo_commits) = load_monorepo_commits(&monorepo_dir, MONOREPO_MAX_COMMITS) {
            report.note(format!(
                "tier3 monorepo fixture loaded {} commits from {}",
                monorepo_commits.len(),
                monorepo_dir.display()
            ));
            fixtures.push(("monorepo".to_string(), monorepo_commits));
        }
    }
    let payloads: Vec<CommitGraphPayload> = fixtures.iter().map(|(_, c)| assemble(c)).collect();
    let encoded: Vec<Vec<u8>> = payloads
        .iter()
        .map(|p| serde_json::to_vec(p).expect("serialize payload"))
        .collect();
    let unchanged = CommitGraphPayload {
        rows: Vec::new(),
        head_id: fixtures[0].1.first().map(|c| c.id.clone()),
        refs: Vec::new(),
        has_more: false,
        warnings: Vec::new(),
        notices: Vec::new(),
        mainline_id: None,
        mainline_name: None,
        graph_token: Some("0123456789abcdef".to_string()),
        unchanged: true,
        window_unchanged: false,
    };

    let mut cases: Vec<Case> = Vec::new();
    for (index, (label, commits)) in fixtures.iter().enumerate() {
        let payload = &payloads[index];
        let bytes = &encoded[index];
        cases.push(Case::new(format!("assemble {label}"), move || {
            let payload = assemble(commits);
            let connections: usize = payload.rows.iter().map(|r| r.connections.len()).sum();
            std::hint::black_box(&payload);
            Sample::default()
                .counter("rows", payload.rows.len() as u64)
                .counter("connections", connections as u64)
        }));
        cases.push(Case::new(format!("serialize {label}"), move || {
            let out = serde_json::to_vec(payload).expect("serialize");
            std::hint::black_box(&out);
            Sample::default()
                .counter("rows", payload.rows.len() as u64)
                .counter("payload_bytes", out.len() as u64)
        }));
        cases.push(Case::new(format!("decode {label}"), move || {
            let value: serde_json::Value = serde_json::from_slice(bytes).expect("decode");
            std::hint::black_box(&value);
            Sample::default().counter("payload_bytes", bytes.len() as u64)
        }));
    }
    cases.push(Case::new("unchanged payload serialize", || {
        let out = serde_json::to_vec(&unchanged).expect("serialize");
        std::hint::black_box(&out);
        Sample::default().counter("payload_bytes", out.len() as u64)
    }));

    let rows = interleave(cases, opts.samples(7), opts.warmup(1));
    report.note(
        "fixture generated in process: mainline with a 3-commit side branch merged every 12th \
         commit, ~55-character subjects; synthetic, so byte counts belong to this fixture"
            .to_string(),
    );
    report.extend(rows);
    report.finish();
}
