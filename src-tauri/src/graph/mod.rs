// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

pub mod assemble;
pub mod binary;
pub mod coarsen;
pub mod collapse;
pub mod incremental_condense;
pub mod lane_solver;
pub mod order;
pub mod ref_scope;
pub mod refs;
pub mod session_cache;
pub mod simplify;

pub use assemble::{
    assemble_commit_graph, assemble_commit_graph_full, assemble_commit_graph_full_solved,
    assemble_commit_graph_full_solved_with_condensation,
    assemble_commit_graph_full_solved_with_row_hints, assemble_commit_graph_full_with_row_hints,
    assemble_commit_graph_solved, assemble_commit_graph_with_coarsening,
    assemble_commit_graph_with_hints, assemble_commit_graph_with_options,
    decode_commit_graph_payload, encode_commit_graph_payload, encode_solved_commit_graph_payload,
    resolve_lane_policy, resolve_mainline_hint, CommitGraphPayload, CondensationAssemblyInfo,
    GraphNotes, ResolvedMainline, SolvedCommitGraphPayload, MAINLINE_NAME_FALLBACKS,
};
pub use binary::{
    decode_commit_graph_slice, decode_graph_binary, encode_commit_graph_slice, encode_graph_binary,
    encode_solved_graph_binary, BinaryGraphError, DecodedCommitGraph, GraphPayloadMeta,
    LaneSegment,
};
pub use coarsen::{
    coarsen_history, CoarsenMode, CoarsenOptions, CoarsenedHistory, SupernodeKind,
    SupernodeMetadata, DEFAULT_COARSEN_THRESHOLD, DEFAULT_MIN_LINEAR_RUN, MAX_SIDE_BRANCH_SCAN,
};
pub use collapse::{
    collapse_linear_runs, CollapsedHistory, CollapsedLinearRun, LinearRunCollapseOptions,
    DEFAULT_COLLAPSE_THRESHOLD,
};
pub use incremental_condense::{
    build_condensation_state, collect_pinned_commit_ids, try_splice_condensed_session,
};
pub use lane_solver::{
    head_chain_ids, mainline_chain_ids, IntoCommitVec, LaneConnection, LaneHint, LaneLayout,
    LanePolicy, LaneRowHint, LaneSolver, MainlineHint, PrefixSolveResult, RawCommitNode,
    RefPriority, SolvedCommitRow, SolvedGraph, SolverFrontier, VisualCommitRow, HEAD_COLUMN,
    MAINLINE_COLOR, MAINLINE_COLUMN, MAX_PREFIX_CONVERGENCE_ROWS, UNKNOWN_PARENT,
};
pub use order::{reorder_mainline_first, topo_sort_in_window, GraphOrder};
pub use ref_scope::{
    bounded_ref_cap_notice, decoration_patterns, hidden_ref_namespaces, hidden_ref_warning,
    history_rev_args, is_named_ref, HiddenHistory, RefScope, RefScopeBounds,
    AUTO_BOUNDED_REF_THRESHOLD, DEFAULT_REF_CAP,
};
pub use refs::{
    list_ref_decorations, list_ref_decorations_with_bounds, probe_hidden_history, RefDecoration,
    RefKind, RefListing, REFS_OTHER_CAP,
};
pub use session_cache::{
    global_graph_cache, next_session_handle, window_key_from_session, window_key_with_digest,
    CommitGraphSlice, CommitSequenceDigest, CondensationKind, CondensationState,
    CondensedFrontRawPatch, CondensedTailPatch, CrossingEdge, GraphHandle, GraphSessionCache,
    SessionKey, SessionMetadata, SolvedGraphSession, DEFAULT_VIEWPORT_SLICE_ROWS,
    GRAPH_BLOCK_TARGET_ROWS, HEAD_RAW_BUFFER_CAPACITY, MAX_CACHED_GRAPH_BYTES,
    MAX_CACHED_GRAPH_SESSIONS, TAIL_RAW_BUFFER_CAPACITY,
};
pub use simplify::{
    simplify_history, simplify_history_reporting, Simplified, MAX_REWRITTEN_PARENTS,
};
