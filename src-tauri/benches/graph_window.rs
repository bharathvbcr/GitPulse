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

use common::{interleave, Case, Report, Sample};
use std::collections::HashSet;
use waylode_lib::analyzer::CommitFilter;
use waylode_lib::commands::{assemble_commit_graph, CommitGraphPayload, GraphNotes};
use waylode_lib::graph::{
    collapse_linear_runs, simplify_history_reporting, LaneSolver, RawCommitNode, UNKNOWN_PARENT,
};

const SIZES: [(&str, usize); 3] = [("5k", 5_000), ("30k", 30_000), ("100k", 100_000)];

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

/// Repeated criss-cross merges: every 6th commit pair forms an X-shaped
/// merge `(a, b)` / `(b, a)` over a shared base.
fn crisscross_history(pairs: usize) -> Vec<RawCommitNode> {
    let mut commits = Vec::with_capacity(pairs * 5 + 1);
    let mut id = pairs * 5 + 1;
    for _ in 0..pairs {
        let m1 = id;
        let m2 = id - 1;
        let a = id - 2;
        let b = id - 3;
        let base = id - 4;
        commits.push(node(m1, vec![format!("{a:040x}"), format!("{b:040x}")]));
        commits.push(node(m2, vec![format!("{b:040x}"), format!("{a:040x}")]));
        commits.push(node(a, vec![format!("{base:040x}")]));
        commits.push(node(b, vec![format!("{base:040x}")]));
        commits.push(node(
            base,
            if base > 1 {
                vec![format!("{:040x}", base - 1)]
            } else {
                Vec::new()
            },
        ));
        id -= 5;
    }
    commits
}

/// Kept 40-parent octopus merges interleaved with dropped side commits.
fn octopus_filtered_fixture(groups: usize) -> (Vec<RawCommitNode>, Vec<bool>) {
    let mut commits = Vec::new();
    let mut keep = Vec::new();
    let mut id = groups * 45 + 1;
    for _ in 0..groups {
        let octo = id;
        let dropped = id - 1;
        let parents: Vec<String> = (0..40).map(|k| format!("{:040x}", id - 2 - k)).collect();
        commits.push(node(octo, parents.clone()));
        keep.push(true);
        commits.push(node(dropped, vec![parents[0].clone()]));
        keep.push(false);
        let tail = id - 42;
        for (k, p) in parents.iter().enumerate() {
            let p_id = id - 2 - k;
            let next_p = if tail > 1 {
                vec![format!("{tail:040x}")]
            } else {
                Vec::new()
            };
            let _ = p;
            commits.push(node(p_id, next_p));
            keep.push(true);
        }
        commits.push(node(
            tail,
            if tail > 1 {
                vec![format!("{:040x}", tail - 1)]
            } else {
                Vec::new()
            },
        ));
        keep.push(true);
        id -= 43;
    }
    (commits, keep)
}

/// Filtered shallow history whose shallow boundary commits are dropped.
fn filtered_shallow_fixture(count: usize) -> (Vec<RawCommitNode>, Vec<bool>) {
    let mut commits = history(count);
    let mut keep = vec![true; commits.len()];
    if let Some(last) = commits.last_mut() {
        last.parent_ids = vec![UNKNOWN_PARENT.to_string()];
    }
    for (idx, flag) in keep.iter_mut().enumerate() {
        if idx % 3 == 2 {
            *flag = false;
        }
    }
    if let Some(last_keep) = keep.last_mut() {
        *last_keep = false;
    }
    (commits, keep)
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

    let fixtures: Vec<(&str, Vec<RawCommitNode>)> = SIZES
        .iter()
        .map(|(label, count)| (*label, history(*count)))
        .collect();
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

    let crisscross = crisscross_history(1_000);
    cases.push(Case::new("criss-cross 5k", move || {
        let rows = LaneSolver::new(12).solve(&crisscross);
        let connections: usize = rows.iter().map(|r| r.connections.len()).sum();
        std::hint::black_box(&rows);
        Sample::default()
            .counter("rows", rows.len() as u64)
            .counter("connections", connections as u64)
    }));

    let (octo_commits, octo_keep) = octopus_filtered_fixture(50);
    cases.push(Case::new("octopus 40p filtered", move || {
        let simplified = simplify_history_reporting(&octo_commits, &octo_keep);
        let rows = LaneSolver::new(12).solve(&simplified.commits);
        let connections: usize = rows.iter().map(|r| r.connections.len()).sum();
        std::hint::black_box(&rows);
        Sample::default()
            .counter("rows", rows.len() as u64)
            .counter("connections", connections as u64)
    }));

    let (shallow_commits, shallow_keep) = filtered_shallow_fixture(5_000);
    cases.push(Case::new("filtered-shallow 5k", move || {
        let simplified = simplify_history_reporting(&shallow_commits, &shallow_keep);
        let rows = LaneSolver::new(12).solve(&simplified.commits);
        let dangling = rows
            .iter()
            .filter(|r| r.connections.iter().any(|c| c.is_dangling))
            .count();
        std::hint::black_box(&rows);
        Sample::default()
            .counter("rows", rows.len() as u64)
            .counter("dangling_rows", dangling as u64)
    }));

    let linear_fixture = history(5_000);
    cases.push(Case::new("linear-run-collapse 5k", move || {
        let collapsed = collapse_linear_runs(&linear_fixture, &HashSet::new(), 2);
        let rows = LaneSolver::new(12).solve(&collapsed.commits);
        std::hint::black_box(&rows);
        Sample::default()
            .counter("rows", rows.len() as u64)
            .counter("runs_collapsed", collapsed.runs.len() as u64)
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
