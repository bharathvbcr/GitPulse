//! Commit graph assembly: the payload, mainline anchoring, lane solving, stack hierarchy.

use super::*;
use crate::analyzer::CommitGraphFilterInput;
use crate::engine::git_reader::{FirstParentChain, HistoryLogFilter};
use crate::ipc_error::{CommandError, IpcErrorKind};
use crate::stack::StackedBranchNode;
use std::path::Path;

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
    assemble_commit_graph_with_structured(
        raw_commits,
        max_commits,
        filter,
        None,
        refs,
        default_branch,
        head_id,
        notes,
    )
}

#[allow(clippy::too_many_arguments)]
fn assemble_commit_graph_with_structured(
    mut raw_commits: Vec<RawCommitNode>,
    max_commits: usize,
    filter: &CommitFilter,
    structured: Option<&CommitGraphFilterInput>,
    refs: Vec<RefDecoration>,
    default_branch: Option<&str>,
    head_id: Option<String>,
    mut notes: GraphNotes,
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
    let run_post_walk = match structured {
        Some(s) => s.needs_post_walk_filter(),
        None => !filter.is_empty(),
    };
    if run_post_walk {
        let keep: Vec<bool> = raw_commits
            .iter()
            .map(|c| match structured {
                Some(s) => s.matches_post_walk(c),
                None => filter.matches_commit(c),
            })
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

    let rows = LaneSolver::new(12).solve_with_mainline(&raw_commits, &hint);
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
    }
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
// The IPC arguments are flat, as for the other wide commands (cmd_add_worktree,
// cmd_terminal_spawn): request_id (read cancellation) and known_token (graph
// token) each joined a six-argument command.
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
    filter: Option<CommitGraphFilterInput>,
) -> Result<CommitGraphPayload, IpcError> {
    // Registered before the body is queued, so a cancel that arrives while
    // the walk waits for a pool thread still finds it. Only the history walk
    // (the long pole) is cancellable; the short probes beside it run on.
    let read = ReadScope::open(request_id.as_deref());
    off_thread(move || {
        // In force on the pool thread; `commit_graph_page` carries it into the
        // walk, whether the walk runs beside the probes or after them.
        let _cancellable = read.enter();
        commit_graph_page(
            repo_path,
            max_commits,
            query,
            revision,
            skip,
            ref_scope,
            known_token,
            filter,
        )
    })
    .await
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

/// The hash of the arguments a page is asked for.
pub(super) fn view_key(
    repo_path: &str,
    max_commits: usize,
    query: Option<&str>,
    ref_scope: RefScope,
    filter: Option<&CommitGraphFilterInput>,
) -> u64 {
    let normalized_filter = filter
        .map(CommitGraphFilterInput::normalized)
        .filter(|f| !f.is_empty());
    hash_of((
        repo_path,
        max_commits,
        query,
        ref_scope == RefScope::All,
        normalized_filter,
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

/// [`cmd_get_commit_graph`] on the calling thread, so a test can pin the
/// clock the stamps are judged by.
#[allow(clippy::too_many_arguments)]
pub(super) fn commit_graph_page(
    repo_path: String,
    max_commits: usize,
    query: Option<String>,
    revision: Option<String>,
    skip: Option<usize>,
    ref_scope: Option<RefScope>,
    known_token: Option<String>,
    structured_filter: Option<CommitGraphFilterInput>,
) -> Result<CommitGraphPayload, CommandError> {
    {
        // Validate structured filter BEFORE spawning any git process so
        // malformed regular expressions or inverted date ranges return typed
        // per-field errors instead of silent empty graphs.
        let structured_filter = structured_filter
            .map(|f| f.normalized())
            .filter(|f| !f.is_empty());
        if let Some(ref f) = structured_filter {
            if let Err(fields) = f.validate() {
                let summary = fields
                    .values()
                    .next()
                    .cloned()
                    .unwrap_or_else(|| "Invalid commit filter".to_string());
                return Err(CommandError::typed_with_detail(
                    IpcErrorKind::InvalidFilter,
                    summary,
                    serde_json::json!({ "fields": fields }),
                ));
            }
        }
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
        // Two lists, not one: see [`GraphNotes`]. `warnings` is what someone
        // has to fix; `notices` is what this graph is honestly not drawing.
        let mut notes = GraphNotes::default();
        // Legacy `query` parsing applies only when no structured filter was
        // supplied; structured facets push directly into `git log`.
        let filter = if structured_filter.is_some() {
            CommitFilter::default()
        } else {
            query
                .as_deref()
                .map(CommitFilter::parse)
                .unwrap_or_default()
        };
        let log_filter = match structured_filter.as_ref() {
            Some(f) => HistoryLogFilter::from_structured(f),
            None => HistoryLogFilter::from_path(filter.path.as_deref()),
        };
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
        let view = view_key(
            &repo_path,
            max_commits,
            query.as_deref(),
            ref_scope,
            structured_filter.as_ref(),
        );
        // The probes run before the walk only for a token that can still hold
        // (same view, same stamp, unexpired): then the likeliest answer is
        // `unchanged` and a walk started beside the probes would be wasted. Any
        // other request, including one whose token is already stale, starts the
        // walk at once and overlaps it with the probes, as it always has, so a
        // stale token costs one comparison and nothing more than no token.
        let probe_first = known_token
            .as_deref()
            .zip(stamp_before)
            .is_some_and(|(known, stamp)| token_may_hold(known, view, stamp));
        // A test's governor injection is thread-local, so the helper that walks
        // history takes the command's, as `off_thread` does for the pool thread.
        #[cfg(test)]
        let injected = crate::sysload::injected_governor_input();
        // The request's cancel flag is thread-local and does not follow a
        // spawn, so the walk puts it in force on whichever thread runs it.
        let walk_cancel = crate::engine::process::read_cancel::current();
        let walk = || {
            #[cfg(test)]
            let _carried = injected.clone().map(crate::sysload::inject_governor);
            let _cancellable = crate::engine::process::read_cancel::enter(walk_cancel.as_ref());
            GitReader::read_commit_history_paged_filtered(
                &repo_path,
                skip.unwrap_or(0),
                fetch_limit,
                revision.as_deref(),
                &log_filter,
                ref_scope,
            )
        };
        let (history, head, refs, default_branch, hidden) = std::thread::scope(|scope| {
            let history = (!probe_first).then(|| scope.spawn(walk));
            let repo2 = repo_path.clone();
            let head = scope.spawn(move || GitReader::head_id(&repo2));
            let repo3 = repo_path.clone();
            let refs = scope.spawn(move || crate::graph::list_ref_decorations(&repo3, ref_scope));
            let repo4 = repo_path.clone();
            let default_branch = scope.spawn(move || GitReader::default_branch_name(&repo4));
            let repo5 = repo_path.clone();
            let hidden = scope.spawn(move || {
                probe_hidden
                    .then(|| crate::graph::probe_hidden_history(&repo5))
                    .transpose()
            });
            (
                history.map(|walk| walk.join()),
                head.join(),
                refs.join(),
                default_branch.join(),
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
        let refs = match refs {
            Ok(Ok(listing)) => {
                // A capped label set must not pass for a complete one: the
                // rows are still drawn, so silence here would leave a chip
                // missing with nothing to explain it. A notice rather than a
                // warning — the listing succeeded and the cap is ours, so
                // there is nothing here for anyone to fix.
                if let Some(note) = listing.truncation_warning() {
                    notes.notices.push(note);
                }
                listing.decorations
            }
            Ok(Err(err)) => {
                notes.warnings.push(format!(
                    "ref decorations unavailable ({err}); branches/tags will not be labeled",
                    err = err.message()
                ));
                Vec::new()
            }
            Err(_) => {
                notes.warnings.push(
                    "background task failed (thread panic): ref decoration walk died; \
                     branches/tags will not be labeled"
                        .into(),
                );
                Vec::new()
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
                });
            }
        }

        // The walk runs on its own thread; a refusal there comes back in its
        // error with its kind, so a deferred history read is typed (and
        // retried) as it is when the walk runs inline.
        let history = match history {
            Some(history) => history,
            None => std::thread::scope(|scope| scope.spawn(walk).join()),
        };
        let history = match history {
            Ok(history) => history,
            Err(_) => Err("history walker panicked".into()),
        };
        let raw_commits = history?;
        // What the walk returned, before any lane is solved. Computed for the
        // plain view only: a filter's notices come from assembly.
        let is_plain_view = filter.is_empty() && structured_filter.is_none();
        let window = is_plain_view.then(|| {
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
                });
            }
        }
        let mut payload = assemble_commit_graph_with_structured(
            raw_commits,
            max_commits,
            &filter,
            structured_filter.as_ref(),
            refs,
            default_branch.as_deref(),
            head_id,
            notes,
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

#[cfg(test)]
mod structured_filter_tests {
    use super::*;
    use crate::analyzer::{CommitSearchScope, CommitSignatureFilter, CommitTopology};
    use std::process::Command;

    fn git_with_env(dir: &Path, args: &[&str], env: &[(&str, &str)]) {
        let mut cmd = Command::new("git");
        cmd.current_dir(dir)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null");
        for (k, v) in env {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("git command");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn build_rich_repo() -> tempfile::TempDir {
        let repo = crate::test_support::git_repo();
        let root = repo.path();

        // Commit 1: Ada Lovelace, 2026-08-01, file in directory with spaces
        std::fs::create_dir_all(root.join("src/my module")).unwrap();
        std::fs::write(root.join("src/my module/alpha file.txt"), "hello world\n").unwrap();
        git_with_env(root, &["add", "."], &[]);
        git_with_env(
            root,
            &[
                "commit",
                "-m",
                "feat: initial alpha\n\nBody mentions OAUTH_TOKEN_V1",
            ],
            &[
                ("GIT_AUTHOR_NAME", "Ada Lovelace"),
                ("GIT_AUTHOR_EMAIL", "ada@example.com"),
                ("GIT_COMMITTER_NAME", "Ada Lovelace"),
                ("GIT_COMMITTER_EMAIL", "ada@example.com"),
                ("GIT_AUTHOR_DATE", "2026-08-01T12:00:00+00:00"),
                ("GIT_COMMITTER_DATE", "2026-08-01T12:00:00+00:00"),
            ],
        );

        // Side branch commit by Grace Hopper on 2026-09-05 touching second spaced dir
        git_with_env(root, &["checkout", "-b", "feature/space"], &[]);
        std::fs::create_dir_all(root.join("docs/release notes")).unwrap();
        std::fs::write(root.join("docs/release notes/v2.md"), "release_marker_42\n").unwrap();
        git_with_env(root, &["add", "."], &[]);
        git_with_env(
            root,
            &["commit", "-m", "docs: add release notes"],
            &[
                ("GIT_AUTHOR_NAME", "Grace Hopper"),
                ("GIT_AUTHOR_EMAIL", "grace@example.com"),
                ("GIT_COMMITTER_NAME", "Grace Hopper"),
                ("GIT_COMMITTER_EMAIL", "grace@example.com"),
                ("GIT_AUTHOR_DATE", "2026-09-05T12:00:00+00:00"),
                ("GIT_COMMITTER_DATE", "2026-09-05T12:00:00+00:00"),
            ],
        );

        // Back to main: commit by Ada on 2026-09-10, then merge feature/space on 2026-09-12
        git_with_env(root, &["checkout", "main"], &[]);
        std::fs::write(
            root.join("src/my module/alpha file.txt"),
            "hello world\nPICKAXE_NEEDLE_99\n",
        )
        .unwrap();
        git_with_env(root, &["add", "."], &[]);
        git_with_env(
            root,
            &["commit", "-m", "fix: add pickaxe needle"],
            &[
                ("GIT_AUTHOR_NAME", "Ada Lovelace"),
                ("GIT_AUTHOR_EMAIL", "ada@example.com"),
                ("GIT_COMMITTER_NAME", "Ada Lovelace"),
                ("GIT_COMMITTER_EMAIL", "ada@example.com"),
                ("GIT_AUTHOR_DATE", "2026-09-10T12:00:00+00:00"),
                ("GIT_COMMITTER_DATE", "2026-09-10T12:00:00+00:00"),
            ],
        );

        git_with_env(
            root,
            &[
                "merge",
                "--no-ff",
                "feature/space",
                "-m",
                "Merge feature/space",
            ],
            &[
                ("GIT_AUTHOR_NAME", "Ada Lovelace"),
                ("GIT_AUTHOR_EMAIL", "ada@example.com"),
                ("GIT_COMMITTER_NAME", "Ada Lovelace"),
                ("GIT_COMMITTER_EMAIL", "ada@example.com"),
                ("GIT_AUTHOR_DATE", "2026-09-12T12:00:00+00:00"),
                ("GIT_COMMITTER_DATE", "2026-09-12T12:00:00+00:00"),
            ],
        );

        repo
    }

    #[test]
    fn invalid_filter_returns_typed_field_errors_without_spawning_git() {
        let repo = build_rich_repo();
        let root = repo.path().to_string_lossy().into_owned();
        let before_spawns = crate::engine::process::spawn_log::spawns_in(repo.path()).len();

        let bad = CommitGraphFilterInput {
            text: "[invalid".to_string(),
            regex: true,
            date_from: Some("2026-09-20".to_string()),
            date_to: Some("2026-09-10".to_string()),
            ..Default::default()
        };
        let ipc = crate::ipc_error::run_command(|| {
            commit_graph_page(root, 100, None, None, None, None, None, Some(bad))
        })
        .expect_err("invalid filter must fail before git log");
        assert_eq!(ipc.kind, IpcErrorKind::InvalidFilter);
        let fields = ipc
            .detail
            .as_ref()
            .and_then(|d| d.get("fields"))
            .and_then(|f| f.as_object())
            .expect("detail.fields map");
        assert!(fields.contains_key("text"));
        assert!(fields.contains_key("dateRange"));
        assert_eq!(
            crate::engine::process::spawn_log::spawns_in(repo.path()).len(),
            before_spawns,
            "invalid filter must not spawn git"
        );
    }

    #[test]
    fn structured_filter_pushes_down_authors_paths_with_spaces_dates_topology_and_pickaxe() {
        let repo = build_rich_repo();
        let root = repo.path().to_string_lossy().into_owned();

        // 1. Author with space + no merges
        let by_ada_no_merges = commit_graph_page(
            root.clone(),
            100,
            None,
            None,
            None,
            None,
            None,
            Some(CommitGraphFilterInput {
                authors: vec!["Ada Lovelace".to_string()],
                topology: CommitTopology::NoMerges,
                ..Default::default()
            }),
        )
        .unwrap();
        assert_eq!(by_ada_no_merges.rows.len(), 2);
        assert!(by_ada_no_merges
            .rows
            .iter()
            .all(|r| r.author_name == "Ada Lovelace" && !r.is_merge));

        // 2. Merges only
        let merges_only = commit_graph_page(
            root.clone(),
            100,
            None,
            None,
            None,
            None,
            None,
            Some(CommitGraphFilterInput {
                topology: CommitTopology::MergesOnly,
                ..Default::default()
            }),
        )
        .unwrap();
        assert_eq!(merges_only.rows.len(), 1);
        assert_eq!(merges_only.rows[0].summary, "Merge feature/space");

        // 3. Multiple paths with spaces (both branches modified one of the two paths, so
        //    git log --parents keeps the merge commit plus the 3 non-merge commits)
        let spaced_paths = commit_graph_page(
            root.clone(),
            100,
            None,
            None,
            None,
            None,
            None,
            Some(CommitGraphFilterInput {
                paths: vec![
                    "src/my module/alpha file.txt".to_string(),
                    "docs/release notes".to_string(),
                ],
                ..Default::default()
            }),
        )
        .unwrap();
        assert_eq!(spaced_paths.rows.len(), 4);

        let docs_only = commit_graph_page(
            root.clone(),
            100,
            None,
            None,
            None,
            None,
            None,
            Some(CommitGraphFilterInput {
                paths: vec!["docs/release notes".to_string()],
                ..Default::default()
            }),
        )
        .unwrap();
        assert_eq!(docs_only.rows.len(), 1);
        assert_eq!(docs_only.rows[0].summary, "docs: add release notes");

        // 4. Date range (2026-09-01 .. 2026-09-11 includes Grace's 09-05 and Ada's 09-10)
        let september = commit_graph_page(
            root.clone(),
            100,
            None,
            None,
            None,
            None,
            None,
            Some(CommitGraphFilterInput {
                date_from: Some("2026-09-01".to_string()),
                date_to: Some("2026-09-11".to_string()),
                ..Default::default()
            }),
        )
        .unwrap();
        assert_eq!(september.rows.len(), 2);

        // 5. Full message regex search matches body text (OAUTH_TOKEN_V1), while Summary does not
        let body_match = commit_graph_page(
            root.clone(),
            100,
            None,
            None,
            None,
            None,
            None,
            Some(CommitGraphFilterInput {
                text: "OAUTH_TOKEN_V[0-9]+".to_string(),
                search_scope: CommitSearchScope::Message,
                regex: true,
                case_sensitive: true,
                ..Default::default()
            }),
        )
        .unwrap();
        assert_eq!(body_match.rows.len(), 1);
        assert_eq!(body_match.rows[0].summary, "feat: initial alpha");

        let summary_only = commit_graph_page(
            root.clone(),
            100,
            None,
            None,
            None,
            None,
            None,
            Some(CommitGraphFilterInput {
                text: "OAUTH_TOKEN_V1".to_string(),
                search_scope: CommitSearchScope::Summary,
                ..Default::default()
            }),
        )
        .unwrap();
        assert_eq!(summary_only.rows.len(), 0);

        // 6. Pickaxe literal (-S) and Pickaxe regex (-G)
        let pickaxe_s = commit_graph_page(
            root.clone(),
            100,
            None,
            None,
            None,
            None,
            None,
            Some(CommitGraphFilterInput {
                text: "PICKAXE_NEEDLE_99".to_string(),
                search_scope: CommitSearchScope::PickaxeLiteral,
                ..Default::default()
            }),
        )
        .unwrap();
        assert_eq!(pickaxe_s.rows.len(), 1);
        assert_eq!(pickaxe_s.rows[0].summary, "fix: add pickaxe needle");

        let pickaxe_g = commit_graph_page(
            root.clone(),
            100,
            None,
            None,
            None,
            None,
            None,
            Some(CommitGraphFilterInput {
                text: "release_marker_[0-9]+".to_string(),
                search_scope: CommitSearchScope::PickaxeRegex,
                ..Default::default()
            }),
        )
        .unwrap();
        assert_eq!(pickaxe_g.rows.len(), 1);
        assert_eq!(pickaxe_g.rows[0].summary, "docs: add release notes");

        // 7. Unsigned signature filter uses conditional %G? and matches unsigned test commits
        let unsigned = commit_graph_page(
            root.clone(),
            100,
            None,
            None,
            None,
            None,
            None,
            Some(CommitGraphFilterInput {
                signature: CommitSignatureFilter::Unsigned,
                ..Default::default()
            }),
        )
        .unwrap();
        assert_eq!(unsigned.rows.len(), 4);

        // 8. view_key differentiates structured filters
        let k_none = view_key(&root, 100, None, RefScope::Named, None);
        let k_no_merges = view_key(
            &root,
            100,
            None,
            RefScope::Named,
            Some(&CommitGraphFilterInput {
                topology: CommitTopology::NoMerges,
                ..Default::default()
            }),
        );
        assert_ne!(k_none, k_no_merges);
    }
}
