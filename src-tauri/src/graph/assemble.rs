//! Pure commit-graph assembly: payload, mainline anchoring, and lane solving.
//!
//! Kept in `crate::graph` (rather than `crate::commands`) so headless builds
//! and benchmarks (`graph_window`, `real_repo_commit_graph`) can assemble and
//! serialize commit graphs without linking the `gui` / Tauri shell.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::analyzer::CommitFilter;
use crate::graph::{
    mainline_chain_ids, simplify_history_reporting, LaneSolver, MainlineHint, RawCommitNode,
    RefDecoration, RefKind, VisualCommitRow,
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

/// Turns one page of raw history into the graph payload.
pub fn assemble_commit_graph(
    mut raw_commits: Vec<RawCommitNode>,
    max_commits: usize,
    filter: &CommitFilter,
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
    let mut label_tip: Option<String> = None;
    if !filter.is_empty() {
        let keep: Vec<bool> = raw_commits
            .iter()
            .map(|c| filter.matches_commit(c))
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

    let rows = LaneSolver::new(12).solve_with_mainline(&raw_commits, &hint);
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
