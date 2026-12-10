//! Ref decorations: which branches, tags and HEAD point at which commit.
//!
//! The graph is read as much through its labels as through its lanes — a lane
//! with no name on it is just a coloured line — so the rows carry the refs that
//! point at them. They are resolved once per graph load with a single
//! `for-each-ref`, rather than per row, because a repository with thousands of
//! refs would otherwise pay a process spawn for each one.
//!
//! Which refs are read is NOT decided here: [`crate::graph::ref_scope`] owns
//! that for the walk and this listing together, so the graph can never draw a
//! lane this module has no name for.

use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
#[cfg(not(test))]
use std::sync::OnceLock;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use crate::engine::git_cli::{git_text, git_text_shared, validate_repo};
use crate::engine::git_reader::REFS_TAG_CAP;
use crate::engine::process::with_spawn_source;
use crate::engine::ref_cache::{self, Stamp};
use crate::graph::ref_scope::{self, HiddenHistory, RefScope};

/// What a ref is, so the UI can style and order them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RefKind {
    Local,
    Remote,
    Tag,
    /// A detached HEAD. A named branch's HEAD is reported on the branch itself
    /// via `is_head`, not as a separate ref.
    Head,
    /// A ref outside branches, remotes and tags — an agent-harness checkpoint,
    /// a prefetch mirror, `refs/stash`. Only ever produced under
    /// [`RefScope::All`], which is also the only scope that walks them, and
    /// named by its full ref path because such refs have no short form a user
    /// would recognise.
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefDecoration {
    /// Short name: `main`, `origin/main`, `v1.2.0`.
    pub name: String,
    pub kind: RefKind,
    /// The commit this ref resolves to. For an annotated tag this is the
    /// commit it peels to, not the tag object, so it lands on a graph row.
    pub commit_id: String,
    /// True for the branch HEAD is currently on.
    pub is_head: bool,
    /// For a remote-tracking ref, the remote that owns it, by the longest
    /// configured remote name (`team/fork` for `team/fork/main`). Carried so a
    /// consumer never has to guess it from the first path segment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
}

/// Ceiling on decorations for refs outside branches, remotes and tags.
///
/// Only [`RefScope::All`] can produce them, and only that scope walks them —
/// but a CI mirror carries six figures of `refs/pull/*`, and shipping one
/// decoration each over IPC on every graph load would stall the UI on a
/// payload nobody can read. Branches and remotes stay uncapped on purpose:
/// those are a person's own work, and there are never a hundred thousand.
pub const REFS_OTHER_CAP: usize = 200;

/// A decoration listing, and what it had to leave out.
///
/// The counts exist because the caps are old but the reporting was not: a
/// repository with 250 tags showed 200 chips and said nothing, which is a
/// truncated answer wearing a complete answer's clothes. Callers turn a
/// non-zero count into a payload warning.
#[derive(Debug, Clone, Default)]
pub struct RefListing {
    pub decorations: Vec<RefDecoration>,
    /// Tags beyond [`REFS_TAG_CAP`], dropped oldest-first.
    pub tags_dropped: usize,
    /// Non-named refs beyond [`REFS_OTHER_CAP`], dropped oldest-first.
    pub other_dropped: usize,
}

impl RefListing {
    /// One sentence naming what the listing left out, or `None` when it is
    /// complete.
    pub fn truncation_warning(&self) -> Option<String> {
        let mut parts = Vec::new();
        if self.tags_dropped > 0 {
            parts.push(format!(
                "{} older tag(s) beyond the newest {REFS_TAG_CAP}",
                self.tags_dropped
            ));
        }
        if self.other_dropped > 0 {
            parts.push(format!(
                "{} ref(s) outside branches, remotes and tags beyond the newest {REFS_OTHER_CAP}",
                self.other_dropped
            ));
        }
        if parts.is_empty() {
            return None;
        }
        Some(format!(
            "Ref labels are capped for this repository: {} are not shown. Rows they point at \
             are still drawn, just unlabelled.",
            parts.join(", and ")
        ))
    }
}

/// Ceiling on the hidden-history probe. It bounds one `rev-list` on a
/// repository whose custom namespaces hold their own deep history; the result
/// is then reported as a floor rather than rounded down silently.
pub const HIDDEN_PROBE_CAP: usize = 5_000;

/// Ceiling on the ref listing that names the hidden namespaces. A CI mirror
/// can hold six figures of `refs/pull/*`; naming the namespace does not
/// require reading every ref in it.
pub const HIDDEN_REF_SCAN_CAP: usize = 5_000;

