//! Pure commit-graph assembly: payload, mainline anchoring, and lane solving.
//!
//! Kept in `crate::graph` (rather than `crate::commands`) so headless builds
//! and benchmarks (`graph_window`, `real_repo_commit_graph`) can assemble and
//! serialize commit graphs without linking the `gui` / Tauri shell.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::analyzer::CommitFilter;
use crate::graph::{
    build_condensation_state, coarsen_history, collapse_linear_runs, decode_graph_binary,
    encode_graph_binary, encode_solved_graph_binary, head_chain_ids, mainline_chain_ids,
    simplify_history_reporting, BinaryGraphError, CoarsenOptions, CondensationKind,
    CondensationState, GraphPayloadMeta, LaneHint, LanePolicy, LaneRowHint, LaneSolver,
    LinearRunCollapseOptions, MainlineHint, RawCommitNode, RefDecoration, RefKind, RefPriority,
    SolvedGraph, SolverFrontier, VisualCommitRow,
};
use crate::storage::commit_graph::CommitGraphState;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitGraphPayload {
    pub rows: Vec<VisualCommitRow>,
    pub head_id: Option<String>,
    /// Branches, remotes and tags pointing at rows in this graph.
    pub refs: Vec<RefDecoration>,
    /// True when the walk hit its row cap and older commits exist. The client
    /// offers "load more" instead of silently hiding the rest of history.
    pub has_more: bool,
    /// Degradations recorded while assembling this payload: probes that failed
    /// without failing the load (HEAD resolution, ref decoration listing), so a
    /// degraded facet is never indistinguishable from an honest empty set.
    /// Same shape as `AiGeneration::warnings`; `default` keeps payloads from
    /// before this field deserializable.
    #[serde(default)]
    pub warnings: Vec<String>,
    /// What this graph deliberately does not draw — see [`GraphNotes`] for why
    /// these travel separately from `warnings`. `default` keeps payloads from
    /// before this field deserializable.
    #[serde(default)]
    pub notices: Vec<String>,
    /// The commit at the top of the pinned mainline: the straight column-0
    /// rail the solver keeps for the default branch (see
    /// [`crate::graph::MainlineHint`]). `None` only when the graph has no
    /// rows. `default` keeps payloads from before the field deserializable.
    #[serde(default)]
    pub mainline_id: Option<String>,
    /// The branch the mainline was anchored on — `main`, `origin/main`, or
    /// the HEAD branch as a fallback — or `None` when no ref resolved and the
    /// newest commit's chain was pinned instead.
    #[serde(default)]
    pub mainline_name: Option<String>,
    /// Names the state this page was drawn from, for the client to hand back
    /// on its next reload of the same view (see `commands::graph_token`). `None`
    /// whenever the load cannot vouch for it: a revision or paged read, a
    /// degraded facet, or refs written too recently to tell apart.
    #[serde(default)]
    pub graph_token: Option<String>,
    /// True when the client's token still names the repository's state: the
    /// client keeps the page it holds, and `rows` and `refs` are left empty
    /// rather than resent. `head_id`, `warnings`, `notices` and `graph_token`
    /// are current as on any other answer.
    #[serde(default)]
    pub unchanged: bool,
    /// True when the walk just read is, row for row and with the same mainline
    /// anchor, the window the client's token was issued for, although a ref
    /// moved since (a new branch or tag, a ref shifted within or beyond the
    /// window): the client keeps the rows it holds and takes `refs`, which are
    /// current and complete, in place of its own. `rows` is empty and no lane
    /// was solved; the window is never patched, only recognised as identical.
    /// Any difference in what the walk returned is a full page instead.
    #[serde(default)]
    pub window_unchanged: bool,
    /// Session handle for server-side viewport slicing (`cmd_get_commit_graph_slice`).
    /// Present when `viewport_rows` was requested and the solved graph was
    /// retained in the bounded backend LRU cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// Total solved rows in the cached session when viewport windowing is active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_rows: Option<usize>,
    /// Highest occupied lane across the full solved graph, so the frontend can
    /// size the gutter accurately from the initial viewport slice alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_lane: Option<u32>,
    /// True when this payload was served from a fast provisional date-ordered
    /// first-window walk while a repository lacks a fresh commit-graph file.
    /// The client renders these rows immediately and triggers a cancellable
    /// background `--topo-order` refinement pass.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub provisional: bool,
    /// Detected on-disk commit-graph state when provisional ordering activated
    /// (or when a write would improve future opens), so the UI can surface an
    /// opt-in write notice without spawning extra probes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_graph_state: Option<CommitGraphState>,
}

