// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Compact little-endian columnar binary framing (`GPBG` v1) for commit graphs.
//!
//! Replaces JSON serialization of `CommitGraphPayload` (and per-row
//! `active_lanes` / `active_lane_colors` duplication) on the IPC wire with:
//! - a fixed 64-byte little-endian header,
//! - 4/8-byte aligned columnar typed-array blocks for timestamps, packed row
//!   lanes/colors/flags, connections, and lane-lifecycle segments,
//! - compact 20-byte raw SHA-1 commit IDs (with UTF-8 fallback for non-SHA1
//!   IDs), interned `(author_name, author_email)` strings, UTF-8 summary table,
//!   and explicit overrides only for dangling/mismatched parent IDs,
//! - a small UTF-8 JSON tail for metadata (`head_id`, `refs`, `warnings`,
//!   `notices`, `mainline_id`, `mainline_name`, `graph_token`).
//!
//! Compiles in both `gui` and `--no-default-features` headless builds.

use crate::graph::{
    CollapsedLinearRun, CommitGraphSlice, CrossingEdge, LaneConnection, RefDecoration,
    SolvedCommitRow, SolvedGraph, SupernodeMetadata, VisualCommitRow,
};
use crate::storage::commit_graph::CommitGraphState;
use flate2::{read::DeflateDecoder, write::DeflateEncoder, Compression};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io::{Read, Write};

pub const BINARY_GRAPH_MAGIC: u32 = 0x4742_5047; // "GPBG" in little-endian
pub const BINARY_GRAPH_VERSION: u32 = 1;
pub const BINARY_GRAPH_HEADER_BYTES: usize = 64;

const FLAG_HAS_MORE: u32 = 1 << 0;
const FLAG_UNCHANGED: u32 = 1 << 1;
const FLAG_WINDOW_UNCHANGED: u32 = 1 << 2;
const FLAG_RAW_SHA1_OIDS: u32 = 1 << 3;
const FLAG_WIDE_LANES: u32 = 1 << 4;
const FLAG_SEPARATE_FROM_LANE: u32 = 1 << 5;
const FLAG_SEPARATE_PARENT_STARTS: u32 = 1 << 6;
const FLAG_WIDE_AUTHORS: u32 = 1 << 7;
const FLAG_COMPRESSED_SUMMARIES: u32 = 1 << 8;

/// Compress UTF-8 commit summary blocks with raw deflate once uncompressed bytes
/// reach 64 KiB, keeping small viewport slices uncompressed and fast.
const SUMMARY_COMPRESS_THRESHOLD_BYTES: usize = 65_536;

const ROW_FLAG_IS_MERGE: u8 = 1 << 0;
const ROW_FLAG_IS_ROOT: u8 = 1 << 1;
const ROW_FLAG_IS_MAINLINE: u8 = 1 << 2;

const CONN_OFFSET_MASK: u32 = 0x3FFF_FFFF;
const CONN_FLAG_IS_MERGE: u32 = 0x4000_0000;
const CONN_FLAG_IS_DANGLING: u32 = 0x8000_0000;

/// Metadata carried alongside rows in a commit-graph payload.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GraphPayloadMeta {
    pub head_id: Option<String>,
    pub refs: Vec<RefDecoration>,
    pub has_more: bool,
    pub warnings: Vec<String>,
    pub notices: Vec<String>,
    pub mainline_id: Option<String>,
    pub mainline_name: Option<String>,
    pub graph_token: Option<String>,
    pub unchanged: bool,
    pub window_unchanged: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_rows: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_lane: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_row: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub boundary_active_lanes: Vec<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub boundary_active_lane_colors: Vec<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub crossing_edges: Vec<CrossingEdge>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub provisional: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_graph_state: Option<CommitGraphState>,
}

fn is_empty_slice<T>(slice: &[T]) -> bool {
    slice.is_empty()
}

/// JSON tail serialized at the end of a `GPBG` frame (everything except the
/// boolean flags already in the fixed header).
#[derive(Debug, Clone, Default, Serialize)]
struct MetaTail<'a> {
    head_id: Option<&'a str>,
    refs: &'a [RefDecoration],
    warnings: &'a [String],
    notices: &'a [String],
    mainline_id: Option<&'a str>,
    mainline_name: Option<&'a str>,
    graph_token: Option<&'a str>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    handle: Option<&'a str>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    total_rows: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_lane: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    start_row: Option<usize>,
    #[serde(default, skip_serializing_if = "is_empty_slice")]
    boundary_active_lanes: &'a [u32],
    #[serde(default, skip_serializing_if = "is_empty_slice")]
    boundary_active_lane_colors: &'a [u32],
    #[serde(default, skip_serializing_if = "is_empty_slice")]
    crossing_edges: &'a [CrossingEdge],
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    supernodes: Vec<(u32, &'a SupernodeMetadata)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    collapsed_runs: Vec<(u32, &'a CollapsedLinearRun)>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    provisional: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    commit_graph_state: Option<CommitGraphState>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct OwnedMetaTail {
    #[serde(default)]
    head_id: Option<String>,
    #[serde(default)]
    refs: Vec<RefDecoration>,
    #[serde(default)]
    warnings: Vec<String>,
    #[serde(default)]
    notices: Vec<String>,
    #[serde(default)]
    mainline_id: Option<String>,
    #[serde(default)]
    mainline_name: Option<String>,
    #[serde(default)]
    graph_token: Option<String>,
    #[serde(default)]
    handle: Option<String>,
    #[serde(default)]
    total_rows: Option<usize>,
    #[serde(default)]
    max_lane: Option<u32>,
    #[serde(default)]
    start_row: Option<usize>,
    #[serde(default)]
    boundary_active_lanes: Vec<u32>,
    #[serde(default)]
    boundary_active_lane_colors: Vec<u32>,
    #[serde(default)]
    crossing_edges: Vec<CrossingEdge>,
    #[serde(default)]
    supernodes: Vec<(u32, SupernodeMetadata)>,
    #[serde(default)]
    collapsed_runs: Vec<(u32, CollapsedLinearRun)>,
    #[serde(default)]
    provisional: bool,
    #[serde(default)]
    commit_graph_state: Option<CommitGraphState>,
}

/// One lane-lifecycle segment replacing per-row `active_lanes` / `active_lane_colors`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaneSegment {
    pub start_row: u32,
    pub end_row_excl: u32,
    pub column: u32,
    pub color: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinaryGraphError {
    pub message: String,
}

impl BinaryGraphError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for BinaryGraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for BinaryGraphError {}

/// Decoded zero-copy-friendly representation of a `GPBG` v1 binary frame.
#[derive(Debug, Clone)]
pub struct DecodedCommitGraph {
    pub meta: GraphPayloadMeta,
    pub row_count: usize,
    pub conn_count: usize,
    pub parent_count: usize,
    pub max_occupied_lane: u32,
    pub raw_sha1_oids: bool,
    pub wide_lanes: bool,
    pub separate_from_lane: bool,
    pub separate_parent_starts: bool,
    pub timestamps: Vec<i64>,
    pub row_lanes: Vec<u32>,
    pub row_colors: Vec<u32>,
    pub row_flags: Vec<u8>,
    pub author_idx: Vec<u32>,
    pub conn_starts: Vec<u32>,
    pub conn_offset_flags: Vec<u32>,
    pub conn_to_lanes: Vec<u32>,
    pub conn_colors: Vec<u32>,
    pub conn_from_lanes: Option<Vec<u32>>,
    pub parent_starts: Option<Vec<u32>>,
    pub segments: Vec<LaneSegment>,
    pub id_offsets: Vec<u32>,
    pub id_bytes: Vec<u8>,
    pub summary_offsets: Vec<u32>,
    pub summary_bytes: Vec<u8>,
    pub author_names: Vec<String>,
    pub author_emails: Vec<String>,
    pub override_parent_idx: Vec<u32>,
    pub override_parent_offsets: Vec<u32>,
    pub override_parent_bytes: Vec<u8>,
    pub supernodes: Vec<(u32, SupernodeMetadata)>,
    pub collapsed_runs: Vec<(u32, CollapsedLinearRun)>,
}

