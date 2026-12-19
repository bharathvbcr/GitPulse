//! Commit graph assembly: the payload, mainline anchoring, lane solving, stack hierarchy.

use super::*;
use crate::engine::git_reader::FirstParentChain;
use crate::graph::{global_graph_cache, CommitGraphSlice, LaneHint, SessionKey};
use crate::ipc_error::CommandError;
use crate::stack::StackedBranchNode;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitGraphPayload {
    pub rows: Vec<VisualCommitRow>,
    pub head_id: Option<String>,
    /// Branches, remotes and tags pointing at rows in this graph.
    pub refs: Vec<crate::graph::RefDecoration>,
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
    /// on its next reload of the same view (see [`graph_token`]). `None`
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

/// A failed `git rev-parse HEAD` on a branch with no commits yet (a brand-new
/// repository, or `git checkout --orphan`) is a true statement about the
/// repository, not a probe GitPulse failed to run, so it belongs in `notices`
/// rather than the diagnostics ring. The classifier is the one
/// `git_reader` uses; a damaged ref that prints the same words is not unborn.
use crate::engine::git_reader::head_is_unborn;

pub(super) const UNBORN_HEAD_NOTICE: &str =
    "This repository has no commits yet, so the graph has no HEAD marker.";

/// The refs that anchor the straight mainline column, resolved once per
/// graph load from the decoration list already in hand.
pub struct ResolvedMainline {
    pub hint: MainlineHint,
    /// `(commit id, display name)` for every hinted branch tip, in the
    /// hint's priority order.
    tips: Vec<(String, String)>,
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
pub(super) const MAINLINE_NAME_FALLBACKS: [&str; 4] = ["main", "master", "trunk", "develop"];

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
/// ([`simplify_history`]), so survivors stay connected instead of ending in
/// stubs, and the mainline hint is re-anchored on the first survivor of the
/// chain it named — the filtered graph keeps the same branch straight as
/// the unfiltered one. Pure (no git access) so fixtures, smoke checks and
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
    assemble_commit_graph_full(
        raw_commits,
        max_commits,
        filter,
        refs,
        default_branch,
        head_id,
        notes,
        &HashMap::new(),
        &CoarsenOptions::default(),
        &crate::graph::LinearRunCollapseOptions::disabled(),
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
    assemble_commit_graph_full(
        raw_commits,
        max_commits,
        filter,
        refs,
        default_branch,
        head_id,
        notes,
        lane_hints,
        &CoarsenOptions::default(),
        &crate::graph::LinearRunCollapseOptions::disabled(),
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
        &crate::graph::LinearRunCollapseOptions::disabled(),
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
    assemble_commit_graph_full(
        raw_commits,
        max_commits,
        filter,
        refs,
        default_branch,
        head_id,
        notes,
        &HashMap::new(),
        coarsen,
        &crate::graph::LinearRunCollapseOptions::disabled(),
    )
}

/// Full graph assembly supporting prior [`LaneHint`] continuity hints,
/// supernode coarsening, and virtualized linear-run collapsing before lane
/// solving.
#[allow(clippy::too_many_arguments)]
pub fn assemble_commit_graph_full(
    mut raw_commits: Vec<RawCommitNode>,
    max_commits: usize,
    filter: &CommitFilter,
    refs: Vec<RefDecoration>,
    default_branch: Option<&str>,
    head_id: Option<String>,
    mut notes: GraphNotes,
    lane_hints: &HashMap<String, LaneHint>,
    coarsen: &CoarsenOptions,
    collapse_options: &crate::graph::LinearRunCollapseOptions,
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

    // Virtualized linear-run collapsing takes precedence when explicitly
    // enabled (or when coarsening is off and linear collapse activates);
    // otherwise supernode coarsening runs when active. Both run before lane
    // solving so every lane invariant holds on the resulting DAG.
    let run_linear_collapse = collapse_options.enabled == Some(true)
        || (!coarsen.should_activate(raw_commits.len())
            && collapse_options.should_collapse(raw_commits.len()));

    let rows = if run_linear_collapse {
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
        let collapsed =
            crate::graph::collapse_linear_runs(&raw_commits, &pinned_ids, collapse_options);
        if let Some(note) = collapsed.notice() {
            notes.notices.push(note);
        }
        let mut solved = LaneSolver::new(12).solve_with_hints(collapsed.commits, &hint, lane_hints);
        if collapsed.run_metadata.len() == solved.len() {
            for (row, meta) in solved.iter_mut().zip(collapsed.run_metadata) {
                row.collapsed_run = meta;
            }
        }
        solved
    } else if coarsen.should_activate(raw_commits.len()) {
        let mut coarsened =
            coarsen_history(&raw_commits, &refs, head_id.as_deref(), &hint, coarsen);
        notes.notices.extend(coarsened.notice());

        let mut rows = LaneSolver::new(12).solve_with_hints(coarsened.commits, &hint, lane_hints);
        if !coarsened.supernodes.is_empty() {
            for row in &mut rows {
                if let Some(meta) = coarsened.supernodes.remove(&row.id) {
                    row.supernode = Some(meta);
                }
            }
        }
        rows
    } else {
        LaneSolver::new(12).solve_with_hints(raw_commits, &hint, lane_hints)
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

/// Fetches a viewport slice `[start_row .. start_row + count]` from a cached
/// solved commit-graph session, along with boundary active-lane state and
/// exact crossing edges entering `start_row`.
#[tauri::command(async)]
pub async fn cmd_get_commit_graph_slice(
    handle: String,
    start_row: usize,
    count: usize,
) -> Result<CommitGraphSlice, IpcError> {
    off_thread(move || commit_graph_slice(&handle, start_row, count)).await
}

/// Synchronous inner implementation of [`cmd_get_commit_graph_slice`], testable
/// without spawning onto the Tauri blocking pool.
pub fn commit_graph_slice(
    handle: &str,
    start_row: usize,
    count: usize,
) -> Result<CommitGraphSlice, CommandError> {
    let session = {
        let mut cache = global_graph_cache()
            .lock()
            .map_err(|_| CommandError::from("graph session cache lock poisoned"))?;
        cache.get_by_handle(handle)
    };
    let Some(session) = session else {
        return Err(CommandError::from(format!(
            "graph session evicted: handle {handle} not found"
        )));
    };
    Ok(session.slice(start_row, count))
}

/// Encodes a [`CommitGraphPayload`] into the compact `GPBG` v1 binary wire format.
pub fn encode_commit_graph_payload(payload: &CommitGraphPayload) -> Vec<u8> {
    let meta = crate::graph::GraphPayloadMeta {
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
    crate::graph::encode_graph_binary(&payload.rows, &meta)
}

/// Decodes a `GPBG` v1 binary wire frame back into a [`CommitGraphPayload`].
pub fn decode_commit_graph_payload(
    bytes: &[u8],
) -> Result<CommitGraphPayload, crate::graph::BinaryGraphError> {
    let decoded = crate::graph::decode_graph_binary(bytes)?;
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

/// One page of solved graph rows, with the refs that decorate them.
///
/// `ref_scope` decides which refs seed the walk AND which refs get labelled —
/// one answer for both, so the graph cannot draw a lane it has no name for
/// (see [`crate::graph::ref_scope`]). `None` means the named set: branches,
/// remote-tracking branches, tags and HEAD.
///
/// `known_token` is the [`CommitGraphPayload::graph_token`] of the page the
/// client already holds for this same view. When it still names the
/// repository's state the answer is `unchanged`: no history walk, no lane
/// solve, no rows on the wire. It only ever short-circuits — a page is always
/// one lane solve over its whole window, never stitched from two.
///
/// `viewport_rows`, when `Some(n)`, retains the full solved graph in the
/// bounded backend LRU cache and returns only the initial `0..n` slice on the
/// wire alongside `handle`, `total_rows`, and `max_lane`.
// The IPC arguments are flat, as for the other wide commands (cmd_add_worktree,
// cmd_terminal_spawn): request_id (read cancellation), known_token (graph
// token), and viewport_rows (server-side viewport windowing) joined the command.
#[tauri::command(async)]
#[allow(clippy::too_many_arguments)]
pub async fn cmd_get_commit_graph(
    repo_path: String,
    max_commits: usize,
    query: Option<String>,
    revision: Option<String>,
    skip: Option<usize>,
    ref_scope: Option<RefScope>,
    request_id: Option<String>,
    known_token: Option<String>,
    coarsen_mode: Option<CoarsenMode>,
    expanded_span_ids: Option<Vec<String>>,
    max_refs: Option<usize>,
    pinned_refs: Option<Vec<String>>,
    collapse_linear_runs: Option<bool>,
    expanded_runs: Option<Vec<String>>,
    viewport_rows: Option<usize>,
) -> Result<tauri::ipc::Response, IpcError> {
    // Registered before the body is queued, so a cancel that arrives while
    // the walk waits for a pool thread still finds it. Only the history walk
    // (the long pole) is cancellable; the short probes beside it run on.
    let read = ReadScope::open(request_id.as_deref());
    let bytes = off_thread(move || {
        // In force on the pool thread; `commit_graph_page` carries it into the
        // walk, whether the walk runs beside the probes or after them.
        let _cancellable = read.enter();
        let payload = commit_graph_page_full(
            repo_path,
            max_commits,
            query,
            revision,
            skip,
            ref_scope,
            known_token,
            coarsen_mode,
            expanded_span_ids,
            max_refs,
            pinned_refs,
            collapse_linear_runs,
            expanded_runs,
            viewport_rows,
        )?;
        Ok(encode_commit_graph_payload(&payload))
    })
    .await?;
    Ok(tauri::ipc::Response::new(bytes))
}

/// A token names a graph page by four hashes and the second it was issued.
///
/// * **view**: the arguments the page was asked for (repository, window size,
///   query, ref scope), so a token for one window cannot answer for another.
/// * **stamp**: the settled fingerprint of the files that rewrite history
///   (`shallow`, grafts, replace refs) or change how refs resolve (config,
///   packed and reftable stores) and of every loose ref. It must be settled:
///   within the filesystem's timestamp tick a write is indistinguishable from
///   the state stamped.
/// * **content**: the ref tips the page starts from (HEAD, decorations, default
///   branch, notices), compared by content. A degraded facet (any warning) has
///   none, so a probe that failed is retried on the next reload instead of
///   being answered `unchanged` forever.
/// * **window**: the commits the walk returned (every field of every row it
///   read, the has_more probe included) and what anchors the mainline, so a
///   ref change that moved nothing the page draws is recognised after the walk
///   without a lane solve or a row on the wire; see [`window_key`]. Absent
///   (zero) for a filtered view, whose notices come from assembly.
///
/// The first two are known before anything is read, which is what lets a
/// request decide whether the token can still hold without waiting for the
/// probes; see [`token_may_hold`].
struct TokenParts<'a> {
    view: &'a str,
    stamp: &'a str,
    content: &'a str,
    window: &'a str,
    issued: u64,
}

/// Hex digits per hash in a token.
const HASH_HEX: usize = 16;

fn split_token(token: &str) -> Option<TokenParts<'_>> {
    let (hashes, issued) = token.split_once('-')?;
    if hashes.len() != 4 * HASH_HEX || !hashes.is_ascii() {
        return None;
    }
    Some(TokenParts {
        view: &hashes[..HASH_HEX],
        stamp: &hashes[HASH_HEX..2 * HASH_HEX],
        content: &hashes[2 * HASH_HEX..3 * HASH_HEX],
        window: &hashes[3 * HASH_HEX..],
        issued: issued.parse().ok()?,
    })
}

fn hex(hash: u64) -> String {
    format!("{hash:016x}")
}

fn hash_of(parts: impl std::hash::Hash) -> u64 {
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    parts.hash(&mut hasher);
    hasher.finish()
}

/// The hash of the arguments a page is asked for, including coarsening mode
/// and canonicalized expanded span IDs so toggling coarsening or expanding a
/// span invalidates `graph_token`.
#[cfg(test)]
pub(super) fn view_key(
    repo_path: &str,
    max_commits: usize,
    query: Option<&str>,
    ref_scope: RefScope,
    coarsen_mode: CoarsenMode,
    expanded_span_ids: &[String],
) -> u64 {
    view_key_with_options(
        repo_path,
        max_commits,
        query,
        ref_scope,
        coarsen_mode,
        expanded_span_ids,
        &crate::graph::RefScopeBounds::auto(),
        &crate::graph::LinearRunCollapseOptions::auto(),
    )
}

/// The hash of the full page request arguments, including coarsening mode,
/// expanded spans, bounded ref-scope settings, and linear-run collapse/expansion
/// options so `graph_token` caching stays exact across all toggles.
#[allow(clippy::too_many_arguments)]
pub(super) fn view_key_with_options(
    repo_path: &str,
    max_commits: usize,
    query: Option<&str>,
    ref_scope: RefScope,
    coarsen_mode: CoarsenMode,
    expanded_span_ids: &[String],
    bounds: &crate::graph::RefScopeBounds,
    collapse: &crate::graph::LinearRunCollapseOptions,
) -> u64 {
    let mut canonical_spans: Vec<&str> = expanded_span_ids.iter().map(String::as_str).collect();
    canonical_spans.sort_unstable();
    canonical_spans.dedup();
    hash_of((
        repo_path,
        max_commits,
        query,
        ref_scope == RefScope::All,
        coarsen_mode,
        canonical_spans,
        bounds.max_refs,
        &bounds.pinned_refs,
        collapse.enabled,
        &collapse.expanded_runs,
    ))
}

/// The hash of the ref tips a page starts from, or `None` when the page cannot
/// be vouched for (any warning).
fn content_key(
    head_id: Option<&str>,
    refs: &[RefDecoration],
    default_branch: Option<&str>,
    notes: &GraphNotes,
) -> Option<u64> {
    if !notes.warnings.is_empty() {
        return None;
    }
    let refs = serde_json::to_vec(refs).ok()?;
    Some(hash_of((head_id, &refs, default_branch, &notes.notices)))
}

fn issued_token(view: u64, stamp: u64, content: u64, window: u64, issued: u64) -> String {
    format!(
        "{}{}{}{}-{issued}",
        hex(view),
        hex(stamp),
        hex(content),
        hex(window)
    )
}

/// The hash of what a page draws that the walk decides: every field of every
/// commit read (a replace ref changes a commit's parents under the same id) and
/// the refs that anchor the straight mainline column. Equal hashes mean the
/// lane solver gets the same input, so a ref that moved without changing either
/// (a new branch or tag, a tip shared by two refs, a ref moving within or
/// beyond the window) leaves the drawn page as it was. Never zero, which a
/// token carries for "no window hash".
fn window_key(
    raw: &[RawCommitNode],
    refs: &[RefDecoration],
    default_branch: Option<&str>,
    head_id: Option<&str>,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    raw.len().hash(&mut hasher);
    for commit in raw {
        commit.id.hash(&mut hasher);
        commit.parent_ids.hash(&mut hasher);
        commit.timestamp.hash(&mut hasher);
        commit.author_name.hash(&mut hasher);
        commit.author_email.hash(&mut hasher);
        commit.summary.hash(&mut hasher);
    }
    let mainline = resolve_mainline_hint(refs, default_branch, head_id);
    mainline.tips.hash(&mut hasher);
    mainline.hint.fallback_tip.hash(&mut hasher);
    // The fallback rail is labelled by the HEAD branch's name.
    refs.iter()
        .find(|r| r.is_head)
        .map(|r| r.name.as_str())
        .hash(&mut hasher);
    hasher.finish() | 1
}

/// True when `known` was issued for this view, is still fresh and names this
/// window, whatever refs have moved since.
fn token_names_window(known: &str, view: u64, window: u64) -> bool {
    split_token(known).is_some_and(|parts| {
        parts.view == hex(view) && parts.window == hex(window) && token_fresh(parts.issued)
    })
}

/// Seconds since the Unix epoch on the clock the ref cache judges stamps by.
fn issue_seconds() -> u64 {
    crate::engine::ref_cache::wall_now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// True while a token is younger than the ref cache's TTL. The stamp cannot
/// see everything a graph is a function of (a file pulled in by `include.path`
/// can switch off replace refs without touching any stamped file), which is
/// why the ref cache bounds every answer by [`crate::engine::ref_cache::TTL`];
/// a token carries the same bound. An issue time in the future (the clock
/// stepped back) is not trusted. Judged on the clock a test can pin.
fn token_fresh(issued: u64) -> bool {
    issue_seconds()
        .checked_sub(issued)
        .is_some_and(|age| age < crate::engine::ref_cache::TTL.as_secs())
}

/// Whether `known` can still hold for this request, from what is known before
/// any probe runs: the same view, the same stamp, not expired. A request whose
/// token fails this is certain to be answered in full, so it starts its walk at
/// once beside the probes, exactly as a request with no token does; only a
/// token that passes waits for the probes to compare tip content. This is one
/// comparison of a stamp already read, not a second read of anything.
pub(super) fn token_may_hold(known: &str, view: u64, stamp: u64) -> bool {
    split_token(known).is_some_and(|parts| {
        parts.view == hex(view) && parts.stamp == hex(stamp) && token_fresh(parts.issued)
    })
}

/// True when `known` names exactly this view, stamp and tip content and is
/// still fresh.
fn token_names(known: &str, view: u64, stamp: u64, content: u64) -> bool {
    split_token(known).is_some_and(|parts| {
        parts.view == hex(view)
            && parts.stamp == hex(stamp)
            && parts.content == hex(content)
            && token_fresh(parts.issued)
    })
}

/// The settled fingerprint of the files [`graph_token`] stands on, read now.
pub(super) fn graph_stamp(repo_path: &str, ref_scope: RefScope) -> Option<u64> {
    crate::engine::ref_cache::stamp(
        Path::new(repo_path),
        crate::graph::decoration_patterns(ref_scope),
    )?
    .settled_fingerprint()
}

/// Maximum cached graph windows held across all repositories and worktrees.
const MAX_WINDOW_CACHE_ENTRIES: usize = 64;
/// Maximum total estimated bytes held in the per-view graph window cache.
const MAX_WINDOW_CACHE_BYTES: usize = 64 * 1024 * 1024;
/// Maximum estimated bytes for a single cached window entry.
const MAX_WINDOW_CACHE_ENTRY_BYTES: usize = 24 * 1024 * 1024;
/// Maximum total raw commit rows held across all cached windows.
const MAX_WINDOW_CACHE_TOTAL_ROWS: usize = 150_000;
/// Maximum incremental prefix commits spliced before falling back to a full walk.
const SPLICE_PREFIX_CAP: usize = 512;

/// Cached plain first-page window used for incremental `old-tips..new-tips`
/// splicing and cross-reload `LaneHint` continuity.
struct CachedGraphWindow {
    raw_commits: Vec<RawCommitNode>,
    tip_ids: Vec<String>,
    history_rewrite_stamp: u64,
    mainline_id: Option<String>,
    lane_hints: HashMap<String, LaneHint>,
    approx_bytes: usize,
}

struct WindowCacheEntry {
    window: Arc<CachedGraphWindow>,
    last_used: u64,
}

#[derive(Default)]
struct GraphWindowCache {
    entries: HashMap<(u64, String), WindowCacheEntry>,
    total_bytes: usize,
    total_rows: usize,
    clock: u64,
}

impl GraphWindowCache {
    fn get(&mut self, view: u64, token: &str) -> Option<Arc<CachedGraphWindow>> {
        let key = (view, token.to_string());
        let entry = self.entries.get_mut(&key)?;
        self.clock = self.clock.wrapping_add(1);
        entry.last_used = self.clock;
        Some(Arc::clone(&entry.window))
    }

    fn insert(&mut self, view: u64, token: String, window: CachedGraphWindow) {
        if window.approx_bytes > MAX_WINDOW_CACHE_ENTRY_BYTES
            || window.raw_commits.len() > MAX_WINDOW_CACHE_TOTAL_ROWS
        {
            return;
        }
        let key = (view, token);
        if let Some(prev) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.window.approx_bytes);
            self.total_rows = self
                .total_rows
                .saturating_sub(prev.window.raw_commits.len());
        }
        self.clock = self.clock.wrapping_add(1);
        let bytes = window.approx_bytes;
        let rows = window.raw_commits.len();
        self.entries.insert(
            key,
            WindowCacheEntry {
                window: Arc::new(window),
                last_used: self.clock,
            },
        );
        self.total_bytes += bytes;
        self.total_rows += rows;

        while self.entries.len() > MAX_WINDOW_CACHE_ENTRIES
            || self.total_bytes > MAX_WINDOW_CACHE_BYTES
            || self.total_rows > MAX_WINDOW_CACHE_TOTAL_ROWS
        {
            let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest_key) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.window.approx_bytes);
                self.total_rows = self
                    .total_rows
                    .saturating_sub(removed.window.raw_commits.len());
            }
        }
    }
}

fn window_cache() -> &'static Mutex<GraphWindowCache> {
    static CACHE: OnceLock<Mutex<GraphWindowCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(GraphWindowCache::default()))
}