/// Compact commit-graph payload holding a sparse [`SolvedGraph`] (without
/// dense per-row `active_lanes` / `active_lane_colors`) alongside the same
/// metadata as [`CommitGraphPayload`].
///
/// Used on the hot `GPBG` v1 binary encoding and [`crate::graph::SolvedGraphSession`]
/// caching paths to avoid `O(N × width)` per-row allocations.
#[derive(Debug, Clone)]
pub struct SolvedCommitGraphPayload {
    pub graph: SolvedGraph,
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
    pub handle: Option<String>,
    pub total_rows: Option<usize>,
    pub max_lane: Option<u32>,
    pub provisional: bool,
    pub commit_graph_state: Option<CommitGraphState>,
}

impl SolvedCommitGraphPayload {
    /// Materializes dense [`VisualCommitRow`]s into a [`CommitGraphPayload`].
    pub fn into_payload(self) -> CommitGraphPayload {
        CommitGraphPayload {
            rows: self.graph.into_visual_rows(),
            head_id: self.head_id,
            refs: self.refs,
            has_more: self.has_more,
            warnings: self.warnings,
            notices: self.notices,
            mainline_id: self.mainline_id,
            mainline_name: self.mainline_name,
            graph_token: self.graph_token,
            unchanged: self.unchanged,
            window_unchanged: self.window_unchanged,
            handle: self.handle,
            total_rows: self.total_rows,
            max_lane: self.max_lane,
            provisional: self.provisional,
            commit_graph_state: self.commit_graph_state,
        }
    }
}

/// What a graph load has to say about itself, in the two kinds that must not
/// be confused.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct GraphNotes {
    /// A facet that could not be read: a probe that failed, a thread that
    /// died. Belongs in diagnostics — someone has to fix it.
    pub warnings: Vec<String>,
    /// A completeness disclosure about an otherwise-healthy load. Belongs on
    /// screen, next to the graph it is about, never in the fault log.
    pub notices: Vec<String>,
}

/// The refs that anchor the straight mainline column, resolved once per
/// graph load from the decoration list already in hand.
pub struct ResolvedMainline {
    pub hint: MainlineHint,
    /// `(commit id, display name)` for every hinted branch tip, in the
    /// hint's priority order.
    pub tips: Vec<(String, String)>,
}

impl ResolvedMainline {
    /// The label for a mainline anchored on commit `id`: the branch name for
    /// a hinted tip, the HEAD ref (a branch name, or `HEAD` when detached)
    /// for the fallback, and nothing when the newest commit was pinned.
    pub fn name_for(&self, id: &str, refs: &[RefDecoration]) -> Option<String> {
        if let Some((_, name)) = self.tips.iter().find(|(tip, _)| tip == id) {
            return Some(name.clone());
        }
        if self.hint.fallback_tip.as_deref() == Some(id) {
            return refs.iter().find(|r| r.is_head).map(|r| r.name.clone());
        }
        None
    }
}

/// Conventional default-branch names, probed in this order when the
/// repository's own default branch could not be resolved.
pub const MAINLINE_NAME_FALLBACKS: [&str; 4] = ["main", "master", "trunk", "develop"];

