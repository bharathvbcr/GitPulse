// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Bounded LRU cache of solved commit-graph sessions for server-side viewport windowing.
//!
//! Large repositories (30k–100k+ commits) solve once in Rust and retain the
//! solved [`VisualCommitRow`] vector behind a compact session handle. The
//! frontend fetches only `[start_row .. start_row + count]` plus boundary
//! active-lane state and exact crossing edges entering `start_row`, keeping
//! IPC wire payloads and JSON decode costs O(viewport) instead of O(history).

use crate::graph::binary::extract_lane_segments;
use crate::graph::{
    LaneSegment, PrefixSolveResult, RawCommitNode, RefDecoration, SolvedCommitRow, SolvedGraph,
    SolverFrontier, VisualCommitRow,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Maximum number of solved graph sessions retained simultaneously.
pub const MAX_CACHED_GRAPH_SESSIONS: usize = 4;

/// Strict aggregate memory budget across all retained graph sessions (256 MiB).
pub const MAX_CACHED_GRAPH_BYTES: usize = 256 * 1024 * 1024;

/// Default initial viewport slice size when a caller requests windowed loading.
pub const DEFAULT_VIEWPORT_SLICE_ROWS: usize = 250;

/// Target number of commit rows stored in each copy-on-write [`GraphBlock`].
///
/// At 256 rows per block, a 100k-commit session spans ~391 blocks, bounding
/// every incremental prefix update to `O(B + k + c + active_width)` row work
/// and every block-level window-hash fold to ~391 constant-time operations.
pub const GRAPH_BLOCK_TARGET_ROWS: usize = 256;

/// Span threshold (in rows) above which a connector is rendered by the frontend
/// long-connector overlay (`GraphRenderer.drawLongConnectors`) rather than baked
/// into static strip tiles. Must stay synchronized with `LOOKBACK_ROWS` in
/// `src/lib/canvas/GraphRenderer.ts`.
pub const LONG_EDGE_LOOKBACK_ROWS: usize = 60;

/// Mersenne prime `2^61 - 1` for branch-free associative polynomial hashing.
const POLY_M61: u64 = (1u64 << 61) - 1;
/// Two independent odd polynomial bases `< POLY_M61`.
const POLY_BASE_1: u64 = 0x1337_5A5A_9E37_79B9 & POLY_M61;
const POLY_BASE_2: u64 = 0x1D65_3C9F_BF58_476D & POLY_M61;

#[inline]
fn add_mod_m61(a: u64, b: u64) -> u64 {
    let s = a + b;
    if s >= POLY_M61 {
        s - POLY_M61
    } else {
        s
    }
}

#[inline]
fn sub_mod_m61(a: u64, b: u64) -> u64 {
    if a >= b {
        a - b
    } else {
        POLY_M61 - (b - a)
    }
}

#[inline]
fn mul_mod_m61(a: u64, b: u64) -> u64 {
    let prod = (a as u128) * (b as u128);
    let lo = (prod as u64) & POLY_M61;
    let hi = (prod >> 61) as u64;
    let s = lo + hi;
    if s >= POLY_M61 {
        s - POLY_M61
    } else {
        s
    }
}

#[inline]
fn pow_mod_m61(mut base: u64, mut exp: u64) -> u64 {
    let mut acc = 1u64;
    while exp > 0 {
        if (exp & 1) != 0 {
            acc = mul_mod_m61(acc, base);
        }
        base = mul_mod_m61(base, base);
        exp >>= 1;
    }
    acc
}

/// Multiplicative inverse in `GF(2^61 - 1)` via Fermat's Little Theorem.
#[inline]
fn inv_mod_m61(a: u64) -> u64 {
    debug_assert!(a != 0 && a < POLY_M61);
    pow_mod_m61(a, POLY_M61 - 2)
}

#[inline]
fn reduce_m61(x: u64) -> u64 {
    let lo = x & POLY_M61;
    let hi = x >> 61;
    let s = lo + hi;
    if s >= POLY_M61 {
        s - POLY_M61
    } else {
        s
    }
}

#[inline]
fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

#[inline]
fn hash_commit_fields(
    id: &str,
    parent_ids: &[String],
    timestamp: i64,
    author_name: &str,
    author_email: &str,
    summary: &str,
) -> (u64, u64) {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    id.hash(&mut hasher);
    parent_ids.hash(&mut hasher);
    timestamp.hash(&mut hasher);
    author_name.hash(&mut hasher);
    author_email.hash(&mut hasher);
    summary.hash(&mut hasher);
    let h1 = hasher.finish();
    let h2 = splitmix64(h1 ^ 0xA076_1D64_78BD_642F);
    // Shift by +1 before reduction so empty/zero hashes remain non-degenerate.
    (
        reduce_m61(h1).wrapping_add(1) % POLY_M61,
        reduce_m61(h2).wrapping_add(1) % POLY_M61,
    )
}

/// Associative, block-size-independent polynomial digest of an ordered sequence
/// of commits' raw fields (`id`, `parent_ids`, `timestamp`, `author_name`,
/// `author_email`, `summary`).
///
/// Because [`Self::combine`] is a monoid homomorphism over concatenation,
/// folding per-block digests produces the exact same bits as hashing the full
/// commit slice linearly, regardless of block boundaries or incremental splits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommitSequenceDigest {
    pub len: usize,
    poly1: u64,
    pow1: u64,
    poly2: u64,
    pow2: u64,
}

impl CommitSequenceDigest {
    pub const EMPTY: Self = Self {
        len: 0,
        poly1: 0,
        pow1: 1,
        poly2: 0,
        pow2: 1,
    };

    #[inline]
    fn push_pair(&mut self, x1: u64, x2: u64) {
        self.len += 1;
        self.poly1 = add_mod_m61(mul_mod_m61(self.poly1, POLY_BASE_1), x1);
        self.pow1 = mul_mod_m61(self.pow1, POLY_BASE_1);
        self.poly2 = add_mod_m61(mul_mod_m61(self.poly2, POLY_BASE_2), x2);
        self.pow2 = mul_mod_m61(self.pow2, POLY_BASE_2);
    }

    /// Computes the digest for a single [`RawCommitNode`].
    pub fn from_raw_commit(commit: &RawCommitNode) -> Self {
        let mut d = Self::EMPTY;
        let (x1, x2) = hash_commit_fields(
            &commit.id,
            &commit.parent_ids,
            commit.timestamp,
            &commit.author_name,
            &commit.author_email,
            &commit.summary,
        );
        d.push_pair(x1, x2);
        d
    }

    /// Computes the digest for a slice of [`RawCommitNode`]s.
    pub fn from_raw_commits(commits: &[RawCommitNode]) -> Self {
        let mut d = Self::EMPTY;
        for commit in commits {
            let (x1, x2) = hash_commit_fields(
                &commit.id,
                &commit.parent_ids,
                commit.timestamp,
                &commit.author_name,
                &commit.author_email,
                &commit.summary,
            );
            d.push_pair(x1, x2);
        }
        d
    }

    /// Computes the digest for a slice of [`SolvedCommitRow`]s.
    pub fn from_solved_rows(rows: &[SolvedCommitRow]) -> Self {
        let mut d = Self::EMPTY;
        for row in rows {
            let (x1, x2) = hash_commit_fields(
                &row.id,
                &row.parent_ids,
                row.timestamp,
                &row.author_name,
                &row.author_email,
                &row.summary,
            );
            d.push_pair(x1, x2);
        }
        d
    }

    /// Concatenates two adjacent sequence digests in `O(1)`.
    #[inline]
    pub fn combine(self, rhs: Self) -> Self {
        if self.len == 0 {
            return rhs;
        }
        if rhs.len == 0 {
            return self;
        }
        Self {
            len: self.len + rhs.len,
            poly1: add_mod_m61(mul_mod_m61(self.poly1, rhs.pow1), rhs.poly1),
            pow1: mul_mod_m61(self.pow1, rhs.pow1),
            poly2: add_mod_m61(mul_mod_m61(self.poly2, rhs.pow2), rhs.poly2),
            pow2: mul_mod_m61(self.pow2, rhs.pow2),
        }
    }

    /// Removes a known leading prefix digest `prefix` from `self = prefix.combine(suffix)`
    /// in `O(1)` time over `GF(2^61 - 1)`.
    pub fn strip_prefix(self, prefix: Self) -> Option<Self> {
        if prefix.len > self.len {
            return None;
        }
        if prefix.len == 0 {
            return Some(self);
        }
        if prefix.len == self.len {
            return (self == prefix).then_some(Self::EMPTY);
        }
        let pow1 = mul_mod_m61(self.pow1, inv_mod_m61(prefix.pow1));
        let pow2 = mul_mod_m61(self.pow2, inv_mod_m61(prefix.pow2));
        let poly1 = sub_mod_m61(self.poly1, mul_mod_m61(prefix.poly1, pow1));
        let poly2 = sub_mod_m61(self.poly2, mul_mod_m61(prefix.poly2, pow2));
        Some(Self {
            len: self.len - prefix.len,
            poly1,
            pow1,
            poly2,
            pow2,
        })
    }

    /// Removes a known trailing suffix digest `suffix` from `self = prefix.combine(suffix)`
    /// in `O(1)` time over `GF(2^61 - 1)`.
    pub fn strip_suffix(self, suffix: Self) -> Option<Self> {
        if suffix.len > self.len {
            return None;
        }
        if suffix.len == 0 {
            return Some(self);
        }
        if suffix.len == self.len {
            return (self == suffix).then_some(Self::EMPTY);
        }
        let inv1 = inv_mod_m61(suffix.pow1);
        let inv2 = inv_mod_m61(suffix.pow2);
        let pow1 = mul_mod_m61(self.pow1, inv1);
        let pow2 = mul_mod_m61(self.pow2, inv2);
        let poly1 = mul_mod_m61(sub_mod_m61(self.poly1, suffix.poly1), inv1);
        let poly2 = mul_mod_m61(sub_mod_m61(self.poly2, suffix.poly2), inv2);
        Some(Self {
            len: self.len - suffix.len,
            poly1,
            pow1,
            poly2,
            pow2,
        })
    }

    /// Feeds the canonical digest state into an arbitrary [`Hasher`].
    #[inline]
    pub fn hash_into<H: Hasher>(&self, state: &mut H) {
        self.len.hash(state);
        self.poly1.hash(state);
        self.poly2.hash(state);
    }
}

/// Finalizes a commit-sequence digest with mainline anchors, HEAD branch label,
/// and optional pinned ref-boundary digest. Never zero (`| 1`), which a token
/// carries for "no window hash".
fn finalize_window_key(
    seq_digest: CommitSequenceDigest,
    refs: &[RefDecoration],
    default_branch: Option<&str>,
    head_id: Option<&str>,
    pinned_digest: Option<u64>,
) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    seq_digest.hash_into(&mut hasher);
    let mainline = crate::graph::resolve_mainline_hint(refs, default_branch, head_id);
    mainline.tips.hash(&mut hasher);
    mainline.hint.fallback_tip.hash(&mut hasher);
    // The fallback rail is labelled by the HEAD branch's name.
    refs.iter()
        .find(|r| r.is_head)
        .map(|r| r.name.as_str())
        .hash(&mut hasher);
    if let Some(digest) = pinned_digest {
        true.hash(&mut hasher);
        digest.hash(&mut hasher);
    }
    hasher.finish() | 1
}

/// Computes the canonical window hash from raw commits, mainline anchors, HEAD
/// branch label, and optional pinned ref-boundary digest using an associative
/// block-size-independent polynomial digest. Never zero (`| 1`).
pub fn window_key_with_digest(
    raw: &[RawCommitNode],
    refs: &[RefDecoration],
    default_branch: Option<&str>,
    head_id: Option<&str>,
    pinned_digest: Option<u64>,
) -> u64 {
    let seq_digest = CommitSequenceDigest::from_raw_commits(raw);
    finalize_window_key(seq_digest, refs, default_branch, head_id, pinned_digest)
}

/// Computes the exact same [`window_key_with_digest`] hash in `O(N / B)` time
/// by folding per-block [`CommitSequenceDigest`]s from a [`SolvedGraphSession`]
/// plus its optional `has_more` probe tail, matching full solves bit-for-bit
/// regardless of block split boundaries.
pub fn window_key_from_session(
    session: &SolvedGraphSession,
    refs: &[RefDecoration],
    default_branch: Option<&str>,
    head_id: Option<&str>,
) -> u64 {
    let mut seq_digest = session.commit_sequence_digest();
    if let Some(probe) = session.metadata.probe_tail.as_ref() {
        seq_digest = seq_digest.combine(CommitSequenceDigest::from_raw_commit(probe));
    }
    finalize_window_key(
        seq_digest,
        refs,
        default_branch,
        head_id,
        session.metadata.pinned_ref_digest,
    )
}

/// A non-dangling edge crossing either boundary of a viewport slice:
/// - top-crossing: `child_row < start_row && target_row >= start_row`, or
/// - bottom-exiting long or closing: `start_row <= child_row < end_row && target_row >= end_row`
///   where either `target_row - child_row > LONG_EDGE_LOOKBACK_ROWS` or
///   `!is_merge && from_lane != to_lane`.
///
/// Supplied by [`SolvedGraphSession::slice`] so `GraphRenderer` can stroke
/// long-span branch connectors and hit-test closing descents accurately at any
/// scroll offset without holding the full commit array in the WebView.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CrossingEdge {
    pub child_row: usize,
    pub target_row: usize,
    pub from_lane: u32,
    pub to_lane: u32,
    pub color_index: u32,
    pub is_merge: bool,
}

