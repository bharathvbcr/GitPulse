// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

pub mod binary;
pub mod coarsen;
pub mod lane_solver;
pub mod ref_scope;
pub mod refs;
pub mod session_cache;
pub mod simplify;

pub use binary::{
    decode_graph_binary, encode_graph_binary, BinaryGraphError, DecodedCommitGraph,
    GraphPayloadMeta, LaneSegment,
};
pub use coarsen::{
    coarsen_history, CoarsenMode, CoarsenOptions, CoarsenedHistory, SupernodeKind,
    SupernodeMetadata, DEFAULT_COARSEN_THRESHOLD, DEFAULT_MIN_LINEAR_RUN,
};
pub use lane_solver::{
    mainline_chain_ids, IntoCommitVec, LaneConnection, LaneSolver, MainlineHint, RawCommitNode,
    VisualCommitRow, MAINLINE_COLOR, MAINLINE_COLUMN, UNKNOWN_PARENT,
};
pub use ref_scope::{
    decoration_patterns, hidden_ref_namespaces, hidden_ref_warning, history_rev_args, is_named_ref,
    HiddenHistory, RefScope,
};
pub use refs::{
    list_ref_decorations, probe_hidden_history, RefDecoration, RefKind, RefListing, REFS_OTHER_CAP,
};
pub use session_cache::{
    global_graph_cache, CommitGraphSlice, CrossingEdge, GraphHandle, GraphSessionCache, SessionKey,
    SolvedGraphSession, DEFAULT_VIEWPORT_SLICE_ROWS, MAX_CACHED_GRAPH_BYTES,
    MAX_CACHED_GRAPH_SESSIONS,
};
pub use simplify::{
    simplify_history, simplify_history_reporting, Simplified, MAX_REWRITTEN_PARENTS,
};