fn window_cache_get(view: u64, token: &str) -> Option<Arc<CachedGraphWindow>> {
    window_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(view, token)
}

fn window_cache_insert(view: u64, token: String, window: CachedGraphWindow) {
    window_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(view, token, window);
}

/// Returns `(entries, total_bytes, total_rows)` currently held in the bounded
/// commit-graph window cache, for diagnostics and bounds verification tests.
pub fn graph_window_cache_stats() -> (usize, usize, usize) {
    let guard = window_cache().lock().unwrap_or_else(|e| e.into_inner());
    (guard.entries.len(), guard.total_bytes, guard.total_rows)
}

fn estimate_window_bytes(
    raw_commits: &[RawCommitNode],
    tip_ids: &[String],
    lane_hints: &HashMap<String, LaneHint>,
    token: &str,
) -> usize {
    let commit_bytes: usize = raw_commits
        .iter()
        .map(|c| {
            std::mem::size_of::<RawCommitNode>()
                + c.id.len()
                + c.author_name.len()
                + c.author_email.len()
                + c.summary.len()
                + c.parent_ids.len() * std::mem::size_of::<String>()
                + c.parent_ids.iter().map(String::len).sum::<usize>()
        })
        .sum();
    let tip_bytes: usize = tip_ids
        .iter()
        .map(|t| std::mem::size_of::<String>() + t.len())
        .sum();
    let hint_bytes: usize = lane_hints
        .keys()
        .map(|k| std::mem::size_of::<String>() + k.len() + std::mem::size_of::<LaneHint>() + 16)
        .sum();
    std::mem::size_of::<CachedGraphWindow>() + token.len() + commit_bytes + tip_bytes + hint_bytes
}