/// One viewport slice of a cached solved commit graph.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CommitGraphSlice {
    pub handle: String,
    pub start_row: usize,
    pub total_rows: usize,
    pub max_lane: u32,
    pub rows: Vec<VisualCommitRow>,
    /// Active lanes (column indices) on the row immediately above `start_row`.
    pub boundary_active_lanes: Vec<u32>,
    /// Matching palette color indices for `boundary_active_lanes`.
    pub boundary_active_lane_colors: Vec<u32>,
    /// Non-dangling edges crossing into `[start_row .. start_row + rows.len())`
    /// from rows strictly above `start_row`, plus bottom-exiting long or closing
    /// edges starting inside the slice and targeting rows at or below the slice end.
    pub crossing_edges: Vec<CrossingEdge>,
}

/// Compact handle metadata returned for a cached graph session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphHandle {
    pub handle: String,
    pub total_rows: usize,
    pub max_lane: u32,
    pub head_id: Option<String>,
    pub refs: Vec<RefDecoration>,
    pub has_more: bool,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub notices: Vec<String>,
    #[serde(default)]
    pub mainline_id: Option<String>,
    #[serde(default)]
    pub mainline_name: Option<String>,
    #[serde(default)]
    pub graph_token: Option<String>,
    pub initial_slice: CommitGraphSlice,
}

/// Cache key identifying a repository view and optional settled state token.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SessionKey {
    pub repo_path: String,
    pub view_key: u64,
    pub graph_token: Option<String>,
}

/// Maximum number of leading raw commits retained on a condensed
/// [`SolvedGraphSession`] for bounded boundary re-condensation (`MAX_SIDE_BRANCH_SCAN` + margin).
pub const HEAD_RAW_BUFFER_CAPACITY: usize = crate::graph::coarsen::MAX_SIDE_BRANCH_SCAN + 1_024;

/// Maximum number of trailing raw commits retained on a condensed
/// [`SolvedGraphSession`] for incremental `max_commits` tail truncation.
pub const TAIL_RAW_BUFFER_CAPACITY: usize = 2_048;

/// Which condensation pass produced a condensed [`SolvedGraphSession`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CondensationKind {
    Coarsen,
    LinearCollapse,
}

/// Bounded raw-commit head/tail buffers and aggregate span counters retained on
/// a condensed [`SolvedGraphSession`] so forward tip updates can re-condense
/// only the boundary zone without a full `git log` walk.
#[derive(Debug, Clone)]
pub struct CondensationState {
    pub kind: CondensationKind,
    /// Total raw commits in the loaded window (excluding `probe_tail`).
    pub raw_len: usize,
    /// Total collapsed spans (`coarsen_history`) or runs (`collapse_linear_runs`).
    pub collapsed_spans: usize,
    /// Total raw commits folded into those collapsed spans/runs.
    pub collapsed_commits: usize,
    /// Bounded prefix of raw commits (`0..min(raw_len, HEAD_RAW_BUFFER_CAPACITY)`).
    pub head_raw_buffer: Vec<RawCommitNode>,
    /// Bounded suffix of raw commits (`raw_len.saturating_sub(TAIL_RAW_BUFFER_CAPACITY)..raw_len`).
    pub tail_raw_buffer: Vec<RawCommitNode>,
    /// Sorted, deduplicated commit IDs pinned by refs, HEAD, or mainline anchor.
    pub pinned_commit_ids: Vec<String>,
}

fn raw_commit_heap_bytes(c: &RawCommitNode) -> usize {
    c.id.capacity()
        + c.summary.capacity()
        + c.author_name.capacity()
        + c.author_email.capacity()
        + c.parent_ids.capacity() * std::mem::size_of::<String>()
        + c.parent_ids.iter().map(String::capacity).sum::<usize>()
}

impl CondensationState {
    pub fn approx_heap_bytes(&self) -> usize {
        let head_bytes = self.head_raw_buffer.capacity() * std::mem::size_of::<RawCommitNode>()
            + self
                .head_raw_buffer
                .iter()
                .map(raw_commit_heap_bytes)
                .sum::<usize>();
        let tail_bytes = self.tail_raw_buffer.capacity() * std::mem::size_of::<RawCommitNode>()
            + self
                .tail_raw_buffer
                .iter()
                .map(raw_commit_heap_bytes)
                .sum::<usize>();
        let pinned_bytes = self.pinned_commit_ids.capacity() * std::mem::size_of::<String>()
            + self
                .pinned_commit_ids
                .iter()
                .map(String::capacity)
                .sum::<usize>();
        head_bytes + tail_bytes + pinned_bytes
    }
}

/// Raw-commit digest information for updating per-block `block_hash` during
/// condensed incremental prefix updates.
#[derive(Debug, Clone)]
pub struct CondensedFrontRawPatch {
    /// Raw commits covering `new_prefix ++ old_head_raw[0..c_raw_idx]`.
    pub new_front_raw: Vec<RawCommitNode>,
    /// For each row in `solved.prefix_rows`, its starting raw index in `new_front_raw`.
    pub new_front_emit_raw_indices: Vec<usize>,
    /// Old raw commits covering `old_head_raw[0..c_raw_idx]`.
    pub old_head_raw_to_c: Vec<RawCommitNode>,
}

/// Optional tail-zone replacement applied when `max_commits` truncation
/// reshapes condensed rows near the bottom of a [`SolvedGraphSession`].
#[derive(Debug, Clone)]
pub struct CondensedTailPatch {
    /// Old logical row index where the tail replacement starts.
    pub tail_cut_old_row: usize,
    /// Newly condensed & lane-solved tail rows replacing `prior[tail_cut_old_row..m]`.
    pub tail_rows: Vec<SolvedCommitRow>,
    /// Starting raw index inside `new_tail_raw` for each row in `tail_rows`.
    pub tail_emit_raw_indices: Vec<usize>,
    /// Raw commits covered by `tail_rows`.
    pub new_tail_raw: Vec<RawCommitNode>,
    /// Old raw commits replaced (`old_raw[tail_raw_cut..old_raw_len]`).
    pub old_tail_raw: Vec<RawCommitNode>,
    /// Lane segments originating inside `tail_rows` (relative to `0..tail_rows.len()`).
    pub tail_segments: Vec<LaneSegment>,
    /// New `end_row_excl` offset relative to `tail_cut_old_row` for each active
    /// lane crossing `tail_cut_old_row` from above (`0` drops the segment).
    pub crossing_lane_ends: BTreeMap<u32, usize>,
}

/// Unified persistent session metadata retained alongside solved rows.
///
/// Replaces the separate `GraphWindowCache` so tip IDs, rewrite stamps,
/// mainline anchors, coarsened ref-boundary digests, and compact solver
/// frontier metadata share one bounded store with [`SolvedGraphSession`].
#[derive(Debug, Clone, Default)]
pub struct SessionMetadata {
    pub tip_ids: Vec<String>,
    pub history_rewrite_stamp: Option<u64>,
    pub mainline_id: Option<String>,
    pub mainline_name: Option<String>,
    pub mainline_signature: u64,
    pub has_more: bool,
    /// Optional extra `max_commits + 1` probe commit when `has_more` is true,
    /// allowing fallback solves to reconstruct the exact window without a
    /// duplicate `Vec<RawCommitNode>` clone.
    pub probe_tail: Option<RawCommitNode>,
    /// Digest of pinned ref/HEAD/mainline commit boundaries for coarsened or
    /// collapsed sessions, enabling `window_unchanged: true` on ref-only moves.
    pub pinned_ref_digest: Option<u64>,
    pub is_coarsened_or_collapsed: bool,
    pub assembly_notices: Vec<String>,
    pub window_hash: u64,
    pub frontier: Option<SolverFrontier>,
    /// Bounded raw head/tail buffers and span counters when condensed.
    pub condensation: Option<CondensationState>,
}

impl SessionMetadata {
    fn approx_heap_bytes(&self) -> usize {
        let tip_bytes: usize = self.tip_ids.capacity() * std::mem::size_of::<String>()
            + self.tip_ids.iter().map(String::capacity).sum::<usize>();
        let mainline_bytes = self.mainline_id.as_ref().map_or(0, String::capacity)
            + self.mainline_name.as_ref().map_or(0, String::capacity);
        let notice_bytes: usize = self.assembly_notices.capacity() * std::mem::size_of::<String>()
            + self
                .assembly_notices
                .iter()
                .map(String::capacity)
                .sum::<usize>();
        let probe_bytes = self.probe_tail.as_ref().map_or(0, raw_commit_heap_bytes);
        let condensation_bytes = self
            .condensation
            .as_ref()
            .map_or(0, CondensationState::approx_heap_bytes);
        tip_bytes + mainline_bytes + notice_bytes + probe_bytes + condensation_bytes
    }
}

fn solved_row_heap_bytes(row: &SolvedCommitRow) -> usize {
    row.id.len()
        + row.summary.len()
        + row.author_name.len()
        + row.author_email.len()
        + row.parent_ids.capacity() * std::mem::size_of::<String>()
        + row.parent_ids.iter().map(String::len).sum::<usize>()
        + row.connections.capacity() * std::mem::size_of::<crate::graph::LaneConnection>()
}

/// Lane-lifecycle interval stored in virtual coordinates inside the
/// [`GraphBlock`] where it originates (`start_vrow` in `[block.start_vrow, block.end_vrow())`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BlockLaneSegment {
    start_vrow: i64,
    end_vrow_excl: i64,
    column: u32,
    color: u32,
}

/// Multi-row span edge (`to_row_offset > 1`) stored in virtual coordinates
/// inside the [`GraphBlock`] where its child commit lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BlockSpanEdge {
    child_vrow: i64,
    target_vrow: i64,
    from_lane: u32,
    to_lane: u32,
    color_index: u32,
    is_merge: bool,
}

/// Immutable copy-on-write chunk of a [`SolvedGraphSession`].
///
/// All row indices inside a block use virtual coordinates (`i64`) offset by
/// `SolvedGraphSession::row_origin`, so prepending commits at the front only
/// decrements `row_origin` and leaves untouched middle blocks completely
/// immutable and shareable across concurrent `Arc` readers.
#[derive(Clone)]
struct GraphBlock {
    start_vrow: i64,
    rows: Vec<SolvedCommitRow>,
    /// Segments originating in `[start_vrow, end_vrow())`, sorted by `(start_vrow, column)`.
    segments: Vec<BlockLaneSegment>,
    /// Maximum `end_vrow_excl` over `segments` (`i64::MIN` if empty).
    block_max_end: i64,
    /// Non-dangling edges with `to_row_offset > 1` originating in this block,
    /// sorted by `(child_vrow, target_vrow, from_lane, to_lane)`.
    span_edges: Vec<BlockSpanEdge>,
    /// Maximum `target_vrow` over `span_edges` (`i64::MIN` if empty).
    block_max_target: i64,
    /// Maximum lane index referenced by any row, non-dangling connection, or segment in this block.
    block_max_lane: u32,
    /// Associative polynomial digest of `rows` in this block.
    block_hash: CommitSequenceDigest,
    /// Approximate heap bytes owned by this `GraphBlock` (including its `Arc` payload).
    approx_bytes: usize,
}

impl GraphBlock {
    #[inline]
    fn end_vrow(&self) -> i64 {
        self.start_vrow + self.rows.len() as i64
    }

    fn build(
        start_vrow: i64,
        rows: Vec<SolvedCommitRow>,
        segments: Vec<BlockLaneSegment>,
        window_end_vrow: i64,
    ) -> Self {
        let block_hash = CommitSequenceDigest::from_solved_rows(&rows);
        Self::build_with_hash(start_vrow, rows, segments, window_end_vrow, block_hash)
    }

    fn build_with_hash(
        start_vrow: i64,
        rows: Vec<SolvedCommitRow>,
        mut segments: Vec<BlockLaneSegment>,
        window_end_vrow: i64,
        block_hash: CommitSequenceDigest,
    ) -> Self {
        segments.sort_unstable_by_key(|s| (s.start_vrow, s.column));
        let mut span_edges = Vec::new();
        for (offset, row) in rows.iter().enumerate() {
            let child_vrow = start_vrow + offset as i64;
            for conn in &row.connections {
                if conn.is_dangling {
                    continue;
                }
                let row_offset = conn.to_row_offset as usize;
                let target_vrow = child_vrow + row_offset as i64;
                if row_offset > 1 && target_vrow < window_end_vrow {
                    span_edges.push(BlockSpanEdge {
                        child_vrow,
                        target_vrow,
                        from_lane: conn.from_lane,
                        to_lane: conn.to_lane,
                        color_index: conn.color_index,
                        is_merge: conn.is_merge,
                    });
                }
            }
        }
        let mut block = Self {
            start_vrow,
            rows,
            segments,
            block_max_end: i64::MIN,
            span_edges,
            block_max_target: i64::MIN,
            block_max_lane: 0,
            block_hash,
            approx_bytes: 0,
        };
        block.recompute_summaries(false);
        block
    }