/// Hard safety ceiling on total refs parsed into one [`RefIndex`] snapshot.
/// Bounds backend memory on pathological mirrors with six figures of refs while
/// keeping normal and large monorepos (tens of thousands of tags/branches)
/// completely indexed without a 200-tag cutoff.
pub const MAX_INDEXED_REFS: usize = 50_000;

/// Maximum number of per-repository [`RefIndex`] snapshots retained in the LRU cache.
pub const REF_INDEX_CACHE_MAX_REPOS: usize = 16;

/// Default maximum number of ref decorations returned per commit when the
/// caller omits `per_commit_cap`.
pub const DEFAULT_PER_COMMIT_REF_CAP: usize = 16;

/// Decorations for one requested commit in a batched [`get_commit_refs`] reply,
/// with structured overflow metadata when the commit carries more refs than the
/// per-commit display cap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitRefBatchEntry {
    pub commit_id: String,
    pub refs: Vec<RefDecoration>,
    /// Number of additional refs pointing at `commit_id` beyond `per_commit_cap`.
    pub overflow_count: usize,
}

/// Wire payload of `cmd_get_commit_refs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitRefsBatchPayload {
    pub commits: Vec<CommitRefBatchEntry>,
    /// True when the backend ref index hit [`MAX_INDEXED_REFS`] while scanning
    /// the repository's refs.
    #[serde(default)]
    pub refs_scan_capped: bool,
}

/// Commit-keyed ref index built from a single `for-each-ref` pass per settled
/// ref-store stamp. Serves batched viewport decoration lookups, mainline anchor
/// resolution, graph-token content fingerprints, and the hidden-ref namespace
/// census from one cached snapshot.
#[derive(Debug, Clone)]
pub struct RefIndex {
    by_commit: HashMap<String, Vec<RefDecoration>>,
    branch_refs: Vec<RefDecoration>,
    hidden_namespaces: BTreeMap<String, usize>,
    refs_scan_capped: bool,
    named_fingerprint: u64,
    all_fingerprint: u64,
    total_refs: usize,
}

impl RefIndex {
    /// Local, remote, and detached-HEAD decorations for mainline resolution.
    pub fn branch_refs(&self) -> &[RefDecoration] {
        &self.branch_refs
    }

    /// Top-level hidden namespace counts (`refs/cmux` => 18) collected during
    /// the same `for-each-ref` pass that built the commit index.
    pub fn hidden_namespaces(&self) -> &BTreeMap<String, usize> {
        &self.hidden_namespaces
    }

    /// True when the `for-each-ref` scan hit its hard ref ceiling.
    pub fn refs_scan_capped(&self) -> bool {
        self.refs_scan_capped
    }

    /// Stable content fingerprint of all indexed refs visible in `scope`.
    pub fn scope_fingerprint(&self, scope: RefScope) -> u64 {
        match scope {
            RefScope::Named => self.named_fingerprint,
            RefScope::All => self.all_fingerprint,
        }
    }

    /// Total number of refs indexed in this snapshot.
    pub fn total_refs(&self) -> usize {
        self.total_refs
    }

    /// Looks up bounded decorations for `commit_ids` in `scope`.
    ///
    /// `per_commit_cap == None` uses [`DEFAULT_PER_COMMIT_REF_CAP`];
    /// `Some(0)` returns all indexed refs for the commit (on-demand expansion).
    pub fn decorations_for_commits(
        &self,
        commit_ids: &[String],
        scope: RefScope,
        per_commit_cap: Option<usize>,
    ) -> CommitRefsBatchPayload {
        let cap = per_commit_cap.unwrap_or(DEFAULT_PER_COMMIT_REF_CAP);
        let mut seen = HashSet::with_capacity(commit_ids.len());
        let mut commits = Vec::new();
        for id in commit_ids {
            let trimmed = id.trim();
            if trimmed.is_empty() || !seen.insert(trimmed) {
                continue;
            }
            let Some(all_for_commit) = self.by_commit.get(trimmed) else {
                continue;
            };
            let matching: Vec<&RefDecoration> = all_for_commit
                .iter()
                .filter(|d| scope == RefScope::All || d.kind != RefKind::Other)
                .collect();
            if matching.is_empty() {
                continue;
            }
            let (refs, overflow_count) = if cap == 0 || matching.len() <= cap {
                (matching.into_iter().cloned().collect(), 0)
            } else {
                let overflow = matching.len() - cap;
                (matching.into_iter().take(cap).cloned().collect(), overflow)
            };
            commits.push(CommitRefBatchEntry {
                commit_id: trimmed.to_string(),
                refs,
                overflow_count,
            });
        }
        CommitRefsBatchPayload {
            commits,
            refs_scan_capped: self.refs_scan_capped,
        }
    }
}

struct CachedRefIndex {
    stamp: Stamp,
    stored_at: Instant,
    last_used: u64,
    index: Arc<RefIndex>,
}

