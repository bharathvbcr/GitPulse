// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration tests for `GPBG` v1 binary viewport slice encoding/decoding parity.

mod common;

use waylode_lib::graph::{
    decode_commit_graph_slice, decode_graph_binary, encode_commit_graph_slice, encode_graph_binary,
    GraphPayloadMeta, LaneSolver, MainlineHint, RawCommitNode, RefDecoration, RefKind, SessionKey,
    SolvedGraphSession,
};

fn sha(n: u32) -> String {
    format!("{n:040x}")
}

fn commit(id: String, parents: Vec<String>, summary: &str, author: &str) -> RawCommitNode {
    RawCommitNode {
        id,
        parent_ids: parents,
        timestamp: 1_700_000_000,
        author_name: author.to_string(),
        author_email: format!("{}@example.com", author.to_lowercase()),
        summary: summary.to_string(),
    }
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[test]
fn round_trips_scrolled_viewport_slice_with_crossing_edges_and_boundary_lanes() {
    let commits = vec![
        commit(sha(10), vec![sha(8), sha(9)], "Merge feat into main", "Ada"),
        commit(sha(9), vec![sha(7)], "feat: second commit", "Grace"),
        commit(sha(8), vec![sha(6)], "main: advance", "Ada"),
        commit(sha(7), vec![sha(6)], "feat: first commit", "Grace"),
        commit(
            sha(6),
            vec![sha(5), sha(999)],
            "Merge with dangling parent",
            "Ada",
        ),
        commit(sha(5), vec!["".to_string()], "shallow boundary", "Ada"),
        commit(sha(4), vec![], "root commit", "Linus"),
    ];
    let hint = MainlineHint {
        branch_tips: vec![sha(10)],
        fallback_tip: Some(sha(10)),
    };
    let rows = LaneSolver::new(12).solve_with_mainline(commits, &hint);
    let session = SolvedGraphSession::new(
        "gh-parity-slice".to_string(),
        SessionKey {
            repo_path: "/tmp/parity".to_string(),
            view_key: 7,
            graph_token: Some("tok-parity-1".to_string()),
        },
        rows.clone(),
    );
    let slice = session.slice(2, 3);
    assert_eq!(slice.start_row, 2);
    assert_eq!(slice.rows.len(), 3);
    assert!(!slice.boundary_active_lanes.is_empty());
    assert!(!slice.crossing_edges.is_empty());

    let bytes = encode_commit_graph_slice(&slice);
    let decoded_raw = decode_graph_binary(&bytes).expect("decode raw binary slice");
    assert!(!decoded_raw.segments.is_empty());
    assert_eq!(decoded_raw.meta.start_row, Some(2));
    assert_eq!(
        decoded_raw.meta.boundary_active_lanes,
        slice.boundary_active_lanes
    );
    assert_eq!(
        decoded_raw.meta.boundary_active_lane_colors,
        slice.boundary_active_lane_colors
    );
    assert_eq!(decoded_raw.meta.crossing_edges, slice.crossing_edges);

    let round_tripped = decode_commit_graph_slice(&bytes).expect("decode commit graph slice");
    assert_eq!(round_tripped, slice);

    // Also verify full-graph frames omit slice tail fields and match the on-disk fixture.
    let multi_meta = GraphPayloadMeta {
        head_id: Some(sha(10)),
        refs: vec![
            RefDecoration {
                name: "main".to_string(),
                kind: RefKind::Local,
                commit_id: sha(10),
                is_head: true,
                remote: None,
            },
            RefDecoration {
                name: "origin/feat".to_string(),
                kind: RefKind::Remote,
                commit_id: sha(9),
                is_head: false,
                remote: Some("origin".to_string()),
            },
        ],
        has_more: true,
        warnings: vec!["probe degraded".to_string()],
        notices: vec!["3 hidden commits".to_string()],
        mainline_id: Some(sha(10)),
        mainline_name: Some("main".to_string()),
        graph_token: Some("tok-parity-1".to_string()),
        unchanged: false,
        window_unchanged: false,
        ..Default::default()
    };
    let full_bytes = encode_graph_binary(&rows, &multi_meta);
    let fixture_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../src/lib/graph/__tests__/fixtures/binary-graph-parity.fixture.json");
    let raw = std::fs::read_to_string(&fixture_path).expect("read binary parity fixture");
    let mut on_disk: serde_json::Value =
        serde_json::from_str(&raw).expect("parse binary parity fixture");
    assert_eq!(
        on_disk["multi_branch"]["binary_hex"].as_str(),
        Some(bytes_to_hex(&full_bytes).as_str()),
        "Full-graph GPBG frame must remain byte-identical"
    );

    let slice_entry = serde_json::json!({
        "expected": serde_json::to_value(&slice).expect("serialize viewport slice"),
        "binary_hex": bytes_to_hex(&bytes),
    });
    if std::env::var_os("UPDATE_BINARY_PARITY_FIXTURE").is_some() {
        on_disk["viewport_slice"] = slice_entry;
        let pretty = serde_json::to_string_pretty(&on_disk).expect("format fixture");
        std::fs::write(&fixture_path, format!("{pretty}\n")).expect("write fixture");
        return;
    }
    assert_eq!(
        on_disk["viewport_slice"], slice_entry,
        "viewport_slice parity fixture drifted from Rust encoder"
    );
}

#[test]
fn sparse_incremental_prefix_matches_full_solve_and_slices() {
    use std::collections::HashMap;
    use std::sync::Arc;
    use waylode_lib::graph::{LaneHint, SessionMetadata};

    fn make_node(n: usize, parents: Vec<String>) -> RawCommitNode {
        RawCommitNode {
            id: format!("{n:040x}"),
            parent_ids: parents,
            timestamp: 1_700_000_000 + n as i64,
            author_name: "Ada Lovelace".to_string(),
            author_email: "ada@example.com".to_string(),
            summary: format!("commit {n}"),
        }
    }

    fn synthetic_history(count: usize) -> Vec<RawCommitNode> {
        let mut commits = Vec::with_capacity(count);
        let mut next = count;
        while next > 0 && commits.len() < count {
            if next > 5 && next.is_multiple_of(12) {
                commits.push(make_node(
                    next,
                    vec![format!("{:040x}", next - 4), format!("{:040x}", next - 1)],
                ));
                commits.push(make_node(next - 1, vec![format!("{:040x}", next - 2)]));
                commits.push(make_node(next - 2, vec![format!("{:040x}", next - 3)]));
                commits.push(make_node(next - 3, vec![format!("{:040x}", next - 4)]));
                next -= 4;
            } else {
                let parents = if next > 1 {
                    vec![format!("{:040x}", next - 1)]
                } else {
                    Vec::new()
                };
                commits.push(make_node(next, parents));
                next -= 1;
            }
        }
        commits.truncate(count);
        commits
    }

    let base_count = 300;
    let base_commits = synthetic_history(base_count);
    let base_hint = MainlineHint {
        branch_tips: vec![base_commits[0].id.clone()],
        fallback_tip: None,
    };
    let (base_solved, base_frontier) = LaneSolver::new(8).solve_sparse_with_hints_and_frontier(
        base_commits.clone(),
        &base_hint,
        &HashMap::new(),
    );
    let hints: HashMap<String, LaneHint> = base_solved
        .rows
        .iter()
        .map(|row| {
            (
                row.id.clone(),
                LaneHint {
                    column: row.lane,
                    color: row.color_index,
                },
            )
        })
        .collect();
    let old_mainline_id = base_commits[0].id.as_str();
    let base_session = Arc::new(SolvedGraphSession::from_solved_graph_with_metadata(
        "gh-sparse-base".to_string(),
        SessionKey {
            repo_path: "/parity/sparse-incremental".to_string(),
            view_key: 1,
            graph_token: Some("tok-0".to_string()),
        },
        base_solved,
        SessionMetadata {
            frontier: Some(base_frontier),
            ..SessionMetadata::default()
        },
    ));

    let assert_parity =
        |label: &str, prefix: Vec<RawCommitNode>, max_rows: usize, next_hint: MainlineHint| {
            let solved = LaneSolver::new(8)
                .solve_incremental_prefix_sparse(
                    &prefix,
                    &base_session.rows,
                    base_session.segments(),
                    base_session.max_end_prefix(),
                    max_rows,
                    &next_hint,
                    Some(old_mainline_id),
                    base_session.metadata.frontier.as_ref(),
                )
                .unwrap_or_else(|| panic!("{label}: expected prefix-only convergence"));

            let updated = SolvedGraphSession::apply_incremental_prefix(
                Arc::new((*base_session).clone()),
                format!("gh-{label}"),
                base_session.key.clone(),
                solved,
                SessionMetadata::default(),
            )
            .unwrap_or_else(|_| panic!("{label}: apply_incremental_prefix failed"));

            let mut full_commits = Vec::with_capacity(max_rows);
            let prefix_len = prefix.len();
            full_commits.extend(prefix);
            full_commits.extend(base_commits.iter().take(max_rows - prefix_len).cloned());
            let full_rows = LaneSolver::new(8).solve_with_hints(full_commits, &next_hint, &hints);
            let fresh = SolvedGraphSession::new(
                format!("gh-fresh-{label}"),
                base_session.key.clone(),
                full_rows,
            );

            assert_eq!(updated.rows.len(), fresh.rows.len(), "{label}: row count");
            assert_eq!(updated.max_lane, fresh.max_lane, "{label}: max_lane");
            let inc_slice = updated.slice(0, updated.rows.len());
            let fresh_slice = fresh.slice(0, fresh.rows.len());
            assert_eq!(inc_slice.rows, fresh_slice.rows, "{label}: full rows");
            for offset in [0, 1, 2, 12, 25, 150, updated.rows.len() - 1] {
                let s_inc = updated.slice(offset, 32);
                let s_fresh = fresh.slice(offset, 32);
                assert_eq!(
                    s_inc.rows, s_fresh.rows,
                    "{label}: slice rows at offset {offset}"
                );
                assert_eq!(
                    s_inc.boundary_active_lanes, s_fresh.boundary_active_lanes,
                    "{label}: boundary_active_lanes at offset {offset}"
                );
                assert_eq!(
                    s_inc.boundary_active_lane_colors, s_fresh.boundary_active_lane_colors,
                    "{label}: boundary_active_lane_colors at offset {offset}"
                );
                assert_eq!(
                    s_inc.crossing_edges, s_fresh.crossing_edges,
                    "{label}: crossing_edges at offset {offset}"
                );
                let encoded = encode_commit_graph_slice(&s_inc);
                let decoded = decode_commit_graph_slice(&encoded).expect("decode slice");
                assert_eq!(
                    decoded, s_inc,
                    "{label}: binary slice roundtrip at {offset}"
                );
            }
        };

    // Single-tip grow & truncated
    let main_tip = make_node(base_count + 1, vec![base_commits[0].id.clone()]);
    assert_parity(
        "single-tip-grow",
        vec![main_tip.clone()],
        base_count + 1,
        MainlineHint {
            branch_tips: vec![main_tip.id.clone()],
            fallback_tip: None,
        },
    );
    assert_parity(
        "single-tip-truncated",
        vec![main_tip.clone()],
        base_count,
        MainlineHint {
            branch_tips: vec![main_tip.id.clone()],
            fallback_tip: None,
        },
    );

    // Non-newest-parent side branch
    let side_tip = make_node(base_count + 10, vec![base_commits[7].id.clone()]);
    assert_parity(
        "non-newest-parent",
        vec![side_tip],
        base_count,
        MainlineHint {
            branch_tips: vec![base_commits[0].id.clone()],
            fallback_tip: None,
        },
    );

    // Multi-tip update
    let main_tip2 = make_node(base_count + 20, vec![base_commits[0].id.clone()]);
    let side_tip2 = make_node(base_count + 21, vec![base_commits[10].id.clone()]);
    assert_parity(
        "multi-tip",
        vec![side_tip2, main_tip2.clone()],
        base_count,
        MainlineHint {
            branch_tips: vec![main_tip2.id.clone()],
            fallback_tip: None,
        },
    );
}