    fn recompute_summaries(&mut self, recompute_hash: bool) {
        let mut max_end = i64::MIN;
        let mut max_lane = 0u32;
        for seg in &self.segments {
            max_end = max_end.max(seg.end_vrow_excl);
            max_lane = max_lane.max(seg.column);
        }
        let mut max_target = i64::MIN;
        for edge in &self.span_edges {
            max_target = max_target.max(edge.target_vrow);
        }
        let mut rows_heap = 0usize;
        for row in &self.rows {
            max_lane = max_lane.max(row.lane);
            rows_heap += solved_row_heap_bytes(row);
            for conn in &row.connections {
                if !conn.is_dangling {
                    max_lane = max_lane.max(conn.to_lane);
                }
            }
        }
        if recompute_hash {
            self.block_hash = CommitSequenceDigest::from_solved_rows(&self.rows);
        }
        self.block_max_end = max_end;
        self.block_max_target = max_target;
        self.block_max_lane = max_lane;
        self.approx_bytes = std::mem::size_of::<Self>()
            + self.rows.capacity() * std::mem::size_of::<SolvedCommitRow>()
            + rows_heap
            + self.segments.capacity() * std::mem::size_of::<BlockLaneSegment>()
            + self.span_edges.capacity() * std::mem::size_of::<BlockSpanEdge>();
    }
}

/// Partition `rows` + `segments` (which must originate inside `[start_vrow, start_vrow + rows.len())`)
/// into `GraphBlock`s of size at most `GRAPH_BLOCK_TARGET_ROWS`.
///
/// When `pack_from_back` is true, full `GRAPH_BLOCK_TARGET_ROWS` chunks are placed
/// toward the back and any remainder sits in the front block. This keeps repeated
/// single-commit prepends touching only the front block without accumulating
/// tiny blocks or causing periodic compaction spikes.
fn partition_into_blocks(
    start_vrow: i64,
    rows: Vec<SolvedCommitRow>,
    segments: Vec<BlockLaneSegment>,
    window_end_vrow: i64,
    pack_from_back: bool,
) -> Vec<Arc<GraphBlock>> {
    partition_into_blocks_with_raw(
        start_vrow,
        rows,
        segments,
        window_end_vrow,
        pack_from_back,
        None,
    )
}

fn partition_into_blocks_with_raw(
    start_vrow: i64,
    mut rows: Vec<SolvedCommitRow>,
    mut segments: Vec<BlockLaneSegment>,
    window_end_vrow: i64,
    pack_from_back: bool,
    raw_source: Option<(&[RawCommitNode], &[usize])>,
) -> Vec<Arc<GraphBlock>> {
    let total = rows.len();
    if total == 0 {
        return Vec::new();
    }
    segments.sort_unstable_by_key(|s| (s.start_vrow, s.column));

    // Compute chunk lengths summing to `total`.
    let mut chunk_lens = Vec::with_capacity(total.div_ceil(GRAPH_BLOCK_TARGET_ROWS));
    if pack_from_back {
        let rem = total % GRAPH_BLOCK_TARGET_ROWS;
        if rem > 0 {
            chunk_lens.push(rem);
        }
        chunk_lens.extend(std::iter::repeat_n(
            GRAPH_BLOCK_TARGET_ROWS,
            total / GRAPH_BLOCK_TARGET_ROWS,
        ));
    } else {
        let mut left = total;
        while left > 0 {
            let take = left.min(GRAPH_BLOCK_TARGET_ROWS);
            chunk_lens.push(take);
            left -= take;
        }
    }

    let mut blocks = Vec::with_capacity(chunk_lens.len());
    let mut row_iter = rows.drain(..);
    let mut seg_idx = 0usize;
    let mut cur_vrow = start_vrow;
    let mut row_offset = 0usize;
    for chunk_len in chunk_lens {
        let chunk_end = cur_vrow + chunk_len as i64;
        let chunk_rows: Vec<SolvedCommitRow> = row_iter.by_ref().take(chunk_len).collect();
        let seg_start = seg_idx;
        while seg_idx < segments.len() && segments[seg_idx].start_vrow < chunk_end {
            seg_idx += 1;
        }
        let chunk_segs = segments[seg_start..seg_idx].to_vec();
        let block = if let Some((raw_commits, emit_raw_indices)) = raw_source {
            let raw_start = if row_offset == 0 {
                0
            } else {
                emit_raw_indices[row_offset]
            };
            let next_offset = row_offset + chunk_len;
            let raw_end = if next_offset >= total {
                raw_commits.len()
            } else {
                emit_raw_indices[next_offset]
            };
            let block_hash =
                CommitSequenceDigest::from_raw_commits(&raw_commits[raw_start..raw_end]);
            GraphBlock::build_with_hash(
                cur_vrow,
                chunk_rows,
                chunk_segs,
                window_end_vrow,
                block_hash,
            )
        } else {
            GraphBlock::build(cur_vrow, chunk_rows, chunk_segs, window_end_vrow)
        };
        blocks.push(Arc::new(block));
        cur_vrow = chunk_end;
        row_offset += chunk_len;
    }
    blocks
}

/// One solved commit graph retained in Rust memory, partitioned into immutable
/// copy-on-write [`GraphBlock`] chunks for `O(log(N/B) + viewport + active_width)`
/// slicing and `O(B + k + c + active_width + N/B)` incremental prefix updates.
///
/// Stores compact [`SolvedCommitRow`]s alongside block-originating lane-lifecycle
/// segments, span edges, per-block max-end/max-target summaries, and associative
/// polynomial block hashes so concurrent `Arc` readers share untouched middle
/// blocks by reference without cloning 100k rows.
#[derive(Clone)]
pub struct SolvedGraphSession {
    pub handle: String,
    pub key: SessionKey,
    pub max_lane: u32,
    pub approx_bytes: usize,
    pub metadata: SessionMetadata,
    /// Contiguous fixed-target-size copy-on-write blocks ordered by ascending `start_vrow`.
    blocks: VecDeque<Arc<GraphBlock>>,
    /// Virtual row coordinate of logical row `0`. Decremented by `k` on each
    /// incremental prepend so untouched middle blocks require zero coordinate shifts.
    row_origin: i64,
    /// Total number of commit rows across all blocks.
    total_rows: usize,
}

impl SolvedGraphSession {
    fn compute_approx_bytes(
        blocks: &VecDeque<Arc<GraphBlock>>,
        metadata: &SessionMetadata,
    ) -> usize {
        let block_bytes: usize = blocks.iter().map(|b| b.approx_bytes).sum();
        std::mem::size_of::<Self>()
            + blocks.capacity() * std::mem::size_of::<Arc<GraphBlock>>()
            + block_bytes
            + metadata.approx_heap_bytes()
    }

    /// Builds an indexed solved session from dense [`VisualCommitRow`]s,
    /// compressing per-row active-lane vectors into sparse [`LaneSegment`]s.
    pub fn new(handle: String, key: SessionKey, rows: Vec<VisualCommitRow>) -> Self {
        Self::with_metadata(handle, key, rows, SessionMetadata::default())
    }

    /// Builds an indexed solved session from dense [`VisualCommitRow`]s with
    /// unified [`SessionMetadata`], compressing per-row active-lane vectors
    /// into sparse [`LaneSegment`]s.
    pub fn with_metadata(
        handle: String,
        key: SessionKey,
        rows: Vec<VisualCommitRow>,
        metadata: SessionMetadata,
    ) -> Self {
        let mut active_max_lane = 0u32;
        for row in &rows {
            for &l in &row.active_lanes {
                active_max_lane = active_max_lane.max(l);
            }
        }
        let segments = extract_lane_segments(&rows, active_max_lane);
        let width = active_max_lane.saturating_add(1);
        let compact_rows: Vec<SolvedCommitRow> = rows.into_iter().map(Into::into).collect();
        Self::from_solved_graph_with_metadata(
            handle,
            key,
            SolvedGraph {
                rows: compact_rows,
                segments,
                width,
            },
            metadata,
        )
    }

    /// Builds an indexed solved session directly from a sparse [`SolvedGraph`]
    /// without allocating dense per-row `active_lanes` / `active_lane_colors`.
    pub fn from_solved_graph(handle: String, key: SessionKey, graph: SolvedGraph) -> Self {
        Self::from_solved_graph_with_metadata(handle, key, graph, SessionMetadata::default())
    }

    /// Builds an indexed solved session directly from a sparse [`SolvedGraph`]
    /// with unified [`SessionMetadata`].
    pub fn from_solved_graph_with_metadata(
        handle: String,
        key: SessionKey,
        graph: SolvedGraph,
        metadata: SessionMetadata,
    ) -> Self {
        Self::from_solved_graph_with_raw_digests(handle, key, graph, metadata, None)
    }

    /// Builds an indexed solved session directly from a sparse [`SolvedGraph`]
    /// with per-block raw commit digests when `raw_source` is supplied (used
    /// for coarsened and linear-collapsed sessions so `window_key_from_session`
    /// folds exact raw commit digests in `O(N / B)`).
    pub fn from_solved_graph_with_raw_digests(
        handle: String,
        key: SessionKey,
        graph: SolvedGraph,
        metadata: SessionMetadata,
        raw_source: Option<(&[RawCommitNode], &[usize])>,
    ) -> Self {
        let SolvedGraph { rows, segments, .. } = graph;
        let total_rows = rows.len();
        let block_segs: Vec<BlockLaneSegment> = segments
            .into_iter()
            .filter(|s| (s.start_row as usize) < total_rows && s.start_row < s.end_row_excl)
            .map(|s| BlockLaneSegment {
                start_vrow: s.start_row as i64,
                end_vrow_excl: (s.end_row_excl as usize).min(total_rows) as i64,
                column: s.column,
                color: s.color,
            })
            .collect();
        let blocks: VecDeque<Arc<GraphBlock>> = partition_into_blocks_with_raw(
            0,
            rows,
            block_segs,
            total_rows as i64,
            false,
            raw_source,
        )
        .into();
        let max_lane = blocks.iter().map(|b| b.block_max_lane).max().unwrap_or(0);
        let approx_bytes = Self::compute_approx_bytes(&blocks, &metadata);

        Self {
            handle,
            key,
            max_lane,
            approx_bytes,
            metadata,
            blocks,
            row_origin: 0,
            total_rows,
        }
    }

    /// Total number of commit rows in this session.
    #[inline]
    pub fn len(&self) -> usize {
        self.total_rows
    }