/// Decides which refs the lane solver keeps straight.
pub fn resolve_mainline_hint(
    refs: &[RefDecoration],
    default_branch: Option<&str>,
    head_id: Option<&str>,
) -> ResolvedMainline {
    let mut names: Vec<&str> = Vec::new();
    if let Some(name) = default_branch.map(str::trim).filter(|n| !n.is_empty()) {
        names.push(name);
    }
    for name in MAINLINE_NAME_FALLBACKS {
        if !names.contains(&name) {
            names.push(name);
        }
    }

    let mut tips: Vec<(String, String)> = Vec::new();
    for name in names {
        let locals: Vec<&RefDecoration> = refs
            .iter()
            .filter(|r| r.kind == RefKind::Local && r.name == name)
            .collect();
        let remotes: Vec<&RefDecoration> = refs
            .iter()
            .filter(|r| {
                r.kind == RefKind::Remote
                    && match r.remote.as_deref() {
                        Some(remote) => r
                            .name
                            .strip_prefix(remote)
                            .and_then(|rest| rest.strip_prefix('/')),
                        None => r.name.split_once('/').map(|(_, short)| short),
                    } == Some(name)
            })
            .collect();
        if locals.is_empty() && remotes.is_empty() {
            continue;
        }
        let has_local = !locals.is_empty();
        for r in locals {
            tips.push((r.commit_id.clone(), r.name.clone()));
        }
        for r in remotes {
            let label = if has_local {
                name.to_string()
            } else {
                r.name.clone()
            };
            tips.push((r.commit_id.clone(), label));
        }
        break;
    }

    ResolvedMainline {
        hint: MainlineHint {
            branch_tips: tips.iter().map(|(id, _)| id.clone()).collect(),
            fallback_tip: head_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from),
        },
        tips,
    }
}

/// The [`LanePolicy`] that draws HEAD beside the mainline and local branches
/// before remote ones.
pub fn resolve_lane_policy(refs: &[RefDecoration], head_id: Option<&str>) -> LanePolicy {
    let mut policy = LanePolicy {
        head_tip: head_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from),
        ..LanePolicy::default()
    };
    for r in refs.iter().filter(|r| !r.commit_id.is_empty()) {
        let priority = match r.kind {
            RefKind::Local | RefKind::Head => RefPriority::Local,
            RefKind::Remote => RefPriority::Remote,
            RefKind::Tag => RefPriority::Tag,
            RefKind::Other => RefPriority::Other,
        };
        policy
            .tip_priorities
            .entry(r.commit_id.clone())
            .and_modify(|best| *best = priority.min(*best))
            .or_insert(priority);
    }
    policy
}

/// Turns one page of raw history into the graph payload.
pub fn assemble_commit_graph(
    raw_commits: Vec<RawCommitNode>,
    max_commits: usize,
    filter: &CommitFilter,
    refs: Vec<RefDecoration>,
    default_branch: Option<&str>,
    head_id: Option<String>,
    notes: GraphNotes,
) -> CommitGraphPayload {
    assemble_commit_graph_with_options(
        raw_commits,
        max_commits,
        filter,
        refs,
        default_branch,
        head_id,
        notes,
        &HashMap::new(),
        &CoarsenOptions::default(),
    )
}

/// [`assemble_commit_graph`] with prior `(commit_id -> column, color)` hints
/// forwarded to [`LaneSolver::solve_with_hints`] for cross-reload continuity.
#[allow(clippy::too_many_arguments)]
pub fn assemble_commit_graph_with_hints(
    raw_commits: Vec<RawCommitNode>,
    max_commits: usize,
    filter: &CommitFilter,
    refs: Vec<RefDecoration>,
    default_branch: Option<&str>,
    head_id: Option<String>,
    notes: GraphNotes,
    lane_hints: &HashMap<String, LaneHint>,
) -> CommitGraphPayload {
    assemble_commit_graph_with_options(
        raw_commits,
        max_commits,
        filter,
        refs,
        default_branch,
        head_id,
        notes,
        lane_hints,
        &CoarsenOptions::default(),
    )
}

/// [`assemble_commit_graph`] with explicit supernode coarsening options.
///
/// When a query filter is active, [`simplify_history_reporting`] runs first
/// and coarsening runs on the surviving graph only if it still satisfies
/// `coarsen.should_activate`. Coarsening runs before
/// [`LaneSolver::solve_with_hints`] so every lane invariant holds on the
/// coarsened topology, and any collapsed-span disclosure is recorded in
/// [`CommitGraphPayload::notices`].
#[allow(clippy::too_many_arguments)]
pub fn assemble_commit_graph_with_coarsening(
    raw_commits: Vec<RawCommitNode>,
    max_commits: usize,
    filter: &CommitFilter,
    refs: Vec<RefDecoration>,
    default_branch: Option<&str>,
    head_id: Option<String>,
    notes: GraphNotes,
    coarsen: &CoarsenOptions,
) -> CommitGraphPayload {
    assemble_commit_graph_with_options(
        raw_commits,
        max_commits,
        filter,
        refs,
        default_branch,
        head_id,
        notes,
        &HashMap::new(),
        coarsen,
    )
}