#[derive(Default)]
struct RefIndexLru {
    entries: HashMap<PathBuf, CachedRefIndex>,
    clock: u64,
}

type RefIndexTable = Mutex<RefIndexLru>;

#[cfg(not(test))]
fn ref_index_cache() -> &'static RefIndexTable {
    static CACHE: OnceLock<RefIndexTable> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(RefIndexLru::default()))
}

#[cfg(test)]
fn ref_index_cache() -> &'static RefIndexTable {
    thread_local! {
        static TABLE: &'static RefIndexTable = Box::leak(Box::new(Mutex::new(RefIndexLru::default())));
    }
    TABLE.with(|table| *table)
}

/// Evicts cached [`RefIndex`] snapshots when idle. Called by
/// [`crate::engine::ref_cache::trim_idle`].
pub(crate) fn trim_ref_index_idle() -> usize {
    let Ok(mut table) = ref_index_cache().try_lock() else {
        return 0;
    };
    let evicted = table.entries.len();
    if evicted > 0 {
        table.entries.clear();
        table.entries.shrink_to_fit();
    }
    evicted
}

fn decoration_sort_key(d: &RefDecoration) -> (bool, u8, &str) {
    (
        !d.is_head,
        match d.kind {
            RefKind::Head => 0,
            RefKind::Local => 1,
            RefKind::Remote => 2,
            RefKind::Tag => 3,
            RefKind::Other => 4,
        },
        d.name.as_str(),
    )
}

fn kind_rank(kind: RefKind) -> u8 {
    match kind {
        RefKind::Head => 0,
        RefKind::Local => 1,
        RefKind::Remote => 2,
        RefKind::Tag => 3,
        RefKind::Other => 4,
    }
}

fn build_ref_index_with_cap(repo: &Path, max_refs: usize) -> Result<RefIndex, CommandError> {
    let count_arg = format!("--count={}", max_refs.saturating_add(1));
    let raw = git_text_shared(
        repo,
        &[
            "for-each-ref",
            "--format=%(objectname)%00%(refname)%00%(*objectname)%01",
            count_arg.as_str(),
            "refs/",
        ],
    )?;
    let remote_names = crate::engine::git_reader::configured_remote_names(repo);

    let failures = crate::engine::process::process_failures();
    let current_branch = crate::engine::git_reader::head_branch_cached(repo)
        .unwrap_or_default()
        .unwrap_or_default();
    if crate::engine::process::process_failures() != failures {
        return Err(crate::engine::process::last_process_failure()
            .unwrap_or_else(|| "the current-branch lookup produced no answer".into()));
    }

    let mut by_commit: HashMap<String, Vec<RefDecoration>> = HashMap::new();
    let mut branch_refs: Vec<RefDecoration> = Vec::new();
    let mut hidden_namespaces: BTreeMap<String, usize> = BTreeMap::new();
    let mut refs_scan_capped = false;
    let mut total_refs: usize = 0;

    for record in raw.split('\x01') {
        let record = record.trim_matches(['\n', '\r']);
        if record.trim().is_empty() {
            continue;
        }
        if total_refs >= max_refs {
            refs_scan_capped = true;
            break;
        }
        total_refs += 1;

        let fields: Vec<&str> = record.split('\x00').collect();
        if fields.len() < 2 {
            continue;
        }
        let object_id = fields[0].trim();
        let refname = fields[1].trim();
        let peeled = fields.get(2).map(|s| s.trim()).unwrap_or("");
        let commit_id = if peeled.is_empty() { object_id } else { peeled };

        if !ref_scope::is_named_ref(refname) {
            if let Some(rest) = refname.strip_prefix("refs/") {
                let ns = match rest.find('/') {
                    None => refname,
                    Some(cut) => &refname[..("refs/".len() + cut)],
                };
                *hidden_namespaces.entry(ns.to_string()).or_insert(0) += 1;
            }
        }

        let (kind, name) = if let Some(short) = refname.strip_prefix("refs/heads/") {
            (RefKind::Local, short)
        } else if let Some(short) = refname.strip_prefix("refs/remotes/") {
            if crate::engine::git_reader::is_remote_head(&remote_names, refname) {
                continue;
            }
            (RefKind::Remote, short)
        } else if let Some(short) = refname.strip_prefix("refs/tags/") {
            (RefKind::Tag, short)
        } else if let Some(rest) = refname.strip_prefix("refs/") {
            if rest.is_empty() {
                continue;
            }
            (RefKind::Other, rest)
        } else {
            continue;
        };

        if commit_id.is_empty() || name.is_empty() {
            continue;
        }
        let decoration = RefDecoration {
            name: name.to_string(),
            kind,
            commit_id: commit_id.to_string(),
            is_head: kind == RefKind::Local && !current_branch.is_empty() && name == current_branch,
            remote: (kind == RefKind::Remote)
                .then(|| crate::engine::remotes::split_tracking_ref(&remote_names, name))
                .flatten()
                .map(|(owner, _)| owner.to_string()),
        };
        if matches!(decoration.kind, RefKind::Local | RefKind::Remote) {
            branch_refs.push(decoration.clone());
        }
        by_commit
            .entry(decoration.commit_id.clone())
            .or_default()
            .push(decoration);
    }

    if current_branch.is_empty() {
        if let Ok(head) = with_spawn_source("graph.refs.detached_head", || {
            git_text(repo, &["rev-parse", "HEAD"])
        }) {
            let head = head.trim().to_string();
            if !head.is_empty() {
                let detached = RefDecoration {
                    name: "HEAD".to_string(),
                    kind: RefKind::Head,
                    commit_id: head.clone(),
                    is_head: true,
                    remote: None,
                };
                branch_refs.push(detached.clone());
                by_commit.entry(head).or_default().push(detached);
            }
        }
    }

    branch_refs.sort_by(|a, b| decoration_sort_key(a).cmp(&decoration_sort_key(b)));
    for list in by_commit.values_mut() {
        list.sort_by(|a, b| decoration_sort_key(a).cmp(&decoration_sort_key(b)));
    }

    let mut commit_keys: Vec<&str> = by_commit.keys().map(String::as_str).collect();
    commit_keys.sort_unstable();
    let mut named_hasher = std::collections::hash_map::DefaultHasher::new();
    let mut all_hasher = std::collections::hash_map::DefaultHasher::new();
    refs_scan_capped.hash(&mut named_hasher);
    refs_scan_capped.hash(&mut all_hasher);
    for commit_id in commit_keys {
        if let Some(list) = by_commit.get(commit_id) {
            for d in list {
                let entry_tuple = (
                    commit_id,
                    kind_rank(d.kind),
                    d.name.as_str(),
                    d.is_head,
                    d.remote.as_deref(),
                );
                entry_tuple.hash(&mut all_hasher);
                if d.kind != RefKind::Other {
                    entry_tuple.hash(&mut named_hasher);
                }
            }
        }
    }

    Ok(RefIndex {
        by_commit,
        branch_refs,
        hidden_namespaces,
        refs_scan_capped,
        named_fingerprint: named_hasher.finish(),
        all_fingerprint: all_hasher.finish(),
        total_refs,
    })
}