    /// Returns true if this session contains zero commit rows.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.total_rows == 0
    }

    /// Number of copy-on-write [`GraphBlock`] chunks backing this session.
    #[inline]
    pub fn block_count(&self) -> usize {
        self.blocks.len()
    }

    /// Counts how many `Arc<GraphBlock>` allocations in `self` are pointer-shared
    /// with `other` (diagnostic / structural-sharing verification helper).
    pub fn shared_block_count_with(&self, other: &Self) -> usize {
        let other_ptrs: BTreeSet<*const GraphBlock> =
            other.blocks.iter().map(Arc::as_ptr).collect();
        self.blocks
            .iter()
            .filter(|b| other_ptrs.contains(&Arc::as_ptr(b)))
            .count()
    }

    /// Locates the block index containing `target_vrow` in `O(log(N/B))` time.
    #[inline]
    fn block_index_for_vrow(&self, target_vrow: i64) -> Option<usize> {
        let idx = self.blocks.partition_point(|b| b.start_vrow <= target_vrow);
        if idx == 0 {
            return None;
        }
        let b_idx = idx - 1;
        let block = &self.blocks[b_idx];
        if target_vrow < block.end_vrow() {
            Some(b_idx)
        } else {
            None
        }
    }

    /// Returns a reference to the solved commit row at logical index `idx` in `O(log(N/B))`.
    #[inline]
    pub fn row(&self, idx: usize) -> Option<&SolvedCommitRow> {
        if idx >= self.total_rows {
            return None;
        }
        let vrow = self.row_origin + idx as i64;
        let b_idx = self.block_index_for_vrow(vrow)?;
        let block = &self.blocks[b_idx];
        block.rows.get((vrow - block.start_vrow) as usize)
    }

    /// Iterates over all solved commit rows in logical row order without cloning.
    pub fn iter_rows(&self) -> impl Iterator<Item = &SolvedCommitRow> {
        self.blocks.iter().flat_map(|b| b.rows.iter())
    }

    /// Folds per-block associative polynomial hashes across all chunks in `O(N/B)` time.
    pub fn commit_sequence_digest(&self) -> CommitSequenceDigest {
        let mut acc = CommitSequenceDigest::EMPTY;
        for block in &self.blocks {
            acc = acc.combine(block.block_hash);
        }
        acc
    }

    /// Number of lane-lifecycle segments retained across all blocks in this session.
    pub fn segment_count(&self) -> usize {
        self.blocks.iter().map(|b| b.segments.len()).sum()
    }

    /// Materializes sorted lane-lifecycle segments in logical row coordinates.
    pub fn segments(&self) -> Vec<LaneSegment> {
        let mut out = Vec::with_capacity(self.segment_count());
        for block in &self.blocks {
            for seg in &block.segments {
                out.push(LaneSegment {
                    start_row: (seg.start_vrow - self.row_origin) as u32,
                    end_row_excl: (seg.end_vrow_excl - self.row_origin) as u32,
                    column: seg.column,
                    color: seg.color,
                });
            }
        }
        out
    }

    /// Returns a cloned [`SolvedGraph`] view of this session for direct sparse
    /// `GPBG` v1 binary encoding without materializing dense per-row active lanes.
    pub fn to_solved_graph(&self) -> SolvedGraph {
        let mut rows = Vec::with_capacity(self.total_rows);
        for block in &self.blocks {
            rows.extend_from_slice(&block.rows);
        }
        SolvedGraph {
            rows,
            segments: self.segments(),
            width: if self.total_rows == 0 {
                0
            } else {
                self.max_lane.saturating_add(1)
            },
        }
    }

    /// Returns true if `lane` is active on `row_idx`, locating the block in
    /// `O(log(N/B))` and pruning backward block scans via `block_max_end`.
    pub fn is_lane_active_at(&self, row_idx: usize, lane: u32) -> bool {
        if row_idx >= self.total_rows {
            return false;
        }
        let target_vrow = self.row_origin + row_idx as i64;
        let Some(hi_block) = self.block_index_for_vrow(target_vrow) else {
            return false;
        };
        for b in (0..=hi_block).rev() {
            let block = &self.blocks[b];
            if block.block_max_end <= target_vrow {
                continue;
            }
            for seg in &block.segments {
                if seg.start_vrow > target_vrow {
                    break;
                }
                if seg.column == lane && seg.end_vrow_excl > target_vrow {
                    return true;
                }
            }
        }
        false
    }

    /// Returns `(active_lanes, active_lane_colors)` sorted by column at `row_idx`.
    pub fn active_lanes_at(&self, row_idx: usize) -> (Vec<u32>, Vec<u32>) {
        if row_idx >= self.total_rows {
            return (Vec::new(), Vec::new());
        }
        let target_vrow = self.row_origin + row_idx as i64;
        let Some(hi_block) = self.block_index_for_vrow(target_vrow) else {
            return (Vec::new(), Vec::new());
        };
        let mut active: Vec<(u32, u32)> = Vec::new();
        for b in (0..=hi_block).rev() {
            let block = &self.blocks[b];
            if block.block_max_end <= target_vrow {
                continue;
            }
            for seg in &block.segments {
                if seg.start_vrow > target_vrow {
                    break;
                }
                if seg.end_vrow_excl > target_vrow {
                    active.push((seg.column, seg.color));
                }
            }
        }
        active.sort_unstable_by_key(|&(col, _)| col);
        let mut lanes = Vec::with_capacity(active.len());
        let mut colors = Vec::with_capacity(active.len());
        for (col, color) in active {
            lanes.push(col);
            colors.push(color);
        }
        (lanes, colors)
    }

    /// Incrementally applies a converged [`PrefixSolveResult`] onto `prior` in
    /// `O(B + k + c + active_width + N/B)` worst-case time:
    /// - Rebuilds only the front blocks covering `0..(k + c)`.
    /// - Shares all untouched middle `Arc<GraphBlock>` chunks by reference even
    ///   when concurrent readers hold an `Arc<SolvedGraphSession>` clone.
    /// - Copy-on-write patches only the tail/origin blocks touched by truncation,
    ///   trimming truncated continuation segments to `child_row + 1` and dropping
    ///   orphaned merge segments on `to_lane`.
    ///
    /// Returns `Err(prior)` only on genuine tail-truncation layout conflicts
    /// (dead-first-parent inheritance or dangling-tail column-reuse collision),
    /// returning `prior` untouched so the caller can fall back to a full solve.
    pub fn apply_incremental_prefix(
        prior: Arc<Self>,
        new_handle: String,
        new_key: SessionKey,
        solved: PrefixSolveResult,
        new_metadata: SessionMetadata,
    ) -> Result<Self, Arc<Self>> {
        Self::apply_incremental_prefix_condensed(
            prior,
            new_handle,
            new_key,
            solved,
            new_metadata,
            None,
            None,
        )
    }

    /// Generalized counterpart to [`Self::apply_incremental_prefix`] that also
    /// supports replacing `0..solved.replaced_old_prefix`, maintaining exact
    /// per-block raw commit digests via [`CondensedFrontRawPatch`], and
    /// applying an optional [`CondensedTailPatch`] when `max_commits`
    /// truncation reshapes condensed tail spans.
    pub fn apply_incremental_prefix_condensed(
        prior: Arc<Self>,
        new_handle: String,
        new_key: SessionKey,
        solved: PrefixSolveResult,
        mut new_metadata: SessionMetadata,
        front_raw_patch: Option<CondensedFrontRawPatch>,
        tail_patch: Option<CondensedTailPatch>,
    ) -> Result<Self, Arc<Self>> {
        let k = solved.added_count;
        let r = solved.replaced_old_prefix;
        let c = solved.converged_at_old_row;
        let m_kept = solved.kept_suffix_end;
        let m = prior.total_rows;
        if r > c || c > m_kept || m_kept > m || solved.prefix_rows.len() != k + (c - r) {
            return Err(prior);
        }
        if let Some(tp) = tail_patch.as_ref() {
            if tp.tail_cut_old_row < c || tp.tail_cut_old_row > m || m_kept != m {
                return Err(prior);
            }
        }
        let delta: isize = (k as isize) - (r as isize);
        let effective_suffix_end = tail_patch.as_ref().map_or(m_kept, |tp| tp.tail_cut_old_row);
        let new_tail_len = tail_patch.as_ref().map_or(0, |tp| tp.tail_rows.len());
        let new_total = ((effective_suffix_end as isize + delta) as usize) + new_tail_len;
        let old_origin = prior.row_origin;
        let new_origin = old_origin - delta as i64;
        let c_vrow = old_origin + c as i64;
        let m_kept_vrow = old_origin + effective_suffix_end as i64;
        let new_window_end_vrow = m_kept_vrow + new_tail_len as i64;

        // 1. Check tail truncation (`m_kept < m` without a `tail_patch`): find
        //    every edge in `prior` crossing `m_kept` so edges whose target was
        //    dropped become dangling and their segments are trimmed or dropped cleanly.
        let pure_tail_trunc = tail_patch.is_none() && m_kept < m;
        let truncated_edges = if pure_tail_trunc {
            prior.crossing_edges_at(m_kept)
        } else {
            Vec::new()
        };

        // Map truncated continuation lanes -> trimmed end_vrow (`child_vrow + 1`),
        // and truncated merge spawns -> `(to_lane, child_vrow + 1)`.
        let mut trunc_cont_end: BTreeMap<u32, i64> = BTreeMap::new();
        let mut trunc_merge_spawns: BTreeSet<(u32, i64)> = BTreeSet::new();

        if pure_tail_trunc {
            // Track per-row conflict checks (deduplicated by child_row).
            let mut checked_rows: BTreeSet<usize> = BTreeSet::new();
            for edge in &truncated_edges {
                let child_vrow = old_origin + edge.child_row as i64;
                let Some(row) = prior.row(edge.child_row) else {
                    return Err(prior);
                };

                if edge.to_lane == row.lane {
                    let trimmed_end = child_vrow + 1;
                    trunc_cont_end
                        .entry(edge.to_lane)
                        .and_modify(|e| *e = (*e).max(trimmed_end))
                        .or_insert(trimmed_end);
                } else {
                    trunc_merge_spawns.insert((edge.to_lane, child_vrow + 1));
                }

                if edge.child_row >= c && checked_rows.insert(edge.child_row) {
                    // (a) Dead-first-parent inheritance check (`lane_solver.rs:L956`):
                    // If a non-mainline merge loses its first parent to truncation
                    // while a later parent stays in-window, a full solve lets that
                    // later parent inherit `row.lane`.
                    if !row.is_mainline {
                        let first_truncated = row.connections.first().is_some_and(|c0| {
                            !c0.is_dangling
                                && edge.child_row + (c0.to_row_offset as usize) >= m_kept
                        });
                        if first_truncated {
                            let later_survives = row.connections.iter().skip(1).any(|cn| {
                                !cn.is_dangling
                                    && edge.child_row + (cn.to_row_offset as usize) < m_kept
                            });
                            if later_survives {
                                return Err(prior);
                            }
                        }
                    }

                    // (b) Genuine dangling-tail column-reuse collision check
                    // (`lane_solver.rs:L568-L574`): turning `edge.child_row` into
                    // a dangling tail pads `alloc_until` to `child_row + 1`. Only
                    // collides if `row`'s segment did NOT already cover `child_row + 1`
                    // on `row.lane` (neither continuing in-window nor truncated on
                    // `row.lane`) yet another segment is active on `row.lane` at
                    // `child_row + 1`.
                    if edge.child_row + 1 < m_kept {
                        let has_same_lane_edge = row
                            .connections
                            .iter()
                            .any(|conn| !conn.is_dangling && conn.to_lane == row.lane);
                        if !has_same_lane_edge
                            && prior.is_lane_active_at(edge.child_row + 1, row.lane)
                        {
                            return Err(prior);
                        }
                    }
                }
            }
        }

        let tail_crossing_ends = tail_patch.as_ref().map(|tp| &tp.crossing_lane_ends);
        let adjusted_end_for_seg = |seg: &BlockLaneSegment| -> Option<i64> {
            if let Some(lane_ends) = tail_crossing_ends {
                if seg.end_vrow_excl <= m_kept_vrow {
                    return Some(seg.end_vrow_excl);
                }
                let offset = *lane_ends.get(&seg.column)?;
                if offset == 0 {
                    return None;
                }
                return Some(m_kept_vrow + offset as i64);
            }
            if !pure_tail_trunc || seg.end_vrow_excl <= m_kept_vrow {
                return Some(seg.end_vrow_excl);
            }
            if let Some(&new_end) = trunc_cont_end.get(&seg.column) {
                if new_end > seg.start_vrow {
                    return Some(new_end);
                }
            }
            if trunc_merge_spawns.contains(&(seg.column, seg.start_vrow)) {
                return None;
            }
            Some(m_kept_vrow)
        };

        // 2. Collect prior segments crossing `c_vrow` (with `start_vrow < c_vrow < end_vrow_excl`)
        //    and those starting exactly at `c_vrow` so prefix segments ending at `c_vrow`
        //    coalesce cleanly while prefix-originated truncated segments are suppressed.
        let mut crossing_c_end: BTreeMap<(u32, u32), i64> = BTreeMap::new();
        let mut starting_at_c: BTreeMap<(u32, u32), i64> = BTreeMap::new();
        if c < effective_suffix_end {
            if let Some(c_block_idx) = prior.block_index_for_vrow(c_vrow) {
                for b in (0..=c_block_idx).rev() {
                    let block = &prior.blocks[b];
                    if block.block_max_end <= c_vrow {
                        continue;
                    }
                    for seg in &block.segments {
                        if seg.start_vrow > c_vrow {
                            break;
                        }
                        if seg.end_vrow_excl <= c_vrow {
                            continue;
                        }
                        let Some(adj_end) = adjusted_end_for_seg(seg) else {
                            continue;
                        };
                        if adj_end <= c_vrow {
                            continue;
                        }
                        if seg.start_vrow < c_vrow {
                            crossing_c_end.insert((seg.column, seg.color), adj_end);
                        } else {
                            // `seg.start_vrow == c_vrow`
                            starting_at_c.insert((seg.column, seg.color), adj_end);
                        }
                    }
                }
            }
        }

        // 3. Extract prefix segments covering `[new_origin .. c_vrow)` and coalesce
        //    matching segments reaching `c_vrow`.
        let mut prefix_max_lane = 0u32;
        for row in &solved.prefix_rows {
            prefix_max_lane = prefix_max_lane.max(row.lane);
            for &l in &row.active_lanes {
                prefix_max_lane = prefix_max_lane.max(l);
            }
        }
        let raw_prefix_segs = extract_lane_segments(&solved.prefix_rows, prefix_max_lane);
        let mut absorbed_at_c: BTreeSet<(u32, u32)> = BTreeSet::new();
        let mut prefix_segments: Vec<BlockLaneSegment> = Vec::with_capacity(raw_prefix_segs.len());
        for seg in raw_prefix_segs {
            let start_vrow = new_origin + seg.start_row as i64;
            let mut end_vrow_excl = new_origin + seg.end_row_excl as i64;
            if end_vrow_excl == c_vrow {
                if let Some(&ext_end) = crossing_c_end.get(&(seg.column, seg.color)) {
                    end_vrow_excl = ext_end;
                } else if let Some(&ext_end) = starting_at_c.get(&(seg.column, seg.color)) {
                    end_vrow_excl = ext_end;
                    absorbed_at_c.insert((seg.column, seg.color));
                }
            }
            prefix_segments.push(BlockLaneSegment {
                start_vrow,
                end_vrow_excl,
                column: seg.column,
                color: seg.color,
            });
        }

        let compact_prefix: Vec<SolvedCommitRow> =
            solved.prefix_rows.into_iter().map(Into::into).collect();

        new_metadata.frontier = Some(solved.frontier);

        // Pre-validate straddling block raw-digest arithmetic before consuming `prior`.
        if let Some(patch) = front_raw_patch.as_ref() {
            if patch.new_front_emit_raw_indices.len() != compact_prefix.len() {
                return Err(prior);
            }
            let mut popped_raw = 0usize;
            for b in &prior.blocks {
                if b.end_vrow() <= c_vrow {
                    popped_raw += b.block_hash.len;
                } else {
                    if b.start_vrow < c_vrow && patch.old_head_raw_to_c.len() < popped_raw {
                        return Err(prior);
                    }
                    break;
                }
            }
        }
        if let Some(tp) = tail_patch.as_ref() {
            if tp.tail_emit_raw_indices.len() != tp.tail_rows.len() {
                return Err(prior);
            }
            let mut popped_tail_raw = 0usize;
            for b in prior.blocks.iter().rev() {
                if b.start_vrow >= m_kept_vrow {
                    popped_tail_raw += b.block_hash.len;
                } else {
                    if b.end_vrow() > m_kept_vrow && tp.old_tail_raw.len() < popped_tail_raw {
                        return Err(prior);
                    }
                    break;
                }
            }
        }

        // 4. Take ownership of `blocks` VecDeque if unshared, or clone only the
        //    `Arc<GraphBlock>` pointers (`O(N/B)`) so untouched middle blocks are
        //    shared by reference with concurrent readers.
        let mut new_blocks: VecDeque<Arc<GraphBlock>> = match Arc::try_unwrap(prior) {
            Ok(owned) => owned.blocks,
            Err(shared) => shared.blocks.clone(),
        };

        // 5. Tail truncation or replacement: drop blocks past `m_kept_vrow` and
        //    CoW-truncate the straddling tail block if needed.
        if pure_tail_trunc || tail_patch.is_some() {
            let mut popped_tail_raw = 0usize;
            while let Some(back) = new_blocks.back() {
                if back.start_vrow >= m_kept_vrow {
                    popped_tail_raw += back.block_hash.len;
                    new_blocks.pop_back();
                } else {
                    break;
                }
            }
            if let Some(back) = new_blocks.back() {
                if back.end_vrow() > m_kept_vrow {
                    let keep_len = (m_kept_vrow - back.start_vrow) as usize;
                    let mut cloned = (**back).clone();
                    cloned.rows.truncate(keep_len);
                    cloned.segments.retain(|s| s.start_vrow < m_kept_vrow);
                    cloned.span_edges.retain(|e| {
                        e.child_vrow < m_kept_vrow && e.target_vrow < new_window_end_vrow
                    });
                    if let Some(tp) = tail_patch.as_ref() {
                        let trimmed_raw_len = tp.old_tail_raw.len() - popped_tail_raw;
                        let trimmed_digest = CommitSequenceDigest::from_raw_commits(
                            &tp.old_tail_raw[..trimmed_raw_len],
                        );
                        cloned.block_hash = cloned
                            .block_hash
                            .strip_suffix(trimmed_digest)
                            .expect("pre-validated tail strip_suffix");
                        cloned.recompute_summaries(false);
                    } else {
                        cloned.recompute_summaries(true);
                    }
                    *new_blocks.back_mut().unwrap() = Arc::new(cloned);
                }
            }
        }

        // 6. Front replacement: drop blocks completely covered by `< c_vrow`,
        //    merge any straddling front block (or small adjacent front block)
        //    with `compact_prefix`, and pack full-sized chunks toward the back
        //    so repeated single-commit prepends stay `O(B + k + c)`.
        if c == effective_suffix_end {
            new_blocks.clear();
            let front_blocks = if let Some(patch) = front_raw_patch.as_ref() {
                partition_into_blocks_with_raw(
                    new_origin,
                    compact_prefix,
                    prefix_segments,
                    new_window_end_vrow,
                    true,
                    Some((&patch.new_front_raw, &patch.new_front_emit_raw_indices)),
                )
            } else {
                partition_into_blocks(
                    new_origin,
                    compact_prefix,
                    prefix_segments,
                    new_window_end_vrow,
                    true,
                )
            };
            for b in front_blocks.into_iter().rev() {
                new_blocks.push_front(b);
            }
        } else {
            let mut popped_front_raw = 0usize;
            while let Some(front) = new_blocks.front() {
                if front.end_vrow() <= c_vrow {
                    popped_front_raw += front.block_hash.len;
                    new_blocks.pop_front();
                } else {
                    break;
                }
            }

            let should_absorb_front = new_blocks.front().is_some_and(|front| {
                front.start_vrow < c_vrow
                    || !absorbed_at_c.is_empty()
                    || compact_prefix.len() + front.rows.len() <= GRAPH_BLOCK_TARGET_ROWS
            });

            if let Some(patch) = front_raw_patch.as_ref() {
                if should_absorb_front {
                    if let Some(front) = new_blocks.pop_front() {
                        let skip = (c_vrow - front.start_vrow).max(0) as usize;
                        let dropped_digest = CommitSequenceDigest::from_raw_commits(
                            &patch.old_head_raw_to_c[popped_front_raw..],
                        );
                        let surviving_digest = front
                            .block_hash
                            .strip_prefix(dropped_digest)
                            .expect("pre-validated front strip_prefix");
                        let surviving_rows = &front.rows[skip..];
                        let mut surviving_segs = Vec::new();
                        for seg in &front.segments {
                            if seg.start_vrow < c_vrow {
                                continue;
                            }
                            if seg.start_vrow == c_vrow
                                && absorbed_at_c.contains(&(seg.column, seg.color))
                            {
                                continue;
                            }
                            surviving_segs.push(*seg);
                        }

                        if compact_prefix.len() + surviving_rows.len() <= GRAPH_BLOCK_TARGET_ROWS {
                            let mut combined_rows = compact_prefix;
                            combined_rows.extend_from_slice(surviving_rows);
                            let mut combined_segs = prefix_segments;
                            combined_segs.extend(surviving_segs);
                            let combined_hash =
                                CommitSequenceDigest::from_raw_commits(&patch.new_front_raw)
                                    .combine(surviving_digest);
                            let merged = Arc::new(GraphBlock::build_with_hash(
                                new_origin,
                                combined_rows,
                                combined_segs,
                                new_window_end_vrow,
                                combined_hash,
                            ));
                            new_blocks.push_front(merged);
                        } else {
                            if !surviving_rows.is_empty() {
                                let trimmed = Arc::new(GraphBlock::build_with_hash(
                                    c_vrow,
                                    surviving_rows.to_vec(),
                                    surviving_segs,
                                    new_window_end_vrow,
                                    surviving_digest,
                                ));
                                new_blocks.push_front(trimmed);
                            }
                            let front_blocks = partition_into_blocks_with_raw(
                                new_origin,
                                compact_prefix,
                                prefix_segments,
                                new_window_end_vrow,
                                true,
                                Some((&patch.new_front_raw, &patch.new_front_emit_raw_indices)),
                            );
                            for b in front_blocks.into_iter().rev() {
                                new_blocks.push_front(b);
                            }
                        }
                    }
                } else {
                    let front_blocks = partition_into_blocks_with_raw(
                        new_origin,
                        compact_prefix,
                        prefix_segments,
                        new_window_end_vrow,
                        true,
                        Some((&patch.new_front_raw, &patch.new_front_emit_raw_indices)),
                    );
                    for b in front_blocks.into_iter().rev() {
                        new_blocks.push_front(b);
                    }
                }
            } else {
                let mut front_rows = compact_prefix;
                let mut front_segs = prefix_segments;
                if should_absorb_front {
                    if let Some(front) = new_blocks.pop_front() {
                        let skip = (c_vrow - front.start_vrow).max(0) as usize;
                        front_rows.extend_from_slice(&front.rows[skip..]);
                        for seg in &front.segments {
                            if seg.start_vrow < c_vrow {
                                continue;
                            }
                            if seg.start_vrow == c_vrow
                                && absorbed_at_c.contains(&(seg.column, seg.color))
                            {
                                continue;
                            }
                            front_segs.push(*seg);
                        }
                    }
                }
                let front_blocks = partition_into_blocks(
                    new_origin,
                    front_rows,
                    front_segs,
                    new_window_end_vrow,
                    true,
                );
                for b in front_blocks.into_iter().rev() {
                    new_blocks.push_front(b);
                }
            }
        }

        // 7. Apply tail-truncation / tail-replacement segment trims and patches
        //    via copy-on-write ONLY to the blocks actually touched.
        if pure_tail_trunc || tail_patch.is_some() {
            // 7a. Patch any block with a segment extending past `m_kept_vrow`.
            for b_idx in (0..new_blocks.len()).rev() {
                if new_blocks[b_idx].block_max_end <= m_kept_vrow {
                    continue;
                }
                let mut cloned = (*new_blocks[b_idx]).clone();
                let mut changed = false;
                let mut kept_segs = Vec::with_capacity(cloned.segments.len());
                for mut seg in cloned.segments.drain(..) {
                    if seg.end_vrow_excl > m_kept_vrow {
                        changed = true;
                        if let Some(adj_end) = adjusted_end_for_seg(&seg) {
                            if adj_end > seg.start_vrow {
                                seg.end_vrow_excl = adj_end;
                                kept_segs.push(seg);
                            }
                        }
                    } else {
                        kept_segs.push(seg);
                    }
                }
                cloned.segments = kept_segs;
                if changed {
                    cloned.recompute_summaries(false);
                    new_blocks[b_idx] = Arc::new(cloned);
                }
            }

            // 7b. Patch suffix rows whose connections were truncated (`child_row >= c`).
            if pure_tail_trunc {
                let mut patch_rows_by_block: BTreeMap<usize, Vec<i64>> = BTreeMap::new();
                for edge in &truncated_edges {
                    if edge.child_row >= c {
                        let child_vrow = old_origin + edge.child_row as i64;
                        let idx = new_blocks.partition_point(|b| b.start_vrow <= child_vrow);
                        if idx > 0 {
                            let b_idx = idx - 1;
                            if child_vrow < new_blocks[b_idx].end_vrow() {
                                patch_rows_by_block
                                    .entry(b_idx)
                                    .or_default()
                                    .push(child_vrow);
                            }
                        }
                    }
                }
                for (b_idx, mut child_vrows) in patch_rows_by_block {
                    child_vrows.sort_unstable();
                    child_vrows.dedup();
                    let mut cloned = (*new_blocks[b_idx]).clone();
                    let b_start = cloned.start_vrow;
                    for child_vrow in child_vrows {
                        let local_idx = (child_vrow - b_start) as usize;
                        let row = &mut cloned.rows[local_idx];
                        let lane = row.lane;
                        let color = row.color_index;
                        for conn in &mut row.connections {
                            if !conn.is_dangling
                                && child_vrow + conn.to_row_offset as i64 >= m_kept_vrow
                            {
                                conn.is_dangling = true;
                                conn.to_lane = lane;
                                conn.to_row_offset = 1;
                                conn.color_index = color;
                            }
                        }
                    }
                    cloned.span_edges.retain(|e| e.target_vrow < m_kept_vrow);
                    cloned.recompute_summaries(false);
                    new_blocks[b_idx] = Arc::new(cloned);
                }
            }

            // 7c. Append newly condensed tail blocks when `tail_patch` is present.
            if let Some(tp) = tail_patch {
                if !tp.tail_rows.is_empty() {
                    let tail_segs: Vec<BlockLaneSegment> = tp
                        .tail_segments
                        .into_iter()
                        .map(|s| BlockLaneSegment {
                            start_vrow: m_kept_vrow + s.start_row as i64,
                            end_vrow_excl: m_kept_vrow + s.end_row_excl as i64,
                            column: s.column,
                            color: s.color,
                        })
                        .collect();
                    let tail_blocks = partition_into_blocks_with_raw(
                        m_kept_vrow,
                        tp.tail_rows,
                        tail_segs,
                        new_window_end_vrow,
                        false,
                        Some((&tp.new_tail_raw, &tp.tail_emit_raw_indices)),
                    );
                    for b in tail_blocks {
                        new_blocks.push_back(b);
                    }
                }
            }
        }

        let max_lane = new_blocks
            .iter()
            .map(|b| b.block_max_lane)
            .max()
            .unwrap_or(0);
        let approx_bytes = Self::compute_approx_bytes(&new_blocks, &new_metadata);

        Ok(Self {
            handle: new_handle,
            key: new_key,
            max_lane,
            approx_bytes,
            metadata: new_metadata,
            blocks: new_blocks,
            row_origin: new_origin,
            total_rows: new_total,
        })
    }

    /// Returns every non-dangling edge with `child_row < start_row && target_row >= start_row`,
    /// ordered by `(child_row, target_row, from_lane, to_lane)`.
    pub fn crossing_edges_at(&self, start_row: usize) -> Vec<CrossingEdge> {
        let total = self.total_rows;
        if start_row == 0 || start_row >= total {
            return Vec::new();
        }

        let start_vrow = self.row_origin + start_row as i64;
        let prev_vrow = start_vrow - 1;
        let Some(hi_block) = self.block_index_for_vrow(prev_vrow) else {
            return Vec::new();
        };

        let mut result = Vec::new();
        // 1. Multi-row edges (`to_row_offset > 1`) starting strictly above `start_row`,
        //    pruning blocks whose `block_max_target < start_vrow` in O(1).
        for b in (0..=hi_block).rev() {
            let block = &self.blocks[b];
            if block.block_max_target < start_vrow {
                continue;
            }
            for edge in &block.span_edges {
                if edge.child_vrow >= start_vrow {
                    break;
                }
                if edge.target_vrow >= start_vrow {
                    result.push(CrossingEdge {
                        child_row: (edge.child_vrow - self.row_origin) as usize,
                        target_row: (edge.target_vrow - self.row_origin) as usize,
                        from_lane: edge.from_lane,
                        to_lane: edge.to_lane,
                        color_index: edge.color_index,
                        is_merge: edge.is_merge,
                    });
                }
            }
        }

        // 2. Unit edges (`to_row_offset == 1`) from `start_row - 1` landing on `start_row`.
        let prev_block = &self.blocks[hi_block];
        let prev_row = &prev_block.rows[(prev_vrow - prev_block.start_vrow) as usize];
        let prev = start_row - 1;
        for conn in &prev_row.connections {
            if !conn.is_dangling && conn.to_row_offset == 1 {
                result.push(CrossingEdge {
                    child_row: prev,
                    target_row: start_row,
                    from_lane: conn.from_lane,
                    to_lane: conn.to_lane,
                    color_index: conn.color_index,
                    is_merge: conn.is_merge,
                });
            }
        }

        result.sort_unstable_by_key(|e| (e.child_row, e.target_row, e.from_lane, e.to_lane));
        result
    }

    /// Returns every non-dangling edge crossing either boundary of `[start_row .. end_row)`:
    /// - all top-crossing edges (`child_row < start_row && target_row >= start_row`), and
    /// - all bottom-exiting long (`target_row - child_row > LONG_EDGE_LOOKBACK_ROWS`) or
    ///   closing (`!is_merge && from_lane != to_lane`) edges with
    ///   `start_row <= child_row < end_row && target_row >= end_row`.
    ///
    /// Uses per-block `span_edges` and `block_max_target` summaries and returns
    /// results sorted deterministically by `(child_row, target_row, from_lane, to_lane)`.
    pub fn crossing_edges_for_slice(&self, start_row: usize, end_row: usize) -> Vec<CrossingEdge> {
        let total = self.total_rows;
        let start = start_row.min(total);
        let end = end_row.min(total);
        if start >= end {
            return Vec::new();
        }

        let mut result = self.crossing_edges_at(start);

        if end < total {
            let start_vrow = self.row_origin + start as i64;
            let end_vrow = self.row_origin + end as i64;
            if let (Some(lo_block), Some(hi_block)) = (
                self.block_index_for_vrow(start_vrow),
                self.block_index_for_vrow(end_vrow - 1),
            ) {
                for b in lo_block..=hi_block {
                    let block = &self.blocks[b];
                    if block.block_max_target < end_vrow {
                        continue;
                    }
                    for edge in &block.span_edges {
                        if edge.child_vrow < start_vrow {
                            continue;
                        }
                        if edge.child_vrow >= end_vrow {
                            break;
                        }
                        if edge.target_vrow >= end_vrow {
                            let span = (edge.target_vrow - edge.child_vrow) as usize;
                            let is_long = span > LONG_EDGE_LOOKBACK_ROWS;
                            let is_closing = !edge.is_merge && edge.from_lane != edge.to_lane;
                            if is_long || is_closing {
                                result.push(CrossingEdge {
                                    child_row: (edge.child_vrow - self.row_origin) as usize,
                                    target_row: (edge.target_vrow - self.row_origin) as usize,
                                    from_lane: edge.from_lane,
                                    to_lane: edge.to_lane,
                                    color_index: edge.color_index,
                                    is_merge: edge.is_merge,
                                });
                            }
                        }
                    }
                }
            }
            result.sort_unstable_by_key(|e| (e.child_row, e.target_row, e.from_lane, e.to_lane));
        }

        result
    }

    /// Extracts `[start_row .. start_row + count]` with boundary active-lane state
    /// and crossing edges without mutating any solved lane or offset.
    ///
    /// Locates the target block in `O(log(N/B))` and prunes backward segment scans
    /// via per-block `block_max_end` summaries, materializing active lanes only
    /// for `[start - 1 .. end)`.
    pub fn slice(&self, start_row: usize, count: usize) -> CommitGraphSlice {
        let total_rows = self.total_rows;
        let start = start_row.min(total_rows);
        let end = start.saturating_add(count).min(total_rows);
        let need_boundary = start > 0 && start < total_rows;
        let query_start = if need_boundary { start - 1 } else { start };
        let span_len = end.saturating_sub(query_start);

        let mut boundary_active_lanes = Vec::new();
        let mut boundary_active_lane_colors = Vec::new();
        let mut rows = Vec::with_capacity(end.saturating_sub(start));

        if span_len > 0 {
            let query_start_vrow = self.row_origin + query_start as i64;
            let end_vrow = self.row_origin + end as i64;

            // Collect all segments overlapping `[query_start_vrow, end_vrow)`.
            let mut local_segs: Vec<BlockLaneSegment> = Vec::new();
            if let Some(hi_block) = self.block_index_for_vrow(end_vrow - 1) {
                for b in (0..=hi_block).rev() {
                    let block = &self.blocks[b];
                    if block.block_max_end <= query_start_vrow {
                        continue;
                    }
                    for seg in &block.segments {
                        if seg.start_vrow >= end_vrow {
                            break;
                        }
                        if seg.end_vrow_excl > query_start_vrow {
                            local_segs.push(*seg);
                        }
                    }
                }
            }

            const NONE_SEG: usize = usize::MAX;
            let mut start_head = vec![NONE_SEG; span_len + 1];
            let mut start_next = vec![NONE_SEG; local_segs.len()];
            let mut end_head = vec![NONE_SEG; span_len + 1];
            let mut end_next = vec![NONE_SEG; local_segs.len()];
            let mut max_col = 0usize;
            for (s, seg) in local_segs.iter().enumerate() {
                let s_rel = (seg.start_vrow - query_start_vrow).max(0) as usize;
                let e_rel = (seg.end_vrow_excl.min(end_vrow) - query_start_vrow).max(0) as usize;
                if s_rel < e_rel {
                    start_next[s] = start_head[s_rel];
                    start_head[s_rel] = s;
                    end_next[s] = end_head[e_rel];
                    end_head[e_rel] = s;
                    max_col = max_col.max(seg.column as usize);
                }
            }

            // Maintain an O(1) sequential block cursor for rows in `[start .. end)`.
            let mut cur_block = if start < end {
                self.block_index_for_vrow(self.row_origin + start as i64)
                    .unwrap_or(0)
            } else {
                0
            };
            let mut cur_offset = if start < end {
                ((self.row_origin + start as i64) - self.blocks[cur_block].start_vrow) as usize
            } else {
                0
            };

            let dense_width = max_col + 1;
            if dense_width <= 4096 {
                const INACTIVE_COL: u32 = u32::MAX;
                let mut active_color = vec![INACTIVE_COL; dense_width];
                let mut active_count = 0usize;

                for rel in 0..span_len {
                    let mut s = end_head[rel];
                    while s != NONE_SEG {
                        let col = local_segs[s].column as usize;
                        if active_color[col] != INACTIVE_COL {
                            active_color[col] = INACTIVE_COL;
                            active_count -= 1;
                        }
                        s = end_next[s];
                    }
                    let mut s = start_head[rel];
                    while s != NONE_SEG {
                        let col = local_segs[s].column as usize;
                        if active_color[col] == INACTIVE_COL {
                            active_count += 1;
                        }
                        active_color[col] = local_segs[s].color;
                        s = start_next[s];
                    }

                    let mut active_lanes = Vec::with_capacity(active_count);
                    let mut active_lane_colors = Vec::with_capacity(active_count);
                    for (col, &lane_color) in active_color.iter().enumerate() {
                        if lane_color != INACTIVE_COL {
                            active_lanes.push(col as u32);
                            active_lane_colors.push(lane_color);
                        }
                    }

                    if need_boundary && rel == 0 {
                        boundary_active_lanes = active_lanes;
                        boundary_active_lane_colors = active_lane_colors;
                    } else {
                        let block = &self.blocks[cur_block];
                        rows.push(
                            block.rows[cur_offset].to_visual_row(active_lanes, active_lane_colors),
                        );
                        cur_offset += 1;
                        if cur_offset == block.rows.len() {
                            cur_block += 1;
                            cur_offset = 0;
                        }
                    }
                }
            } else {
                let mut active: BTreeMap<u32, u32> = BTreeMap::new();
                for rel in 0..span_len {
                    let mut s = end_head[rel];
                    while s != NONE_SEG {
                        active.remove(&local_segs[s].column);
                        s = end_next[s];
                    }
                    let mut s = start_head[rel];
                    while s != NONE_SEG {
                        active.insert(local_segs[s].column, local_segs[s].color);
                        s = start_next[s];
                    }

                    let mut active_lanes = Vec::with_capacity(active.len());
                    let mut active_lane_colors = Vec::with_capacity(active.len());
                    for (&col, &lane_color) in &active {
                        active_lanes.push(col);
                        active_lane_colors.push(lane_color);
                    }

                    if need_boundary && rel == 0 {
                        boundary_active_lanes = active_lanes;
                        boundary_active_lane_colors = active_lane_colors;
                    } else {
                        let block = &self.blocks[cur_block];
                        rows.push(
                            block.rows[cur_offset].to_visual_row(active_lanes, active_lane_colors),
                        );
                        cur_offset += 1;
                        if cur_offset == block.rows.len() {
                            cur_block += 1;
                            cur_offset = 0;
                        }
                    }
                }
            }
        }

        let crossing_edges = self.crossing_edges_for_slice(start, end);
        CommitGraphSlice {
            handle: self.handle.clone(),
            start_row: start,
            total_rows,
            max_lane: self.max_lane,
            rows,
            boundary_active_lanes,
            boundary_active_lane_colors,
            crossing_edges,
        }
    }
}