/// [`assemble_commit_graph`] with both prior [`LaneHint`] continuity hints and
/// explicit [`CoarsenOptions`].
#[allow(clippy::too_many_arguments)]
pub fn assemble_commit_graph_with_options(
    raw_commits: Vec<RawCommitNode>,
    max_commits: usize,
    filter: &CommitFilter,
    refs: Vec<RefDecoration>,
    default_branch: Option<&str>,
    head_id: Option<String>,
    notes: GraphNotes,
    lane_hints: &HashMap<String, LaneHint>,
    coarsen: &CoarsenOptions,
) -> CommitGraphPayload {
    assemble_commit_graph_full(
        raw_commits,
        max_commits,
        filter,
        refs,
        default_branch,
        head_id,
        notes,
        lane_hints,
        coarsen,
        &LinearRunCollapseOptions::disabled(),
    )
}

/// Full graph assembly supporting prior [`LaneHint`] continuity hints,
/// supernode coarsening, and virtualized linear-run collapsing before lane
/// solving.
#[allow(clippy::too_many_arguments)]
pub fn assemble_commit_graph_full(
    raw_commits: Vec<RawCommitNode>,
    max_commits: usize,
    filter: &CommitFilter,
    refs: Vec<RefDecoration>,
    default_branch: Option<&str>,
    head_id: Option<String>,
    notes: GraphNotes,
    lane_hints: &HashMap<String, LaneHint>,
    coarsen: &CoarsenOptions,
    collapse_options: &LinearRunCollapseOptions,
) -> CommitGraphPayload {
    assemble_commit_graph_full_solved(
        raw_commits,
        max_commits,
        filter,
        refs,
        default_branch,
        head_id,
        notes,
        lane_hints,
        coarsen,
        collapse_options,
    )
    .into_payload()
}

/// Sparse counterpart of [`assemble_commit_graph`] returning a
/// [`SolvedCommitGraphPayload`] without materializing dense per-row
/// `active_lanes` / `active_lane_colors`.
pub fn assemble_commit_graph_solved(
    raw_commits: Vec<RawCommitNode>,
    max_commits: usize,
    filter: &CommitFilter,
    refs: Vec<RefDecoration>,
    default_branch: Option<&str>,
    head_id: Option<String>,
    notes: GraphNotes,
) -> SolvedCommitGraphPayload {
    assemble_commit_graph_full_solved(
        raw_commits,
        max_commits,
        filter,
        refs,
        default_branch,
        head_id,
        notes,
        &HashMap::new(),
        &CoarsenOptions::default(),
        &LinearRunCollapseOptions::disabled(),
    )
}