impl DecodedCommitGraph {
    /// Materializes full `VisualCommitRow` structs for exact field-for-field parity checks.
    pub fn materialize_rows(&self) -> Result<Vec<VisualCommitRow>, BinaryGraphError> {
        let n = self.row_count;
        if n == 0 {
            return Ok(Vec::new());
        }

        // Sweep lane segments back into per-row active_lanes / active_lane_colors.
        let mut start_head = vec![u32::MAX; n + 1];
        let mut start_next = vec![u32::MAX; self.segments.len()];
        let mut end_head = vec![u32::MAX; n + 1];
        let mut end_next = vec![u32::MAX; self.segments.len()];
        for (s, seg) in self.segments.iter().enumerate() {
            let sr = (seg.start_row as usize).min(n);
            start_next[s] = start_head[sr];
            start_head[sr] = s as u32;
            let er = (seg.end_row_excl as usize).min(n);
            end_next[s] = end_head[er];
            end_head[er] = s as u32;
        }
        let mut active: std::collections::BTreeMap<u32, u32> = std::collections::BTreeMap::new();

        let ids: Vec<String> = (0..n).map(|i| self.row_id(i)).collect::<Result<_, _>>()?;
        let parent_starts = self.parent_starts.as_deref().unwrap_or(&self.conn_starts);
        let mut supernode_by_row: FxHashMap<usize, SupernodeMetadata> =
            FxHashMap::with_capacity_and_hasher(self.supernodes.len(), Default::default());
        for (row_idx, meta) in &self.supernodes {
            supernode_by_row.insert(*row_idx as usize, meta.clone());
        }
        let mut collapsed_run_by_row: FxHashMap<usize, CollapsedLinearRun> =
            FxHashMap::with_capacity_and_hasher(self.collapsed_runs.len(), Default::default());
        for (row_idx, meta) in &self.collapsed_runs {
            collapsed_run_by_row.insert(*row_idx as usize, meta.clone());
        }

        let mut rows = Vec::with_capacity(n);
        for i in 0..n {
            let mut cur = end_head[i];
            while cur != u32::MAX {
                let s = cur as usize;
                active.remove(&self.segments[s].column);
                cur = end_next[s];
            }
            let mut cur = start_head[i];
            while cur != u32::MAX {
                let s = cur as usize;
                active.insert(self.segments[s].column, self.segments[s].color);
                cur = start_next[s];
            }

            let mut active_lanes = Vec::with_capacity(active.len());
            let mut active_lane_colors = Vec::with_capacity(active.len());
            for (&col, &color) in &active {
                active_lanes.push(col);
                active_lane_colors.push(color);
            }

            let c_start = self.conn_starts[i] as usize;
            let c_end = self.conn_starts[i + 1] as usize;
            let lane = self.row_lanes[i];
            let mut connections = Vec::with_capacity(c_end - c_start);
            for e in c_start..c_end {
                let off_flags = self.conn_offset_flags[e];
                let from_lane = self.conn_from_lanes.as_ref().map_or(lane, |froms| froms[e]);
                connections.push(LaneConnection {
                    from_lane,
                    to_lane: self.conn_to_lanes[e],
                    to_row_offset: off_flags & CONN_OFFSET_MASK,
                    is_merge: (off_flags & CONN_FLAG_IS_MERGE) != 0,
                    color_index: self.conn_colors[e],
                    is_dangling: (off_flags & CONN_FLAG_IS_DANGLING) != 0,
                });
            }

            let p_start = parent_starts[i] as usize;
            let p_end = parent_starts[i + 1] as usize;
            let mut parent_ids = Vec::with_capacity(p_end - p_start);
            for flat in p_start..p_end {
                if let Ok(ov) = self.override_parent_idx.binary_search(&(flat as u32)) {
                    let b0 = self.override_parent_offsets[ov] as usize;
                    let b1 = self.override_parent_offsets[ov + 1] as usize;
                    let s = std::str::from_utf8(&self.override_parent_bytes[b0..b1])
                        .map_err(|e| BinaryGraphError::new(format!("invalid utf-8 parent: {e}")))?;
                    parent_ids.push(s.to_string());
                } else {
                    let offset = (self.conn_offset_flags[flat] & CONN_OFFSET_MASK) as usize;
                    let target = i + offset;
                    if target < n {
                        parent_ids.push(ids[target].clone());
                    } else {
                        parent_ids.push(String::new());
                    }
                }
            }

            let s0 = self.summary_offsets[i] as usize;
            let s1 = self.summary_offsets[i + 1] as usize;
            let summary = std::str::from_utf8(&self.summary_bytes[s0..s1])
                .map_err(|e| BinaryGraphError::new(format!("invalid utf-8 summary: {e}")))?
                .to_string();

            let a_idx = self.author_idx[i] as usize;
            let flags = self.row_flags[i];
            rows.push(VisualCommitRow {
                id: ids[i].clone(),
                parent_ids,
                summary,
                author_name: self.author_names[a_idx].clone(),
                author_email: self.author_emails[a_idx].clone(),
                timestamp: self.timestamps[i],
                lane,
                color_index: self.row_colors[i],
                active_lanes,
                active_lane_colors,
                connections,
                is_merge: (flags & ROW_FLAG_IS_MERGE) != 0,
                is_root: (flags & ROW_FLAG_IS_ROOT) != 0,
                is_mainline: (flags & ROW_FLAG_IS_MAINLINE) != 0,
                collapsed_run: collapsed_run_by_row.remove(&i),
                supernode: supernode_by_row.remove(&i),
            });
        }

        Ok(rows)
    }

    fn row_id(&self, i: usize) -> Result<String, BinaryGraphError> {
        if self.raw_sha1_oids {
            let base = i * 20;
            Ok(encode_hex_oid(&self.id_bytes[base..base + 20]))
        } else {
            let b0 = self.id_offsets[i] as usize;
            let b1 = self.id_offsets[i + 1] as usize;
            std::str::from_utf8(&self.id_bytes[b0..b1])
                .map(str::to_string)
                .map_err(|e| BinaryGraphError::new(format!("invalid utf-8 id: {e}")))
        }
    }
}

#[inline]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

#[inline]
fn is_lowercase_sha1_hex(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == 40 && bytes.iter().all(|&b| hex_nibble(b).is_some())
}

#[inline]
fn write_hex_oid_raw(s: &str, out: &mut Vec<u8>) {
    let bytes = s.as_bytes();
    for &[high, low] in bytes.as_chunks::<2>().0 {
        let hi = hex_nibble(high).unwrap_or(0);
        let lo = hex_nibble(low).unwrap_or(0);
        out.push((hi << 4) | lo);
    }
}

fn encode_hex_oid(raw: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = vec![0u8; 40];
    for (idx, &b) in raw.iter().enumerate() {
        out[idx * 2] = HEX[(b >> 4) as usize];
        out[idx * 2 + 1] = HEX[(b & 0x0f) as usize];
    }
    // SAFETY: `HEX` contains only ASCII bytes.
    unsafe { String::from_utf8_unchecked(out) }
}

#[inline]
fn align_vec(buf: &mut Vec<u8>, align: usize) {
    let rem = buf.len() % align;
    if rem != 0 {
        buf.resize(buf.len() + (align - rem), 0);
    }
}

/// Sweeps per-row `active_lanes` / `active_lane_colors` into minimal contiguous
/// `(start_row, end_row_excl, column, color)` lifecycle segments sorted by
/// `(start_row, column)`.
pub(crate) fn extract_lane_segments(rows: &[VisualCommitRow], max_lane: u32) -> Vec<LaneSegment> {
    let n = rows.len();
    if n == 0 {
        return Vec::new();
    }
    // Fast dense table when max_lane is reasonable (almost always < 64).
    let dense_len = (max_lane as usize).saturating_add(1);
    let mut segments: Vec<LaneSegment> = Vec::new();
    if dense_len <= 4096 {
        // (start_row, color), or u32::MAX if closed.
        let mut open: Vec<(u32, u32)> = vec![(u32::MAX, 0); dense_len];
        let mut seen_epoch: Vec<u32> = vec![0; dense_len];
        let mut open_cols: Vec<u32> = Vec::with_capacity(16);

        for (i, row) in rows.iter().enumerate() {
            let epoch = (i as u32).wrapping_add(1);
            let row_u32 = i as u32;
            for (l, &col) in row.active_lanes.iter().enumerate() {
                let col_usize = col as usize;
                let color = row.active_lane_colors.get(l).copied().unwrap_or(col);
                seen_epoch[col_usize] = epoch;
                let (cur_start, cur_color) = open[col_usize];
                if cur_start == u32::MAX {
                    open[col_usize] = (row_u32, color);
                    open_cols.push(col);
                } else if cur_color != color {
                    segments.push(LaneSegment {
                        start_row: cur_start,
                        end_row_excl: row_u32,
                        column: col,
                        color: cur_color,
                    });
                    open[col_usize] = (row_u32, color);
                }
            }
            let mut idx = 0;
            while idx < open_cols.len() {
                let col = open_cols[idx];
                if seen_epoch[col as usize] != epoch {
                    let (cur_start, cur_color) = open[col as usize];
                    segments.push(LaneSegment {
                        start_row: cur_start,
                        end_row_excl: row_u32,
                        column: col,
                        color: cur_color,
                    });
                    open[col as usize] = (u32::MAX, 0);
                    open_cols.swap_remove(idx);
                } else {
                    idx += 1;
                }
            }
        }
        let n_u32 = n as u32;
        for col in open_cols {
            let (cur_start, cur_color) = open[col as usize];
            if cur_start != u32::MAX {
                segments.push(LaneSegment {
                    start_row: cur_start,
                    end_row_excl: n_u32,
                    column: col,
                    color: cur_color,
                });
            }
        }
    } else {
        let mut open: FxHashMap<u32, (u32, u32)> = FxHashMap::default();
        let mut seen: Vec<u32> = Vec::new();
        for (i, row) in rows.iter().enumerate() {
            let row_u32 = i as u32;
            seen.clear();
            for (l, &col) in row.active_lanes.iter().enumerate() {
                let color = row.active_lane_colors.get(l).copied().unwrap_or(col);
                seen.push(col);
                match open.get(&col).copied() {
                    None => {
                        open.insert(col, (row_u32, color));
                    }
                    Some((cur_start, cur_color)) if cur_color != color => {
                        segments.push(LaneSegment {
                            start_row: cur_start,
                            end_row_excl: row_u32,
                            column: col,
                            color: cur_color,
                        });
                        open.insert(col, (row_u32, color));
                    }
                    Some(_) => {}
                }
            }
            open.retain(|&col, &mut (cur_start, cur_color)| {
                if seen.contains(&col) {
                    true
                } else {
                    segments.push(LaneSegment {
                        start_row: cur_start,
                        end_row_excl: row_u32,
                        column: col,
                        color: cur_color,
                    });
                    false
                }
            });
        }
        let n_u32 = n as u32;
        for (col, (cur_start, cur_color)) in open {
            segments.push(LaneSegment {
                start_row: cur_start,
                end_row_excl: n_u32,
                column: col,
                color: cur_color,
            });
        }
    }

    segments.sort_unstable_by_key(|s| (s.start_row, s.column));
    segments
}

/// Common read-only row projection shared between dense [`VisualCommitRow`]
/// and compact [`SolvedCommitRow`] so `encode_graph_binary` and
/// `encode_solved_graph_binary` share one `GPBG` v1 encoder implementation.
trait GraphRowFields {
    fn id(&self) -> &str;
    fn parent_ids(&self) -> &[String];
    fn summary(&self) -> &str;
    fn author_name(&self) -> &str;
    fn author_email(&self) -> &str;
    fn timestamp(&self) -> i64;
    fn lane(&self) -> u32;
    fn color_index(&self) -> u32;
    fn connections(&self) -> &[LaneConnection];
    fn is_merge(&self) -> bool;
    fn is_root(&self) -> bool;
    fn is_mainline(&self) -> bool;
    fn collapsed_run(&self) -> Option<&CollapsedLinearRun>;
    fn supernode(&self) -> Option<&SupernodeMetadata>;
}

