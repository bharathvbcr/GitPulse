//! Commit graph assembly: the payload, mainline anchoring, and lane solving.
//!
//! Kept in `crate::graph` (rather than `gui`-only `crate::commands`) so pure
//! assembly benchmarks and headless consumers can run without the Tauri shell.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::analyzer::CommitFilter;
use crate::graph::{
    coarsen_history, decode_graph_binary, encode_graph_binary, mainline_chain_ids,
    simplify_history_reporting, BinaryGraphError, CoarsenOptions, GraphPayloadMeta, LaneSolver,
    MainlineHint, RawCommitNode, RefDecoration, RefKind, VisualCommitRow,
};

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
    /// on its next reload of the same view. `None` whenever the load cannot
    /// vouch for it: a revision or paged read, a degraded facet, or refs
    /// written too recently to tell apart.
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
}

/// What a graph load has to say about itself, in the two kinds that must not
/// be confused.
///
/// They were one `Vec<String>` and every entry went to the diagnostics ring —
/// the app's crash log. That put a *true statement about the repository*
/// ("36 commits live in `refs/cmux` and this scope does not draw them") in the
/// same place as a *malfunction*, once per repository per launch, and since
/// the sentence embeds a commit count it minted a fresh entry every time a
/// harness wrote another checkpoint. A bounded fault log filling with correct
/// statements is how the one real failure in it stops being visible.
///
/// The rule for which list an entry belongs in: `warnings` is "GitPulse could
/// not do this", `notices` is "GitPulse did not draw this, and here is how to
/// change that". Only the first is a fault.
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
///
/// The repository's default branch comes first; the conventional names are
/// probed only when that is unknown. The FIRST name with any ref supplies
/// every tip carrying it — the local branch, then each remote-tracking copy
/// (`origin/main`, `upstream/main`) — so the solver anchors on the user's
/// own branch and extends the rail through a remote that is ahead of it.
/// Falling through to a *different* name when the default branch's tips are
/// not loaded would pin the wrong branch, so that never happens: HEAD is the
/// only fallback, for windows (single-branch, path-filtered) that hold none
/// of the mainline's tips.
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
                // The owning remote was decided with the longest-prefix rule
                // when the ref was listed (`team/fork` owns `team/fork/main`);
                // the first segment is only the fallback for a decoration
                // that carries none.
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
        // One display name per branch: the local name when the branch exists
        // locally (a remote that is ahead still reads as "main"), else the
        // remote-tracking ref so the label says where the rail comes from.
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

/// Turns one page of raw history into the graph payload.
///
/// `raw_commits` may carry one row past `max_commits` (the has_more probe).
/// The filter's non-path terms are applied here with git-style history
/// simplification: dropped rows hand their lineage to their children
/// ([`crate::graph::simplify_history`]), so survivors stay connected instead of
/// ending in stubs, and the mainline hint is re-anchored on the first survivor
/// of the chain it named — the filtered graph keeps the same branch straight
/// as the unfiltered one. Pure (no git access) so fixtures, smoke checks and
/// unit tests run exactly the code the command runs.
pub fn assemble_commit_graph(
    raw_commits: Vec<RawCommitNode>,
    max_commits: usize,
    filter: &CommitFilter,
    refs: Vec<RefDecoration>,
    default_branch: Option<&str>,
    head_id: Option<String>,
    notes: GraphNotes,
) -> CommitGraphPayload {
    assemble_commit_graph_with_coarsening(
        raw_commits,
        max_commits,
        filter,
        refs,
        default_branch,
        head_id,
        notes,
        &CoarsenOptions::default(),
    )
}

/// [`assemble_commit_graph`] with explicit supernode coarsening options.
///
/// When a query filter is active, [`simplify_history_reporting`] runs first
/// and coarsening runs on the surviving graph only if it still satisfies
/// `coarsen.should_activate`. Coarsening runs before
/// [`LaneSolver::solve_with_mainline`] so every lane invariant holds on the
/// coarsened topology, and any collapsed-span disclosure is recorded in
/// [`CommitGraphPayload::notices`].
#[allow(clippy::too_many_arguments)]
pub fn assemble_commit_graph_with_coarsening(
    mut raw_commits: Vec<RawCommitNode>,
    max_commits: usize,
    filter: &CommitFilter,
    refs: Vec<RefDecoration>,
    default_branch: Option<&str>,
    head_id: Option<String>,
    mut notes: GraphNotes,
    coarsen: &CoarsenOptions,
) -> CommitGraphPayload {
    let has_more = raw_commits.len() > max_commits;
    if has_more {
        raw_commits.truncate(max_commits);
    }

    let mainline = resolve_mainline_hint(&refs, default_branch, head_id.as_deref());
    let mut hint = mainline.hint.clone();
    // The tip whose ref labels the rail once the filter has moved the
    // anchor down the chain; None when nothing on the chain survived.
    let mut label_tip: Option<String> = None;
    if !filter.is_empty() {
        let keep: Vec<bool> = raw_commits
            .iter()
            .map(|c| filter.matches_commit(c))
            .collect();
        if keep.iter().any(|kept| !kept) {
            let chain = mainline_chain_ids(&raw_commits, &hint);
            let simplified = simplify_history_reporting(&raw_commits, &keep);
            // The parent cap protects the solver's width; say when it cut.
            notes.notices.extend(simplified.notice());
            raw_commits = simplified.commits;
            let kept: HashSet<&str> = raw_commits.iter().map(|c| c.id.as_str()).collect();
            let survivor = chain.iter().find(|id| kept.contains(id.as_str())).cloned();
            if survivor.is_some() {
                label_tip = chain.first().cloned();
            }
            // A chain with no survivor leaves the hint empty on purpose: the
            // solver then pins the newest survivor's own chain rather than
            // an unrelated branch that happens to be loaded.
            hint = MainlineHint {
                branch_tips: survivor.into_iter().collect(),
                fallback_tip: None,
            };
        }
    }

    let rows = if coarsen.should_activate(raw_commits.len()) {
        let mut coarsened =
            coarsen_history(&raw_commits, &refs, head_id.as_deref(), &hint, coarsen);
        notes.notices.extend(coarsened.notice());

        let mut rows = LaneSolver::new(12).solve_with_mainline(coarsened.commits, &hint);
        if !coarsened.supernodes.is_empty() {
            for row in &mut rows {
                if let Some(meta) = coarsened.supernodes.remove(&row.id) {
                    row.supernode = Some(meta);
                }
            }
        }
        rows
    } else {
        LaneSolver::new(12).solve_with_mainline(raw_commits, &hint)
    };
    // The solver owns which chain was pinned; the payload only reports it,
    // so the two can never disagree.
    let mainline_id = rows.iter().find(|r| r.is_mainline).map(|r| r.id.clone());
    let mainline_name = mainline_id.as_deref().and_then(|id| {
        mainline.name_for(id, &refs).or_else(|| {
            label_tip
                .as_deref()
                .and_then(|tip| mainline.name_for(tip, &refs))
        })
    });
    CommitGraphPayload {
        rows,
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
    }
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
    };
    encode_graph_binary(&payload.rows, &meta)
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
    })
}