/// Full sparse graph assembly supporting prior [`LaneHint`] continuity hints,
/// supernode coarsening, and virtualized linear-run collapsing without
/// materializing dense per-row active-lane vectors.
#[allow(clippy::too_many_arguments)]
pub fn assemble_commit_graph_full_solved(
    mut raw_commits: Vec<RawCommitNode>,
    max_commits: usize,
    filter: &CommitFilter,
    refs: Vec<RefDecoration>,
    default_branch: Option<&str>,
    head_id: Option<String>,
    mut notes: GraphNotes,
    lane_hints: &HashMap<String, LaneHint>,
    coarsen: &CoarsenOptions,
    collapse_options: &LinearRunCollapseOptions,
) -> SolvedCommitGraphPayload {
    let has_more = raw_commits.len() > max_commits;
    if has_more {
        raw_commits.truncate(max_commits);
    }

    let mainline = resolve_mainline_hint(&refs, default_branch, head_id.as_deref());
    let mut hint = mainline.hint.clone();
    let mut label_tip: Option<String> = None;
    if !filter.is_empty() {
        let compiled_regex = filter.compile_text_regex().ok().flatten();
        let keep: Vec<bool> = raw_commits
            .iter()
            .map(|c| filter.matches_commit_with_regex(c, compiled_regex.as_ref()))
            .collect();
        if keep.iter().any(|kept| !kept) {
            let chain = mainline_chain_ids(&raw_commits, &hint);
            let simplified = simplify_history_reporting(&raw_commits, &keep);
            notes.notices.extend(simplified.notice());
            raw_commits = simplified.commits;
            let kept: HashSet<&str> = raw_commits.iter().map(|c| c.id.as_str()).collect();
            let survivor = chain.iter().find(|id| kept.contains(id.as_str())).cloned();
            if survivor.is_some() {
                label_tip = chain.first().cloned();
            }
            hint = MainlineHint {
                branch_tips: survivor.into_iter().collect(),
                fallback_tip: None,
            };
        }
    }

    // Virtualized linear-run collapsing takes precedence when explicitly
    // enabled (or when coarsening is off and linear collapse activates);
    // otherwise supernode coarsening runs when active. Both run before lane
    // solving so every lane invariant holds on the resulting DAG.
    let run_linear_collapse = collapse_options.enabled == Some(true)
        || (!coarsen.should_activate(raw_commits.len())
            && collapse_options.should_collapse(raw_commits.len()));

    let graph = if run_linear_collapse {
        let mut pinned_ids: HashSet<&str> =
            HashSet::with_capacity(refs.len() + hint.branch_tips.len() + 2);
        for r in &refs {
            if !r.commit_id.is_empty() {
                pinned_ids.insert(r.commit_id.as_str());
            }
        }
        if let Some(head) = head_id.as_deref().filter(|s| !s.is_empty()) {
            pinned_ids.insert(head);
        }
        for tip in &hint.branch_tips {
            if !tip.is_empty() {
                pinned_ids.insert(tip.as_str());
            }
        }
        if let Some(fb) = hint.fallback_tip.as_deref().filter(|s| !s.is_empty()) {
            pinned_ids.insert(fb);
        }
        let collapsed = collapse_linear_runs(&raw_commits, &pinned_ids, collapse_options);
        if let Some(note) = collapsed.notice() {
            notes.notices.push(note);
        }
        let mut solved =
            LaneSolver::new(12).solve_sparse_with_hints(collapsed.commits, &hint, lane_hints);
        if collapsed.run_metadata.len() == solved.rows.len() {
            for (row, meta) in solved.rows.iter_mut().zip(collapsed.run_metadata) {
                row.collapsed_run = meta;
            }
        }
        solved
    } else if coarsen.should_activate(raw_commits.len()) {
        let mut coarsened =
            coarsen_history(&raw_commits, &refs, head_id.as_deref(), &hint, coarsen);
        notes.notices.extend(coarsened.notice());

        let mut solved =
            LaneSolver::new(12).solve_sparse_with_hints(coarsened.commits, &hint, lane_hints);
        if !coarsened.supernodes.is_empty() {
            for row in &mut solved.rows {
                if let Some(meta) = coarsened.supernodes.remove(&row.id) {
                    row.supernode = Some(meta);
                }
            }
        }
        solved
    } else {
        LaneSolver::new(12).solve_sparse_with_hints(raw_commits, &hint, lane_hints)
    };
    let mainline_id = graph
        .rows
        .iter()
        .find(|r| r.is_mainline)
        .map(|r| r.id.clone());
    let mainline_name = mainline_id.as_deref().and_then(|id| {
        mainline.name_for(id, &refs).or_else(|| {
            label_tip
                .as_deref()
                .and_then(|tip| mainline.name_for(tip, &refs))
        })
    });
    SolvedCommitGraphPayload {
        graph,
        head_id,
        refs,
        has_more,
        warnings: notes.warnings,
        notices: notes.notices,
        mainline_id,
        mainline_name,
        graph_token: None,
        unchanged: false,
        window_unchanged: false,
        handle: None,
        total_rows: None,
        max_lane: None,
        provisional: false,
        commit_graph_state: None,
    }
}