impl GraphRowFields for VisualCommitRow {
    #[inline]
    fn id(&self) -> &str {
        &self.id
    }
    #[inline]
    fn parent_ids(&self) -> &[String] {
        &self.parent_ids
    }
    #[inline]
    fn summary(&self) -> &str {
        &self.summary
    }
    #[inline]
    fn author_name(&self) -> &str {
        &self.author_name
    }
    #[inline]
    fn author_email(&self) -> &str {
        &self.author_email
    }
    #[inline]
    fn timestamp(&self) -> i64 {
        self.timestamp
    }
    #[inline]
    fn lane(&self) -> u32 {
        self.lane
    }
    #[inline]
    fn color_index(&self) -> u32 {
        self.color_index
    }
    #[inline]
    fn connections(&self) -> &[LaneConnection] {
        &self.connections
    }
    #[inline]
    fn is_merge(&self) -> bool {
        self.is_merge
    }
    #[inline]
    fn is_root(&self) -> bool {
        self.is_root
    }
    #[inline]
    fn is_mainline(&self) -> bool {
        self.is_mainline
    }
    #[inline]
    fn collapsed_run(&self) -> Option<&CollapsedLinearRun> {
        self.collapsed_run.as_ref()
    }
    #[inline]
    fn supernode(&self) -> Option<&SupernodeMetadata> {
        self.supernode.as_ref()
    }
}

impl GraphRowFields for SolvedCommitRow {
    #[inline]
    fn id(&self) -> &str {
        &self.id
    }
    #[inline]
    fn parent_ids(&self) -> &[String] {
        &self.parent_ids
    }
    #[inline]
    fn summary(&self) -> &str {
        &self.summary
    }
    #[inline]
    fn author_name(&self) -> &str {
        &self.author_name
    }
    #[inline]
    fn author_email(&self) -> &str {
        &self.author_email
    }
    #[inline]
    fn timestamp(&self) -> i64 {
        self.timestamp
    }
    #[inline]
    fn lane(&self) -> u32 {
        self.lane
    }
    #[inline]
    fn color_index(&self) -> u32 {
        self.color_index
    }
    #[inline]
    fn connections(&self) -> &[LaneConnection] {
        &self.connections
    }
    #[inline]
    fn is_merge(&self) -> bool {
        self.is_merge
    }
    #[inline]
    fn is_root(&self) -> bool {
        self.is_root
    }
    #[inline]
    fn is_mainline(&self) -> bool {
        self.is_mainline
    }
    #[inline]
    fn collapsed_run(&self) -> Option<&CollapsedLinearRun> {
        self.collapsed_run.as_ref()
    }
    #[inline]
    fn supernode(&self) -> Option<&SupernodeMetadata> {
        self.supernode.as_ref()
    }
}

/// Encodes solved rows + metadata into the compact `GPBG` v1 binary format.
pub fn encode_graph_binary(rows: &[VisualCommitRow], meta: &GraphPayloadMeta) -> Vec<u8> {
    let mut active_max_lane = 0u32;
    for row in rows {
        for &l in &row.active_lanes {
            active_max_lane = active_max_lane.max(l);
        }
    }
    let segments = extract_lane_segments(rows, active_max_lane);
    encode_graph_binary_inner(rows, &segments, meta)
}

/// Encodes a compact [`SolvedGraph`] directly into `GPBG` v1 without calling
/// `extract_lane_segments`, producing byte-for-byte identical output to
/// [`encode_graph_binary`] on materialized rows.
pub fn encode_solved_graph_binary(graph: &SolvedGraph, meta: &GraphPayloadMeta) -> Vec<u8> {
    encode_graph_binary_inner(&graph.rows, &graph.segments, meta)
}

fn encode_graph_binary_inner<R: GraphRowFields>(
    rows: &[R],
    segments: &[LaneSegment],
    meta: &GraphPayloadMeta,
) -> Vec<u8> {
    encode_graph_binary_inner_with_threshold(rows, segments, meta, SUMMARY_COMPRESS_THRESHOLD_BYTES)
}