struct CacheEntry {
    key: SessionKey,
    session: Arc<SolvedGraphSession>,
}

/// Bounded LRU cache of solved commit-graph sessions.
///
/// Ordered oldest-first (front = least recently used, back = most recently used).
/// With `MAX_CACHED_GRAPH_SESSIONS <= 4`, linear scans over the `VecDeque` are
/// cache-line-local and avoid secondary index bookkeeping bugs.
pub struct GraphSessionCache {
    max_sessions: usize,
    max_bytes: usize,
    total_bytes: usize,
    entries: VecDeque<CacheEntry>,
}

static HANDLE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Allocates the next unique session handle identifier.
pub fn next_session_handle() -> String {
    let id = HANDLE_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("gh-{id}")
}

impl GraphSessionCache {
    pub fn new(max_sessions: usize, max_bytes: usize) -> Self {
        Self {
            max_sessions: max_sessions.max(1),
            max_bytes: max_bytes.max(1),
            total_bytes: 0,
            entries: VecDeque::with_capacity(max_sessions.max(1)),
        }
    }

    /// Stores a solved graph, replacing any prior session for the same `(repo_path, view_key)`
    /// and evicting least-recently-used entries until entry and memory caps hold.
    pub fn insert(
        &mut self,
        key: SessionKey,
        rows: Vec<VisualCommitRow>,
    ) -> Arc<SolvedGraphSession> {
        self.insert_with_metadata(key, rows, SessionMetadata::default())
    }