/// Full graph assembly supporting prior row continuity hints
/// (borrowed directly from either [`VisualCommitRow`] or [`crate::graph::SolvedCommitRow`]
/// without allocating a `HashMap<String, LaneHint>`), supernode coarsening,
/// and virtualized linear-run collapsing.
///
/// Returns `(payload, frontier, assembly_notices)` where `assembly_notices`
/// contains only notices produced by coarsening/collapsing/filtering during
/// assembly (so `window_unchanged` hits on coarsened sessions can replay them).
#[allow(clippy::too_many_arguments)]
pub fn assemble_commit_graph_full_with_row_hints(
    raw_commits: Vec<RawCommitNode>,
    max_commits: usize,
    filter: &CommitFilter,
    refs: Vec<RefDecoration>,
    default_branch: Option<&str>,
    head_id: Option<String>,
    notes: GraphNotes,
    prior_rows: &[impl LaneRowHint],
    coarsen: &CoarsenOptions,
    collapse_options: &LinearRunCollapseOptions,
) -> (CommitGraphPayload, SolverFrontier, Vec<String>) {
    let (solved, frontier, assembly_notices) = assemble_commit_graph_full_solved_with_row_hints(
        raw_commits,
        max_commits,
        filter,
        refs,
        default_branch,
        head_id,
        notes,
        prior_rows,
        coarsen,
        collapse_options,
        LanePolicy::default(),
    );
    (solved.into_payload(), frontier, assembly_notices)
}

/// Auxiliary condensation data emitted by
/// [`assemble_commit_graph_full_solved_with_condensation`] so the session cache
/// can store bounded raw head/tail buffers and exact per-block raw
/// [`crate::graph::CommitSequenceDigest`]s without cloning the full raw window.
#[derive(Debug, Clone)]
pub struct CondensationAssemblyInfo {
    pub state: CondensationState,
    pub raw_commits: Vec<RawCommitNode>,
    pub emit_raw_indices: Vec<usize>,
}

/// Sparse counterpart to [`assemble_commit_graph_full_with_row_hints`] that
/// returns a compact [`SolvedCommitGraphPayload`] directly without
/// materializing dense per-row `active_lanes` / `active_lane_colors`.
///
/// `lane_policy` places the branches; the empty one leaves that to the solver.
#[allow(clippy::too_many_arguments)]
pub fn assemble_commit_graph_full_solved_with_row_hints(
    raw_commits: Vec<RawCommitNode>,
    max_commits: usize,
    filter: &CommitFilter,
    refs: Vec<RefDecoration>,
    default_branch: Option<&str>,
    head_id: Option<String>,
    notes: GraphNotes,
    prior_rows: &[impl LaneRowHint],
    coarsen: &CoarsenOptions,
    collapse_options: &LinearRunCollapseOptions,
    lane_policy: LanePolicy,
) -> (SolvedCommitGraphPayload, SolverFrontier, Vec<String>) {
    let (payload, frontier, notices, _cond) = assemble_commit_graph_full_solved_with_condensation(
        raw_commits,
        max_commits,
        filter,
        refs,
        default_branch,
        head_id,
        notes,
        prior_rows,
        coarsen,
        collapse_options,
        lane_policy,
    );
    (payload, frontier, notices)
}