fn collect_tip_ids(refs: &[RefDecoration], head_id: Option<&str>) -> Vec<String> {
    let mut tips: Vec<String> = refs
        .iter()
        .filter(|r| !r.commit_id.is_empty())
        .map(|r| r.commit_id.clone())
        .collect();
    if let Some(head) = head_id.filter(|h| !h.is_empty()) {
        tips.push(head.to_string());
    }
    tips.sort();
    tips.dedup();
    tips
}

fn build_lane_hints(rows: &[VisualCommitRow]) -> HashMap<String, LaneHint> {
    let mut hints = HashMap::with_capacity(rows.len());
    for row in rows {
        hints.insert(
            row.id.clone(),
            LaneHint {
                column: row.lane,
                color: row.color_index,
            },
        );
    }
    hints
}

/// Attempts an incremental `old-tips..new-tips` walk and splices the prefix
/// onto `cached.raw_commits`, trimmed to `fetch_limit`. Returns `None` on any
/// precondition failure or ambiguity so the caller falls back to a cold full
/// walk with guaranteed parity.
#[allow(clippy::too_many_arguments)]
fn try_incremental_splice(
    repo_path: &str,
    cached: &CachedGraphWindow,
    new_tips: &[String],
    refs: &[RefDecoration],
    default_branch: Option<&str>,
    head_id: Option<&str>,
    max_commits: usize,
    fetch_limit: usize,
    rewrite_stamp_before: Option<u64>,
) -> Option<Vec<RawCommitNode>> {
    if rewrite_stamp_before != Some(cached.history_rewrite_stamp) {
        return None;
    }
    if new_tips == cached.tip_ids.as_slice() {
        return Some(cached.raw_commits.clone());
    }
    let old_tip_set: HashSet<&str> = cached.tip_ids.iter().map(String::as_str).collect();
    let new_tip_set: HashSet<&str> = new_tips.iter().map(String::as_str).collect();
    let added_tips: Vec<&str> = new_tips
        .iter()
        .map(String::as_str)
        .filter(|t| !old_tip_set.contains(t))
        .collect();
    let removed_tips: Vec<&str> = cached
        .tip_ids
        .iter()
        .map(String::as_str)
        .filter(|t| !new_tip_set.contains(t))
        .collect();

    if added_tips.is_empty() {
        // Tips were only deleted or rewound to existing tips; fall back to
        // a full walk so dropped commits never linger in the window.
        return None;
    }
    if added_tips.len() > 1 {
        // Multiple independent tips moved simultaneously; fall back to avoid
        // any `--topo-order` interleaving ambiguity.
        return None;
    }

    let prefix_cap = max_commits.min(SPLICE_PREFIX_CAP);
    let prefix = GitReader::read_commit_history_range(
        repo_path,
        new_tips,
        &cached.tip_ids,
        prefix_cap.saturating_add(1),
    )
    .ok()?;
    if prefix.len() > prefix_cap {
        return None;
    }
    if prefix.is_empty() {
        // The added tip was already reachable from `old_tips` (for example a
        // new branch or tag pointing at an existing ancestor).
        return removed_tips.is_empty().then(|| cached.raw_commits.clone());
    }

    let prefix_ids: HashSet<&str> = prefix.iter().map(|c| c.id.as_str()).collect();
    let prefix_parents: HashSet<&str> = prefix
        .iter()
        .flat_map(|c| c.parent_ids.iter().map(String::as_str))
        .collect();

    // Every removed old tip must be directly reached by `prefix`, proving no
    // tip was deleted, force-pushed away, or rebased.
    if !removed_tips.iter().all(|t| prefix_parents.contains(t)) {
        return None;
    }

    // Exact `--topo-order` parity check: when `cached.raw_commits` is
    // non-empty, `prefix` must attach exclusively to `cached.raw_commits[0]`
    // and its tip must be strictly newer than the previous top commit (or be
    // the sole tip), guaranteeing `prefix ++ cached.raw_commits` matches cold
    // `git log --topo-order` row-for-row.
    if let Some(old_top) = cached.raw_commits.first() {
        for commit in &prefix {
            for parent in &commit.parent_ids {
                if !prefix_ids.contains(parent.as_str()) && parent != &old_top.id {
                    return None;
                }
            }
        }
        if new_tips.len() > 1 && prefix[0].timestamp <= old_top.timestamp {
            return None;
        }
    }

    let mut spliced = Vec::with_capacity(
        prefix
            .len()
            .saturating_add(cached.raw_commits.len())
            .min(fetch_limit),
    );
    spliced.extend(prefix);
    let remaining = fetch_limit.saturating_sub(spliced.len());
    spliced.extend(cached.raw_commits.iter().take(remaining).cloned());

    // Mainline anchor shift check: if a mainline was pinned before, it must
    // still be the same commit or its forward extension through `prefix`.
    if let Some(old_mainline) = cached.mainline_id.as_deref() {
        let new_mainline = resolve_mainline_hint(refs, default_branch, head_id);
        let chain = mainline_chain_ids(&spliced, &new_mainline.hint);
        let prefix_len = spliced.len().saturating_sub(remaining);
        let continuous = chain
            .iter()
            .take(prefix_len.saturating_add(1))
            .any(|id| id == old_mainline);
        if !continuous {
            return None;
        }
    }

    Some(spliced)
}

