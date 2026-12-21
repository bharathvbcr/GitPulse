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
        rows,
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
    let full_bytes = encode_graph_binary(&session.rows, &multi_meta);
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