/// Returns the cached [`RefIndex`] for `repo_path`, rebuilding it from
/// `for-each-ref` when the settled ref-store stamp changed or expired.
pub fn load_ref_index(repo_path: &str) -> Result<Arc<RefIndex>, CommandError> {
    let repo = validate_repo(repo_path)?;
    crate::repository_trust::require_git_safe(&repo)?;
    let settled_stamp = ref_cache::stamp(&repo, &[ref_cache::ALL_REFS]).filter(Stamp::is_settled);

    if let Some(ref stamp) = settled_stamp {
        let mut table = ref_index_cache()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let hit = table
            .entries
            .get(&repo)
            .is_some_and(|entry| &entry.stamp == stamp && ref_cache::is_fresh(entry.stored_at));
        if hit {
            table.clock = table.clock.wrapping_add(1);
            let tick = table.clock;
            if let Some(entry) = table.entries.get_mut(&repo) {
                entry.last_used = tick;
                return Ok(Arc::clone(&entry.index));
            }
        }
    }

    let index = Arc::new(build_ref_index_with_cap(&repo, MAX_INDEXED_REFS)?);

    if let Some(stamp) = settled_stamp {
        let mut table = ref_index_cache()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        table.clock = table.clock.wrapping_add(1);
        let tick = table.clock;
        table.entries.insert(
            repo.clone(),
            CachedRefIndex {
                stamp,
                stored_at: ref_cache::mono_now(),
                last_used: tick,
                index: Arc::clone(&index),
            },
        );
        while table.entries.len() > REF_INDEX_CACHE_MAX_REPOS {
            let Some(victim) = table
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(path, _)| path.clone())
            else {
                break;
            };
            table.entries.remove(&victim);
        }
    }

    Ok(index)
}

/// Batched ref decoration lookup backed by the cached [`RefIndex`].
pub fn get_commit_refs(
    repo_path: &str,
    commit_ids: &[String],
    scope: RefScope,
    per_commit_cap: Option<usize>,
) -> Result<CommitRefsBatchPayload, CommandError> {
    if commit_ids.is_empty() {
        return Ok(CommitRefsBatchPayload {
            commits: Vec::new(),
            refs_scan_capped: false,
        });
    }
    let index = load_ref_index(repo_path)?;
    Ok(index.decorations_for_commits(commit_ids, scope, per_commit_cap))
}