/// [`cmd_get_commit_graph`] on the calling thread, so a test can pin the
/// clock the stamps are judged by.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn commit_graph_page(
    repo_path: String,
    max_commits: usize,
    query: Option<String>,
    revision: Option<String>,
    skip: Option<usize>,
    ref_scope: Option<RefScope>,
    known_token: Option<String>,
    coarsen_mode: Option<CoarsenMode>,
    expanded_span_ids: Option<Vec<String>>,
    viewport_rows: Option<usize>,
) -> Result<CommitGraphPayload, CommandError> {
    commit_graph_page_full(
        repo_path,
        max_commits,
        query,
        revision,
        skip,
        ref_scope,
        known_token,
        coarsen_mode,
        expanded_span_ids,
        None,
        None,
        None,
        None,
        viewport_rows,
    )
}

/// [`cmd_get_commit_graph`] on the calling thread with bounded ref-scope and
/// linear-run collapse options.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn commit_graph_page_with_options(
    repo_path: String,
    max_commits: usize,
    query: Option<String>,
    revision: Option<String>,
    skip: Option<usize>,
    ref_scope: Option<RefScope>,
    known_token: Option<String>,
    max_refs: Option<usize>,
    pinned_refs: Option<Vec<String>>,
    collapse_linear_runs: Option<bool>,
    expanded_runs: Option<Vec<String>>,
) -> Result<CommitGraphPayload, CommandError> {
    commit_graph_page_full(
        repo_path,
        max_commits,
        query,
        revision,
        skip,
        ref_scope,
        known_token,
        None,
        None,
        max_refs,
        pinned_refs,
        collapse_linear_runs,
        expanded_runs,
        None,
    )
}