/// Full sparse graph assembly that also returns [`CondensationAssemblyInfo`]
/// when unfiltered supernode coarsening or linear-run collapsing ran.
#[allow(clippy::too_many_arguments)]
pub fn assemble_commit_graph_full_solved_with_condensation(
    mut raw_commits: Vec<RawCommitNode>,
    max_commits: usize,
    filter: &CommitFilter,
    refs: Vec<RefDecoration>,
    default_branch: Option<&str>,
    head_id: Option<String>,
    mut notes: GraphNotes,
    prior_rows: &[impl LaneRowHint],
    coarsen: &CoarsenOptions,
    collapse_options: &LinearRunCollapseOptions,
    mut lane_policy: LanePolicy,
) -> (
    SolvedCommitGraphPayload,
    SolverFrontier,
    Vec<String>,
    Option<CondensationAssemblyInfo>,
) {
    let has_more = raw_commits.len() > max_commits;
    if has_more {
        raw_commits.truncate(max_commits);
    }

    let mainline = resolve_mainline_hint(&refs, default_branch, head_id.as_deref());
    let mut hint = mainline.hint.clone();
    let mut label_tip: Option<String> = None;
    let mut assembly_notices = Vec::new();
    if !filter.is_empty() {
        let keep: Vec<bool> = raw_commits
            .iter()
            .map(|c| filter.matches_commit(c))
            .collect();
        if keep.iter().any(|kept| !kept) {
            let chain = mainline_chain_ids(&raw_commits, &hint);
            let head_chain = head_chain_ids(&raw_commits, &hint, lane_policy.head_tip.as_deref());
            let simplified = simplify_history_reporting(&raw_commits, &keep);
            if let Some(note) = simplified.notice() {
                assembly_notices.push(note.clone());
                notes.notices.push(note);
            }
            raw_commits = simplified.commits;
            let kept: HashSet<&str> = raw_commits.iter().map(|c| c.id.as_str()).collect();
            let survivor = chain.iter().find(|id| kept.contains(id.as_str())).cloned();
            if survivor.is_some() {
                label_tip = chain.first().cloned();
            }
            lane_policy.head_tip = head_chain.into_iter().find(|id| kept.contains(id.as_str()));
            hint = MainlineHint {
                branch_tips: survivor.into_iter().collect(),
                fallback_tip: None,
            };
        }
    }

    let run_linear_collapse = collapse_options.enabled == Some(true)
        || (!coarsen.should_activate(raw_commits.len())
            && collapse_options.should_collapse(raw_commits.len()));

    // A commit HEAD's lane was moved to is kept out of a folded run, as HEAD is.
    let kept_head = lane_policy.head_tip.clone().or_else(|| head_id.clone());
    let mut solver = LaneSolver::new(12).with_policy(lane_policy);
    let (graph, frontier, condensation_info) = if run_linear_collapse {
        let mut pinned_ids: HashSet<&str> =
            HashSet::with_capacity(refs.len() + hint.branch_tips.len() + 2);
        for r in &refs {
            if !r.commit_id.is_empty() {
                pinned_ids.insert(r.commit_id.as_str());
            }
        }
        if let Some(head) = kept_head.as_deref().filter(|s| !s.is_empty()) {
            pinned_ids.insert(head);
        }
        for tip in &hint.branch_tips {
            if !tip.is_empty() {
                pinned_ids.insert(tip.as_str());
            }
        }
        if let Some(fb) = hint.fallback_tip.as_deref().filter(|s| !s.is_empty()) {
            pinned_ids.insert(fb);
        }
        let collapsed = collapse_linear_runs(&raw_commits, &pinned_ids, collapse_options);
        if let Some(note) = collapsed.notice() {
            assembly_notices.push(note.clone());
            notes.notices.push(note);
        }
        let cond_info = filter.is_empty().then(|| {
            let state = build_condensation_state(
                CondensationKind::LinearCollapse,
                &raw_commits,
                collapsed.collapsed_runs,
                collapsed.collapsed_commits,
                &refs,
                kept_head.as_deref(),
                &hint,
            );
            CondensationAssemblyInfo {
                state,
                raw_commits,
                emit_raw_indices: collapsed.emit_raw_indices,
            }
        });
        let (mut solved, frontier) =
            solver.solve_sparse_with_row_hints(collapsed.commits, &hint, prior_rows);
        if collapsed.run_metadata.len() == solved.rows.len() {
            for (row, meta) in solved.rows.iter_mut().zip(collapsed.run_metadata) {
                row.collapsed_run = meta;
            }
        }
        (solved, frontier, cond_info)
    } else if coarsen.should_activate(raw_commits.len()) {
        let mut coarsened =
            coarsen_history(&raw_commits, &refs, kept_head.as_deref(), &hint, coarsen);
        if let Some(note) = coarsened.notice() {
            assembly_notices.push(note.clone());
            notes.notices.push(note);
        }
        let cond_info = filter.is_empty().then(|| {
            let state = build_condensation_state(
                CondensationKind::Coarsen,
                &raw_commits,
                coarsened.collapsed_spans,
                coarsened.collapsed_commits,
                &refs,
                kept_head.as_deref(),
                &hint,
            );
            CondensationAssemblyInfo {
                state,
                raw_commits,
                emit_raw_indices: coarsened.emit_raw_indices,
            }
        });

        let (mut solved, frontier) =
            solver.solve_sparse_with_row_hints(coarsened.commits, &hint, prior_rows);
        if !coarsened.supernodes.is_empty() {
            for row in &mut solved.rows {
                if let Some(meta) = coarsened.supernodes.remove(&row.id) {
                    row.supernode = Some(meta);
                }
            }
        }
        (solved, frontier, cond_info)
    } else {
        let (solved, frontier) = solver.solve_sparse_with_row_hints(raw_commits, &hint, prior_rows);
        (solved, frontier, None)
    };
    let mainline_id = graph
        .rows
        .iter()
        .find(|r| r.is_mainline)
        .map(|r| r.id.clone());
    let mainline_name = mainline_id.as_deref().and_then(|id| {
        mainline.name_for(id, &refs).or_else(|| {
            label_tip
                .as_deref()
                .and_then(|tip| mainline.name_for(tip, &refs))
        })
    });
    let payload = SolvedCommitGraphPayload {
        graph,
        head_id,
        refs,
        has_more,
        warnings: notes.warnings,
        notices: notes.notices,
        mainline_id,
        mainline_name,
        graph_token: None,
        unchanged: false,
        window_unchanged: false,
        handle: None,
        total_rows: None,
        max_lane: None,
        provisional: false,
        commit_graph_state: None,
    };
    (payload, frontier, assembly_notices, condensation_info)
}