/// Counts commits reachable only from refs outside [`RefScope::Named`] without
/// running a second ref listing. Callers that already hold a [`RefIndex`] can
/// combine this count with [`RefIndex::hidden_namespaces`] and
/// [`RefIndex::refs_scan_capped`].
pub fn probe_hidden_commits(repo_path: &str) -> Result<(usize, bool), CommandError> {
    let repo = validate_repo(repo_path)?;
    let max_count = format!("--max-count={}", HIDDEN_PROBE_CAP);
    let mut args: Vec<&str> = vec!["rev-list", max_count.as_str(), "--all", "--not"];
    args.extend_from_slice(ref_scope::history_rev_args(RefScope::Named));
    // Both reads are functions of the whole ref store (`--all` includes every
    // worktree's HEAD), so an edit that moves no ref costs neither.
    let all_refs: &[&str] = &[crate::engine::ref_cache::ALL_REFS];
    let stdout = crate::engine::ref_cache::git_text(&repo, all_refs, &args)?;
    let commits = stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count();
    Ok((commits, commits >= HIDDEN_PROBE_CAP))
}

/// Counts the history a [`RefScope::Named`] walk leaves out, and names the
/// namespaces holding it from the cached [`RefIndex`].
///
/// The commit probe runs first and the ref index is read only when it finds
/// something: with no refs outside the named set every tip is immediately
/// uninteresting and `rev-list` returns at once, so the common repository pays
/// one cheap process and never the full ref scan.
pub fn probe_hidden_history(repo_path: &str) -> Result<HiddenHistory, CommandError> {
    let (commits, capped) = probe_hidden_commits(repo_path)?;
    if commits == 0 {
        return Ok(HiddenHistory::default());
    }

    let index = load_ref_index(repo_path)?;
    Ok(HiddenHistory {
        commits,
        capped,
        namespaces: index.hidden_namespaces().clone(),
        refs_scan_capped: index.refs_scan_capped(),
    })
}