/// Full [`cmd_get_commit_graph`] execution on the calling thread with coarsening,
/// bounded ref-scope, linear-run collapse, and viewport windowing options.
#[allow(clippy::too_many_arguments)]
pub(super) fn commit_graph_page_full(
    repo_path: String,
    max_commits: usize,
    query: Option<String>,
    revision: Option<String>,
    skip: Option<usize>,
    ref_scope: Option<RefScope>,
    known_token: Option<String>,
    coarsen_mode: Option<CoarsenMode>,
    expanded_span_ids: Option<Vec<String>>,
    max_refs: Option<usize>,
    pinned_refs: Option<Vec<String>>,
    collapse_linear_runs: Option<bool>,
    expanded_runs: Option<Vec<String>>,
    viewport_rows: Option<usize>,
) -> Result<CommitGraphPayload, CommandError> {
    {
        // One row over the cap: the extra row is the has_more probe and is
        // dropped before lanes are solved. This arithmetic and the reader's
        // page_count_limit clamp must stay in lockstep — if the clamp swallows
        // the extra row, has_more dies at exactly MAX_HISTORY_COMMITS and a
        // ceiling-scale repository truncates silently (both helpers carry
        // tests pinning their side of the contract).
        let fetch_limit = graph_fetch_limit(max_commits);
        // Absent, or from a client built before the field existed: the named
        // set. A MALFORMED value never reaches here — serde refuses the whole
        // argument struct, which is the right answer at an IPC boundary and is
        // why the frontend normalizes the persisted preference before sending
        // it. Widening the graph beyond the refs it can label stays opt-in.
        let ref_scope = ref_scope.unwrap_or_default();
        let coarsen_mode = coarsen_mode.unwrap_or_default();
        let expanded_span_ids = expanded_span_ids.unwrap_or_default();
        let coarsen_options = CoarsenOptions {
            mode: coarsen_mode,
            threshold: DEFAULT_COARSEN_THRESHOLD,
            expanded_span_ids: expanded_span_ids.clone(),
            ..CoarsenOptions::default()
        };
        let bounds = crate::graph::RefScopeBounds::from_ipc(max_refs, pinned_refs);
        let collapse_opts =
            crate::graph::LinearRunCollapseOptions::from_ipc(collapse_linear_runs, expanded_runs);
        // Two lists, not one: see [`GraphNotes`]. `warnings` is what someone
        // has to fix; `notices` is what this graph is honestly not drawing.
        let mut notes = GraphNotes::default();
        // Parsing is pure string work, so it happens BEFORE the walk: a `path:`
        // token has to reach git itself. Narrowing a full walk afterwards left
        // every survivor naming parents that had been filtered out, and the
        // lane solver drew the result as disconnected stubs; git's own
        // path-limited log rewrites those parents to the nearest surviving
        // ancestors and keeps the history connected.
        let filter = query
            .as_deref()
            .map(CommitFilter::parse)
            .unwrap_or_default();
        let path_filter = filter.path.clone();
        // History is the long pole; HEAD and ref decorations are independent of
        // it, so they run concurrently instead of serializing three walks behind
        // one another on a large repository.
        // A named-scope walk deliberately leaves some refs out. Probing what
        // it left out only makes sense when the scope is what chose the tips:
        // an explicit `revision` already narrows the walk on the caller's
        // orders, and RefScope::All leaves nothing out to report.
        //
        // Paging is excluded too. What a scope hides is a property of the
        // repository's refs, not of the page being read, so re-probing on
        // every "load more" would spend a subprocess to recompute a warning
        // the first page already carries.
        let probe_hidden =
            revision.is_none() && ref_scope == RefScope::Named && skip.unwrap_or(0) == 0;
        // A token is only vouched for on the plain first page of a view: a
        // named revision may start anywhere in the ref store, and a paged read
        // is a different window. The stamp is read BEFORE anything is walked,
        // so a ref that moves during this load makes the token it issues stale
        // on arrival instead of naming a state newer than the rows.
        let tokenable = revision.is_none() && skip.unwrap_or(0) == 0;
        let issued = issue_seconds();
        let stamp_before = if tokenable {
            graph_stamp(&repo_path, ref_scope)
        } else {
            None
        };
        let view = view_key_with_options(
            &repo_path,
            max_commits,
            query.as_deref(),
            ref_scope,
            coarsen_mode,
            &expanded_span_ids,
            &bounds,
            &collapse_opts,
        );
        let cached_window = if tokenable && filter.is_empty() {
            known_token
                .as_deref()
                .filter(|known| {
                    split_token(known)
                        .is_some_and(|parts| parts.view == hex(view) && token_fresh(parts.issued))
                })
                .and_then(|known| window_cache_get(view, known))
        } else {
            None
        };
        let rewrite_stamp_before = if tokenable && filter.is_empty() {
            crate::engine::ref_cache::history_rewrite_fingerprint(Path::new(&repo_path))
        } else {
            None
        };
        let can_try_splice = cached_window
            .as_ref()
            .is_some_and(|cached| rewrite_stamp_before == Some(cached.history_rewrite_stamp));
        // The probes run before the walk when a token can still hold
        // (`unchanged` fast path) OR when a fresh cached window is eligible
        // for incremental `old-tips..new-tips` splicing. Any other request,
        // including one whose token is stale/unknown, starts the full walk at
        // once beside the probes.
        let probe_first = known_token
            .as_deref()
            .zip(stamp_before)
            .is_some_and(|(known, stamp)| token_may_hold(known, view, stamp))
            || can_try_splice;
        // When bounded ref-scope mode may apply (`RefScope::Named`, no explicit
        // revision, not explicitly Unlimited), resolve the bounded decoration
        // listing before launching the history walk so walk set and decoration
        // set are derived from ONE resolved ref list.
        let may_bound_refs =
            revision.is_none() && ref_scope == RefScope::Named && bounds.max_refs != Some(0);
        // A test's governor injection is thread-local, so the helper that walks
        // history takes the command's, as `off_thread` does for the pool thread.
        #[cfg(test)]
        let injected = crate::sysload::injected_governor_input();
        // The request's cancel flag is thread-local and does not follow a
        // spawn, so the walk puts it in force on whichever thread runs it.
        let walk_cancel = crate::engine::process::read_cancel::current();
        let run_walk = |walk_refs: Option<&[String]>| {
            #[cfg(test)]
            let _carried = injected.clone().map(crate::sysload::inject_governor);
            let _cancellable = crate::engine::process::read_cancel::enter(walk_cancel.as_ref());
            GitReader::read_commit_history_paged_with_refs(
                &repo_path,
                skip.unwrap_or(0),
                fetch_limit,
                revision.as_deref(),
                path_filter.as_deref(),
                ref_scope,
                walk_refs,
            )
        };
        let (history, head, refs, default_branch, hidden) = std::thread::scope(|scope| {
            let overlap_walk = !probe_first && !may_bound_refs;
            let history = overlap_walk.then(|| scope.spawn(|| run_walk(None)));
            let repo2 = repo_path.clone();
            let head = scope.spawn(move || GitReader::head_id(&repo2));
            let repo4 = repo_path.clone();
            let default_branch_handle = scope.spawn(move || GitReader::default_branch_name(&repo4));
            let repo5 = repo_path.clone();
            let hidden = scope.spawn(move || {
                probe_hidden
                    .then(|| crate::graph::probe_hidden_history(&repo5))
                    .transpose()
            });
            let (default_branch, refs) = if may_bound_refs {
                let default_branch = default_branch_handle.join();
                let default_branch_hint = match &default_branch {
                    Ok(Ok(name)) => name.as_deref(),
                    _ => None,
                };
                let refs = Ok(crate::graph::list_ref_decorations_with_bounds(
                    &repo_path,
                    ref_scope,
                    &bounds,
                    default_branch_hint,
                ));
                (default_branch, refs)
            } else {
                let repo3 = repo_path.clone();
                let bounds_ref = &bounds;
                let refs = scope.spawn(move || {
                    crate::graph::list_ref_decorations_with_bounds(
                        &repo3, ref_scope, bounds_ref, None,
                    )
                });
                (default_branch_handle.join(), refs.join())
            };
            (
                history.map(|walk| walk.join()),
                head.join(),
                refs,
                default_branch,
                hidden.join(),
            )
        });
        // A failed HEAD or decoration probe degrades exactly one facet of an
        // otherwise-good payload; record it instead of rendering a fallback
        // indistinguishable from an honest empty set (ai's warnings pattern).
        let head_id = match head {
            Ok(Ok(id)) => Some(id),
            Ok(Err(err)) => {
                if head_is_unborn(Path::new(&repo_path), err.message()) {
                    notes.notices.push(UNBORN_HEAD_NOTICE.into());
                } else {
                    notes.warnings.push(format!(
                        "HEAD unavailable ({err}); commit graph may lack the HEAD marker",
                        err = err.message()
                    ));
                }
                None
            }
            Err(_) => {
                notes.warnings.push(
                    "background task failed (thread panic): HEAD probe died; commit graph may \
                     lack the HEAD marker"
                        .into(),
                );
                None
            }
        };
        let (refs, walk_refs, tips_complete) = match refs {
            Ok(Ok(listing)) => {
                let complete = listing.tags_dropped == 0
                    && listing.other_dropped == 0
                    && listing.branches_excluded == 0
                    && listing.remotes_excluded == 0;
                // A capped label set must not pass for a complete one: the
                // rows are still drawn, so silence here would leave a chip
                // missing with nothing to explain it. A notice rather than a
                // warning — the listing succeeded and the cap is ours, so
                // there is nothing here for anyone to fix.
                if let Some(note) = listing.bounded_ref_notice() {
                    notes.notices.push(note);
                }
                if let Some(note) = listing.truncation_warning() {
                    notes.notices.push(note);
                }
                (listing.decorations, listing.walk_refs, complete)
            }
            Ok(Err(err)) => {
                notes.warnings.push(format!(
                    "ref decorations unavailable ({err}); branches/tags will not be labeled",
                    err = err.message()
                ));
                (Vec::new(), None, false)
            }
            Err(_) => {
                notes.warnings.push(
                    "background task failed (thread panic): ref decoration walk died; \
                     branches/tags will not be labeled"
                        .into(),
                );
                (Vec::new(), None, false)
            }
        };
        // The default-branch probe only picks WHICH branch is kept straight;
        // losing it degrades to the conventional names, then HEAD — recorded
        // so a mainline anchored on the wrong branch is never a silent guess.
        let default_branch = match default_branch {
            Ok(Ok(name)) => name,
            Ok(Err(err)) => {
                notes.warnings.push(format!(
                    "default branch unresolved ({err}); the straight mainline column is \
                     anchored on a conventional branch name or HEAD",
                    err = err.message()
                ));
                None
            }
            Err(_) => {
                notes.warnings.push(
                    "background task failed (thread panic): default branch probe died; the \
                     straight mainline column is anchored on a conventional branch name or HEAD"
                        .into(),
                );
                None
            }
        };

        // History outside the walked scope is data, not an error: it is named
        // so the reader can tell "GitPulse is not drawing this" apart from
        // "this does not exist" — the same reason a dangling edge draws a stub
        // instead of a line to whatever sits on the next row.
        match hidden {
            Ok(Ok(Some(hidden))) => {
                if let Some(note) = crate::graph::hidden_ref_warning(&hidden) {
                    notes.notices.push(note);
                }
            }
            Ok(Ok(None)) => {}
            Ok(Err(err)) => notes.warnings.push(format!(
                "hidden-ref probe failed ({err}); refs outside branches, remotes and tags may \
                 hold history this graph does not draw",
                err = err.message()
            )),
            Err(_) => notes.warnings.push(
                "background task failed (thread panic): hidden-ref probe died; refs outside \
                 branches, remotes and tags may hold history this graph does not draw"
                    .into(),
            ),
        }

        // What this page is a function of, as it stands now. Compared with the
        // client's token before any history is read, and issued with the page
        // otherwise.
        let current = tokenable
            .then(|| {
                let stamp = stamp_before?;
                let content =
                    content_key(head_id.as_deref(), &refs, default_branch.as_deref(), &notes)?;
                Some((stamp, content))
            })
            .flatten();
        if let (Some(known), Some((stamp, content))) = (known_token.as_deref(), current) {
            if token_names(known, view, stamp, content) {
                let cached_meta = viewport_rows.and_then(|_| {
                    global_graph_cache()
                        .lock()
                        .ok()
                        .and_then(|mut cache| cache.touch_by_token(&repo_path, view, known))
                });
                return Ok(CommitGraphPayload {
                    rows: Vec::new(),
                    head_id,
                    refs: Vec::new(),
                    has_more: false,
                    warnings: notes.warnings,
                    notices: notes.notices,
                    mainline_id: None,
                    mainline_name: None,
                    // The token it came with, so its age keeps counting from
                    // the load that really read the page.
                    graph_token: Some(known.to_string()),
                    unchanged: true,
                    window_unchanged: false,
                    handle: cached_meta.as_ref().map(|s| s.handle.clone()),
                    total_rows: cached_meta.as_ref().map(|s| s.rows.len()),
                    max_lane: cached_meta.as_ref().map(|s| s.max_lane),
                });
            }
        }

        let tip_ids = if tokenable && filter.is_empty() && tips_complete {
            Some(collect_tip_ids(&refs, head_id.as_deref()))
        } else {
            None
        };

        // Try the incremental `old-tips..new-tips` splice before falling back
        // to the full history walk.
        let spliced_raw = if history.is_none() && notes.warnings.is_empty() {
            match (cached_window.as_deref(), tip_ids.as_deref()) {
                (Some(cached), Some(new_tips)) => try_incremental_splice(
                    &repo_path,
                    cached,
                    new_tips,
                    &refs,
                    default_branch.as_deref(),
                    head_id.as_deref(),
                    max_commits,
                    fetch_limit,
                    rewrite_stamp_before,
                ),
                _ => None,
            }
        } else {
            None
        };

        // The walk runs on its own thread; a refusal there comes back in its
        // error with its kind, so a deferred history read is typed (and
        // retried) as it is when the walk runs inline.
        let raw_commits = match spliced_raw {
            Some(raw) => raw,
            None => {
                let history = match history {
                    Some(history) => history,
                    None => std::thread::scope(|scope| {
                        let walk_refs_ref = walk_refs.as_deref();
                        scope.spawn(move || run_walk(walk_refs_ref)).join()
                    }),
                };
                let history = match history {
                    Ok(history) => history,
                    Err(_) => Err("history walker panicked".into()),
                };
                history?
            }
        };
        // What the walk returned, before any lane is solved. Computed for the
        // plain uncoarsened/uncollapsed view only: a filter, active coarsening,
        // or active linear-run collapse produces notices and ref-dependent span
        // boundaries during assembly.
        let effective_rows = raw_commits.len().min(max_commits);
        let may_coarsen = coarsen_options.should_activate(effective_rows);
        let may_collapse = collapse_opts.should_collapse(effective_rows);
        let window = (filter.is_empty() && !may_coarsen && !may_collapse).then(|| {
            window_key(
                &raw_commits,
                &refs,
                default_branch.as_deref(),
                head_id.as_deref(),
            )
        });
        if let (Some(known), Some(window)) = (known_token.as_deref(), window) {
            if tokenable && notes.warnings.is_empty() && token_names_window(known, view, window) {
                // A token for the new state when the stamp has settled, else
                // none. Never the one held: these refs were read after that
                // token's state, so pairing them with it would let a later
                // reload whose fingerprint returned to the old one (a loose
                // ref created then deleted) match it and be answered
                // unchanged while the client still draws the refs of the
                // moved state. The client drops the token it offered when no
                // new one comes back, so the next reload is a full read.
                let token = match current {
                    Some((stamp, content))
                        if stamp_before.is_some()
                            && graph_stamp(&repo_path, ref_scope) == stamp_before =>
                    {
                        Some(issued_token(view, stamp, content, window, issued))
                    }
                    _ => None,
                };
                if let (Some(ref new_token), Some(cached), Some(new_tips), Some(rw_stamp)) = (
                    &token,
                    cached_window.as_deref(),
                    tip_ids.as_ref(),
                    rewrite_stamp_before,
                ) {
                    if crate::engine::ref_cache::history_rewrite_fingerprint(Path::new(&repo_path))
                        == Some(rw_stamp)
                    {
                        let approx_bytes = estimate_window_bytes(
                            &raw_commits,
                            new_tips,
                            &cached.lane_hints,
                            new_token,
                        );
                        window_cache_insert(
                            view,
                            new_token.clone(),
                            CachedGraphWindow {
                                raw_commits,
                                tip_ids: new_tips.clone(),
                                history_rewrite_stamp: rw_stamp,
                                mainline_id: cached.mainline_id.clone(),
                                lane_hints: cached.lane_hints.clone(),
                                approx_bytes,
                            },
                        );
                    }
                }
                let handle = viewport_rows.and_then(|_| {
                    global_graph_cache().lock().ok().and_then(|mut cache| {
                        cache.update_token_for_view(&repo_path, view, known, token.clone())
                    })
                });
                return Ok(CommitGraphPayload {
                    rows: Vec::new(),
                    head_id,
                    refs,
                    has_more: false,
                    warnings: notes.warnings,
                    notices: notes.notices,
                    mainline_id: None,
                    mainline_name: None,
                    graph_token: token,
                    unchanged: false,
                    window_unchanged: true,
                    handle,
                    total_rows: None,
                    max_lane: None,
                });
            }
        }
        let empty_hints = HashMap::new();
        let prior_hints = cached_window
            .as_deref()
            .map_or(&empty_hints, |cached| &cached.lane_hints);
        let raw_for_cache = if tokenable && filter.is_empty() && tips_complete {
            Some(raw_commits.clone())
        } else {
            None
        };
        let mut payload = assemble_commit_graph_full(
            raw_commits,
            max_commits,
            &filter,
            refs,
            default_branch.as_deref(),
            head_id,
            notes,
            prior_hints,
            &coarsen_options,
            &collapse_opts,
        );
        // Vouched for only if no ref, config or history-rewriting file moved
        // while the page was being drawn: the rows were read after the stamp
        // and the decorations in the same window, so an unchanged stamp ties
        // them to one state.
        if tokenable && stamp_before.is_some() && graph_stamp(&repo_path, ref_scope) == stamp_before
        {
            payload.graph_token = current.map(|(stamp, content)| {
                issued_token(view, stamp, content, window.unwrap_or(0), issued)
            });
            if let (Some(ref new_token), Some(raw_cached), Some(new_tips), Some(rw_stamp)) = (
                &payload.graph_token,
                raw_for_cache,
                tip_ids,
                rewrite_stamp_before,
            ) {
                if crate::engine::ref_cache::history_rewrite_fingerprint(Path::new(&repo_path))
                    == Some(rw_stamp)
                {
                    let lane_hints = build_lane_hints(&payload.rows);
                    let approx_bytes =
                        estimate_window_bytes(&raw_cached, &new_tips, &lane_hints, new_token);
                    window_cache_insert(
                        view,
                        new_token.clone(),
                        CachedGraphWindow {
                            raw_commits: raw_cached,
                            tip_ids: new_tips,
                            history_rewrite_stamp: rw_stamp,
                            mainline_id: payload.mainline_id.clone(),
                            lane_hints,
                            approx_bytes,
                        },
                    );
                }
            }
        }
        if let Some(viewport_count) = viewport_rows {
            let slice_count = viewport_count.max(1);
            let total_rows = payload.rows.len();
            if let Ok(mut cache) = global_graph_cache().lock() {
                let full_rows = std::mem::take(&mut payload.rows);
                let session = cache.insert(
                    SessionKey {
                        repo_path,
                        view_key: view,
                        graph_token: payload.graph_token.clone(),
                    },
                    full_rows,
                );
                let initial = session.slice(0, slice_count);
                payload.rows = initial.rows;
                payload.handle = Some(session.handle.clone());
                payload.total_rows = Some(total_rows);
                payload.max_lane = Some(session.max_lane);
            }
        }
        Ok(payload)
    }
}