fn encode_graph_binary_inner_with_threshold<R: GraphRowFields>(
    rows: &[R],
    segments: &[LaneSegment],
    meta: &GraphPayloadMeta,
    summary_compress_threshold: usize,
) -> Vec<u8> {
    let n = rows.len();

    let mut conn_count = 0usize;
    let mut parent_count = 0usize;
    let mut max_lane = 0u32;
    let mut max_color = 0u32;
    let mut max_occupied_lane = 0u32;
    let mut raw_sha1_oids = n > 0;
    let mut separate_from_lane = false;
    let mut separate_parent_starts = false;
    let mut summary_bytes_len = 0usize;

    for seg in segments {
        max_lane = max_lane.max(seg.column);
        max_occupied_lane = max_occupied_lane.max(seg.column);
        max_color = max_color.max(seg.color);
    }

    for row in rows {
        if raw_sha1_oids && !is_lowercase_sha1_hex(row.id()) {
            raw_sha1_oids = false;
        }
        max_lane = max_lane.max(row.lane());
        max_color = max_color.max(row.color_index());
        max_occupied_lane = max_occupied_lane.max(row.lane());
        let parent_ids = row.parent_ids();
        let connections = row.connections();
        if parent_ids.len() != connections.len() {
            separate_parent_starts = true;
        }
        conn_count += connections.len();
        parent_count += parent_ids.len();
        summary_bytes_len += row.summary().len();
        for conn in connections {
            if conn.from_lane != row.lane() {
                separate_from_lane = true;
            }
            max_lane = max_lane.max(conn.from_lane).max(conn.to_lane);
            max_color = max_color.max(conn.color_index);
            max_occupied_lane = max_occupied_lane.max(conn.from_lane);
            if !conn.is_dangling {
                max_occupied_lane = max_occupied_lane.max(conn.to_lane);
            }
        }
    }

    let wide_lanes = max_lane > u16::MAX as u32 || max_color > u8::MAX as u32;

    // Intern unique (author_name, author_email) pairs.
    let mut author_map: FxHashMap<(&str, &str), u32> = FxHashMap::default();
    let mut authors: Vec<(&str, &str)> = Vec::new();
    let mut row_author_idx: Vec<u32> = Vec::with_capacity(n);
    let mut author_bytes_len = 0usize;
    for row in rows {
        let key = (row.author_name(), row.author_email());
        let idx = if let Some(&existing) = author_map.get(&key) {
            existing
        } else {
            let next = authors.len() as u32;
            author_map.insert(key, next);
            authors.push(key);
            author_bytes_len += key.0.len() + key.1.len();
            next
        };
        row_author_idx.push(idx);
    }
    let wide_authors = authors.len() > u16::MAX as usize;

    // Collect override parent IDs (only dangling edges or edges whose parent_id
    // differs from rows[i + offset].id, or all parents if separate_parent_starts).
    let mut override_parent_idx: Vec<u32> = Vec::new();
    let mut override_parent_strs: Vec<&str> = Vec::new();
    let mut override_parent_bytes_len = 0usize;
    let mut flat_parent_idx = 0u32;
    for (i, row) in rows.iter().enumerate() {
        let connections = row.connections();
        for (k, parent_id) in row.parent_ids().iter().enumerate() {
            let needs_override = if separate_parent_starts {
                true
            } else {
                let conn = &connections[k];
                if conn.is_dangling {
                    true
                } else {
                    let target = i.saturating_add(conn.to_row_offset as usize);
                    target >= n || rows[target].id() != parent_id.as_str()
                }
            };
            if needs_override {
                override_parent_idx.push(flat_parent_idx);
                override_parent_strs.push(parent_id.as_str());
                override_parent_bytes_len += parent_id.len();
            }
            flat_parent_idx += 1;
        }
    }

    let id_bytes_len = if raw_sha1_oids {
        n * 20
    } else {
        rows.iter().map(|r| r.id().len()).sum()
    };

    let supernodes: Vec<(u32, &SupernodeMetadata)> = rows
        .iter()
        .enumerate()
        .filter_map(|(i, r)| r.supernode().map(|meta| (i as u32, meta)))
        .collect();
    let collapsed_runs: Vec<(u32, &CollapsedLinearRun)> = rows
        .iter()
        .enumerate()
        .filter_map(|(i, r)| r.collapsed_run().map(|meta| (i as u32, meta)))
        .collect();
    let meta_tail = MetaTail {
        head_id: meta.head_id.as_deref(),
        refs: &meta.refs,
        warnings: &meta.warnings,
        notices: &meta.notices,
        mainline_id: meta.mainline_id.as_deref(),
        mainline_name: meta.mainline_name.as_deref(),
        graph_token: meta.graph_token.as_deref(),
        handle: meta.handle.as_deref(),
        total_rows: meta.total_rows,
        max_lane: meta.max_lane,
        start_row: meta.start_row,
        boundary_active_lanes: &meta.boundary_active_lanes,
        boundary_active_lane_colors: &meta.boundary_active_lane_colors,
        crossing_edges: &meta.crossing_edges,
        supernodes,
        collapsed_runs,
        provisional: meta.provisional,
        commit_graph_state: meta.commit_graph_state,
    };
    let meta_json = serde_json::to_vec(&meta_tail).expect("serialize graph metadata tail");

    let mut flags = 0u32;
    if meta.has_more {
        flags |= FLAG_HAS_MORE;
    }
    if meta.unchanged {
        flags |= FLAG_UNCHANGED;
    }
    if meta.window_unchanged {
        flags |= FLAG_WINDOW_UNCHANGED;
    }
    if raw_sha1_oids {
        flags |= FLAG_RAW_SHA1_OIDS;
    }
    if wide_lanes {
        flags |= FLAG_WIDE_LANES;
    }
    if separate_from_lane {
        flags |= FLAG_SEPARATE_FROM_LANE;
    }
    if separate_parent_starts {
        flags |= FLAG_SEPARATE_PARENT_STARTS;
    }
    if wide_authors {
        flags |= FLAG_WIDE_AUTHORS;
    }

    let compressed_summary_bytes = if summary_bytes_len >= summary_compress_threshold {
        let mut encoder = DeflateEncoder::new(
            Vec::with_capacity(summary_bytes_len / 2),
            Compression::fast(),
        );
        for row in rows {
            encoder
                .write_all(row.summary().as_bytes())
                .expect("compress graph summary bytes");
        }
        let compressed = encoder.finish().expect("finish graph summary compression");
        if compressed.len() < summary_bytes_len {
            Some(compressed)
        } else {
            None
        }
    } else {
        None
    };
    let compressed_summary_bytes_len = compressed_summary_bytes.as_ref().map_or(0, Vec::len);
    if compressed_summary_bytes.is_some() {
        flags |= FLAG_COMPRESSED_SUMMARIES;
    }
    let wire_summary_bytes_len = compressed_summary_bytes
        .as_ref()
        .map_or(summary_bytes_len, Vec::len);

    // Estimate total capacity to avoid repeated reallocations.
    let est_cap = BINARY_GRAPH_HEADER_BYTES
        + n * 24
        + conn_count * 8
        + segments.len() * 16
        + id_bytes_len
        + wire_summary_bytes_len
        + author_bytes_len
        + override_parent_bytes_len
        + meta_json.len()
        + 256;
    let mut out = Vec::with_capacity(est_cap);

    // Header (16 * u32 = 64 bytes)
    let header_words: [u32; 16] = [
        BINARY_GRAPH_MAGIC,
        BINARY_GRAPH_VERSION,
        flags,
        n as u32,
        conn_count as u32,
        parent_count as u32,
        segments.len() as u32,
        authors.len() as u32,
        override_parent_idx.len() as u32,
        max_occupied_lane,
        id_bytes_len as u32,
        summary_bytes_len as u32,
        author_bytes_len as u32,
        override_parent_bytes_len as u32,
        meta_json.len() as u32,
        compressed_summary_bytes_len as u32,
    ];
    for w in header_words {
        out.extend_from_slice(&w.to_le_bytes());
    }

    // 1. Timestamps (8-byte aligned; offset 64 is already aligned)
    align_vec(&mut out, 8);
    for row in rows {
        out.extend_from_slice(&row.timestamp().to_le_bytes());
    }

    // 2. Row lane / color / flags
    align_vec(&mut out, 4);
    if !wide_lanes {
        for row in rows {
            let mut rflags = 0u32;
            if row.is_merge() {
                rflags |= u32::from(ROW_FLAG_IS_MERGE);
            }
            if row.is_root() {
                rflags |= u32::from(ROW_FLAG_IS_ROOT);
            }
            if row.is_mainline() {
                rflags |= u32::from(ROW_FLAG_IS_MAINLINE);
            }
            let packed =
                (row.lane() & 0xFFFF) | ((row.color_index() & 0xFF) << 16) | (rflags << 24);
            out.extend_from_slice(&packed.to_le_bytes());
        }
    } else {
        for row in rows {
            out.extend_from_slice(&row.lane().to_le_bytes());
        }
        for row in rows {
            out.extend_from_slice(&row.color_index().to_le_bytes());
        }
        align_vec(&mut out, 4);
        for row in rows {
            let mut rflags = 0u8;
            if row.is_merge() {
                rflags |= ROW_FLAG_IS_MERGE;
            }
            if row.is_root() {
                rflags |= ROW_FLAG_IS_ROOT;
            }
            if row.is_mainline() {
                rflags |= ROW_FLAG_IS_MAINLINE;
            }
            out.push(rflags);
        }
    }

    // 3. Author indices
    align_vec(&mut out, 4);
    if wide_authors {
        for &a in &row_author_idx {
            out.extend_from_slice(&a.to_le_bytes());
        }
    } else {
        for &a in &row_author_idx {
            out.extend_from_slice(&(a as u16).to_le_bytes());
        }
    }

    // 4. Connection starts
    align_vec(&mut out, 4);
    if n > 0 {
        let mut cursor = 0u32;
        out.extend_from_slice(&cursor.to_le_bytes());
        for row in rows {
            cursor += row.connections().len() as u32;
            out.extend_from_slice(&cursor.to_le_bytes());
        }
    }

    // 5. Connections
    align_vec(&mut out, 4);
    for row in rows {
        for conn in row.connections() {
            let mut v = conn.to_row_offset & CONN_OFFSET_MASK;
            if conn.is_merge {
                v |= CONN_FLAG_IS_MERGE;
            }
            if conn.is_dangling {
                v |= CONN_FLAG_IS_DANGLING;
            }
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    if !wide_lanes {
        for row in rows {
            for conn in row.connections() {
                let v = (conn.to_lane & 0xFFFF) | ((conn.color_index & 0xFF) << 16);
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
    } else {
        for row in rows {
            for conn in row.connections() {
                out.extend_from_slice(&conn.to_lane.to_le_bytes());
            }
        }
        for row in rows {
            for conn in row.connections() {
                out.extend_from_slice(&conn.color_index.to_le_bytes());
            }
        }
    }
    if separate_from_lane {
        for row in rows {
            for conn in row.connections() {
                out.extend_from_slice(&conn.from_lane.to_le_bytes());
            }
        }
    }

    // 6. Optional parent starts
    if separate_parent_starts && n > 0 {
        align_vec(&mut out, 4);
        let mut cursor = 0u32;
        out.extend_from_slice(&cursor.to_le_bytes());
        for row in rows {
            cursor += row.parent_ids().len() as u32;
            out.extend_from_slice(&cursor.to_le_bytes());
        }
    }

    // 7. Lane-lifecycle segments
    align_vec(&mut out, 4);
    for seg in segments {
        out.extend_from_slice(&seg.start_row.to_le_bytes());
    }
    for seg in segments {
        out.extend_from_slice(&seg.end_row_excl.to_le_bytes());
    }
    for seg in segments {
        out.extend_from_slice(&seg.column.to_le_bytes());
    }
    for seg in segments {
        out.extend_from_slice(&seg.color.to_le_bytes());
    }

    // 8. Commit IDs
    align_vec(&mut out, 4);
    if raw_sha1_oids {
        for row in rows {
            write_hex_oid_raw(row.id(), &mut out);
        }
    } else if n > 0 {
        let mut cursor = 0u32;
        out.extend_from_slice(&cursor.to_le_bytes());
        for row in rows {
            cursor += row.id().len() as u32;
            out.extend_from_slice(&cursor.to_le_bytes());
        }
        for row in rows {
            out.extend_from_slice(row.id().as_bytes());
        }
    }

    // 9. Summaries
    align_vec(&mut out, 4);
    if n > 0 {
        let mut cursor = 0u32;
        out.extend_from_slice(&cursor.to_le_bytes());
        for row in rows {
            cursor += row.summary().len() as u32;
            out.extend_from_slice(&cursor.to_le_bytes());
        }
        if let Some(compressed) = &compressed_summary_bytes {
            out.extend_from_slice(compressed);
        } else {
            for row in rows {
                out.extend_from_slice(row.summary().as_bytes());
            }
        }
    }

    // 10. Interned authors
    align_vec(&mut out, 4);
    if !authors.is_empty() {
        let mut cursor = 0u32;
        out.extend_from_slice(&cursor.to_le_bytes());
        for &(name, email) in &authors {
            cursor += name.len() as u32;
            out.extend_from_slice(&cursor.to_le_bytes());
            cursor += email.len() as u32;
            out.extend_from_slice(&cursor.to_le_bytes());
        }
        for &(name, email) in &authors {
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(email.as_bytes());
        }
    }

    // 11. Override parent IDs
    align_vec(&mut out, 4);
    for &idx in &override_parent_idx {
        out.extend_from_slice(&idx.to_le_bytes());
    }
    if !override_parent_strs.is_empty() {
        let mut cursor = 0u32;
        out.extend_from_slice(&cursor.to_le_bytes());
        for &s in &override_parent_strs {
            cursor += s.len() as u32;
            out.extend_from_slice(&cursor.to_le_bytes());
        }
        for &s in &override_parent_strs {
            out.extend_from_slice(s.as_bytes());
        }
    }

    // 12. Metadata JSON tail
    align_vec(&mut out, 4);
    out.extend_from_slice(&meta_json);

    out
}

/// Encodes a viewport [`CommitGraphSlice`] into the compact `GPBG` v1 binary format,
/// carrying `start_row`, boundary active lanes, and crossing edges in the optional
/// JSON metadata tail while encoding rows and lane-lifecycle segments in columnar blocks.
pub fn encode_commit_graph_slice(slice: &CommitGraphSlice) -> Vec<u8> {
    let meta = GraphPayloadMeta {
        handle: Some(slice.handle.clone()),
        start_row: Some(slice.start_row),
        total_rows: Some(slice.total_rows),
        max_lane: Some(slice.max_lane),
        boundary_active_lanes: slice.boundary_active_lanes.clone(),
        boundary_active_lane_colors: slice.boundary_active_lane_colors.clone(),
        crossing_edges: slice.crossing_edges.clone(),
        ..Default::default()
    };
    encode_graph_binary(&slice.rows, &meta)
}

/// Decodes a `GPBG` v1 binary viewport slice frame back into a [`CommitGraphSlice`].
pub fn decode_commit_graph_slice(bytes: &[u8]) -> Result<CommitGraphSlice, BinaryGraphError> {
    let decoded = decode_graph_binary(bytes)?;
    let rows = decoded.materialize_rows()?;
    Ok(CommitGraphSlice {
        handle: decoded.meta.handle.unwrap_or_default(),
        start_row: decoded.meta.start_row.unwrap_or(0),
        total_rows: decoded.meta.total_rows.unwrap_or(rows.len()),
        max_lane: decoded.meta.max_lane.unwrap_or(decoded.max_occupied_lane),
        rows,
        boundary_active_lanes: decoded.meta.boundary_active_lanes,
        boundary_active_lane_colors: decoded.meta.boundary_active_lane_colors,
        crossing_edges: decoded.meta.crossing_edges,
    })
}

struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn align(&mut self, align: usize) -> Result<(), BinaryGraphError> {
        let rem = self.pos % align;
        if rem != 0 {
            let next = self
                .pos
                .checked_add(align - rem)
                .ok_or_else(|| BinaryGraphError::new("alignment overflow"))?;
            if next > self.bytes.len() {
                return Err(BinaryGraphError::new(format!(
                    "truncated while aligning to {align} bytes at offset {}",
                    self.pos
                )));
            }
            self.pos = next;
        }
        Ok(())
    }

    fn read_slice(&mut self, len: usize, label: &str) -> Result<&'a [u8], BinaryGraphError> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| BinaryGraphError::new(format!("length overflow for {label}")))?;
        if end > self.bytes.len() {
            return Err(BinaryGraphError::new(format!(
                "truncated while reading {label} at offset {} (need {len}, have {})",
                self.pos,
                self.bytes.len().saturating_sub(self.pos)
            )));
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u32_vec(&mut self, count: usize, label: &str) -> Result<Vec<u32>, BinaryGraphError> {
        self.align(4)?;
        let byte_len = count
            .checked_mul(4)
            .ok_or_else(|| BinaryGraphError::new(format!("u32 count overflow for {label}")))?;
        let slice = self.read_slice(byte_len, label)?;
        let mut out = Vec::with_capacity(count);
        for chunk in slice.as_chunks::<4>().0 {
            out.push(u32::from_le_bytes(*chunk));
        }
        Ok(out)
    }

    fn read_u16_as_u32_vec(
        &mut self,
        count: usize,
        label: &str,
    ) -> Result<Vec<u32>, BinaryGraphError> {
        self.align(4)?;
        let byte_len = count
            .checked_mul(2)
            .ok_or_else(|| BinaryGraphError::new(format!("u16 count overflow for {label}")))?;
        let slice = self.read_slice(byte_len, label)?;
        let mut out = Vec::with_capacity(count);
        for chunk in slice.as_chunks::<2>().0 {
            out.push(u32::from(u16::from_le_bytes(*chunk)));
        }
        Ok(out)
    }

    fn read_i64_vec(&mut self, count: usize, label: &str) -> Result<Vec<i64>, BinaryGraphError> {
        self.align(8)?;
        let byte_len = count
            .checked_mul(8)
            .ok_or_else(|| BinaryGraphError::new(format!("i64 count overflow for {label}")))?;
        let slice = self.read_slice(byte_len, label)?;
        let mut out = Vec::with_capacity(count);
        for chunk in slice.as_chunks::<8>().0 {
            out.push(i64::from_le_bytes(*chunk));
        }
        Ok(out)
    }
}

fn validate_monotonic_offsets(
    offsets: &[u32],
    expected_count: usize,
    max_val: usize,
    label: &str,
) -> Result<(), BinaryGraphError> {
    if expected_count == 0 {
        return Ok(());
    }
    if offsets.len() != expected_count + 1 {
        return Err(BinaryGraphError::new(format!(
            "{label} offsets length mismatch"
        )));
    }
    if offsets[0] != 0 {
        return Err(BinaryGraphError::new(format!(
            "{label} offsets must start at 0"
        )));
    }
    let mut prev = 0usize;
    for (idx, &cur_u32) in offsets.iter().enumerate().skip(1) {
        let cur = cur_u32 as usize;
        if cur < prev || cur > max_val {
            return Err(BinaryGraphError::new(format!(
                "{label} offset out of bounds at {idx}: {cur} (max {max_val})"
            )));
        }
        prev = cur;
    }
    Ok(())
}

/// Decodes and validates a `GPBG` v1 binary frame with strict bounds checks.
pub fn decode_graph_binary(bytes: &[u8]) -> Result<DecodedCommitGraph, BinaryGraphError> {
    if bytes.len() < BINARY_GRAPH_HEADER_BYTES {
        return Err(BinaryGraphError::new(format!(
            "binary graph too short for header ({} < {BINARY_GRAPH_HEADER_BYTES})",
            bytes.len()
        )));
    }

    let mut cur = Cursor::new(bytes);
    let header = cur.read_u32_vec(16, "header")?;
    if header[0] != BINARY_GRAPH_MAGIC {
        return Err(BinaryGraphError::new(format!(
            "invalid GPBG magic: 0x{:08x}",
            header[0]
        )));
    }
    if header[1] != BINARY_GRAPH_VERSION {
        return Err(BinaryGraphError::new(format!(
            "unsupported GPBG version: {}",
            header[1]
        )));
    }

    let flags = header[2];
    let row_count = header[3] as usize;
    let conn_count = header[4] as usize;
    let parent_count = header[5] as usize;
    let segment_count = header[6] as usize;
    let author_count = header[7] as usize;
    let override_parent_count = header[8] as usize;
    let max_occupied_lane = header[9];
    let id_bytes_len = header[10] as usize;
    let summary_bytes_len = header[11] as usize;
    let author_bytes_len = header[12] as usize;
    let override_parent_bytes_len = header[13] as usize;
    let meta_json_len = header[14] as usize;
    let compressed_summary_bytes_len = header[15] as usize;

    let has_more = (flags & FLAG_HAS_MORE) != 0;
    let unchanged = (flags & FLAG_UNCHANGED) != 0;
    let window_unchanged = (flags & FLAG_WINDOW_UNCHANGED) != 0;
    let raw_sha1_oids = (flags & FLAG_RAW_SHA1_OIDS) != 0;
    let wide_lanes = (flags & FLAG_WIDE_LANES) != 0;
    let separate_from_lane = (flags & FLAG_SEPARATE_FROM_LANE) != 0;
    let separate_parent_starts = (flags & FLAG_SEPARATE_PARENT_STARTS) != 0;
    let wide_authors = (flags & FLAG_WIDE_AUTHORS) != 0;
    let compressed_summaries = (flags & FLAG_COMPRESSED_SUMMARIES) != 0;

    if raw_sha1_oids && id_bytes_len != row_count.saturating_mul(20) {
        return Err(BinaryGraphError::new("raw_sha1_oids byte length mismatch"));
    }
    if !compressed_summaries && compressed_summary_bytes_len != 0 {
        return Err(BinaryGraphError::new(
            "compressed_summary_bytes_len must be 0 without FLAG_COMPRESSED_SUMMARIES",
        ));
    }
    if compressed_summaries && summary_bytes_len > 0 && compressed_summary_bytes_len == 0 {
        return Err(BinaryGraphError::new(
            "compressed_summary_bytes_len must be non-zero when FLAG_COMPRESSED_SUMMARIES is set for non-empty summaries",
        ));
    }
    if compressed_summaries && row_count == 0 && compressed_summary_bytes_len != 0 {
        return Err(BinaryGraphError::new(
            "compressed_summary_bytes_len must be 0 for empty graph",
        ));
    }

    let timestamps = cur.read_i64_vec(row_count, "timestamps")?;

    let (row_lanes, row_colors, row_flags) = if !wide_lanes {
        let packed = cur.read_u32_vec(row_count, "row_packed")?;
        let mut lanes = Vec::with_capacity(row_count);
        let mut colors = Vec::with_capacity(row_count);
        let mut rflags = Vec::with_capacity(row_count);
        for v in packed {
            lanes.push(v & 0xFFFF);
            colors.push((v >> 16) & 0xFF);
            rflags.push((v >> 24) as u8);
        }
        (lanes, colors, rflags)
    } else {
        let lanes = cur.read_u32_vec(row_count, "row_lane")?;
        let colors = cur.read_u32_vec(row_count, "row_color")?;
        cur.align(4)?;
        let rflags = cur.read_slice(row_count, "row_flags")?.to_vec();
        (lanes, colors, rflags)
    };

    let author_idx = if wide_authors {
        cur.read_u32_vec(row_count, "author_idx_u32")?
    } else {
        cur.read_u16_as_u32_vec(row_count, "author_idx_u16")?
    };

    let conn_starts = if row_count > 0 {
        let v = cur.read_u32_vec(row_count + 1, "conn_starts")?;
        validate_monotonic_offsets(&v, row_count, conn_count, "conn_starts")?;
        v
    } else {
        Vec::new()
    };

    let conn_offset_flags = cur.read_u32_vec(conn_count, "conn_offset_flags")?;
    let (conn_to_lanes, conn_colors) = if !wide_lanes {
        let packed = cur.read_u32_vec(conn_count, "conn_lane_color")?;
        let mut to_lanes = Vec::with_capacity(conn_count);
        let mut colors = Vec::with_capacity(conn_count);
        for v in packed {
            to_lanes.push(v & 0xFFFF);
            colors.push((v >> 16) & 0xFF);
        }
        (to_lanes, colors)
    } else {
        let to_lanes = cur.read_u32_vec(conn_count, "conn_to_lane")?;
        let colors = cur.read_u32_vec(conn_count, "conn_color")?;
        (to_lanes, colors)
    };

    let conn_from_lanes = if separate_from_lane {
        Some(cur.read_u32_vec(conn_count, "conn_from_lane")?)
    } else {
        None
    };

    let parent_starts = if separate_parent_starts {
        if row_count > 0 {
            let v = cur.read_u32_vec(row_count + 1, "parent_starts")?;
            validate_monotonic_offsets(&v, row_count, parent_count, "parent_starts")?;
            Some(v)
        } else {
            Some(Vec::new())
        }
    } else {
        if parent_count != conn_count {
            return Err(BinaryGraphError::new(
                "parent_count != conn_count without separate_parent_starts",
            ));
        }
        None
    };

    let seg_start = cur.read_u32_vec(segment_count, "seg_start_row")?;
    let seg_end = cur.read_u32_vec(segment_count, "seg_end_row_excl")?;
    let seg_col = cur.read_u32_vec(segment_count, "seg_column")?;
    let seg_color = cur.read_u32_vec(segment_count, "seg_color")?;
    let mut segments = Vec::with_capacity(segment_count);
    for s in 0..segment_count {
        if s > 0 && seg_start[s] < seg_start[s - 1] {
            return Err(BinaryGraphError::new("segments not sorted by start_row"));
        }
        if seg_end[s] as usize > row_count {
            return Err(BinaryGraphError::new("segment end_row_excl out of bounds"));
        }
        segments.push(LaneSegment {
            start_row: seg_start[s],
            end_row_excl: seg_end[s],
            column: seg_col[s],
            color: seg_color[s],
        });
    }

    let (id_offsets, id_bytes) = if raw_sha1_oids {
        cur.align(4)?;
        (
            Vec::new(),
            cur.read_slice(id_bytes_len, "raw_sha1_oids")?.to_vec(),
        )
    } else if row_count > 0 {
        let offsets = cur.read_u32_vec(row_count + 1, "id_offsets")?;
        validate_monotonic_offsets(&offsets, row_count, id_bytes_len, "id_offsets")?;
        let raw = cur.read_slice(id_bytes_len, "id_bytes")?.to_vec();
        (offsets, raw)
    } else {
        (Vec::new(), Vec::new())
    };

    let (summary_offsets, summary_bytes) = if row_count > 0 {
        let offsets = cur.read_u32_vec(row_count + 1, "summary_offsets")?;
        validate_monotonic_offsets(&offsets, row_count, summary_bytes_len, "summary_offsets")?;
        let raw = if compressed_summaries {
            let compressed =
                cur.read_slice(compressed_summary_bytes_len, "compressed_summary_bytes")?;
            let mut decoder = DeflateDecoder::new(compressed);
            // Cap initial allocation against forged headers, and bound reads to
            // summary_bytes_len + 1 to stop zip-bomb memory exhaustion.
            let initial_cap = compressed_summary_bytes_len
                .saturating_mul(4)
                .min(summary_bytes_len);
            let mut inflated = Vec::with_capacity(initial_cap);
            let max_read = (summary_bytes_len as u64).saturating_add(1);
            decoder
                .by_ref()
                .take(max_read)
                .read_to_end(&mut inflated)
                .map_err(|e| {
                    BinaryGraphError::new(format!("failed to inflate summary_bytes: {e}"))
                })?;
            if inflated.len() != summary_bytes_len {
                return Err(BinaryGraphError::new(format!(
                    "inflated summary_bytes length mismatch: got {}, expected {summary_bytes_len}",
                    inflated.len()
                )));
            }
            inflated
        } else {
            cur.read_slice(summary_bytes_len, "summary_bytes")?.to_vec()
        };
        (offsets, raw)
    } else {
        (Vec::new(), Vec::new())
    };

    let (author_names, author_emails) = if author_count > 0 {
        let offsets = cur.read_u32_vec(author_count * 2 + 1, "author_str_offsets")?;
        validate_monotonic_offsets(
            &offsets,
            author_count * 2,
            author_bytes_len,
            "author_str_offsets",
        )?;
        let raw = cur.read_slice(author_bytes_len, "author_bytes")?;
        let mut names = Vec::with_capacity(author_count);
        let mut emails = Vec::with_capacity(author_count);
        for a in 0..author_count {
            let n0 = offsets[a * 2] as usize;
            let n1 = offsets[a * 2 + 1] as usize;
            let e1 = offsets[a * 2 + 2] as usize;
            names.push(
                std::str::from_utf8(&raw[n0..n1])
                    .map_err(|e| BinaryGraphError::new(format!("invalid author name utf-8: {e}")))?
                    .to_string(),
            );
            emails.push(
                std::str::from_utf8(&raw[n1..e1])
                    .map_err(|e| BinaryGraphError::new(format!("invalid author email utf-8: {e}")))?
                    .to_string(),
            );
        }
        (names, emails)
    } else {
        (Vec::new(), Vec::new())
    };

    for (i, &a) in author_idx.iter().enumerate() {
        if a as usize >= author_count {
            return Err(BinaryGraphError::new(format!(
                "author index out of bounds at row {i}: {a}"
            )));
        }
    }

    let override_parent_idx = cur.read_u32_vec(override_parent_count, "override_parent_idx")?;
    let (override_parent_offsets, override_parent_bytes) = if override_parent_count > 0 {
        let offsets = cur.read_u32_vec(override_parent_count + 1, "override_parent_offsets")?;
        validate_monotonic_offsets(
            &offsets,
            override_parent_count,
            override_parent_bytes_len,
            "override_parent_offsets",
        )?;
        let raw = cur
            .read_slice(override_parent_bytes_len, "override_parent_bytes")?
            .to_vec();
        (offsets, raw)
    } else {
        (Vec::new(), Vec::new())
    };

    cur.align(4)?;
    let meta_bytes = cur.read_slice(meta_json_len, "meta_json")?;
    let tail: OwnedMetaTail = if meta_json_len > 0 {
        serde_json::from_slice(meta_bytes)
            .map_err(|e| BinaryGraphError::new(format!("invalid meta json: {e}")))?
    } else {
        OwnedMetaTail::default()
    };

    for &(row_idx, _) in &tail.supernodes {
        if row_idx as usize >= row_count {
            return Err(BinaryGraphError::new(format!(
                "supernode row index out of bounds: {row_idx} >= {row_count}"
            )));
        }
    }
    for &(row_idx, _) in &tail.collapsed_runs {
        if row_idx as usize >= row_count {
            return Err(BinaryGraphError::new(format!(
                "collapsed_run row index out of bounds: {row_idx} >= {row_count}"
            )));
        }
    }

    Ok(DecodedCommitGraph {
        meta: GraphPayloadMeta {
            head_id: tail.head_id,
            refs: tail.refs,
            has_more,
            warnings: tail.warnings,
            notices: tail.notices,
            mainline_id: tail.mainline_id,
            mainline_name: tail.mainline_name,
            graph_token: tail.graph_token,
            unchanged,
            window_unchanged,
            handle: tail.handle,
            total_rows: tail.total_rows,
            max_lane: tail.max_lane,
            start_row: tail.start_row,
            boundary_active_lanes: tail.boundary_active_lanes,
            boundary_active_lane_colors: tail.boundary_active_lane_colors,
            crossing_edges: tail.crossing_edges,
            provisional: tail.provisional,
            commit_graph_state: tail.commit_graph_state,
        },
        row_count,
        conn_count,
        parent_count,
        max_occupied_lane,
        raw_sha1_oids,
        wide_lanes,
        separate_from_lane,
        separate_parent_starts,
        timestamps,
        row_lanes,
        row_colors,
        row_flags,
        author_idx,
        conn_starts,
        conn_offset_flags,
        conn_to_lanes,
        conn_colors,
        conn_from_lanes,
        parent_starts,
        segments,
        id_offsets,
        id_bytes,
        summary_offsets,
        summary_bytes,
        author_names,
        author_emails,
        override_parent_idx,
        override_parent_offsets,
        override_parent_bytes,
        supernodes: tail.supernodes,
        collapsed_runs: tail.collapsed_runs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::{LaneSolver, MainlineHint, RawCommitNode, RefKind};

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

    #[test]
    fn round_trips_multi_branch_merges_dangling_stubs_and_pinned_mainline() {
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
        let meta = GraphPayloadMeta {
            head_id: Some(sha(10)),
            refs: vec![RefDecoration {
                name: "main".to_string(),
                kind: RefKind::Local,
                commit_id: sha(10),
                is_head: true,
                remote: None,
            }],
            has_more: true,
            warnings: vec!["probe degraded".to_string()],
            notices: vec!["3 hidden commits".to_string()],
            mainline_id: Some(sha(10)),
            mainline_name: Some("main".to_string()),
            graph_token: Some("tok-123".to_string()),
            unchanged: false,
            window_unchanged: false,
            ..Default::default()
        };

        let bytes = encode_graph_binary(&rows, &meta);
        let decoded = decode_graph_binary(&bytes).expect("decode binary graph");
        assert!(decoded.raw_sha1_oids);
        assert_eq!(decoded.meta, meta);
        let round_tripped = decoded.materialize_rows().expect("materialize rows");
        assert_eq!(round_tripped, rows);
    }

    #[test]
    fn round_trips_unchanged_and_non_sha1_ids() {
        let unchanged_meta = GraphPayloadMeta {
            head_id: Some("abc".to_string()),
            graph_token: Some("tok".to_string()),
            unchanged: true,
            ..Default::default()
        };
        let bytes = encode_graph_binary(&[], &unchanged_meta);
        let decoded = decode_graph_binary(&bytes).expect("decode unchanged");
        assert_eq!(decoded.row_count, 0);
        assert_eq!(decoded.meta, unchanged_meta);
        assert!(decoded.materialize_rows().unwrap().is_empty());

        let rows = LaneSolver::new(12).solve(vec![
            commit("c2".to_string(), vec!["c1".to_string()], "tip", "Ada"),
            commit("c1".to_string(), vec![], "root", "Ada"),
        ]);
        let bytes = encode_graph_binary(&rows, &GraphPayloadMeta::default());
        let decoded = decode_graph_binary(&bytes).expect("decode non-sha1");
        assert!(!decoded.raw_sha1_oids);
        assert_eq!(decoded.materialize_rows().unwrap(), rows);
    }

    #[test]
    fn rejects_truncated_and_corrupt_buffers() {
        assert!(decode_graph_binary(&[0u8; 10]).is_err());
        let mut bad_magic = vec![0u8; 64];
        bad_magic[0..4].copy_from_slice(b"NOPE");
        assert!(decode_graph_binary(&bad_magic).is_err());

        let rows = LaneSolver::new(12).solve(vec![commit(sha(1), vec![], "only", "Ada")]);
        let bytes = encode_graph_binary(&rows, &GraphPayloadMeta::default());
        for cut in [0, 32, 64, bytes.len() - 1] {
            assert!(
                decode_graph_binary(&bytes[..cut]).is_err(),
                "expected error for truncation at {cut}"
            );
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

    fn fixture_payload_json(
        rows: &[VisualCommitRow],
        meta: &GraphPayloadMeta,
    ) -> serde_json::Value {
        serde_json::json!({
            "rows": rows,
            "head_id": meta.head_id,
            "refs": meta.refs,
            "has_more": meta.has_more,
            "warnings": meta.warnings,
            "notices": meta.notices,
            "mainline_id": meta.mainline_id,
            "mainline_name": meta.mainline_name,
            "graph_token": meta.graph_token,
            "unchanged": meta.unchanged,
            "window_unchanged": meta.window_unchanged,
        })
    }

    #[test]
    fn wire_parity_fixture_matches_rust_encoder() {
        let multi_commits = vec![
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
        let multi_rows = LaneSolver::new(12).solve_with_mainline(multi_commits, &hint);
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
        let multi_bytes = encode_graph_binary(&multi_rows, &multi_meta);

        let non_sha1_rows = LaneSolver::new(12).solve(vec![
            commit("c2".to_string(), vec!["c1".to_string()], "tip", "Ada"),
            commit("c1".to_string(), vec![], "root", "Grace"),
        ]);
        let non_sha1_meta = GraphPayloadMeta {
            head_id: Some("c2".to_string()),
            graph_token: Some("tok-non-sha1".to_string()),
            ..Default::default()
        };
        let non_sha1_bytes = encode_graph_binary(&non_sha1_rows, &non_sha1_meta);

        let unchanged_meta = GraphPayloadMeta {
            head_id: Some(sha(10)),
            graph_token: Some("tok-parity-1".to_string()),
            unchanged: true,
            ..Default::default()
        };
        let unchanged_bytes = encode_graph_binary(&[], &unchanged_meta);

        let window_unchanged_meta = GraphPayloadMeta {
            head_id: Some(sha(10)),
            graph_token: Some("tok-parity-2".to_string()),
            window_unchanged: true,
            ..Default::default()
        };
        let window_unchanged_bytes = encode_graph_binary(&[], &window_unchanged_meta);

        let slice_session = crate::graph::SolvedGraphSession::new(
            "gh-parity-slice".to_string(),
            crate::graph::SessionKey {
                repo_path: "/tmp/parity".to_string(),
                view_key: 7,
                graph_token: Some("tok-parity-1".to_string()),
            },
            multi_rows.clone(),
        );
        let viewport_slice = slice_session.slice(2, 3);
        let viewport_slice_bytes = encode_commit_graph_slice(&viewport_slice);

        // Build a 6-commit history where row 1 (on lane 1) has a closing edge to row 4 (on lane 0,
        // offset 3 > 1), so slicing [1..3) includes both top-crossing and bottom-exiting closing edges.
        let bottom_exit_commits = vec![
            commit(sha(25), vec![sha(23), sha(24)], "Merge branch", "Ada"),
            commit(sha(24), vec![sha(21)], "branch tip", "Grace"),
            commit(sha(23), vec![sha(22)], "main 1", "Ada"),
            commit(sha(22), vec![sha(21)], "main 2", "Ada"),
            commit(sha(21), vec![sha(20)], "shared base", "Ada"),
            commit(sha(20), vec![], "root", "Linus"),
        ];
        let bottom_exit_hint = MainlineHint {
            branch_tips: vec![sha(25)],
            fallback_tip: Some(sha(25)),
        };
        let bottom_exit_rows =
            LaneSolver::new(12).solve_with_mainline(bottom_exit_commits, &bottom_exit_hint);
        let bottom_exit_session = crate::graph::SolvedGraphSession::new(
            "gh-parity-bottom-exit".to_string(),
            crate::graph::SessionKey {
                repo_path: "/tmp/parity-bottom".to_string(),
                view_key: 8,
                graph_token: Some("tok-parity-bottom".to_string()),
            },
            bottom_exit_rows,
        );
        let viewport_slice_bottom_exiting = bottom_exit_session.slice(1, 2);
        let viewport_slice_bottom_exiting_bytes =
            encode_commit_graph_slice(&viewport_slice_bottom_exiting);

        // Build a compact 32-commit fixture whose UTF-8 summaries exceed 64 KiB so
        // FLAG_COMPRESSED_SUMMARIES is active on the wire for Rust-to-TypeScript parity.
        let mut compressed_commits = Vec::with_capacity(32);
        for i in 0..32u32 {
            let id = sha(1000 + (31 - i));
            let parents = if i == 31 {
                Vec::new()
            } else {
                vec![sha(1000 + (30 - i))]
            };
            let repeated_clause =
                format!("feat(graph): compress GPBG summary payload #{i:02} — UTF-8 ✓ 🚀; ");
            let summary = repeated_clause.repeat(32);
            compressed_commits.push(commit(
                id,
                parents,
                &summary,
                if i % 2 == 0 { "Ada" } else { "Grace" },
            ));
        }
        let compressed_rows = LaneSolver::new(12).solve(compressed_commits);
        let compressed_meta = GraphPayloadMeta {
            head_id: Some(sha(1031)),
            graph_token: Some("tok-parity-compressed".to_string()),
            ..Default::default()
        };
        let compressed_bytes = encode_graph_binary(&compressed_rows, &compressed_meta);
        let compressed_flags = u32::from_le_bytes(compressed_bytes[8..12].try_into().unwrap());
        let compressed_uncompressed_len =
            u32::from_le_bytes(compressed_bytes[44..48].try_into().unwrap());
        let compressed_wire_len = u32::from_le_bytes(compressed_bytes[60..64].try_into().unwrap());
        assert_ne!(
            compressed_flags & FLAG_COMPRESSED_SUMMARIES,
            0,
            "compressed_summaries fixture must set FLAG_COMPRESSED_SUMMARIES"
        );
        assert!(
            compressed_wire_len > 0 && compressed_wire_len < compressed_uncompressed_len,
            "compressed_summaries fixture must shrink summary bytes on the wire"
        );

        let fixture = serde_json::json!({
            "multi_branch": {
                "expected": fixture_payload_json(&multi_rows, &multi_meta),
                "binary_hex": bytes_to_hex(&multi_bytes),
            },
            "non_sha1": {
                "expected": fixture_payload_json(&non_sha1_rows, &non_sha1_meta),
                "binary_hex": bytes_to_hex(&non_sha1_bytes),
            },
            "unchanged": {
                "expected": fixture_payload_json(&[], &unchanged_meta),
                "binary_hex": bytes_to_hex(&unchanged_bytes),
            },
            "window_unchanged": {
                "expected": fixture_payload_json(&[], &window_unchanged_meta),
                "binary_hex": bytes_to_hex(&window_unchanged_bytes),
            },
            "viewport_slice": {
                "expected": serde_json::to_value(&viewport_slice).expect("serialize viewport slice fixture"),
                "binary_hex": bytes_to_hex(&viewport_slice_bytes),
            },
            "viewport_slice_bottom_exiting": {
                "expected": serde_json::to_value(&viewport_slice_bottom_exiting).expect("serialize bottom-exiting viewport slice fixture"),
                "binary_hex": bytes_to_hex(&viewport_slice_bottom_exiting_bytes),
            },
            "compressed_summaries": {
                "expected": fixture_payload_json(&compressed_rows, &compressed_meta),
                "binary_hex": bytes_to_hex(&compressed_bytes),
            },
        });

        let fixture_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../src/lib/graph/__tests__/fixtures/binary-graph-parity.fixture.json");
        if std::env::var_os("UPDATE_BINARY_PARITY_FIXTURE").is_some() {
            if let Some(parent) = fixture_path.parent() {
                std::fs::create_dir_all(parent).expect("create fixture dir");
            }
            let pretty = serde_json::to_string_pretty(&fixture).expect("format fixture");
            std::fs::write(&fixture_path, format!("{pretty}\n")).expect("write fixture");
            return;
        }
        let raw = std::fs::read_to_string(&fixture_path).expect("read binary parity fixture");
        let on_disk: serde_json::Value =
            serde_json::from_str(&raw).expect("parse binary parity fixture");
        assert_eq!(
            on_disk, fixture,
            "Rust binary encoder output drifted from TypeScript wire-parity fixture"
        );
    }

    #[test]
    fn roundtrip_preserves_supernode_metadata_and_rejects_oob_index() {
        let mut rows = LaneSolver::new(12).solve(vec![
            commit(sha(2), vec![sha(1)], "tip", "Ada"),
            commit(
                "span:lin:0123456789abcdef".to_string(),
                vec![sha(0)],
                "5 commits",
                "Ada",
            ),
            commit(sha(0), vec![], "root", "Grace"),
        ]);
        rows[1].supernode = Some(SupernodeMetadata {
            span_id: "span:lin:0123456789abcdef".to_string(),
            commit_count: 5,
            head_commit_id: sha(10),
            tail_commit_id: sha(14),
            kind: crate::graph::SupernodeKind::LinearRun,
        });
        let meta = GraphPayloadMeta {
            head_id: Some(sha(2)),
            notices: vec!["Coarsened 5 commits into 1 expandable span".to_string()],
            ..Default::default()
        };

        let bytes = encode_graph_binary(&rows, &meta);
        let decoded = decode_graph_binary(&bytes).expect("decode coarsened binary graph");
        assert_eq!(decoded.supernodes.len(), 1);
        let materialized = decoded
            .materialize_rows()
            .expect("materialize coarsened rows");
        assert_eq!(materialized, rows);
        assert!(materialized[0].supernode.is_none());
        assert_eq!(materialized[1].supernode, rows[1].supernode);
        assert!(materialized[2].supernode.is_none());
    }

    #[test]
    fn encode_solved_graph_binary_matches_dense_byte_for_byte() {
        let commits = vec![
            commit(
                sha(10),
                vec![sha(9), sha(6)],
                "merge feature into main",
                "Ada",
            ),
            commit(sha(9), vec![sha(8)], "main work", "Ada"),
            commit(sha(6), vec![sha(5)], "feature tip", "Grace"),
            commit(sha(5), vec![sha(4)], "feature base", "Grace"),
            commit(sha(8), vec![sha(7), sha(3)], "merge hotfix", "Ada"),
            commit(sha(3), vec![sha(2)], "hotfix", "Linus"),
            commit(sha(7), vec![sha(4)], "main pre-merge", "Ada"),
            commit(sha(4), vec![sha(2)], "shared base", "Ada"),
            commit(sha(2), vec![sha(1)], "older", "Grace"),
            commit(
                sha(1),
                vec!["missing-parent".to_string()],
                "window tail",
                "Grace",
            ),
        ];
        let mut solved = LaneSolver::new(12).solve_sparse(commits.clone());
        solved.rows[2].supernode = Some(SupernodeMetadata {
            span_id: "span:lin:0123456789abcdef".to_string(),
            commit_count: 3,
            head_commit_id: sha(6),
            tail_commit_id: sha(5),
            kind: crate::graph::SupernodeKind::LinearRun,
        });
        let dense = solved.to_visual_rows();
        let meta = GraphPayloadMeta {
            head_id: Some(sha(10)),
            has_more: true,
            graph_token: Some("tok-sparse-parity".to_string()),
            ..Default::default()
        };

        let sparse_bytes = encode_solved_graph_binary(&solved, &meta);
        let dense_bytes = encode_graph_binary(&dense, &meta);
        assert_eq!(
            sparse_bytes, dense_bytes,
            "direct sparse GPBG v1 encoding must match dense encoding byte-for-byte"
        );

        let decoded = decode_graph_binary(&sparse_bytes).expect("decode sparse binary");
        assert_eq!(decoded.materialize_rows().expect("materialize"), dense);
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
            commit(sha(5), vec![sha(4)], "middle commit", "Ada"),
            commit(sha(4), vec![], "root commit", "Linus"),
        ];
        let hint = MainlineHint {
            branch_tips: vec![sha(10)],
            fallback_tip: Some(sha(10)),
        };
        let rows = LaneSolver::new(12).solve_with_mainline(commits, &hint);
        let session = crate::graph::SolvedGraphSession::new(
            "gh-slice-1".to_string(),
            crate::graph::SessionKey {
                repo_path: "/tmp/repo".to_string(),
                view_key: 42,
                graph_token: Some("tok-slice".to_string()),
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
    }

    #[test]
    fn round_trips_viewport_slice_with_bottom_exiting_crossing_edges() {
        let commits = vec![
            commit(sha(25), vec![sha(23), sha(24)], "Merge branch", "Ada"),
            commit(sha(24), vec![sha(21)], "branch tip", "Grace"),
            commit(sha(23), vec![sha(22)], "main 1", "Ada"),
            commit(sha(22), vec![sha(21)], "main 2", "Ada"),
            commit(sha(21), vec![sha(20)], "shared base", "Ada"),
            commit(sha(20), vec![], "root", "Linus"),
        ];
        let hint = MainlineHint {
            branch_tips: vec![sha(25)],
            fallback_tip: Some(sha(25)),
        };
        let rows = LaneSolver::new(12).solve_with_mainline(commits, &hint);
        let session = crate::graph::SolvedGraphSession::new(
            "gh-slice-bottom".to_string(),
            crate::graph::SessionKey {
                repo_path: "/tmp/repo-bottom".to_string(),
                view_key: 43,
                graph_token: Some("tok-slice-bottom".to_string()),
            },
            rows,
        );
        let slice = session.slice(1, 2);
        let slice_end = slice.start_row + slice.rows.len();
        assert!(
            slice
                .crossing_edges
                .iter()
                .any(|e| e.child_row >= slice.start_row
                    && e.child_row < slice_end
                    && e.target_row >= slice_end),
            "expected at least one bottom-exiting closing edge in crossing_edges"
        );

        let bytes = encode_commit_graph_slice(&slice);
        let round_tripped =
            decode_commit_graph_slice(&bytes).expect("decode bottom-exiting commit graph slice");
        assert_eq!(round_tripped, slice);
    }

    #[test]
    fn round_trips_compressed_summaries_above_64kib() {
        let mut commits = Vec::with_capacity(1200);
        for i in 0..1200u32 {
            let id = sha(5000 + (1199 - i));
            let parents = if i == 1199 {
                Vec::new()
            } else {
                vec![sha(5000 + (1198 - i))]
            };
            let summary = format!(
                "feat(graph): commit #{i:04} with repeated compressible summary text — UTF-8 ✓"
            );
            commits.push(commit(id, parents, &summary, "Ada"));
        }
        let rows = LaneSolver::new(12).solve(commits);
        let meta = GraphPayloadMeta {
            head_id: Some(sha(6199)),
            graph_token: Some("tok-compressed-64k".to_string()),
            ..Default::default()
        };

        let bytes = encode_graph_binary(&rows, &meta);
        let flags = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
        let uncompressed_len = u32::from_le_bytes(bytes[44..48].try_into().unwrap()) as usize;
        let compressed_len = u32::from_le_bytes(bytes[60..64].try_into().unwrap()) as usize;

        assert!(uncompressed_len >= SUMMARY_COMPRESS_THRESHOLD_BYTES);
        assert_ne!(flags & FLAG_COMPRESSED_SUMMARIES, 0);
        assert!(compressed_len > 0 && compressed_len < uncompressed_len);

        let decoded = decode_graph_binary(&bytes).expect("decode compressed summaries");
        assert_eq!(decoded.meta, meta);
        assert_eq!(decoded.materialize_rows().expect("materialize"), rows);
    }

    #[test]
    fn encode_solved_graph_binary_matches_dense_with_compressed_summaries() {
        let mut commits = Vec::with_capacity(1200);
        for i in 0..1200u32 {
            let id = sha(8000 + (1199 - i));
            let parents = if i == 1199 {
                Vec::new()
            } else if i % 40 == 0 && i + 2 < 1200 {
                vec![sha(8000 + (1198 - i)), sha(8000 + (1197 - i))]
            } else {
                vec![sha(8000 + (1198 - i))]
            };
            let summary = format!(
                "refactor(binary): dense vs sparse parity row #{i:04} with compressible text"
            );
            commits.push(commit(id, parents, &summary, "Grace"));
        }
        let solved = LaneSolver::new(12).solve_sparse(commits);
        let dense = solved.to_visual_rows();
        let meta = GraphPayloadMeta {
            head_id: Some(sha(9199)),
            graph_token: Some("tok-dense-sparse-compressed".to_string()),
            ..Default::default()
        };

        let sparse_bytes = encode_solved_graph_binary(&solved, &meta);
        let dense_bytes = encode_graph_binary(&dense, &meta);
        assert_eq!(
            sparse_bytes, dense_bytes,
            "sparse and dense GPBG encoding must match byte-for-byte when summaries are compressed"
        );
        let flags = u32::from_le_bytes(sparse_bytes[8..12].try_into().unwrap());
        assert_ne!(flags & FLAG_COMPRESSED_SUMMARIES, 0);

        let decoded = decode_graph_binary(&sparse_bytes).expect("decode compressed sparse graph");
        assert_eq!(decoded.materialize_rows().expect("materialize"), dense);
    }

    #[test]
    fn falls_back_to_uncompressed_for_incompressible_summaries() {
        // Use a small high-entropy UTF-8 summary with threshold = 0 so raw deflate's
        // block/header overhead causes compressed.len() >= summary_bytes_len, directly
        // exercising the incompressible fallback path in encode_graph_binary_inner_with_threshold.
        let summary = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz!@#";
        let rows = LaneSolver::new(12).solve(vec![commit(sha(12_000), vec![], summary, "Ada")]);
        let segments = extract_lane_segments(&rows, 0);
        let meta = GraphPayloadMeta::default();

        // Confirm the test input actually expands under Compression::fast().
        let mut probe = DeflateEncoder::new(Vec::new(), Compression::fast());
        probe.write_all(summary.as_bytes()).unwrap();
        let probe_compressed = probe.finish().unwrap();
        assert!(
            probe_compressed.len() >= summary.len(),
            "test fixture must be incompressible (raw={}, compressed={})",
            summary.len(),
            probe_compressed.len()
        );

        let encoded = encode_graph_binary_inner_with_threshold(&rows, &segments, &meta, 0);
        let flags = u32::from_le_bytes(encoded[8..12].try_into().unwrap());
        let compressed_len = u32::from_le_bytes(encoded[60..64].try_into().unwrap());
        assert_eq!(
            flags & FLAG_COMPRESSED_SUMMARIES,
            0,
            "incompressible summaries must fall back to uncompressed wire bytes"
        );
        assert_eq!(compressed_len, 0);

        let decoded = decode_graph_binary(&encoded).expect("decode incompressible fallback");
        assert_eq!(decoded.materialize_rows().expect("materialize"), rows);
    }

    #[test]
    fn rejects_corrupt_and_invalid_compressed_summary_frames() {
        let mut commits = Vec::with_capacity(64);
        for i in 0..64u32 {
            let id = sha(15_000 + (63 - i));
            let parents = if i == 63 {
                Vec::new()
            } else {
                vec![sha(15_000 + (62 - i))]
            };
            let summary = format!("fix(graph): compressible summary #{i:02} ").repeat(32);
            commits.push(commit(id, parents, &summary, "Ada"));
        }
        let rows = LaneSolver::new(12).solve(commits);
        let meta = GraphPayloadMeta::default();
        let valid = encode_graph_binary(&rows, &meta);
        let valid_flags = u32::from_le_bytes(valid[8..12].try_into().unwrap());
        let valid_uncompressed = u32::from_le_bytes(valid[44..48].try_into().unwrap());
        let valid_compressed = u32::from_le_bytes(valid[60..64].try_into().unwrap());
        assert_ne!(valid_flags & FLAG_COMPRESSED_SUMMARIES, 0);
        assert!(valid_compressed > 0 && valid_compressed < valid_uncompressed);

        // 1. FLAG_COMPRESSED_SUMMARIES set with header[15] == 0 for non-empty summaries.
        let mut zero_compressed_len = valid.clone();
        zero_compressed_len[60..64].copy_from_slice(&0u32.to_le_bytes());
        assert!(decode_graph_binary(&zero_compressed_len).is_err());

        // 2. Non-zero header[15] without FLAG_COMPRESSED_SUMMARIES.
        let small = encode_graph_binary(&rows[..2], &meta);
        let mut stray_header15 = small.clone();
        stray_header15[60..64].copy_from_slice(&16u32.to_le_bytes());
        assert!(decode_graph_binary(&stray_header15).is_err());

        // 3. Inflated output larger than header[11] (zip-bomb / length mismatch cap).
        // Tamper header[11] down to 100 bytes while keeping offsets clamped? Even simpler:
        // craft a single-row frame whose compressed stream inflates to 4096 bytes while
        // header[11] claims only 64 bytes.
        let one_row =
            LaneSolver::new(12).solve(vec![commit(sha(16_000), vec![], &"a".repeat(64), "Ada")]);
        let mut bomb_deflate = DeflateEncoder::new(Vec::new(), Compression::fast());
        bomb_deflate.write_all(&vec![b'A'; 4096]).unwrap();
        let bomb_bytes = bomb_deflate.finish().unwrap();
        assert!(bomb_bytes.len() < 64);

        let uncompressed_one = encode_graph_binary(&one_row, &meta);
        // Locate the 64 'a' bytes in the uncompressed frame and replace with bomb_bytes.
        let needle = vec![b'a'; 64];
        let pos = uncompressed_one
            .windows(needle.len())
            .position(|w| w == needle.as_slice())
            .expect("find summary bytes");
        let mut bomb_frame = Vec::new();
        bomb_frame.extend_from_slice(&uncompressed_one[..pos]);
        bomb_frame.extend_from_slice(&bomb_bytes);
        // Pad to 4-byte boundary to match section 10 alignment (original 64 bytes was 4-byte aligned).
        while bomb_frame.len() % 4 != 0 {
            bomb_frame.push(0);
        }
        bomb_frame.extend_from_slice(&uncompressed_one[pos + 64..]);
        let one_flags = u32::from_le_bytes(bomb_frame[8..12].try_into().unwrap());
        bomb_frame[8..12].copy_from_slice(&(one_flags | FLAG_COMPRESSED_SUMMARIES).to_le_bytes());
        bomb_frame[60..64].copy_from_slice(&(bomb_bytes.len() as u32).to_le_bytes());
        assert!(
            decode_graph_binary(&bomb_frame).is_err(),
            "zip-bomb frame inflating past summary_bytes_len must be rejected"
        );

        // 4. Corrupt deflate stream bytes.
        let mut corrupt_frame = bomb_frame.clone();
        for b in &mut corrupt_frame[pos..pos + bomb_bytes.len()] {
            *b ^= 0xFF;
        }
        assert!(
            decode_graph_binary(&corrupt_frame).is_err(),
            "corrupt deflate stream must be rejected"
        );
    }
}