/// Reads the refs `scope` covers, and marks the checked-out one.
pub fn list_ref_decorations(repo_path: &str, scope: RefScope) -> Result<RefListing, CommandError> {
    let repo = validate_repo(repo_path)?;

    // A branch name can contain anything but the ASCII control characters and a
    // few specials, so the fields are NUL-separated and the records
    // \x01-separated rather than parsed out of whitespace. Tags carry their
    // creatordate so a CI-tagged monorepo with tens of thousands of them can
    // be capped to the newest REFS_TAG_CAP instead of shipping every chip on
    // every graph load.
    let mut for_each_ref: Vec<&str> = vec![
        "for-each-ref",
        "--format=%(objectname)%00%(refname)%00%(objecttype)%00%(*objectname)%00%(creatordate:unix)%01",
    ];
    let patterns = ref_scope::decoration_patterns(scope);
    for_each_ref.extend_from_slice(patterns);
    let raw = crate::engine::ref_cache::git_text(&repo, patterns, &for_each_ref)?;
    let remote_names = crate::engine::git_reader::configured_remote_names(&repo);

    // A detached HEAD makes this exit 1, which is an answer: no current
    // branch. A refusal is not, and used to render the graph with no HEAD
    // branch label at all, so it fails the listing with its own cause.
    let failures = crate::engine::process::process_failures();
    let current_branch = crate::engine::git_reader::head_branch_cached(&repo)
        .unwrap_or_default()
        .unwrap_or_default();
    if crate::engine::process::process_failures() != failures {
        return Err(crate::engine::process::last_process_failure()
            .unwrap_or_else(|| "the current-branch lookup produced no answer".into()));
    }

    let mut decorations = Vec::new();
    // Tags are held aside so the cap can keep the NEWEST ones; branches and
    // remotes go straight through uncapped.
    let mut tags: Vec<(RefDecoration, i64)> = Vec::new();
    // Refs outside branches, remotes and tags carry their own cap: only the
    // all-refs scope produces them, and only in bulk.
    let mut others: Vec<(RefDecoration, i64)> = Vec::new();
    for record in raw.split('\x01') {
        let record = record.trim_matches(['\n', '\r']);
        if record.trim().is_empty() {
            continue;
        }
        let fields: Vec<&str> = record.split('\x00').collect();
        if fields.len() < 3 {
            continue;
        }
        let object_id = fields[0].trim();
        let refname = fields[1].trim();
        let peeled = fields.get(3).map(|s| s.trim()).unwrap_or("");
        // An annotated tag's own object is not on the graph; the commit it
        // peels to is.
        let commit_id = if peeled.is_empty() { object_id } else { peeled };
        let creatordate = fields
            .get(4)
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0);

        let (kind, name) = if let Some(short) = refname.strip_prefix("refs/heads/") {
            (RefKind::Local, short)
        } else if let Some(short) = refname.strip_prefix("refs/remotes/") {
            // `origin/HEAD` is a symbolic pointer, not a branch a user checks
            // out from the graph; showing it duplicates the branch it names.
            // A branch merely named `release/HEAD` is a branch.
            if crate::engine::git_reader::is_remote_head(&remote_names, refname) {
                continue;
            }
            (RefKind::Remote, short)
        } else if let Some(short) = refname.strip_prefix("refs/tags/") {
            (RefKind::Tag, short)
        } else if scope == RefScope::All {
            // Under the scope that WALKS these, they must be labelled too, or
            // the lane they open is unexplainable again. The full path is the
            // name: `cmux/last-turn/<sha>` has no meaningful short form.
            match refname.strip_prefix("refs/") {
                Some(rest) if !rest.is_empty() => (RefKind::Other, rest),
                _ => continue,
            }
        } else {
            continue;
        };

        if commit_id.is_empty() || name.is_empty() {
            continue;
        }
        let decoration = RefDecoration {
            name: name.to_string(),
            kind,
            commit_id: commit_id.to_string(),
            is_head: kind == RefKind::Local && !current_branch.is_empty() && name == current_branch,
            remote: (kind == RefKind::Remote)
                .then(|| crate::engine::remotes::split_tracking_ref(&remote_names, name))
                .flatten()
                .map(|(owner, _)| owner.to_string()),
        };
        match decoration.kind {
            RefKind::Tag => tags.push((decoration, creatordate)),
            RefKind::Other => others.push((decoration, creatordate)),
            _ => decorations.push(decoration),
        }
    }

    // Newest first (creatordate desc, name desc as a deterministic tie-break),
    // keep the newest N, and REMEMBER how many were dropped so the caller can
    // say so. A cap that reports nothing turns a partial label set into an
    // apparently complete one.
    fn cap_newest(items: &mut Vec<(RefDecoration, i64)>, cap: usize) -> usize {
        if items.len() <= cap {
            return 0;
        }
        items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.name.cmp(&a.0.name)));
        let dropped = items.len() - cap;
        items.truncate(cap);
        dropped
    }
    let tags_dropped = cap_newest(&mut tags, REFS_TAG_CAP);
    let other_dropped = cap_newest(&mut others, REFS_OTHER_CAP);
    decorations.extend(tags.into_iter().map(|(d, _)| d));
    decorations.extend(others.into_iter().map(|(d, _)| d));

    // A detached HEAD points at a commit no branch names; without this the
    // graph shows no "you are here" at all.
    if current_branch.is_empty() {
        if let Ok(head) = with_spawn_source("graph.refs.detached_head", || {
            git_text(&repo, &["rev-parse", "HEAD"])
        }) {
            let head = head.trim().to_string();
            if !head.is_empty() {
                decorations.push(RefDecoration {
                    name: "HEAD".to_string(),
                    kind: RefKind::Head,
                    commit_id: head,
                    is_head: true,
                    remote: None,
                });
            }
        }
    }

    // HEAD first, then local branches, then remotes, then tags: the order the
    // chips are drawn in, decided once here rather than in the renderer.
    decorations.sort_by_key(|d| {
        (
            !d.is_head,
            match d.kind {
                RefKind::Head => 0,
                RefKind::Local => 1,
                RefKind::Remote => 2,
                RefKind::Tag => 3,
                RefKind::Other => 4,
            },
            d.name.clone(),
        )
    });
    Ok(RefListing {
        decorations,
        tags_dropped,
        other_dropped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use std::process::Command;

    fn init_repo() -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        let run = |args: &[&str], env: &[(&str, &str)]| {
            let mut cmd = Command::new("git");
            cmd.args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(dir.path());
            for (k, v) in env {
                cmd.env(k, v);
            }
            let out = cmd.output_locked().expect("git helper");
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init", "-q", "-b", "main"], &[]);
        crate::test_support::trust_repo(dir.path());
        run(&["config", "user.name", "t"], &[]);
        run(&["config", "user.email", "t@t"], &[]);
        run(&["config", "commit.gpgsign", "false"], &[]);
        std::fs::write(dir.path().join("f.txt"), "one\n").unwrap();
        run(&["add", "--", "f.txt"], &[]);
        run(&["commit", "-m", "init"], &[]);
        dir
    }

    fn tag_names(decorations: &[RefDecoration]) -> Vec<String> {
        decorations
            .iter()
            .filter(|d| d.kind == RefKind::Tag)
            .map(|d| d.name.clone())
            .collect()
    }

    #[test]
    fn all_tags_are_kept_when_under_the_cap() {
        let dir = init_repo();
        for i in 0..5 {
            let out = Command::new("git")
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(["tag", "-a", "-m", "t", &format!("v0.0.{i}")])
                .env(
                    "GIT_COMMITTER_DATE",
                    format!("2026-01-{:02}T00:00:00Z", i + 1),
                )
                .current_dir(dir.path())
                .output_locked()
                .expect("git tag");
            assert!(
                out.status.success(),
                "tag v0.0.{i} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        let listing = list_ref_decorations(dir.path().to_str().unwrap(), RefScope::Named).unwrap();
        assert_eq!(listing.tags_dropped, 0, "five tags are under the cap");
        assert_eq!(listing.truncation_warning(), None);
        let decorations = listing.decorations;
        let names = tag_names(&decorations);
        assert_eq!(names.len(), 5);
    }

    /// A CI-tagged monorepo can carry tens of thousands of tags; shipping
    /// every chip on every graph load bloats the IPC payload. The decoration
    /// listing caps tags at REFS_TAG_CAP and keeps the NEWEST ones.
    #[test]
    fn tag_decorations_cap_to_the_newest_two_hundred() {
        let dir = init_repo();
        for i in 0..250u32 {
            // Spread dates so recency ordering is unambiguous: v0.0.249 is
            // the newest, v0.0.0 the oldest.
            let day = 1 + (i % 28);
            let month = 1 + i / 28;
            let out = Command::new("git")
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(["tag", "-a", "-m", "t", &format!("v0.0.{i}")])
                .env(
                    "GIT_COMMITTER_DATE",
                    format!("2026-{month:02}-{day:02}T00:00:00Z"),
                )
                .current_dir(dir.path())
                .output_locked()
                .expect("git tag");
            assert!(
                out.status.success(),
                "tag v0.0.{i} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        let listing = list_ref_decorations(dir.path().to_str().unwrap(), RefScope::Named).unwrap();
        assert_eq!(
            listing.tags_dropped, 50,
            "the cap dropped 50 tags and must say so — a truncated label set that reports \
             nothing is indistinguishable from a complete one"
        );
        let note = listing
            .truncation_warning()
            .expect("a truncated listing must produce a warning");
        assert!(note.contains("50 older tag(s)"), "{note}");
        let decorations = listing.decorations;
        let mut names = tag_names(&decorations);
        assert_eq!(names.len(), REFS_TAG_CAP, "cap must hold");
        names.sort();
        // The 50 oldest tags must be gone; every kept name is in the newest 200.
        for i in 0..50u32 {
            assert!(
                !names.contains(&format!("v0.0.{i}")),
                "oldest tag {i} survived"
            );
        }
        for i in 50..250u32 {
            assert!(
                names.contains(&format!("v0.0.{i}")),
                "newest tag {i} dropped"
            );
        }
        // Branches are never subject to the cap.
        assert!(
            decorations
                .iter()
                .any(|d| d.kind == RefKind::Local && d.name == "main"),
            "branch decoration missing"
        );
    }

    /// A detached HEAD is an answer (no current branch); a refused lookup is
    /// not, and used to draw the graph with no HEAD label at all.
    #[test]
    fn a_refused_current_branch_lookup_fails_the_listing() {
        let dir = init_repo();
        let path = dir.path().to_str().unwrap();
        let refused = crate::engine::process::with_forced_spawn_failure_of("symbolic-ref", || {
            list_ref_decorations(path, RefScope::Named)
        });
        let error = refused.expect_err("no current branch was learned");
        assert!(
            error.contains("forced by test"),
            "{error}",
            error = error.message()
        );
        let listing = list_ref_decorations(path, RefScope::Named).unwrap();
        assert!(listing
            .decorations
            .iter()
            .any(|d| d.is_head && d.name == "main"));
    }

    #[test]
    fn ref_index_returns_exact_decorations_preserves_tags_beyond_200_and_invalidates_on_move() {
        crate::engine::ref_cache::eager(|| {
            let dir = init_repo();
            let path = dir.path().to_str().unwrap();
            let first_commit = String::from_utf8(
                Command::new("git")
                    .args(["rev-parse", "HEAD"])
                    .current_dir(dir.path())
                    .output_locked()
                    .unwrap()
                    .stdout,
            )
            .unwrap()
            .trim()
            .to_string();

            // Tag the older commit with v0.0.0, then add a second commit with
            // 210 newer tags so v0.0.0 would have been dropped by the old 200-tag cap.
            assert!(Command::new("git")
                .args(["tag", "v0.0.0", &first_commit])
                .current_dir(dir.path())
                .output_locked()
                .unwrap()
                .status
                .success());
            std::fs::write(dir.path().join("f.txt"), "two\n").unwrap();
            assert!(Command::new("git")
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "-am",
                    "second",
                ])
                .current_dir(dir.path())
                .output_locked()
                .unwrap()
                .status
                .success());
            let second_commit = String::from_utf8(
                Command::new("git")
                    .args(["rev-parse", "HEAD"])
                    .current_dir(dir.path())
                    .output_locked()
                    .unwrap()
                    .stdout,
            )
            .unwrap()
            .trim()
            .to_string();

            let mut batch = String::new();
            for i in 1..=210u32 {
                batch.push_str(&format!("create refs/tags/v0.0.{i} {second_commit}\n"));
            }
            let mut child = Command::new("git")
                .args(["update-ref", "--stdin"])
                .current_dir(dir.path())
                .stdin(std::process::Stdio::piped())
                .spawn_locked()
                .unwrap();
            {
                use std::io::Write;
                child
                    .stdin
                    .as_mut()
                    .unwrap()
                    .write_all(batch.as_bytes())
                    .unwrap();
            }
            assert!(child.wait().unwrap().success());

            // Older commit still has its tag v0.0.0 despite 210 tags on the newer commit.
            let old_batch = get_commit_refs(
                path,
                std::slice::from_ref(&first_commit),
                RefScope::Named,
                Some(16),
            )
            .unwrap();
            assert!(!old_batch.refs_scan_capped);
            assert_eq!(old_batch.commits.len(), 1);
            assert_eq!(old_batch.commits[0].overflow_count, 0);
            assert!(old_batch.commits[0]
                .refs
                .iter()
                .any(|d| d.kind == RefKind::Tag && d.name == "v0.0.0"));

            // Newer commit has 211 refs (main + 210 tags): capped lookup reports overflow,
            // uncapped (Some(0)) returns all of them.
            let capped = get_commit_refs(
                path,
                std::slice::from_ref(&second_commit),
                RefScope::Named,
                Some(10),
            )
            .unwrap();
            assert_eq!(capped.commits[0].refs.len(), 10);
            assert_eq!(capped.commits[0].overflow_count, 201);
            assert!(capped.commits[0].refs[0].is_head);

            let uncapped = get_commit_refs(
                path,
                std::slice::from_ref(&second_commit),
                RefScope::Named,
                Some(0),
            )
            .unwrap();
            assert_eq!(uncapped.commits[0].refs.len(), 211);
            assert_eq!(uncapped.commits[0].overflow_count, 0);

            // Second lookup hits the cached RefIndex without spawning for-each-ref again.
            let before_spawns = crate::engine::process::spawn_log::spawns_in(dir.path())
                .into_iter()
                .filter(|argv| argv.iter().any(|a| a == "for-each-ref"))
                .count();
            let _cached = get_commit_refs(
                path,
                std::slice::from_ref(&first_commit),
                RefScope::Named,
                Some(16),
            )
            .unwrap();
            let after_spawns = crate::engine::process::spawn_log::spawns_in(dir.path())
                .into_iter()
                .filter(|argv| argv.iter().any(|a| a == "for-each-ref"))
                .count();
            assert_eq!(
                before_spawns, after_spawns,
                "settled RefIndex must serve batched lookups from cache"
            );

            // Moving/creating a ref invalidates the cached RefIndex immediately.
            assert!(Command::new("git")
                .args(["branch", "feature-x", &first_commit])
                .current_dir(dir.path())
                .output_locked()
                .unwrap()
                .status
                .success());
            let refreshed = get_commit_refs(
                path,
                std::slice::from_ref(&first_commit),
                RefScope::Named,
                Some(16),
            )
            .unwrap();
            assert!(refreshed.commits[0]
                .refs
                .iter()
                .any(|d| d.kind == RefKind::Local && d.name == "feature-x"));
        });
    }

    #[test]
    fn ref_index_marks_refs_scan_capped_when_ceiling_is_hit() {
        let dir = init_repo();
        for i in 0..8 {
            assert!(Command::new("git")
                .args(["branch", &format!("b{i}")])
                .current_dir(dir.path())
                .output_locked()
                .unwrap()
                .status
                .success());
        }
        let capped = build_ref_index_with_cap(dir.path(), 5).unwrap();
        assert!(capped.refs_scan_capped());
        assert_eq!(capped.total_refs(), 5);

        let uncapped = build_ref_index_with_cap(dir.path(), 50).unwrap();
        assert!(!uncapped.refs_scan_capped());
        assert_eq!(uncapped.total_refs(), 9);
    }
}