/// Rows to request from the history walker for one graph page: the user's cap
/// plus one has_more probe row (dropped before lanes are solved).
pub(super) fn graph_fetch_limit(max_commits: usize) -> usize {
    max_commits.clamp(1, GitReader::MAX_HISTORY_COMMITS) + 1
}

/// Commits the stack's first read takes from the global history. Older forks
/// are found by the repair pass in [`stack_hierarchy`].
const STACK_HISTORY_WINDOW: usize = 2000;

/// Limits on the stack's repair pass. `max_commits` bounds the commits one
/// pass may emit; `deadline` bounds how long it may run.
#[derive(Debug, Clone, Copy)]
pub(super) struct StackWalkBudget {
    pub max_commits: usize,
    pub deadline: std::time::Duration,
}

impl StackWalkBudget {
    /// A far-beyond-any-real-stack ceiling, and a deadline that turns a
    /// pathological history into a labelled partial answer.
    pub(super) const PRODUCTION: Self = Self {
        max_commits: GitReader::MAX_HISTORY_COMMITS,
        deadline: std::time::Duration::from_secs(20),
    };
}

#[tauri::command(async)]
pub async fn cmd_get_stack_hierarchy(
    repo_path: String,
) -> Result<crate::stack::StackHierarchyPayload, IpcError> {
    off_thread(move || {
        stack_hierarchy(
            &repo_path,
            STACK_HISTORY_WINDOW,
            StackWalkBudget::PRODUCTION,
        )
    })
    .await
}