    /// Stores a solved graph with unified [`SessionMetadata`].
    pub fn insert_with_metadata(
        &mut self,
        key: SessionKey,
        rows: Vec<VisualCommitRow>,
        metadata: SessionMetadata,
    ) -> Arc<SolvedGraphSession> {
        let session = SolvedGraphSession::with_metadata(next_session_handle(), key, rows, metadata);
        self.insert_session(session)
    }

    /// Stores a compact [`SolvedGraph`] directly without materializing dense
    /// per-row active-lane vectors, enforcing LRU and byte caps.
    pub fn insert_solved(
        &mut self,
        key: SessionKey,
        graph: SolvedGraph,
    ) -> Arc<SolvedGraphSession> {
        self.insert_solved_with_metadata(key, graph, SessionMetadata::default())
    }

    /// Stores a compact [`SolvedGraph`] with unified [`SessionMetadata`]
    /// directly without materializing dense per-row active-lane vectors.
    pub fn insert_solved_with_metadata(
        &mut self,
        key: SessionKey,
        graph: SolvedGraph,
        metadata: SessionMetadata,
    ) -> Arc<SolvedGraphSession> {
        let session = SolvedGraphSession::from_solved_graph_with_metadata(
            next_session_handle(),
            key,
            graph,
            metadata,
        );
        self.insert_session(session)
    }

    /// Stores a pre-built [`SolvedGraphSession`], strictly enforcing
    /// `max_sessions` and `max_bytes`. If a single session exceeds `max_bytes`,
    /// it is returned for immediate slicing without being retained in the cache.
    pub fn insert_session(&mut self, session: SolvedGraphSession) -> Arc<SolvedGraphSession> {
        let key = session.key.clone();
        // Replace stale sessions for the same repo + view so reloads never leak handles.
        self.remove_where(|e| e.key.repo_path == key.repo_path && e.key.view_key == key.view_key);

        let session = Arc::new(session);
        let incoming_bytes = session.approx_bytes;
        if incoming_bytes > self.max_bytes {
            return session;
        }

        while self.entries.len() >= self.max_sessions
            || (!self.entries.is_empty()
                && self.total_bytes.saturating_add(incoming_bytes) > self.max_bytes)
        {
            if let Some(evicted) = self.entries.pop_front() {
                self.total_bytes = self
                    .total_bytes
                    .saturating_sub(evicted.session.approx_bytes);
            } else {
                break;
            }
        }

        self.total_bytes = self.total_bytes.saturating_add(incoming_bytes);
        self.entries.push_back(CacheEntry {
            key,
            session: Arc::clone(&session),
        });
        session
    }

    /// Removes a session by handle (e.g. before an in-place incremental update
    /// so `Arc::try_unwrap` can move suffix rows without cloning).
    pub fn remove_by_handle(&mut self, handle: &str) -> Option<Arc<SolvedGraphSession>> {
        let pos = self
            .entries
            .iter()
            .position(|e| e.session.handle == handle)?;
        let evicted = self.entries.remove(pos)?;
        self.total_bytes = self
            .total_bytes
            .saturating_sub(evicted.session.approx_bytes);
        Some(evicted.session)
    }

    /// Looks up a session by handle and marks it most recently used.
    pub fn get_by_handle(&mut self, handle: &str) -> Option<Arc<SolvedGraphSession>> {
        let pos = self
            .entries
            .iter()
            .position(|e| e.session.handle == handle)?;
        let entry = self.entries.remove(pos)?;
        let session = Arc::clone(&entry.session);
        self.entries.push_back(entry);
        Some(session)
    }