/// Encodes a [`CommitGraphPayload`] into the compact `GPBG` v1 binary wire format.
pub fn encode_commit_graph_payload(payload: &CommitGraphPayload) -> Vec<u8> {
    let meta = GraphPayloadMeta {
        head_id: payload.head_id.clone(),
        refs: payload.refs.clone(),
        has_more: payload.has_more,
        warnings: payload.warnings.clone(),
        notices: payload.notices.clone(),
        mainline_id: payload.mainline_id.clone(),
        mainline_name: payload.mainline_name.clone(),
        graph_token: payload.graph_token.clone(),
        unchanged: payload.unchanged,
        window_unchanged: payload.window_unchanged,
        handle: payload.handle.clone(),
        total_rows: payload.total_rows,
        max_lane: payload.max_lane,
        provisional: payload.provisional,
        commit_graph_state: payload.commit_graph_state,
        ..Default::default()
    };
    encode_graph_binary(&payload.rows, &meta)
}

/// Encodes a sparse [`SolvedCommitGraphPayload`] directly into `GPBG` v1
/// without calling `extract_lane_segments`.
pub fn encode_solved_commit_graph_payload(payload: &SolvedCommitGraphPayload) -> Vec<u8> {
    let meta = GraphPayloadMeta {
        head_id: payload.head_id.clone(),
        refs: payload.refs.clone(),
        has_more: payload.has_more,
        warnings: payload.warnings.clone(),
        notices: payload.notices.clone(),
        mainline_id: payload.mainline_id.clone(),
        mainline_name: payload.mainline_name.clone(),
        graph_token: payload.graph_token.clone(),
        unchanged: payload.unchanged,
        window_unchanged: payload.window_unchanged,
        handle: payload.handle.clone(),
        total_rows: payload.total_rows,
        max_lane: payload.max_lane,
        provisional: payload.provisional,
        commit_graph_state: payload.commit_graph_state,
        ..Default::default()
    };
    encode_solved_graph_binary(&payload.graph, &meta)
}

/// Decodes a `GPBG` v1 binary wire frame back into a [`CommitGraphPayload`].
pub fn decode_commit_graph_payload(bytes: &[u8]) -> Result<CommitGraphPayload, BinaryGraphError> {
    let decoded = decode_graph_binary(bytes)?;
    let rows = decoded.materialize_rows()?;
    Ok(CommitGraphPayload {
        rows,
        head_id: decoded.meta.head_id,
        refs: decoded.meta.refs,
        has_more: decoded.meta.has_more,
        warnings: decoded.meta.warnings,
        notices: decoded.meta.notices,
        mainline_id: decoded.meta.mainline_id,
        mainline_name: decoded.meta.mainline_name,
        graph_token: decoded.meta.graph_token,
        unchanged: decoded.meta.unchanged,
        window_unchanged: decoded.meta.window_unchanged,
        handle: decoded.meta.handle,
        total_rows: decoded.meta.total_rows,
        max_lane: decoded.meta.max_lane,
        provisional: decoded.meta.provisional,
        commit_graph_state: decoded.meta.commit_graph_state,
    })
}