pub(super) fn stack_hierarchy(
    repo_path: &str,
    window: usize,
    budget: StackWalkBudget,
) -> Result<crate::stack::StackHierarchyPayload, CommandError> {
    let branches = GitReader::list_branches(repo_path)?;
    // Ground truth for the root designation comes from the backend, not a
    // frontend guess: list_branches already resolved the default branch
    // from the primary remote's HEAD (origin, gitlab, company forks all
    // resolve). A nonexistent name here would leave every node rootless.
    let locals: Vec<&BranchInfo> = branches.iter().filter(|b| !b.is_remote).collect();
    let default_branch = locals
        .iter()
        .find(|b| b.is_default)
        .or_else(|| locals.iter().find(|b| b.is_current))
        .map(|b| b.name.clone())
        .unwrap_or_else(|| "main".to_string());

    let mut branch_tips = HashMap::new();
    for b in &locals {
        branch_tips.insert(b.name.clone(), b.tip_commit_id.clone());
    }

    let raw_commits = GitReader::read_commit_history(repo_path, window, None)?;
    let mut commit_parents = HashMap::new();
    for c in raw_commits {
        commit_parents.insert(c.id, c.parent_ids);
    }

    let mut persisted_meta = crate::engine::git_reader::config_snapshot(Path::new(repo_path))
        .map(|cfg| crate::stack::parse_stack_metadata_from_config(&cfg))
        .unwrap_or_default();
    if let Ok(json_meta) = crate::engine::GitWriter::read_stack_metadata(Path::new(repo_path)) {
        persisted_meta.extend(json_meta);
    }

    let mut nodes = StackTreeEngine::build_stack_hierarchy_with_metadata(
        &branch_tips,
        &commit_parents,
        &default_branch,
        &persisted_meta,
    );

    // Deep-history repair: the global window truncates long-lived repos,
    // which used to silently misreport deep-stacked branches as roots. Every
    // branch the window left parentless is resolved from ONE shared
    // first-parent pass that stops at any known tip; the discovered edges are
    // merged into the parent map and the hierarchy is rebuilt once. A branch
    // whose chain reaches a root without meeting a tip stays honestly
    // parentless. A branch the pass could not finish (commit cap, deadline,
    // or a failed git) also stays parentless, but is COUNTED, so "we did not
    // get to it" never reads as "it sits on nothing".
    let tip_oids: HashSet<String> = branch_tips.values().cloned().collect();
    let candidates: Vec<&StackedBranchNode> = nodes
        .iter()
        .filter(|node| node.parent_branch_name.is_none() && node.branch_name != default_branch)
        .collect();
    let mut unresolved_branches = 0;
    let mut cut_short = false;
    let mut enriched = false;
    if !candidates.is_empty() {
        let tips: Vec<String> = candidates
            .iter()
            .map(|node| node.tip_commit_id.clone())
            .collect();
        let started = std::time::Instant::now();
        match GitReader::first_parent_pass(repo_path, &tips, budget.max_commits, budget.deadline) {
            Ok(pass) => {
                cut_short = pass.truncated();
                for node in &candidates {
                    let mut stop_at = tip_oids.clone();
                    stop_at.remove(&node.tip_commit_id);
                    let mut outcome = pass.chain(&node.tip_commit_id, &stop_at);
                    // The commit cap is shared, and a pass is read newest
                    // first across every tip, so one deep unrelated branch
                    // can spend the cap before a shallow branch's fork point
                    // is reached. The per-branch walks this pass replaced
                    // would have placed that branch, so a chain the shared
                    // cap cut gets its own pass over the time that is left.
                    // Only reached once the shared cap is exhausted.
                    if outcome == FirstParentChain::Unfinished && pass.truncated() {
                        let left = budget.deadline.saturating_sub(started.elapsed());
                        if !left.is_zero() {
                            if let Ok(own) = GitReader::first_parent_pass(
                                repo_path,
                                std::slice::from_ref(&node.tip_commit_id),
                                budget.max_commits,
                                left,
                            ) {
                                outcome = own.chain(&node.tip_commit_id, &stop_at);
                            }
                        }
                    }
                    match outcome {
                        FirstParentChain::Reached(chain) => {
                            for edge in chain.windows(2) {
                                // Never overwrite richer multi-parent data
                                // already present from the global window.
                                commit_parents
                                    .entry(edge[1].clone())
                                    .or_insert_with(|| vec![edge[0].clone()]);
                            }
                            enriched = true;
                        }
                        FirstParentChain::Rooted => {}
                        FirstParentChain::Unfinished => unresolved_branches += 1,
                    }
                }
            }
            Err(_) => {
                cut_short = true;
                unresolved_branches = candidates.len();
            }
        }
    }
    if enriched {
        nodes = StackTreeEngine::build_stack_hierarchy_with_metadata(
            &branch_tips,
            &commit_parents,
            &default_branch,
            &persisted_meta,
        );
    }

    // The breadcrumb trail describes the checked-out branch's ancestry;
    // with nothing checked out it degrades to the default branch.
    let focus = locals
        .iter()
        .find(|b| b.is_current)
        .map(|b| b.name.as_str())
        .unwrap_or(default_branch.as_str());
    let breadcrumb = StackTreeEngine::get_ancestry_breadcrumbs(&nodes, focus);

    Ok(crate::stack::StackHierarchyPayload {
        nodes,
        breadcrumb,
        default_branch,
        unresolved_branches,
        walk_incomplete: cut_short && unresolved_branches > 0,
    })
}
