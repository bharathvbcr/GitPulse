pub mod assemble;
pub mod lane_solver;
pub mod ref_scope;
pub mod refs;
pub mod simplify;

pub use assemble::{
    assemble_commit_graph, resolve_mainline_hint, CommitGraphPayload, GraphNotes, ResolvedMainline,
    MAINLINE_NAME_FALLBACKS,
};
pub use lane_solver::{
    mainline_chain_ids, LaneConnection, LaneSolver, MainlineHint, RawCommitNode, VisualCommitRow,
    MAINLINE_COLOR, MAINLINE_COLUMN, UNKNOWN_PARENT,
};
pub use ref_scope::{
    decoration_patterns, hidden_ref_namespaces, hidden_ref_warning, history_rev_args, is_named_ref,
    HiddenHistory, RefScope,
};
pub use refs::{
    list_ref_decorations, probe_hidden_history, RefDecoration, RefKind, RefListing, REFS_OTHER_CAP,
};
pub use simplify::{
    simplify_history, simplify_history_reporting, Simplified, MAX_REWRITTEN_PARENTS,
};