    /// Looks up a session by `(repo_path, view_key, graph_token)` and touches its recency.
    /// Used by `unchanged` / `window_unchanged` reloads to reuse the cached session without
    /// re-solving or churning the cache.
    pub fn touch_by_token(
        &mut self,
        repo_path: &str,
        view_key: u64,
        graph_token: &str,
    ) -> Option<Arc<SolvedGraphSession>> {
        let pos = self.entries.iter().position(|e| {
            e.key.repo_path == repo_path
                && e.key.view_key == view_key
                && e.key.graph_token.as_deref() == Some(graph_token)
        })?;
        let entry = self.entries.remove(pos)?;
        let session = Arc::clone(&entry.session);
        self.entries.push_back(entry);
        Some(session)
    }

    /// Updates the stored `graph_token` (and optional `tip_ids`) for a session
    /// after a `window_unchanged` reload (same rows, moved refs) in O(1) without
    /// re-solving or cloning the row buffer.
    pub fn update_token_for_view(
        &mut self,
        repo_path: &str,
        view_key: u64,
        old_token: &str,
        new_token: Option<String>,
    ) -> Option<String> {
        self.update_token_and_tips_for_view(repo_path, view_key, old_token, new_token, None)
    }

    /// Updates `graph_token` and optionally refreshes `tip_ids` on an unshared
    /// session after a `window_unchanged` reload.
    pub fn update_token_and_tips_for_view(
        &mut self,
        repo_path: &str,
        view_key: u64,
        old_token: &str,
        new_token: Option<String>,
        new_tips: Option<Vec<String>>,
    ) -> Option<String> {
        let pos = self.entries.iter().position(|e| {
            e.key.repo_path == repo_path
                && e.key.view_key == view_key
                && e.key.graph_token.as_deref() == Some(old_token)
        })?;
        let mut entry = self.entries.remove(pos)?;
        let handle = entry.session.handle.clone();
        entry.key.graph_token = new_token.clone();
        if let Some(session_mut) = Arc::get_mut(&mut entry.session) {
            session_mut.key.graph_token = new_token;
            if let Some(tips) = new_tips {
                let old_meta = session_mut.metadata.approx_heap_bytes();
                session_mut.metadata.tip_ids = tips;
                let new_meta = session_mut.metadata.approx_heap_bytes();
                let old_bytes = session_mut.approx_bytes;
                session_mut.approx_bytes =
                    old_bytes.saturating_sub(old_meta).saturating_add(new_meta);
                self.total_bytes = self
                    .total_bytes
                    .saturating_sub(old_bytes)
                    .saturating_add(session_mut.approx_bytes);
            }
        }
        self.entries.push_back(entry);
        Some(handle)
    }

    /// Evicts all sessions belonging to `repo_path` (e.g., on repo close).
    pub fn evict_repo(&mut self, repo_path: &str) -> usize {
        self.remove_where(|e| e.key.repo_path == repo_path)
    }

    /// Number of retained sessions.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Approximate total heap bytes retained across all cached sessions.
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Total solved commit rows retained across all cached sessions.
    pub fn total_rows(&self) -> usize {
        self.entries.iter().map(|e| e.session.len()).sum()
    }

    fn remove_where(&mut self, mut predicate: impl FnMut(&CacheEntry) -> bool) -> usize {
        let mut removed = 0usize;
        let mut idx = 0usize;
        while idx < self.entries.len() {
            if predicate(&self.entries[idx]) {
                if let Some(evicted) = self.entries.remove(idx) {
                    self.total_bytes = self
                        .total_bytes
                        .saturating_sub(evicted.session.approx_bytes);
                    removed += 1;
                }
            } else {
                idx += 1;
            }
        }
        removed
    }
}

static GLOBAL_GRAPH_CACHE: OnceLock<Mutex<GraphSessionCache>> = OnceLock::new();

