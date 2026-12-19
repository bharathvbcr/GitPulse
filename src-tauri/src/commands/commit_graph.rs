//! Commit graph assembly: the payload, mainline anchoring, lane solving, stack hierarchy.

use super::*;
use crate::engine::git_reader::FirstParentChain;
use crate::graph::{global_graph_cache, CommitGraphSlice, SessionKey};
use crate::ipc_error::CommandError;
use crate::stack::StackedBranchNode;
use std::path::Path;

pub use crate::graph::assemble::{
    assemble_commit_graph, assemble_commit_graph_with_coarsening, decode_commit_graph_payload,
    encode_commit_graph_payload, resolve_mainline_hint, CommitGraphPayload, GraphNotes,
    ResolvedMainline, MAINLINE_NAME_FALLBACKS,
};

/// A failed `git rev-parse HEAD` on a branch with no commits yet (a brand-new
/// repository, or `git checkout --orphan`) is a true statement about the
/// repository, not a probe GitPulse failed to run, so it belongs in `notices`
/// rather than the diagnostics ring. The classifier is the one
/// `git_reader` uses; a damaged ref that prints the same words is not unborn.
use crate::engine::git_reader::head_is_unborn;

pub(super) const UNBORN_HEAD_NOTICE: &str =
    "This repository has no commits yet, so the graph has no HEAD marker.";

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
        let payload = commit_graph_page(
            repo_path,
            max_commits,
            query,
            revision,
            skip,
            ref_scope,
            known_token,
            coarsen_mode,
            expanded_span_ids,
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
pub(super) fn view_key(
    repo_path: &str,
    max_commits: usize,
    query: Option<&str>,
    ref_scope: RefScope,
    coarsen_mode: CoarsenMode,
    expanded_span_ids: &[String],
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
    coarsen_mode: Option<CoarsenMode>,
    expanded_span_ids: Option<Vec<String>>,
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
        let view = view_key(
            &repo_path,
            max_commits,
            query.as_deref(),
            ref_scope,
            coarsen_mode,
            &expanded_span_ids,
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
            GitReader::read_commit_history_paged(
                &repo_path,
                skip.unwrap_or(0),
                fetch_limit,
                revision.as_deref(),
                path_filter.as_deref(),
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
        // plain uncoarsened view only: a filter or active coarsening produces
        // notices and ref-dependent span boundaries during assembly.
        let effective_rows = raw_commits.len().min(max_commits);
        let may_coarsen = coarsen_options.should_activate(effective_rows);
        let window = (filter.is_empty() && !may_coarsen).then(|| {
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
        let mut payload = assemble_commit_graph_with_coarsening(
            raw_commits,
            max_commits,
            &filter,
            refs,
            default_branch.as_deref(),
            head_id,
            notes,
            &coarsen_options,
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