/// Process-wide bounded LRU cache of solved commit-graph sessions.
pub fn global_graph_cache() -> &'static Mutex<GraphSessionCache> {
    GLOBAL_GRAPH_CACHE.get_or_init(|| {
        Mutex::new(GraphSessionCache::new(
            MAX_CACHED_GRAPH_SESSIONS,
            MAX_CACHED_GRAPH_BYTES,
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyzer::CommitFilter;
    use crate::commands::{assemble_commit_graph, GraphNotes};
    use crate::graph::RawCommitNode;

    fn make_raw(n: usize, parents: Vec<String>) -> RawCommitNode {
        RawCommitNode {
            id: format!("{n:040x}"),
            parent_ids: parents,
            timestamp: 1_700_000_000 + n as i64,
            author_name: "Ada Lovelace".to_string(),
            author_email: "ada@example.com".to_string(),
            summary: format!("commit {n}"),
        }
    }

    /// Builds a 5,000-row multi-branch graph with:
    /// - regular side-branch merges every 12 commits,
    /// - long-span merges spanning hundreds of rows (e.g., 400 and 1,500 rows),
    /// - dangling stubs whose parents lie outside the window.
    fn multi_branch_5k_history() -> Vec<RawCommitNode> {
        let count = 5_000usize;
        let mut commits = Vec::with_capacity(count);
        let mut i = 0usize;
        while i < count {
            let remaining = count - i;
            if i == 100 && remaining > 1_600 {
                // Long-span merge connecting row 100 to row 1,600.
                commits.push(make_raw(
                    i,
                    vec![format!("{:040x}", i + 1), format!("{:040x}", i + 1_500)],
                ));
                i += 1;
            } else if i == 1_200 && remaining > 500 {
                // Medium-long-span merge connecting row 1,200 to row 1,650.
                commits.push(make_raw(
                    i,
                    vec![format!("{:040x}", i + 1), format!("{:040x}", i + 450)],
                ));
                i += 1;
            } else if i % 250 == 17 && remaining > 1 {
                // Dangling stub parent outside the window alongside a live first parent.
                commits.push(make_raw(
                    i,
                    vec![format!("{:040x}", i + 1), format!("ghost-{i:034x}")],
                ));
                i += 1;
            } else if remaining > 5 && i.is_multiple_of(12) {
                // Merge of a 3-commit side branch.
                commits.push(make_raw(
                    i,
                    vec![format!("{:040x}", i + 4), format!("{:040x}", i + 1)],
                ));
                commits.push(make_raw(i + 1, vec![format!("{:040x}", i + 2)]));
                commits.push(make_raw(i + 2, vec![format!("{:040x}", i + 3)]));
                commits.push(make_raw(i + 3, vec![format!("{:040x}", i + 4)]));
                i += 4;
            } else {
                let parents = if i + 1 < count {
                    vec![format!("{:040x}", i + 1)]
                } else {
                    // Window-cut dangling tail at the very bottom.
                    vec!["out-of-window-parent".to_string()]
                };
                commits.push(make_raw(i, parents));
                i += 1;
            }
        }
        commits.truncate(count);
        commits
    }

    #[test]
    fn viewport_slice_matches_full_assemble_commit_graph_at_arbitrary_offsets() {
        let raw = multi_branch_5k_history();
        let full = assemble_commit_graph(
            raw,
            5_000,
            &CommitFilter::default(),
            Vec::new(),
            Some("main"),
            Some(format!("{:040x}", 0usize)),
            GraphNotes::default(),
        );
        assert_eq!(full.rows.len(), 5_000);

        let session = SolvedGraphSession::new(
            "gh-parity".to_string(),
            SessionKey {
                repo_path: "/repo/parity".to_string(),
                view_key: 42,
                graph_token: Some("tok-1".to_string()),
            },
            full.rows.clone(),
        );

        // Offsets covering start, across the 1,500-row long merge, across dangling stubs,
        // mid-history, and the tail boundary.
        let offsets = [
            0usize, 1, 99, 100, 101, 250, 750, 1_200, 1_400, 1_600, 3_333, 4_850, 4_999,
        ];
        let slice_len = 250usize;

        for start in offsets {
            let slice = session.slice(start, slice_len);
            let expected_end = (start + slice_len).min(full.rows.len());
            assert_eq!(slice.start_row, start);
            assert_eq!(slice.total_rows, full.rows.len());
            assert_eq!(slice.rows.len(), expected_end - start);

            // Every sliced row, active lane, active lane color, and connection matches full output.
            for (offset, row) in slice.rows.iter().enumerate() {
                assert_eq!(
                    row,
                    &full.rows[start + offset],
                    "row mismatch at start={start}, offset={offset}"
                );
            }

            // Boundary active lanes match the row immediately above `start`.
            if start > 0 {
                assert_eq!(
                    slice.boundary_active_lanes,
                    full.rows[start - 1].active_lanes
                );
                assert_eq!(
                    slice.boundary_active_lane_colors,
                    full.rows[start - 1].active_lane_colors
                );
            } else {
                assert!(slice.boundary_active_lanes.is_empty());
                assert!(slice.boundary_active_lane_colors.is_empty());
            }

            // Independently compute every non-dangling edge crossing the top boundary
            // (`child < start && target >= start`) plus bottom-exiting long or closing edges
            // (`start <= child < expected_end && target >= expected_end`).
            let mut expected_crossing = Vec::new();
            for (child, row) in full.rows.iter().enumerate().take(expected_end) {
                for conn in &row.connections {
                    if conn.is_dangling {
                        continue;
                    }
                    let offset = conn.to_row_offset as usize;
                    let target = child + offset;
                    if target >= full.rows.len() {
                        continue;
                    }
                    let is_top_crossing = child < start && target >= start;
                    let is_bottom_exiting = child >= start
                        && target >= expected_end
                        && offset > 1
                        && (offset > LONG_EDGE_LOOKBACK_ROWS
                            || (!conn.is_merge && conn.from_lane != conn.to_lane));
                    if is_top_crossing || is_bottom_exiting {
                        expected_crossing.push(CrossingEdge {
                            child_row: child,
                            target_row: target,
                            from_lane: conn.from_lane,
                            to_lane: conn.to_lane,
                            color_index: conn.color_index,
                            is_merge: conn.is_merge,
                        });
                    }
                }
            }
            expected_crossing
                .sort_unstable_by_key(|e| (e.child_row, e.target_row, e.from_lane, e.to_lane));
            assert_eq!(
                slice.crossing_edges, expected_crossing,
                "crossing edges mismatch at start={start}"
            );
        }

        // Verify the 1,500-row merge (child 100 -> target 1,600) is present when sliced at row 750.
        let mid = session.slice(750, 250);
        assert!(
            mid.crossing_edges
                .iter()
                .any(|e| e.child_row == 100 && e.target_row == 1_600),
            "expected long-span merge edge 100 -> 1600 to appear in crossing_edges at start=750"
        );
    }

    #[test]
    fn cache_enforces_lru_entry_cap_and_repo_eviction() {
        let mut cache = GraphSessionCache::new(2, 64 * 1024 * 1024);
        let make_rows = |id: &str| {
            assemble_commit_graph(
                vec![make_raw(1, vec![])],
                10,
                &CommitFilter::default(),
                Vec::new(),
                Some(id),
                None,
                GraphNotes::default(),
            )
            .rows
        };

        let s1 = cache.insert(
            SessionKey {
                repo_path: "/r/1".into(),
                view_key: 1,
                graph_token: Some("t1".into()),
            },
            make_rows("1"),
        );
        let s2 = cache.insert(
            SessionKey {
                repo_path: "/r/2".into(),
                view_key: 2,
                graph_token: Some("t2".into()),
            },
            make_rows("2"),
        );
        assert_eq!(cache.len(), 2);

        // Touch s1 so s2 becomes the LRU victim.
        assert!(cache.get_by_handle(&s1.handle).is_some());

        let s3 = cache.insert(
            SessionKey {
                repo_path: "/r/3".into(),
                view_key: 3,
                graph_token: Some("t3".into()),
            },
            make_rows("3"),
        );
        assert_eq!(cache.len(), 2);
        assert!(
            cache.get_by_handle(&s2.handle).is_none(),
            "s2 should be LRU-evicted"
        );
        assert!(cache.get_by_handle(&s1.handle).is_some());
        assert!(cache.get_by_handle(&s3.handle).is_some());

        assert_eq!(cache.evict_repo("/r/1"), 1);
        assert!(cache.get_by_handle(&s1.handle).is_none());
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn from_solved_graph_matches_dense_slices_and_reduces_approx_bytes() {
        // Build a 600-commit multi-branch graph with frequent side branches so
        // dense active_lanes vectors are non-trivial.
        let mut commits = Vec::with_capacity(600);
        let mut next = 600usize;
        while next > 0 && commits.len() < 600 {
            if next > 5 && next.is_multiple_of(8) {
                commits.push(make_raw(
                    next,
                    vec![format!("{:040x}", next - 4), format!("{:040x}", next - 1)],
                ));
                commits.push(make_raw(next - 1, vec![format!("{:040x}", next - 2)]));
                commits.push(make_raw(next - 2, vec![format!("{:040x}", next - 3)]));
                commits.push(make_raw(next - 3, vec![format!("{:040x}", next - 4)]));
                next -= 4;
            } else {
                let parents = if next > 1 {
                    vec![format!("{:040x}", next - 1)]
                } else {
                    Vec::new()
                };
                commits.push(make_raw(next, parents));
                next -= 1;
            }
        }
        let solved = crate::graph::LaneSolver::new(12).solve_sparse(commits);
        let dense_rows = solved.to_visual_rows();

        // Compute what dense storage alone would have cost for active_lanes + active_lane_colors.
        let dense_lane_bytes: usize = dense_rows
            .iter()
            .map(|r| {
                r.active_lanes.capacity() * std::mem::size_of::<u32>()
                    + r.active_lane_colors.capacity() * std::mem::size_of::<u32>()
                    + 2 * std::mem::size_of::<Vec<u32>>()
            })
            .sum();

        let key = SessionKey {
            repo_path: "/r/sparse".into(),
            view_key: 42,
            graph_token: Some("tok-sparse".into()),
        };
        let from_dense = SolvedGraphSession::new("h-cmp".into(), key.clone(), dense_rows.clone());
        let from_sparse = SolvedGraphSession::from_solved_graph("h-cmp".into(), key, solved);

        assert_eq!(from_sparse.approx_bytes, from_dense.approx_bytes);
        assert_eq!(from_sparse.segment_count(), from_dense.segment_count());
        let sparse_seg_bytes = from_sparse.segment_count()
            * (std::mem::size_of::<LaneSegment>() + std::mem::size_of::<u32>());
        assert!(
            sparse_seg_bytes < dense_lane_bytes,
            "sparse segments ({sparse_seg_bytes} B) should use less memory than dense per-row active lanes ({dense_lane_bytes} B)"
        );

        for start in [0, 1, 77, 250, 599] {
            let s_sparse = from_sparse.slice(start, 64);
            let s_dense = from_dense.slice(start, 64);
            assert_eq!(s_sparse, s_dense, "slice mismatch at start={start}");
            for (idx, row) in s_sparse.rows.iter().enumerate() {
                assert_eq!(row, &dense_rows[start + idx]);
            }
        }
    }

    #[test]
    fn commit_sequence_digest_is_associative_and_matches_window_key_with_digest() {
        let raw: Vec<RawCommitNode> = (0..700)
            .map(|i| {
                let parents = if i + 1 < 700 {
                    vec![format!("{:040x}", i + 1)]
                } else {
                    Vec::new()
                };
                make_raw(i, parents)
            })
            .collect();

        // Direct digest over the entire slice vs. arbitrary 2-way and 3-way splits.
        let full = CommitSequenceDigest::from_raw_commits(&raw);
        for split in [0usize, 1, 17, 128, 255, 256, 257, 511, 512, 699, 700] {
            let left = CommitSequenceDigest::from_raw_commits(&raw[..split]);
            let right = CommitSequenceDigest::from_raw_commits(&raw[split..]);
            assert_eq!(
                left.combine(right),
                full,
                "2-way associativity failed at split={split}"
            );
        }
        let tri = CommitSequenceDigest::from_raw_commits(&raw[..13])
            .combine(CommitSequenceDigest::from_raw_commits(&raw[13..389]))
            .combine(CommitSequenceDigest::from_raw_commits(&raw[389..]));
        assert_eq!(tri, full, "3-way associativity failed");

        // Bit-for-bit parity between `window_key_with_digest` (raw nodes) and
        // `window_key_from_session` (chunked GraphBlock digests), with and without probe_tail.
        let solved = crate::graph::LaneSolver::new(8).solve_sparse(raw.clone());
        let mut session = SolvedGraphSession::from_solved_graph(
            "gh-digest".into(),
            SessionKey {
                repo_path: "/r/digest".into(),
                view_key: 7,
                graph_token: None,
            },
            solved,
        );
        assert!(session.block_count() >= 3);
        assert_eq!(session.commit_sequence_digest(), full);

        let probe_node = make_raw(700, Vec::new());
        for probe_tail in [None, Some(probe_node)] {
            session.metadata.probe_tail = probe_tail.clone();
            let mut raw_with_probe = raw.clone();
            if let Some(probe) = probe_tail.as_ref() {
                raw_with_probe.push(probe.clone());
            }
            let raw_key = window_key_with_digest(
                &raw_with_probe,
                &[],
                Some("main"),
                Some("0000000000000000000000000000000000000000"),
                None,
            );
            let session_key = window_key_from_session(
                &session,
                &[],
                Some("main"),
                Some("0000000000000000000000000000000000000000"),
            );
            assert_eq!(
                session_key, raw_key,
                "window_key_from_session must match window_key_with_digest bit-for-bit (has_probe={})",
                probe_tail.is_some()
            );
        }
    }

    #[test]
    fn chunked_blocks_share_untouched_middle_blocks_under_concurrent_arc_readers() {
        let count = GRAPH_BLOCK_TARGET_ROWS * 5;
        let mut commits = Vec::with_capacity(count);
        for i in 0..count {
            let parents = if i + 1 < count {
                vec![format!("{:040x}", i + 1)]
            } else {
                Vec::new()
            };
            commits.push(make_raw(i, parents));
        }

        let hint = crate::graph::MainlineHint {
            branch_tips: vec![commits[0].id.clone()],
            fallback_tip: None,
        };
        let (rows, frontier) = crate::graph::LaneSolver::new(8).solve_with_hints_and_frontier(
            commits.clone(),
            &hint,
            &std::collections::HashMap::new(),
        );
        let base = Arc::new(SolvedGraphSession::with_metadata(
            "gh-share-0".into(),
            SessionKey {
                repo_path: "/r/share".into(),
                view_key: 1,
                graph_token: Some("tok-0".into()),
            },
            rows,
            SessionMetadata {
                frontier: Some(frontier),
                ..SessionMetadata::default()
            },
        ));
        assert_eq!(base.block_count(), 5);

        // Hold an extra Arc clone to simulate a concurrent reader slicing the prior session.
        let concurrent_reader = Arc::clone(&base);

        let new_tip = make_raw(count + 1, vec![commits[0].id.clone()]);
        let next_hint = crate::graph::MainlineHint {
            branch_tips: vec![new_tip.id.clone()],
            fallback_tip: None,
        };
        let solved = crate::graph::LaneSolver::new(8)
            .solve_incremental_prefix_session(
                &[new_tip],
                &base,
                count,
                &next_hint,
                Some(commits[0].id.as_str()),
                base.metadata.frontier.as_ref(),
            )
            .expect("single-tip prepend should converge");

        let updated = SolvedGraphSession::apply_incremental_prefix(
            base,
            "gh-share-1".into(),
            concurrent_reader.key.clone(),
            solved,
            SessionMetadata::default(),
        )
        .unwrap_or_else(|_| panic!("apply_incremental_prefix should succeed"));

        // Front block was rebuilt and back block was truncated, so the 3 interior
        // blocks must be shared by Arc pointer with the concurrent reader.
        let shared = updated.shared_block_count_with(&concurrent_reader);
        assert!(
            shared >= 3,
            "expected at least 3 untouched middle blocks to be Arc-shared (got {shared} of {})",
            updated.block_count()
        );
    }

    #[test]
    fn slice_emits_bottom_exiting_long_and_closing_edges_deterministically() {
        use crate::graph::LaneConnection;

        let total = 200usize;
        let mut rows: Vec<VisualCommitRow> = (0..total)
            .map(|i| VisualCommitRow {
                id: format!("{i:040x}"),
                parent_ids: if i + 1 < total {
                    vec![format!("{:040x}", i + 1)]
                } else {
                    Vec::new()
                },
                summary: format!("commit {i}"),
                author_name: "Ada".to_string(),
                author_email: "ada@example.com".to_string(),
                timestamp: 1_700_000_000 - i as i64,
                lane: 0,
                color_index: 0,
                active_lanes: vec![0],
                active_lane_colors: vec![0],
                connections: if i + 1 < total {
                    vec![LaneConnection {
                        from_lane: 0,
                        to_lane: 0,
                        to_row_offset: 1,
                        is_merge: false,
                        color_index: 0,
                        is_dangling: false,
                    }]
                } else {
                    Vec::new()
                },
                is_merge: false,
                is_root: i + 1 == total,
                is_mainline: true,
                collapsed_run: None,
                supernode: None,
            })
            .collect();

        // Top-crossing edge entering slice [20..80): row 5 -> row 110 (long merge).
        rows[5].connections.push(LaneConnection {
            from_lane: 0,
            to_lane: 1,
            to_row_offset: 105,
            is_merge: true,
            color_index: 1,
            is_dangling: false,
        });
        // Bottom-exiting long closing edge: row 30 -> row 120 (span 90 > 60).
        rows[30].connections.push(LaneConnection {
            from_lane: 2,
            to_lane: 0,
            to_row_offset: 90,
            is_merge: false,
            color_index: 2,
            is_dangling: false,
        });
        // Bottom-exiting long merge edge: row 40 -> row 130 (span 90 > 60).
        rows[40].connections.push(LaneConnection {
            from_lane: 0,
            to_lane: 3,
            to_row_offset: 90,
            is_merge: true,
            color_index: 3,
            is_dangling: false,
        });
        // Bottom-exiting short closing edge: row 70 -> row 90 (span 20 <= 60, closing).
        rows[70].connections.push(LaneConnection {
            from_lane: 4,
            to_lane: 0,
            to_row_offset: 20,
            is_merge: false,
            color_index: 4,
            is_dangling: false,
        });
        // Bottom-exiting short same-lane edge: row 72 -> row 92 (span 20 <= 60, non-closing).
        // Must NOT be emitted in crossing_edges.
        rows[72].connections.push(LaneConnection {
            from_lane: 0,
            to_lane: 0,
            to_row_offset: 20,
            is_merge: false,
            color_index: 0,
            is_dangling: false,
        });
        // Bottom-exiting short merge edge: row 74 -> row 94 (span 20 <= 60, merge).
        // Must NOT be emitted in crossing_edges.
        rows[74].connections.push(LaneConnection {
            from_lane: 0,
            to_lane: 5,
            to_row_offset: 20,
            is_merge: true,
            color_index: 5,
            is_dangling: false,
        });
        // Slice-internal closing edge: row 25 -> row 50 (stays inside [20..80)).
        // Must NOT be emitted in crossing_edges.
        rows[25].connections.push(LaneConnection {
            from_lane: 6,
            to_lane: 0,
            to_row_offset: 25,
            is_merge: false,
            color_index: 6,
            is_dangling: false,
        });

        let session = SolvedGraphSession::new(
            "gh-bottom-exit".to_string(),
            SessionKey {
                repo_path: "/r/bottom-exit".to_string(),
                view_key: 99,
                graph_token: Some("tok-be".to_string()),
            },
            rows,
        );

        let slice = session.slice(20, 60);
        assert_eq!(slice.start_row, 20);
        assert_eq!(slice.rows.len(), 60);

        let expected = vec![
            // Top-crossing long merge
            CrossingEdge {
                child_row: 5,
                target_row: 110,
                from_lane: 0,
                to_lane: 1,
                color_index: 1,
                is_merge: true,
            },
            // Top-crossing unit edge from row 19 -> row 20
            CrossingEdge {
                child_row: 19,
                target_row: 20,
                from_lane: 0,
                to_lane: 0,
                color_index: 0,
                is_merge: false,
            },
            // Bottom-exiting long closing edge
            CrossingEdge {
                child_row: 30,
                target_row: 120,
                from_lane: 2,
                to_lane: 0,
                color_index: 2,
                is_merge: false,
            },
            // Bottom-exiting long merge edge
            CrossingEdge {
                child_row: 40,
                target_row: 130,
                from_lane: 0,
                to_lane: 3,
                color_index: 3,
                is_merge: true,
            },
            // Bottom-exiting short closing edge
            CrossingEdge {
                child_row: 70,
                target_row: 90,
                from_lane: 4,
                to_lane: 0,
                color_index: 4,
                is_merge: false,
            },
        ];
        assert_eq!(slice.crossing_edges, expected);

        // Also verify start_row == 0 still emits bottom-exiting long/closing edges.
        let top_slice = session.slice(0, 60);
        assert_eq!(
            top_slice.crossing_edges,
            vec![
                CrossingEdge {
                    child_row: 5,
                    target_row: 110,
                    from_lane: 0,
                    to_lane: 1,
                    color_index: 1,
                    is_merge: true,
                },
                CrossingEdge {
                    child_row: 30,
                    target_row: 120,
                    from_lane: 2,
                    to_lane: 0,
                    color_index: 2,
                    is_merge: false,
                },
                CrossingEdge {
                    child_row: 40,
                    target_row: 130,
                    from_lane: 0,
                    to_lane: 3,
                    color_index: 3,
                    is_merge: true,
                },
            ]
        );
    }

    #[test]
    fn commit_sequence_digest_strip_prefix_and_suffix_round_trip() {
        let commits: Vec<RawCommitNode> = (0..64usize)
            .map(|i| RawCommitNode {
                id: format!("{i:040x}"),
                parent_ids: if i + 1 < 64 {
                    vec![format!("{:040x}", i + 1)]
                } else {
                    Vec::new()
                },
                timestamp: 1_700_000_000 + i as i64,
                author_name: "Test".to_string(),
                author_email: "test@example.com".to_string(),
                summary: format!("commit {i}"),
            })
            .collect();

        let full = CommitSequenceDigest::from_raw_commits(&commits);
        for split in [0usize, 1, 2, 7, 15, 32, 63, 64] {
            let left = CommitSequenceDigest::from_raw_commits(&commits[..split]);
            let right = CommitSequenceDigest::from_raw_commits(&commits[split..]);
            assert_eq!(
                left.combine(right),
                full,
                "combine mismatch at split {split}"
            );
            assert_eq!(
                full.strip_prefix(left),
                Some(right),
                "strip_prefix mismatch at split {split}"
            );
            assert_eq!(
                full.strip_suffix(right),
                Some(left),
                "strip_suffix mismatch at split {split}"
            );
        }
        assert_eq!(
            CommitSequenceDigest::from_raw_commits(&commits[..5]).strip_prefix(full),
            None
        );
        assert_eq!(
            CommitSequenceDigest::from_raw_commits(&commits[..5]).strip_suffix(full),
            None
        );
    }
}
