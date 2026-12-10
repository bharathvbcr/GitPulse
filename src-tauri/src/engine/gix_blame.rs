//! In-process parallel file blame via `gix` for ownership (`KnowledgeReport`) scans.
//!
//! Eliminates per-file `git blame --porcelain -w` subprocess spawns and `process::gate`
//! admission overhead by opening one [`gix::ThreadSafeRepository`] per ownership scan,
//! sharing packfile, loose-object, and commit-graph caches across a bounded worker pool.
//!
//! Repositories requiring unsupported features (replace refs, grafts, shallow boundaries,
//! partial clones with missing objects, `blame.ignoreRevsFile`, or unsupported mailmap
//! configurations) return [`GixBlameOutcome::Fallback`] so `GitReader::measure_ownership`
//! falls back cleanly to `git_cli` without returning false or empty ownership data.

use std::borrow::Cow;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::Instant;

use gix::bstr::{BStr, BString, ByteSlice};
use gix::diff::blob::{Algorithm, Diff, InternedInput, TokenSource};
use gix::objs::FindExt;
use gix::ObjectId;

use crate::engine::git_cli::validate_repo_git_safe;
use crate::ipc_error::CommandError;

/// Minimal per-line attribution required by `GitReader::measure_ownership`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OwnershipLine {
    pub author_name: String,
    pub author_email: String,
    pub timestamp: i64,
}

/// Blame result for a single sampled file.
#[derive(Debug, Clone)]
pub(crate) struct BlamedFile {
    pub path: String,
    pub lines: Vec<OwnershipLine>,
    /// True when the file's porcelain-equivalent output exceeded `blame_cap`
    /// and `lines` is a prefix of the file.
    pub cut_short: bool,
    /// True when blaming this file failed (e.g., unreadable blob).
    pub failed: bool,
}

/// Completed (or deadline-stopped) batch of in-process blame results.
#[derive(Debug)]
pub(crate) struct GixBlameBatch {
    pub files: Vec<BlamedFile>,
    pub deadline_hit: bool,
}

/// Result of attempting in-process `gix` blame for a batch of sampled files.
#[derive(Debug)]
pub(crate) enum GixBlameOutcome {
    /// In-process blame completed (or stopped cleanly at `deadline`).
    Completed(GixBlameBatch),
    /// Caller should fall back to `git_cli` (reason for diagnostics/tests).
    #[cfg_attr(not(test), allow(dead_code))]
    Fallback(&'static str),
}

/// Bounds concurrent in-process blame scans so simultaneous Knowledge reports
/// cannot saturate host CPU or memory (each scan runs a bounded worker pool).
struct BlameSemaphore {
    state: Mutex<usize>,
    cap: usize,
    ready: Condvar,
}

impl BlameSemaphore {
    fn global() -> &'static Self {
        static SEM: OnceLock<BlameSemaphore> = OnceLock::new();
        SEM.get_or_init(|| {
            let cap = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
                .clamp(1, 2);
            BlameSemaphore {
                state: Mutex::new(0),
                cap,
                ready: Condvar::new(),
            }
        })
    }

    fn acquire(&'static self, deadline: Instant) -> Option<BlamePermit<'static>> {
        let mut active = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if Instant::now() > deadline {
                return None;
            }
            if *active < self.cap {
                *active += 1;
                return Some(BlamePermit { sem: self });
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            active = self
                .ready
                .wait_timeout(active, remaining)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

struct BlamePermit<'a> {
    sem: &'a BlameSemaphore,
}

impl Drop for BlamePermit<'_> {
    fn drop(&mut self) {
        let mut active = self
            .sem
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *active = active.saturating_sub(1);
        self.sem.ready.notify_one();
    }
}

/// Test-only counter recording each file blamed in-process by `gix_blame`,
/// mirroring `worktree::status_reads`. Allows tests to assert both cache hits
/// (total blames across backends) and zero `git blame` subprocess spawns.
#[cfg(test)]
pub(crate) mod blame_reads {
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, OnceLock, PoisonError};

    fn log() -> &'static Mutex<Vec<PathBuf>> {
        static LOG: OnceLock<Mutex<Vec<PathBuf>>> = OnceLock::new();
        LOG.get_or_init(|| Mutex::new(Vec::new()))
    }

    pub(crate) fn record(repo: &Path) {
        let canonical = repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf());
        log()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(canonical);
    }

    pub(crate) fn count_in(repo: &Path) -> usize {
        let canonical = repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf());
        log()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|p| *p == &canonical)
            .count()
    }
}

/// Blames `files` at `head` in-process using `gix` with whitespace-ignoring
/// diff comparison (`-w`), `.mailmap` resolution, and `blame_cap` truncation
/// guards, or returns [`GixBlameOutcome::Fallback`] when the repository uses
/// features that require `git_cli`.
pub(crate) fn blame_files(
    repo_path: &Path,
    head: &str,
    files: &[String],
    blame_cap: usize,
    deadline: Instant,
) -> Result<GixBlameOutcome, CommandError> {
    let Some(repo_str) = repo_path.to_str() else {
        return Ok(GixBlameOutcome::Fallback("non_utf8_repo_path"));
    };
    let trusted_repo = validate_repo_git_safe(repo_str)?;

    if files.is_empty() {
        return Ok(GixBlameOutcome::Completed(GixBlameBatch {
            files: Vec::new(),
            deadline_hit: false,
        }));
    }
    if Instant::now() > deadline {
        return Ok(GixBlameOutcome::Completed(GixBlameBatch {
            files: Vec::new(),
            deadline_hit: true,
        }));
    }

    let Some(_permit) = BlameSemaphore::global().acquire(deadline) else {
        return Ok(GixBlameOutcome::Completed(GixBlameBatch {
            files: Vec::new(),
            deadline_hit: true,
        }));
    };

    let Ok(repo) = gix::open(&trusted_repo) else {
        return Ok(GixBlameOutcome::Fallback("gix_open"));
    };

    if let Some(reason) = detect_unsupported_repo(&repo) {
        return Ok(GixBlameOutcome::Fallback(reason));
    }

    let Ok(head_oid) = ObjectId::from_hex(head.as_bytes()) else {
        return Ok(GixBlameOutcome::Fallback("invalid_head_oid"));
    };
    if repo.find_commit(head_oid).is_err() {
        return Ok(GixBlameOutcome::Fallback("head_not_found"));
    }

    let mailmap = match load_mailmap(&repo) {
        Ok(snapshot) => Arc::new(snapshot),
        Err(reason) => return Ok(GixBlameOutcome::Fallback(reason)),
    };

    let diff_algorithm = repo.diff_algorithm().unwrap_or(Algorithm::Myers);
    let commit_graph = Arc::new(repo.commit_graph_if_enabled().ok().flatten());
    let shared_repo = repo.into_sync();

    let worker_count = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(4, 6)
        .min(files.len());

    let next_index = AtomicUsize::new(0);
    let deadline_hit = AtomicBool::new(false);
    let missing_object = AtomicBool::new(false);
    let results: Mutex<Vec<Option<BlamedFile>>> = Mutex::new(vec![None; files.len()]);

    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            let shared_repo = &shared_repo;
            let mailmap = Arc::clone(&mailmap);
            let commit_graph = Arc::clone(&commit_graph);
            let next_index = &next_index;
            let deadline_hit = &deadline_hit;
            let missing_object = &missing_object;
            let results = &results;
            let trusted_repo = &trusted_repo;

            scope.spawn(move || {
                let mut local_repo = shared_repo.to_thread_local();
                local_repo.object_cache_size_if_unset(32 * 1024 * 1024);
                let mut commit_cache: HashMap<ObjectId, CommitAuthorMeta> = HashMap::new();
                let mut node_cache: HashMap<ObjectId, CommitNode> = HashMap::new();
                let mut diff_state = gix::diff::tree::State::default();

                loop {
                    if missing_object.load(Ordering::Acquire) {
                        break;
                    }
                    if Instant::now() > deadline {
                        deadline_hit.store(true, Ordering::Release);
                        break;
                    }
                    let idx = next_index.fetch_add(1, Ordering::Relaxed);
                    if idx >= files.len() {
                        break;
                    }
                    let file_path = &files[idx];
                    match blame_single_file(
                        &local_repo,
                        head_oid,
                        file_path.as_str(),
                        blame_cap,
                        deadline,
                        diff_algorithm,
                        commit_graph.as_ref().as_ref(),
                        mailmap.as_ref(),
                        &mut commit_cache,
                        &mut node_cache,
                        &mut diff_state,
                    ) {
                        SingleBlameResult::Done(blamed) => {
                            #[cfg(test)]
                            blame_reads::record(trusted_repo);
                            let mut slots = results.lock().unwrap_or_else(PoisonError::into_inner);
                            slots[idx] = Some(blamed);
                        }
                        SingleBlameResult::DeadlineHit => {
                            deadline_hit.store(true, Ordering::Release);
                            break;
                        }
                        SingleBlameResult::MissingObject => {
                            missing_object.store(true, Ordering::Release);
                            break;
                        }
                    }
                }
                let _ = trusted_repo;
            });
        }
    });

    if missing_object.load(Ordering::Acquire) {
        return Ok(GixBlameOutcome::Fallback("missing_object"));
    }

    let ordered_files: Vec<BlamedFile> = results
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner)
        .into_iter()
        .flatten()
        .collect();

    Ok(GixBlameOutcome::Completed(GixBlameBatch {
        files: ordered_files,
        deadline_hit: deadline_hit.load(Ordering::Acquire),
    }))
}

/// Checks whether the repository uses features unsupported by the in-process
/// blame engine. Returns `Some(reason)` when `git_cli` fallback is required.
fn detect_unsupported_repo(repo: &gix::Repository) -> Option<&'static str> {
    let common_dir = repo.common_dir();

    // Shallow clones: blame must stop at shallow boundaries cleanly.
    if repo.is_shallow().unwrap_or(true) || common_dir.join("shallow").exists() {
        return Some("shallow");
    }

    // Legacy grafts file alters parent links outside commit objects.
    if common_dir.join("info").join("grafts").exists() {
        return Some("grafts");
    }

    // Replace refs substitute objects at lookup time.
    if has_replace_refs(repo, common_dir) {
        return Some("replace_refs");
    }

    // Partial clones / promisor remotes may omit historical objects locally.
    if is_partial_clone(repo, common_dir) {
        return Some("partial_clone");
    }

    // `blame.ignoreRevsFile` changes blame attribution rules.
    let config = repo.config_snapshot();
    if config
        .string("blame.ignoreRevsFile")
        .is_some_and(|v| !v.is_empty())
    {
        return Some("blame_ignore_revs_file");
    }

    // Mailmap config checks that `gix` does not expand identically to `git`.
    if let Some(file_val) = config.string("mailmap.file") {
        let s = file_val.to_str_lossy();
        if s.starts_with('~') && !s.starts_with("~/") {
            return Some("mailmap_tilde_user");
        }
    }
    if let Some(blob_val) = config.string("mailmap.blob") {
        if blob_val.starts_with(b"-") {
            return Some("mailmap_blob_flag");
        }
    }

    None
}

fn has_replace_refs(repo: &gix::Repository, common_dir: &Path) -> bool {
    let replace_dir = common_dir.join("refs").join("replace");
    if let Ok(mut entries) = std::fs::read_dir(&replace_dir) {
        if entries.next().is_some() {
            return true;
        }
    }
    if let Ok(platform) = repo.references() {
        if let Ok(mut iter) = platform.prefixed("refs/replace/") {
            if iter.next().is_some() {
                return true;
            }
        }
    }
    false
}

fn is_partial_clone(repo: &gix::Repository, common_dir: &Path) -> bool {
    let config = repo.config_snapshot();
    if config
        .string("extensions.partialClone")
        .is_some_and(|v| !v.is_empty())
    {
        return true;
    }
    let has_promisor_remote = config
        .plumbing()
        .sections_by_name("remote")
        .into_iter()
        .flatten()
        .any(|section| {
            section
                .value("promisor")
                .is_some_and(|v| v.eq_ignore_ascii_case(b"true"))
        });
    if has_promisor_remote {
        return true;
    }
    let pack_dir = common_dir.join("objects").join("pack");
    if let Ok(entries) = std::fs::read_dir(&pack_dir) {
        for entry in entries.flatten() {
            if entry
                .path()
                .extension()
                .is_some_and(|ext| ext == "promisor")
            {
                return true;
            }
        }
    }
    false
}

/// Loads mailmap entries in Git's exact precedence order:
/// 1. worktree `.mailmap` (without following symlinks; symlink triggers fallback),
///    or `HEAD:.mailmap` if bare and `mailmap.blob` is unset;
/// 2. `mailmap.blob` (if configured);
/// 3. `mailmap.file` (if configured; missing file is ignored just as `git` does).
fn load_mailmap(repo: &gix::Repository) -> Result<gix::mailmap::Snapshot, &'static str> {
    let mut snapshot = gix::mailmap::Snapshot::default();
    let config = repo.config_snapshot();

    // 1. Worktree `.mailmap`
    if let Some(workdir) = repo.workdir() {
        let dot_mailmap = workdir.join(".mailmap");
        match std::fs::symlink_metadata(&dot_mailmap) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err("mailmap_symlink");
            }
            Ok(meta) if meta.is_file() => {
                let bytes = std::fs::read(&dot_mailmap).map_err(|_| "mailmap_read")?;
                snapshot.merge(gix::mailmap::parse_ignore_errors(&bytes));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("mailmap_read"),
        }
    } else if config.string("mailmap.blob").is_none() {
        if let Ok(mut head) = repo.head() {
            if let Ok(commit) = head.peel_to_commit() {
                if let Ok(tree) = commit.tree() {
                    if let Some(entry) = tree.find_entry(".mailmap") {
                        if let Ok(blob) = repo.find_object(entry.object_id()) {
                            snapshot.merge(gix::mailmap::parse_ignore_errors(&blob.data));
                        }
                    }
                }
            }
        }
    }

    // 2. `mailmap.blob`
    if let Some(blob_spec) = config.string("mailmap.blob") {
        let spec_str = blob_spec.as_bstr();
        if !spec_str.is_empty() {
            if let Ok(id) = repo.rev_parse_single(spec_str) {
                if let Ok(obj) = repo.find_object(id.detach()) {
                    if obj.kind == gix::object::Kind::Blob {
                        snapshot.merge(gix::mailmap::parse_ignore_errors(&obj.data));
                    }
                }
            }
        }
    }

    // 3. `mailmap.file`
    if let Some(file_val) = config.string("mailmap.file") {
        let raw = file_val.to_str_lossy();
        if !raw.is_empty() {
            let resolved = if let Some(rest) = raw.strip_prefix("~/") {
                let home = std::env::var_os("HOME").ok_or("mailmap_no_home")?;
                std::path::PathBuf::from(home).join(rest)
            } else if raw.starts_with('~') {
                return Err("mailmap_tilde_user");
            } else {
                let p = Path::new(raw.as_ref());
                if p.is_absolute() {
                    p.to_path_buf()
                } else if let Some(workdir) = repo.workdir() {
                    workdir.join(p)
                } else {
                    p.to_path_buf()
                }
            };
            match std::fs::read(&resolved) {
                Ok(bytes) => {
                    snapshot.merge(gix::mailmap::parse_ignore_errors(&bytes));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err("mailmap_file_read"),
            }
        }
    }

    Ok(snapshot)
}

/// Cached commit graph metadata (tree OID, committer timestamp, parent OIDs)
/// reused across every file blamed by a worker thread so each commit object is
/// decoded at most once per worker even when no `.git/objects/info/commit-graph`
/// file exists.
#[derive(Clone)]
struct CommitNode {
    tree_id: ObjectId,
    committer_time: i64,
    parents: Vec<ObjectId>,
}

#[derive(Clone)]
struct CommitAuthorMeta {
    author_name: String,
    author_email: String,
    timestamp: i64,
    /// Approximate bytes `git blame --porcelain` emits the first time this
    /// commit appears (commit header metadata lines).
    porcelain_header_bytes: usize,
}

enum SingleBlameResult {
    Done(BlamedFile),
    DeadlineHit,
    MissingObject,
}

#[derive(Clone)]
struct UnblamedHunk {
    /// 0-based exclusive line range in the final blamed file (at HEAD).
    blamed_range: Range<u32>,
    /// 0-based exclusive line range in the current suspect commit's file.
    suspect_range: Range<u32>,
    /// File path in the current suspect commit (tracks renames).
    path: BString,
}

struct FinalizedHunk {
    blamed_range: Range<u32>,
    commit_id: ObjectId,
}

/// Queue entry ordered by newest committer timestamp first, tie-broken by
/// sequence number for deterministic traversal when commits share a timestamp.
#[derive(Eq, PartialEq)]
struct QueueItem {
    commit_time: i64,
    seq: u64,
    commit_id: ObjectId,
}

impl Ord for QueueItem {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.commit_time
            .cmp(&other.commit_time)
            .then_with(|| self.seq.cmp(&other.seq))
            .then_with(|| self.commit_id.cmp(&other.commit_id))
    }
}

impl PartialOrd for QueueItem {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[allow(clippy::too_many_arguments)]
fn blame_single_file(
    repo: &gix::Repository,
    head_oid: ObjectId,
    file_path: &str,
    blame_cap: usize,
    deadline: Instant,
    diff_algorithm: Algorithm,
    commit_graph: Option<&gix::commitgraph::Graph>,
    mailmap: &gix::mailmap::Snapshot,
    commit_cache: &mut HashMap<ObjectId, CommitAuthorMeta>,
    node_cache: &mut HashMap<ObjectId, CommitNode>,
    diff_state: &mut gix::diff::tree::State,
) -> SingleBlameResult {
    let odb = &repo.objects;
    let path_bstr: BString = file_path.as_bytes().into();
    let (mut buf1, mut buf2, mut buf3) = (Vec::new(), Vec::new(), Vec::new());

    let head_node = match load_commit_node(odb, commit_graph, &head_oid, node_cache, &mut buf1) {
        Ok(n) => n,
        Err(LookupErr::MissingObject) => return SingleBlameResult::MissingObject,
        Err(LookupErr::Other) => {
            return SingleBlameResult::Done(BlamedFile {
                path: file_path.to_string(),
                lines: Vec::new(),
                cut_short: false,
                failed: true,
            });
        }
    };

    let head_blob_id = match find_blob_in_tree(
        odb,
        &head_node.tree_id,
        path_bstr.as_bstr(),
        &mut buf1,
        &mut buf2,
    ) {
        Ok(Some(id)) => id,
        Ok(None) => {
            return SingleBlameResult::Done(BlamedFile {
                path: file_path.to_string(),
                lines: Vec::new(),
                cut_short: false,
                failed: true,
            });
        }
        Err(LookupErr::MissingObject) => return SingleBlameResult::MissingObject,
        Err(LookupErr::Other) => {
            return SingleBlameResult::Done(BlamedFile {
                path: file_path.to_string(),
                lines: Vec::new(),
                cut_short: false,
                failed: true,
            });
        }
    };

    let head_blob = match odb.find_blob(&head_blob_id, &mut buf1) {
        Ok(blob) => blob.data.to_vec(),
        Err(_) => return SingleBlameResult::MissingObject,
    };

    let line_slices = split_lines_exact(&head_blob);
    let num_lines = line_slices.len() as u32;
    if num_lines == 0 {
        return SingleBlameResult::Done(BlamedFile {
            path: file_path.to_string(),
            lines: Vec::new(),
            cut_short: false,
            failed: false,
        });
    }

    let head_time = head_node.committer_time;

    let mut pending: HashMap<ObjectId, Vec<UnblamedHunk>> = HashMap::new();
    pending.insert(
        head_oid,
        vec![UnblamedHunk {
            blamed_range: 0..num_lines,
            suspect_range: 0..num_lines,
            path: path_bstr,
        }],
    );

    let mut known_blobs: HashMap<(ObjectId, BString), ObjectId> = HashMap::new();
    known_blobs.insert((head_oid, file_path.as_bytes().into()), head_blob_id);

    let mut queue: BinaryHeap<QueueItem> = BinaryHeap::new();
    let mut seq: u64 = 0;
    queue.push(QueueItem {
        commit_time: head_time,
        seq,
        commit_id: head_oid,
    });

    let mut finalized: Vec<FinalizedHunk> = Vec::new();
    let mut steps: usize = 0;

    while let Some(item) = queue.pop() {
        steps += 1;
        if steps.is_multiple_of(64) && Instant::now() > deadline {
            return SingleBlameResult::DeadlineHit;
        }

        let suspect = item.commit_id;
        let Some(mut hunks) = pending.remove(&suspect) else {
            continue;
        };
        if hunks.is_empty() {
            continue;
        }

        let suspect_node =
            match load_commit_node(odb, commit_graph, &suspect, node_cache, &mut buf1) {
                Ok(n) => n,
                Err(LookupErr::MissingObject) => return SingleBlameResult::MissingObject,
                Err(LookupErr::Other) => {
                    for h in hunks {
                        finalized.push(FinalizedHunk {
                            blamed_range: h.blamed_range,
                            commit_id: suspect,
                        });
                    }
                    continue;
                }
            };

        if suspect_node.parents.is_empty() {
            for h in hunks {
                finalized.push(FinalizedHunk {
                    blamed_range: h.blamed_range,
                    commit_id: suspect,
                });
            }
            continue;
        }

        let mut parents: Vec<(ObjectId, ObjectId, i64)> =
            Vec::with_capacity(suspect_node.parents.len());
        for pid in &suspect_node.parents {
            match load_commit_node(odb, commit_graph, pid, node_cache, &mut buf1) {
                Ok(p_node) => parents.push((*pid, p_node.tree_id, p_node.committer_time)),
                Err(LookupErr::MissingObject) => return SingleBlameResult::MissingObject,
                Err(LookupErr::Other) => {}
            }
        }
        if parents.is_empty() {
            for h in hunks {
                finalized.push(FinalizedHunk {
                    blamed_range: h.blamed_range,
                    commit_id: suspect,
                });
            }
            continue;
        }

        // Fast path: if any parent has the exact same root tree OID as `suspect`
        // (e.g., an empty commit), pass all hunks directly without touching trees.
        if let Some(&(parent_id, _, parent_time)) = parents
            .iter()
            .find(|&&(_, p_tree, _)| p_tree == suspect_node.tree_id)
        {
            enqueue_hunks(
                &mut pending,
                &mut queue,
                &mut seq,
                parent_id,
                parent_time,
                hunks,
            );
            continue;
        }

        // Group hunks by path (almost always 1 path per commit).
        let mut by_path: Vec<(BString, Vec<UnblamedHunk>)> = Vec::new();
        for h in hunks.drain(..) {
            if let Some((_, group)) = by_path.iter_mut().find(|(p, _)| *p == h.path) {
                group.push(h);
            } else {
                let p = h.path.clone();
                by_path.push((p, vec![h]));
            }
        }

        for (cur_path, mut path_hunks) in by_path {
            let suspect_blob_id = match known_blobs.remove(&(suspect, cur_path.clone())) {
                Some(id) => id,
                None => match find_blob_in_tree(
                    odb,
                    &suspect_node.tree_id,
                    cur_path.as_bstr(),
                    &mut buf1,
                    &mut buf2,
                ) {
                    Ok(Some(id)) => id,
                    Ok(None) | Err(LookupErr::Other) => {
                        for h in path_hunks {
                            finalized.push(FinalizedHunk {
                                blamed_range: h.blamed_range,
                                commit_id: suspect,
                            });
                        }
                        continue;
                    }
                    Err(LookupErr::MissingObject) => return SingleBlameResult::MissingObject,
                },
            };

            // Fast path: if any parent has the exact same blob at `cur_path`,
            // transfer all hunks directly to that parent without diffing.
            let mut parent_blobs: Vec<Option<(ObjectId, BString)>> =
                Vec::with_capacity(parents.len());
            let mut matched_same_blob = false;

            for &(parent_id, parent_tree_id, parent_time) in &parents {
                match find_blob_in_tree(
                    odb,
                    &parent_tree_id,
                    cur_path.as_bstr(),
                    &mut buf1,
                    &mut buf2,
                ) {
                    Ok(Some(p_blob_id)) => {
                        if p_blob_id == suspect_blob_id {
                            known_blobs.insert((parent_id, cur_path.clone()), p_blob_id);
                            enqueue_hunks(
                                &mut pending,
                                &mut queue,
                                &mut seq,
                                parent_id,
                                parent_time,
                                path_hunks.drain(..),
                            );
                            matched_same_blob = true;
                            break;
                        }
                        parent_blobs.push(Some((p_blob_id, cur_path.clone())));
                    }
                    Ok(None) => {
                        parent_blobs.push(None);
                    }
                    Err(LookupErr::MissingObject) => return SingleBlameResult::MissingObject,
                    Err(LookupErr::Other) => parent_blobs.push(None),
                }
            }

            if matched_same_blob {
                continue;
            }

            // Lazy-load suspect blob bytes only when at least one parent needs diffing.
            let mut suspect_blob_data: Option<Vec<u8>> = None;

            for (&(parent_id, parent_tree_id, parent_time), slot) in
                parents.iter().zip(parent_blobs)
            {
                if path_hunks.is_empty() {
                    break;
                }

                // If `cur_path` was absent in this parent, check for a rename.
                let parent_target = match slot {
                    Some(found) => Some(found),
                    None => match find_rename_source(
                        odb,
                        suspect_node.tree_id,
                        parent_tree_id,
                        suspect_blob_id,
                        &mut suspect_blob_data,
                        diff_algorithm,
                        diff_state,
                        &mut buf1,
                        &mut buf2,
                        &mut buf3,
                    ) {
                        Ok(found) => found,
                        Err(LookupErr::MissingObject) => {
                            return SingleBlameResult::MissingObject;
                        }
                        Err(LookupErr::Other) => None,
                    },
                };

                let Some((parent_blob_id, parent_path)) = parent_target else {
                    continue;
                };

                if parent_blob_id == suspect_blob_id {
                    // Exact rename (100% identical blob): pass all remaining hunks.
                    known_blobs.insert((parent_id, parent_path.clone()), parent_blob_id);
                    let transferred = path_hunks.drain(..).map(|mut h| {
                        h.path = parent_path.clone();
                        h
                    });
                    enqueue_hunks(
                        &mut pending,
                        &mut queue,
                        &mut seq,
                        parent_id,
                        parent_time,
                        transferred,
                    );
                    break;
                }

                let new_data = match suspect_blob_data.as_deref() {
                    Some(d) => d,
                    None => match odb.find_blob(&suspect_blob_id, &mut buf1) {
                        Ok(b) => {
                            suspect_blob_data = Some(b.data.to_vec());
                            suspect_blob_data.as_deref().unwrap()
                        }
                        Err(_) => return SingleBlameResult::MissingObject,
                    },
                };

                let old_data = match odb.find_blob(&parent_blob_id, &mut buf2) {
                    Ok(b) => b.data.to_vec(),
                    Err(_) => return SingleBlameResult::MissingObject,
                };

                let unchanged_regions =
                    diff_unchanged_regions_ignore_ws(&old_data, new_data, diff_algorithm);

                let (passed_to_parent, stayed_on_suspect) =
                    split_hunks_by_unchanged(path_hunks, &unchanged_regions, parent_path.as_bstr());

                if !passed_to_parent.is_empty() {
                    known_blobs.insert((parent_id, parent_path), parent_blob_id);
                    enqueue_hunks(
                        &mut pending,
                        &mut queue,
                        &mut seq,
                        parent_id,
                        parent_time,
                        passed_to_parent,
                    );
                }
                path_hunks = stayed_on_suspect;
            }

            // Any hunks not claimed by any parent were introduced by `suspect`.
            for h in path_hunks {
                finalized.push(FinalizedHunk {
                    blamed_range: h.blamed_range,
                    commit_id: suspect,
                });
            }
        }
    }

    // Reconstruct per-line attribution in 0..num_lines order while enforcing `blame_cap`.
    let mut line_commits: Vec<Option<ObjectId>> = vec![None; num_lines as usize];
    for entry in finalized {
        for idx in entry.blamed_range {
            if let Some(slot) = line_commits.get_mut(idx as usize) {
                *slot = Some(entry.commit_id);
            }
        }
    }

    let mut lines = Vec::with_capacity(num_lines as usize);
    let mut seen_commits: HashSet<ObjectId> = HashSet::new();
    let mut porcelain_bytes: usize = 0;
    let mut cut_short = false;

    for (line_idx, maybe_oid) in line_commits.into_iter().enumerate() {
        let Some(oid) = maybe_oid else {
            return SingleBlameResult::Done(BlamedFile {
                path: file_path.to_string(),
                lines: Vec::new(),
                cut_short: false,
                failed: true,
            });
        };

        let meta = match resolve_commit_author(odb, &oid, mailmap, commit_cache, &mut buf1) {
            Ok(m) => m,
            Err(LookupErr::MissingObject) => return SingleBlameResult::MissingObject,
            Err(LookupErr::Other) => {
                return SingleBlameResult::Done(BlamedFile {
                    path: file_path.to_string(),
                    lines: Vec::new(),
                    cut_short: false,
                    failed: true,
                });
            }
        };

        // Estimate porcelain wire size to match `git_text_capped(..., blame_cap)`.
        let line_content_len = line_slices[line_idx].len();
        let line_no_digits = decimal_digits(line_idx + 1);
        let mut entry_bytes = 40 + 1 + line_no_digits + 1 + line_no_digits + 1;
        if seen_commits.insert(oid) {
            entry_bytes += meta.porcelain_header_bytes;
        }
        // `\t<content>\n`
        entry_bytes += 1 + line_content_len + 1;

        if porcelain_bytes.saturating_add(entry_bytes) > blame_cap {
            cut_short = true;
            break;
        }
        porcelain_bytes += entry_bytes;

        lines.push(OwnershipLine {
            author_name: meta.author_name.clone(),
            author_email: meta.author_email.clone(),
            timestamp: meta.timestamp,
        });
    }

    SingleBlameResult::Done(BlamedFile {
        path: file_path.to_string(),
        lines,
        cut_short,
        failed: false,
    })
}

fn enqueue_hunks(
    pending: &mut HashMap<ObjectId, Vec<UnblamedHunk>>,
    queue: &mut BinaryHeap<QueueItem>,
    seq: &mut u64,
    commit_id: ObjectId,
    commit_time: i64,
    hunks: impl IntoIterator<Item = UnblamedHunk>,
) {
    let entry = pending.entry(commit_id).or_default();
    let was_empty = entry.is_empty();
    entry.extend(hunks);
    if was_empty && !entry.is_empty() {
        *seq += 1;
        queue.push(QueueItem {
            commit_time,
            seq: *seq,
            commit_id,
        });
    }
}

/// An unchanged block mapping `new_range` (in suspect) to `old_range` (in parent)
/// of equal length.
struct UnchangedRegion {
    old_start: u32,
    new_start: u32,
    len: u32,
}

/// Computes unchanged line regions between `old_data` and `new_data` ignoring
/// all ASCII whitespace (`git blame -w` / `XDF_IGNORE_WHITESPACE`).
fn diff_unchanged_regions_ignore_ws(
    old_data: &[u8],
    new_data: &[u8],
    algorithm: Algorithm,
) -> Vec<UnchangedRegion> {
    let old_tokens = IgnoreWsLines::new(old_data);
    let new_tokens = IgnoreWsLines::new(new_data);
    let new_line_count = new_tokens.line_count as u32;

    let input = InternedInput::new(old_tokens, new_tokens);
    let mut diff = Diff::compute(algorithm, &input);
    diff.postprocess_lines(&input);

    let mut regions = Vec::new();
    let mut old_cursor: u32 = 0;
    let mut new_cursor: u32 = 0;

    for hunk in diff.hunks() {
        if hunk.after.start > new_cursor {
            let len = hunk.after.start - new_cursor;
            regions.push(UnchangedRegion {
                old_start: old_cursor,
                new_start: new_cursor,
                len,
            });
        }
        old_cursor = hunk.before.end;
        new_cursor = hunk.after.end;
    }

    if new_line_count > new_cursor {
        let len = new_line_count - new_cursor;
        regions.push(UnchangedRegion {
            old_start: old_cursor,
            new_start: new_cursor,
            len,
        });
    }

    regions
}

/// Splits `hunks` against sorted, non-overlapping `unchanged` regions.
/// Parts overlapping an unchanged region transfer to `parent_path` with
/// translated `suspect_range`; remaining parts stay on the current suspect.
fn split_hunks_by_unchanged(
    hunks: Vec<UnblamedHunk>,
    unchanged: &[UnchangedRegion],
    parent_path: &BStr,
) -> (Vec<UnblamedHunk>, Vec<UnblamedHunk>) {
    let mut passed = Vec::new();
    let mut stayed = Vec::new();

    for hunk in hunks {
        let mut cursor = hunk.suspect_range.start;
        let hunk_end = hunk.suspect_range.end;
        let blamed_base = hunk.blamed_range.start;
        let suspect_base = hunk.suspect_range.start;

        // Binary search for the first unchanged region that could overlap `cursor`.
        let start_idx = unchanged.partition_point(|r| r.new_start + r.len <= cursor);

        for region in &unchanged[start_idx..] {
            if region.new_start >= hunk_end {
                break;
            }
            let overlap_start = cursor.max(region.new_start);
            let overlap_end = hunk_end.min(region.new_start + region.len);
            if overlap_start >= overlap_end {
                continue;
            }

            // Gap before overlap stays on suspect.
            if overlap_start > cursor {
                let b_start = blamed_base + (cursor - suspect_base);
                let b_end = blamed_base + (overlap_start - suspect_base);
                stayed.push(UnblamedHunk {
                    blamed_range: b_start..b_end,
                    suspect_range: cursor..overlap_start,
                    path: hunk.path.clone(),
                });
            }

            // Overlap passes to parent.
            let b_start = blamed_base + (overlap_start - suspect_base);
            let b_end = blamed_base + (overlap_end - suspect_base);
            let p_start = region.old_start + (overlap_start - region.new_start);
            let p_end = region.old_start + (overlap_end - region.new_start);
            passed.push(UnblamedHunk {
                blamed_range: b_start..b_end,
                suspect_range: p_start..p_end,
                path: parent_path.to_owned(),
            });

            cursor = overlap_end;
        }

        // Trailing gap stays on suspect.
        if cursor < hunk_end {
            let b_start = blamed_base + (cursor - suspect_base);
            let b_end = blamed_base + (hunk_end - suspect_base);
            stayed.push(UnblamedHunk {
                blamed_range: b_start..b_end,
                suspect_range: cursor..hunk_end,
                path: hunk.path,
            });
        }
    }

    (passed, stayed)
}

/// Line tokenizer stripping all ASCII whitespace (`XDF_IGNORE_WHITESPACE` / `-w`).
struct IgnoreWsLines<'a> {
    data: &'a [u8],
    line_count: usize,
}

impl<'a> IgnoreWsLines<'a> {
    fn new(data: &'a [u8]) -> Self {
        let line_count = if data.is_empty() {
            0
        } else {
            let newlines = data.iter().filter(|&&b| b == b'\n').count();
            if data.ends_with(b"\n") {
                newlines
            } else {
                newlines + 1
            }
        };
        Self { data, line_count }
    }
}

struct IgnoreWsLineIter<'a> {
    remaining: &'a [u8],
}

impl<'a> Iterator for IgnoreWsLineIter<'a> {
    type Item = Cow<'a, [u8]>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining.is_empty() {
            return None;
        }
        let line = match self.remaining.iter().position(|&b| b == b'\n') {
            Some(pos) => {
                let l = &self.remaining[..pos];
                self.remaining = &self.remaining[pos + 1..];
                l
            }
            None => {
                let l = self.remaining;
                self.remaining = &[];
                l
            }
        };

        // Fast path: if the line contains no ASCII whitespace, borrow directly.
        if !line.iter().any(|&b| is_git_whitespace(b)) {
            return Some(Cow::Borrowed(line));
        }

        let stripped: Vec<u8> = line
            .iter()
            .copied()
            .filter(|&b| !is_git_whitespace(b))
            .collect();
        Some(Cow::Owned(stripped))
    }
}

#[inline]
fn is_git_whitespace(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0x0b | 0x0c)
}

impl<'a> TokenSource for IgnoreWsLines<'a> {
    type Token = Cow<'a, [u8]>;
    type Tokenizer = IgnoreWsLineIter<'a>;

    fn tokenize(&self) -> Self::Tokenizer {
        IgnoreWsLineIter {
            remaining: self.data,
        }
    }

    fn estimate_tokens(&self) -> u32 {
        self.line_count as u32
    }
}

/// Splits a blob into raw line slices (excluding `\n`) matching `git blame` line count.
fn split_lines_exact(data: &[u8]) -> Vec<&[u8]> {
    if data.is_empty() {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut rem = data;
    while !rem.is_empty() {
        match rem.iter().position(|&b| b == b'\n') {
            Some(pos) => {
                lines.push(&rem[..pos]);
                rem = &rem[pos + 1..];
            }
            None => {
                lines.push(rem);
                break;
            }
        }
    }
    lines
}

enum LookupErr {
    MissingObject,
    Other,
}

fn load_commit_node(
    odb: &impl gix::objs::Find,
    commit_graph: Option<&gix::commitgraph::Graph>,
    commit_id: &ObjectId,
    cache: &mut HashMap<ObjectId, CommitNode>,
    buf: &mut Vec<u8>,
) -> Result<CommitNode, LookupErr> {
    if let Some(node) = cache.get(commit_id) {
        return Ok(node.clone());
    }
    let node = if let Some(graph) = commit_graph {
        if let Some(pos) = graph.lookup(commit_id) {
            let commit = graph.commit_at(pos);
            let mut parents = Vec::new();
            for parent_pos in commit.iter_parents() {
                let p_pos = parent_pos.map_err(|_| LookupErr::Other)?;
                parents.push(graph.commit_at(p_pos).id().to_owned());
            }
            CommitNode {
                tree_id: commit.root_tree_id().to_owned(),
                committer_time: commit.committer_timestamp() as i64,
                parents,
            }
        } else {
            decode_commit_node(odb, commit_id, buf)?
        }
    } else {
        decode_commit_node(odb, commit_id, buf)?
    };
    cache.insert(*commit_id, node.clone());
    Ok(node)
}

fn decode_commit_node(
    odb: &impl gix::objs::Find,
    commit_id: &ObjectId,
    buf: &mut Vec<u8>,
) -> Result<CommitNode, LookupErr> {
    let mut commit_iter = odb
        .find_commit_iter(commit_id, buf)
        .map_err(|_| LookupErr::MissingObject)?;
    let tree_id = commit_iter.tree_id().map_err(|_| LookupErr::Other)?;
    let parents: Vec<ObjectId> = commit_iter.parent_ids().collect();
    let committer_time = gix::objs::CommitRefIter::from_bytes(buf, commit_id.kind())
        .committer()
        .map_err(|_| LookupErr::Other)?
        .seconds();
    Ok(CommitNode {
        tree_id,
        committer_time,
        parents,
    })
}

fn find_blob_in_tree(
    odb: &impl gix::objs::Find,
    tree_id: &ObjectId,
    file_path: &BStr,
    buf1: &mut Vec<u8>,
    buf2: &mut Vec<u8>,
) -> Result<Option<ObjectId>, LookupErr> {
    let tree_iter = odb
        .find_tree_iter(tree_id, buf1)
        .map_err(|_| LookupErr::MissingObject)?;
    let entry = tree_iter
        .lookup_entry(odb, buf2, file_path.split(|&b| b == b'/'))
        .map_err(|_| LookupErr::MissingObject)?;
    Ok(entry.map(|e| e.oid))
}

/// Targeted single-file rename detection matching `git blame`'s `find_rename`:
/// walks only modified subtrees between `parent_tree_id` and `suspect_tree_id`
/// to collect deleted blobs, short-circuits immediately when there are no
/// deletions or when an exact OID match exists, and otherwise compares only
/// `suspect_blob_id` against size-compatible deleted blobs (>= 50% similarity).
#[allow(clippy::too_many_arguments)]
fn find_rename_source(
    odb: &(impl gix::objs::Find + gix::objs::FindHeader),
    suspect_tree_id: ObjectId,
    parent_tree_id: ObjectId,
    suspect_blob_id: ObjectId,
    suspect_blob_data: &mut Option<Vec<u8>>,
    diff_algorithm: Algorithm,
    diff_state: &mut gix::diff::tree::State,
    buf1: &mut Vec<u8>,
    buf2: &mut Vec<u8>,
    buf3: &mut Vec<u8>,
) -> Result<Option<(ObjectId, BString)>, LookupErr> {
    const RENAME_LIMIT: usize = 1000;

    let parent_tree_iter = odb
        .find_tree_iter(&parent_tree_id, buf2)
        .map_err(|_| LookupErr::MissingObject)?;
    let suspect_tree_iter = odb
        .find_tree_iter(&suspect_tree_id, buf3)
        .map_err(|_| LookupErr::MissingObject)?;

    let mut recorder = gix::diff::tree::Recorder::default();
    if gix::diff::tree(
        parent_tree_iter,
        suspect_tree_iter,
        diff_state,
        odb,
        &mut recorder,
    )
    .is_err()
    {
        return Err(LookupErr::Other);
    }

    let mut deletions: Vec<(ObjectId, BString)> = Vec::new();
    for change in recorder.records {
        if let gix::diff::tree::recorder::Change::Deletion {
            entry_mode,
            oid,
            path,
            ..
        } = change
        {
            if !entry_mode.is_blob() {
                continue;
            }
            if oid == suspect_blob_id {
                return Ok(Some((oid, path)));
            }
            deletions.push((oid, path));
        }
    }

    if deletions.is_empty() || deletions.len() > RENAME_LIMIT {
        return Ok(None);
    }

    let suspect_size = match suspect_blob_data.as_deref() {
        Some(d) => d.len() as u64,
        None => match gix::objs::FindHeader::try_header(odb, &suspect_blob_id) {
            Ok(Some(h)) => h.size,
            _ => return Err(LookupErr::MissingObject),
        },
    };
    if suspect_size == 0 {
        return Ok(None);
    }

    let mut best: Option<(f64, ObjectId, BString)> = None;
    for (del_oid, del_path) in deletions {
        let del_size = match gix::objs::FindHeader::try_header(odb, &del_oid) {
            Ok(Some(h)) => h.size,
            _ => return Err(LookupErr::MissingObject),
        };
        if del_size == 0 {
            continue;
        }
        let min_sz = suspect_size.min(del_size);
        let max_sz = suspect_size.max(del_size);
        if min_sz.saturating_mul(2) < max_sz {
            continue;
        }

        let new_data = match suspect_blob_data.as_deref() {
            Some(d) => d,
            None => match odb.find_blob(&suspect_blob_id, buf1) {
                Ok(b) => {
                    *suspect_blob_data = Some(b.data.to_vec());
                    suspect_blob_data.as_deref().unwrap()
                }
                Err(_) => return Err(LookupErr::MissingObject),
            },
        };
        let old_data = match odb.find_blob(&del_oid, buf2) {
            Ok(b) => b.data.to_vec(),
            Err(_) => return Err(LookupErr::MissingObject),
        };

        let score = blob_similarity_score(&old_data, new_data, diff_algorithm);
        if score >= 0.50 {
            let replace = match &best {
                Some((best_score, _, _)) => score > *best_score,
                None => true,
            };
            if replace {
                best = Some((score, del_oid, del_path));
            }
        }
    }

    Ok(best.map(|(_, oid, path)| (oid, path)))
}

fn blob_similarity_score(old_data: &[u8], new_data: &[u8], algorithm: Algorithm) -> f64 {
    let max_len = old_data.len().max(new_data.len());
    if max_len == 0 {
        return 0.0;
    }
    let old_lines = split_lines_slices(old_data);
    let new_lines = split_lines_slices(new_data);
    let unchanged = diff_unchanged_regions_ignore_ws(old_data, new_data, algorithm);
    let mut matched_bytes: usize = 0;
    for r in unchanged {
        let start = r.old_start as usize;
        let end = (start + r.len as usize).min(old_lines.len());
        for line in &old_lines[start..end] {
            matched_bytes += line.len();
        }
    }
    let _ = new_lines;
    matched_bytes as f64 / max_len as f64
}

fn split_lines_slices(data: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut start = 0usize;
    for (i, &b) in data.iter().enumerate() {
        if b == b'\n' {
            out.push(&data[start..=i]);
            start = i + 1;
        }
    }
    if start < data.len() {
        out.push(&data[start..]);
    }
    out
}

fn resolve_commit_author<'a>(
    odb: &impl gix::objs::Find,
    commit_id: &ObjectId,
    mailmap: &gix::mailmap::Snapshot,
    cache: &'a mut HashMap<ObjectId, CommitAuthorMeta>,
    buf: &mut Vec<u8>,
) -> Result<&'a CommitAuthorMeta, LookupErr> {
    if !cache.contains_key(commit_id) {
        let commit_iter = odb
            .find_commit_iter(commit_id, buf)
            .map_err(|_| LookupErr::MissingObject)?;
        let author_sig = commit_iter.author().map_err(|_| LookupErr::Other)?;
        let timestamp = author_sig.seconds();
        let resolved = mailmap.resolve_cow(author_sig);
        let author_name = resolved.name.to_str_lossy().into_owned();
        let author_email = resolved.email.to_str_lossy().into_owned();
        // Approximate porcelain first-sight metadata block (~200 bytes + name/email).
        let porcelain_header_bytes = 200 + author_name.len() + author_email.len();
        cache.insert(
            *commit_id,
            CommitAuthorMeta {
                author_name,
                author_email,
                timestamp,
                porcelain_header_bytes,
            },
        );
    }
    Ok(cache.get(commit_id).expect("inserted above"))
}

fn decimal_digits(mut n: usize) -> usize {
    if n == 0 {
        return 1;
    }
    let mut digits = 0;
    while n > 0 {
        digits += 1;
        n /= 10;
    }
    digits
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::budget;
    use crate::engine::git_reader::{GitReader, KnowledgeReport};
    use crate::engine::process;
    use crate::engine::ref_cache;
    use std::path::PathBuf;
    use std::time::Duration;

    fn git_cmd(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> String {
        let mut cmd = std::process::Command::new("git");
        cmd.args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null");
        for (k, v) in env {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn init_trusted_repo() -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        git_cmd(dir.path(), &["init", "-q", "-b", "main"], &[]);
        git_cmd(dir.path(), &["config", "user.name", "Default User"], &[]);
        git_cmd(
            dir.path(),
            &["config", "user.email", "default@example.com"],
            &[],
        );
        crate::test_support::trust_repo(dir.path());
        dir
    }

    fn commit_as(dir: &Path, msg: &str, name: &str, email: &str, epoch: i64) {
        let ts = format!("{epoch} +0000");
        git_cmd(dir, &["add", "-A"], &[]);
        git_cmd(
            dir,
            &["commit", "-q", "-m", msg],
            &[
                ("GIT_AUTHOR_NAME", name),
                ("GIT_AUTHOR_EMAIL", email),
                ("GIT_AUTHOR_DATE", &ts),
                ("GIT_COMMITTER_NAME", name),
                ("GIT_COMMITTER_EMAIL", email),
                ("GIT_COMMITTER_DATE", &ts),
            ],
        );
    }

    /// Parses `git blame --porcelain -w <head> -- <path>` into `OwnershipLine`s
    /// for line-by-line differential comparison against `gix_blame`.
    fn git_cli_blame_lines(dir: &Path, head: &str, file_path: &str) -> Vec<OwnershipLine> {
        let stdout = git_cmd(
            dir,
            &["blame", "--porcelain", "-w", head, "--", file_path],
            &[],
        );
        let mut commit_meta: HashMap<String, (String, String, i64)> = HashMap::new();
        let mut cur_oid = String::new();
        let mut cur_author = String::new();
        let mut cur_email = String::new();
        let mut cur_time: i64 = 0;
        let mut lines = Vec::new();

        for line in stdout.lines() {
            if line.starts_with('\t') {
                let (a, e, t) = commit_meta
                    .get(&cur_oid)
                    .cloned()
                    .unwrap_or_else(|| (cur_author.clone(), cur_email.clone(), cur_time));
                lines.push(OwnershipLine {
                    author_name: a,
                    author_email: e,
                    timestamp: t,
                });
            } else if let Some(rest) = line.strip_prefix("author ") {
                cur_author = rest.to_string();
            } else if let Some(rest) = line.strip_prefix("author-mail ") {
                cur_email = rest
                    .trim()
                    .trim_start_matches('<')
                    .trim_end_matches('>')
                    .to_string();
            } else if let Some(rest) = line.strip_prefix("author-time ") {
                cur_time = rest.trim().parse().unwrap_or(0);
                commit_meta.insert(
                    cur_oid.clone(),
                    (cur_author.clone(), cur_email.clone(), cur_time),
                );
            } else {
                let first = line.split_whitespace().next().unwrap_or("");
                if (first.len() == 40 || first.len() == 64)
                    && first.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    cur_oid = first.to_string();
                }
            }
        }
        lines
    }

    fn normalize_report_for_parity(mut report: KnowledgeReport) -> KnowledgeReport {
        report.duration_ms = 0;
        report.primary_authors.sort_by(|a, b| {
            b.lines_owned
                .cmp(&a.lines_owned)
                .then_with(|| a.author_email.cmp(&b.author_email))
                .then_with(|| a.author_name.cmp(&b.author_name))
        });
        report.orphaned_files.sort_by(|a, b| {
            b.lines_count
                .cmp(&a.lines_count)
                .then_with(|| a.path.cmp(&b.path))
        });
        report
    }

    fn git_blame_subprocess_count(root: &Path) -> usize {
        process::spawn_log::spawns_in(root)
            .iter()
            .filter(|argv| argv.iter().any(|a| a == "blame"))
            .count()
    }

    #[test]
    fn differential_parity_merges_renames_whitespace_mailmap_and_empty_files() {
        let dir = init_trusted_repo();
        let root = dir.path().canonicalize().unwrap();

        // 1. Seed initial files (including an empty file and no-trailing-newline file).
        std::fs::write(root.join("empty.txt"), "").unwrap();
        std::fs::write(root.join("no_eol.rs"), "fn alpha() {}\nfn beta() {}").unwrap();
        std::fs::write(
            root.join("ws.rs"),
            "fn a() {\n    let x = 1;\n    let y = 2;\n}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("orig_name.rs"),
            "line 1\nline 2\nline 3\nline 4\nline 5\n",
        )
        .unwrap();
        std::fs::write(
            root.join("merge_target.rs"),
            "header\nsection_a_1\nsection_a_2\nmiddle\nsection_b_1\nsection_b_2\nfooter\n",
        )
        .unwrap();
        commit_as(
            &root,
            "seed",
            "Alice Old",
            "alice-old@example.com",
            1_700_000_000,
        );

        // 2. Whitespace-only edit on ws.rs by Bob (must still attribute to Alice under -w).
        std::fs::write(
            root.join("ws.rs"),
            "fn a() {  \r\n\t\tlet x = 1;\r\n    let  y  =  2;   \n}\n",
        )
        .unwrap();
        commit_as(&root, "ws only", "Bob", "bob@example.com", 1_700_010_000);

        // 3. Rename orig_name.rs -> mid_name.rs -> final_name.rs with an edit by Carol.
        git_cmd(&root, &["mv", "orig_name.rs", "mid_name.rs"], &[]);
        commit_as(&root, "rename 1", "Bob", "bob@example.com", 1_700_020_000);
        git_cmd(&root, &["mv", "mid_name.rs", "final_name.rs"], &[]);
        std::fs::write(
            root.join("final_name.rs"),
            "line 1\nline 2\nline 3 edited by carol\nline 4\nline 5\n",
        )
        .unwrap();
        commit_as(
            &root,
            "rename 2 + edit",
            "Carol",
            "carol@example.com",
            1_700_030_000,
        );

        // 4. Branch and merge (clean changes on different sections + new file on side branch).
        git_cmd(&root, &["checkout", "-q", "-b", "feature"], &[]);
        std::fs::write(
            root.join("merge_target.rs"),
            "header\nsection_a_1\nsection_a_2\nmiddle\nsection_b_1_feat\nsection_b_2\nfooter\n",
        )
        .unwrap();
        std::fs::write(root.join("side_only.rs"), "fn side() {}\n").unwrap();
        commit_as(
            &root,
            "feature change",
            "Dave",
            "dave@example.com",
            1_700_040_000,
        );

        git_cmd(&root, &["checkout", "-q", "main"], &[]);
        std::fs::write(
            root.join("merge_target.rs"),
            "header\nsection_a_1_main\nsection_a_2\nmiddle\nsection_b_1\nsection_b_2\nfooter\n",
        )
        .unwrap();
        commit_as(
            &root,
            "main change",
            "Bob",
            "bob@example.com",
            1_700_050_000,
        );

        let merge_ts = "1700060000 +0000";
        git_cmd(
            &root,
            &["merge", "-q", "--no-ff", "feature", "-m", "merge feature"],
            &[
                ("GIT_AUTHOR_NAME", "Merger"),
                ("GIT_AUTHOR_EMAIL", "merger@example.com"),
                ("GIT_AUTHOR_DATE", merge_ts),
                ("GIT_COMMITTER_NAME", "Merger"),
                ("GIT_COMMITTER_EMAIL", "merger@example.com"),
                ("GIT_COMMITTER_DATE", merge_ts),
            ],
        );

        // 5. Add .mailmap mapping Alice Old -> Alice Canonical.
        std::fs::write(
            root.join(".mailmap"),
            "Alice Canonical <alice@example.com> <alice-old@example.com>\n",
        )
        .unwrap();
        commit_as(
            &root,
            "add mailmap",
            "Alice Old",
            "alice-old@example.com",
            1_700_070_000,
        );

        let head = git_cmd(&root, &["rev-parse", "HEAD"], &[])
            .trim()
            .to_string();
        let files: Vec<String> = vec![
            ".mailmap",
            "empty.txt",
            "final_name.rs",
            "merge_target.rs",
            "no_eol.rs",
            "side_only.rs",
            "ws.rs",
        ]
        .into_iter()
        .map(String::from)
        .collect();

        let deadline = Instant::now() + Duration::from_secs(30);
        let outcome = blame_files(&root, &head, &files, budget::MAX_BLAME_BYTES, deadline)
            .expect("gix blame should succeed");
        let GixBlameOutcome::Completed(batch) = outcome else {
            panic!("expected Completed, got {outcome:?}");
        };
        assert!(!batch.deadline_hit);
        assert_eq!(batch.files.len(), files.len());

        // Verify exact line-by-line parity with `git blame --porcelain -w`.
        for blamed in &batch.files {
            assert!(!blamed.failed, "file {} failed", blamed.path);
            assert!(!blamed.cut_short, "file {} cut short", blamed.path);
            let expected = git_cli_blame_lines(&root, &head, &blamed.path);
            assert_eq!(
                blamed.lines, expected,
                "line attribution mismatch on {}",
                blamed.path
            );
        }

        // Verify full KnowledgeReport parity between in-process gix and git_cli fallback.
        let path_str = root.to_str().unwrap();
        let before_spawns = git_blame_subprocess_count(&root);
        let gix_report = GitReader::knowledge_report(path_str, None).expect("gix report");
        assert_eq!(
            git_blame_subprocess_count(&root),
            before_spawns,
            "supported repo must spawn zero git blame subprocesses"
        );

        // Force fallback via an empty ignore-revs file (no commits ignored, identical git semantics).
        let empty_ignore = root.join(".empty-ignore-revs");
        std::fs::write(&empty_ignore, "").unwrap();
        git_cmd(
            &root,
            &[
                "config",
                "blame.ignoreRevsFile",
                empty_ignore.to_str().unwrap(),
            ],
            &[],
        );
        let cli_report = GitReader::knowledge_report(path_str, None).expect("cli report");
        assert!(
            git_blame_subprocess_count(&root) > before_spawns,
            "fallback path must invoke git blame"
        );

        assert_eq!(
            serde_json::to_value(normalize_report_for_parity(gix_report)).unwrap(),
            serde_json::to_value(normalize_report_for_parity(cli_report)).unwrap(),
            "KnowledgeReport fields must match identically between gix and git_cli"
        );
    }

    #[test]
    fn replace_refs_trigger_fallback_and_complete_via_git_cli() {
        let dir = init_trusted_repo();
        let root = dir.path().canonicalize().unwrap();

        std::fs::write(root.join("code.rs"), "fn main() {}\n").unwrap();
        commit_as(&root, "orig", "Original", "orig@example.com", 1_700_000_000);
        let orig_oid = git_cmd(&root, &["rev-parse", "HEAD"], &[])
            .trim()
            .to_string();

        // Create an orphan replacement commit with a different author.
        git_cmd(&root, &["checkout", "-q", "--orphan", "replacement"], &[]);
        std::fs::write(root.join("code.rs"), "fn main() {}\n").unwrap();
        commit_as(
            &root,
            "replaced",
            "Replaced Author",
            "replaced@example.com",
            1_700_005_000,
        );
        let repl_oid = git_cmd(&root, &["rev-parse", "HEAD"], &[])
            .trim()
            .to_string();

        git_cmd(&root, &["checkout", "-q", "main"], &[]);
        git_cmd(&root, &["replace", &orig_oid, &repl_oid], &[]);

        let files = vec!["code.rs".to_string()];
        let outcome = blame_files(
            &root,
            &orig_oid,
            &files,
            budget::MAX_BLAME_BYTES,
            Instant::now() + Duration::from_secs(10),
        )
        .expect("blame_files");
        match outcome {
            GixBlameOutcome::Fallback(reason) => assert_eq!(reason, "replace_refs"),
            other => panic!("expected Fallback(replace_refs), got {other:?}"),
        }

        let before = git_blame_subprocess_count(&root);
        let report = GitReader::knowledge_report(root.to_str().unwrap(), None).expect("report");
        assert!(git_blame_subprocess_count(&root) > before);
        assert_eq!(report.scanned_files, 1);
        assert_eq!(
            report.primary_authors[0].author_email,
            "replaced@example.com"
        );
    }

    #[test]
    fn shallow_clone_triggers_fallback_and_completes_via_git_cli() {
        let src = init_trusted_repo();
        std::fs::write(src.path().join("a.rs"), "fn a() {}\n").unwrap();
        commit_as(
            src.path(),
            "c1",
            "Alice",
            "alice@example.com",
            1_700_000_000,
        );
        std::fs::write(src.path().join("b.rs"), "fn b() {}\n").unwrap();
        commit_as(src.path(), "c2", "Bob", "bob@example.com", 1_700_010_000);

        let parent = tempfile::TempDir::new().unwrap();
        let url = format!("file://{}", src.path().canonicalize().unwrap().display());
        git_cmd(
            parent.path(),
            &["clone", "-q", "--depth", "1", &url, "shallow"],
            &[],
        );
        let shallow: PathBuf = parent.path().join("shallow").canonicalize().unwrap();
        crate::test_support::trust_repo(&shallow);

        let head = git_cmd(&shallow, &["rev-parse", "HEAD"], &[])
            .trim()
            .to_string();
        let files = vec!["a.rs".to_string(), "b.rs".to_string()];
        let outcome = blame_files(
            &shallow,
            &head,
            &files,
            budget::MAX_BLAME_BYTES,
            Instant::now() + Duration::from_secs(10),
        )
        .expect("blame_files");
        match outcome {
            GixBlameOutcome::Fallback(reason) => assert_eq!(reason, "shallow"),
            other => panic!("expected Fallback(shallow), got {other:?}"),
        }

        let before = git_blame_subprocess_count(&shallow);
        let report = GitReader::knowledge_report(shallow.to_str().unwrap(), None).expect("report");
        assert!(git_blame_subprocess_count(&shallow) > before);
        assert_eq!(report.scanned_files, 2);
        assert_eq!(report.scanned_lines, 2);
    }

    #[test]
    fn grafts_trigger_fallback_and_complete_via_git_cli() {
        let dir = init_trusted_repo();
        let root = dir.path().canonicalize().unwrap();

        std::fs::write(root.join("code.rs"), "line 1\n").unwrap();
        commit_as(&root, "c1", "Alice", "alice@example.com", 1_700_000_000);
        std::fs::write(root.join("code.rs"), "line 1\nline 2\n").unwrap();
        commit_as(&root, "c2", "Bob", "bob@example.com", 1_700_010_000);
        let head = git_cmd(&root, &["rev-parse", "HEAD"], &[])
            .trim()
            .to_string();

        // Graft HEAD to have no parents, so git blames both lines on Bob.
        let grafts_path = root.join(".git").join("info").join("grafts");
        std::fs::create_dir_all(grafts_path.parent().unwrap()).unwrap();
        std::fs::write(&grafts_path, format!("{head}\n")).unwrap();

        let files = vec!["code.rs".to_string()];
        let outcome = blame_files(
            &root,
            &head,
            &files,
            budget::MAX_BLAME_BYTES,
            Instant::now() + Duration::from_secs(10),
        )
        .expect("blame_files");
        match outcome {
            GixBlameOutcome::Fallback(reason) => assert_eq!(reason, "grafts"),
            other => panic!("expected Fallback(grafts), got {other:?}"),
        }

        let before = git_blame_subprocess_count(&root);
        let report = GitReader::knowledge_report(root.to_str().unwrap(), None).expect("report");
        assert!(git_blame_subprocess_count(&root) > before);
        assert_eq!(report.scanned_lines, 2);
        assert_eq!(report.primary_authors.len(), 1);
        assert_eq!(report.primary_authors[0].author_email, "bob@example.com");
    }

    #[test]
    fn ref_cache_hits_on_repeated_calls_with_zero_git_blame_spawns() {
        let _kept = ref_cache::retention();
        ref_cache::eager(|| {
            let dir = init_trusted_repo();
            let root = dir.path().canonicalize().unwrap();

            for i in 0..8 {
                std::fs::write(root.join(format!("f{i}.rs")), format!("fn f{i}() {{}}\n")).unwrap();
            }
            commit_as(&root, "seed", "Alice", "alice@example.com", 1_700_000_000);

            let path_str = root.to_str().unwrap();
            let before_git = git_blame_subprocess_count(&root);
            let before_gix = blame_reads::count_in(&root);

            let cold = GitReader::knowledge_report(path_str, None).expect("cold");
            assert_eq!(cold.scanned_files, 8);
            assert_eq!(
                git_blame_subprocess_count(&root) - before_git,
                0,
                "cold call must spawn zero git blame subprocesses"
            );
            let after_cold_gix = blame_reads::count_in(&root);
            assert_eq!(
                after_cold_gix - before_gix,
                8,
                "cold call must blame all 8 files in-process"
            );

            let warm = GitReader::knowledge_report(path_str, None).expect("warm");
            assert_eq!(
                git_blame_subprocess_count(&root) - before_git,
                0,
                "warm call must spawn zero git blame subprocesses"
            );
            assert_eq!(
                blame_reads::count_in(&root),
                after_cold_gix,
                "warm call must be served from ref_cache without re-blaming"
            );
            assert_eq!(warm.scanned_files, cold.scanned_files);
            assert_eq!(warm.scanned_lines, cold.scanned_lines);
        });
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "manual benchmark on the GitPulse repository (128 and 512 files)"]
    fn benchmark_gitpulse_head_128_and_512() {
        let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .canonicalize()
            .unwrap();
        crate::test_support::trust_repo(&repo_root);
        let head = git_cmd(&repo_root, &["rev-parse", "HEAD"], &[])
            .trim()
            .to_string();

        // Collect candidate source files at HEAD (matching measure_ownership filter).
        let ls_out = git_cmd(&repo_root, &["ls-tree", "-r", "-z", &head], &[]);
        let mut candidates: Vec<String> = ls_out
            .split('\0')
            .filter_map(|entry| {
                let (meta, path) = entry.split_once('\t')?;
                if meta.starts_with("160000 ") {
                    return None;
                }
                let ext = path.rsplit('.').next().unwrap_or("");
                if matches!(
                    ext,
                    "png"
                        | "jpg"
                        | "jpeg"
                        | "gif"
                        | "svg"
                        | "ico"
                        | "lock"
                        | "map"
                        | "woff"
                        | "woff2"
                        | "ttf"
                        | "eot"
                        | "mp4"
                        | "zip"
                        | "tar"
                        | "gz"
                ) {
                    None
                } else {
                    Some(path.to_string())
                }
            })
            .collect();
        candidates.sort();

        let rusage_secs = || -> f64 {
            let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
            // SAFETY: `usage` is a valid zero-initialized `libc::rusage` pointer.
            let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) };
            if rc != 0 {
                return 0.0;
            }
            // SAFETY: `getrusage` returned 0, so `usage` is initialized.
            let u = unsafe { usage.assume_init() };
            let user = u.ru_utime.tv_sec as f64 + u.ru_utime.tv_usec as f64 / 1_000_000.0;
            let sys = u.ru_stime.tv_sec as f64 + u.ru_stime.tv_usec as f64 / 1_000_000.0;
            user + sys
        };

        for cap in [128usize, 512usize] {
            let sample: Vec<String> = candidates.iter().take(cap).cloned().collect();
            let before_git = git_blame_subprocess_count(&repo_root);
            let cpu_before = rusage_secs();
            let started = Instant::now();
            let outcome = blame_files(
                &repo_root,
                &head,
                &sample,
                budget::MAX_BLAME_BYTES,
                started + Duration::from_secs(60),
            )
            .expect("gix blame benchmark");
            let wall = started.elapsed().as_secs_f64();
            let cpu_used = (rusage_secs() - cpu_before).max(0.0);
            let cpu_util_pct = if wall > 0.0 {
                (cpu_used / wall) * 100.0
            } else {
                0.0
            };
            let git_spawns = git_blame_subprocess_count(&repo_root) - before_git;
            let GixBlameOutcome::Completed(batch) = outcome else {
                panic!("expected Completed, got {outcome:?}");
            };
            let total_lines: usize = batch.files.iter().map(|f| f.lines.len()).sum();
            let failed = batch.files.iter().filter(|f| f.failed).count();
            eprintln!(
                "BENCH gix_blame cap={cap} wall={wall:.3}s cpu={cpu_used:.3}s ({cpu_util_pct:.1}% of 1 core) files={}/{} lines={total_lines} failed={failed} deadline_hit={} git_blame_spawns={git_spawns}",
                batch.files.len(),
                sample.len(),
                batch.deadline_hit,
            );
            assert_eq!(git_spawns, 0, "expected 0 git blame subprocess spawns");
            assert_eq!(batch.files.len(), sample.len());
            assert_eq!(failed, 0);
        }

        // Baseline: sequential `git blame --porcelain -w` on the same 128 files under a 10s deadline.
        let sample_128: Vec<String> = candidates.iter().take(128).cloned().collect();
        let baseline_started = Instant::now();
        let baseline_deadline = baseline_started + Duration::from_secs(10);
        let mut baseline_completed = 0usize;
        for f in &sample_128 {
            if Instant::now() > baseline_deadline {
                break;
            }
            let _ = git_cmd(
                &repo_root,
                &["blame", "--porcelain", "-w", &head, "--", f],
                &[],
            );
            baseline_completed += 1;
        }
        eprintln!(
            "BENCH baseline_git_cli cap=128 wall={:.3}s files={}/128 git_blame_spawns={baseline_completed}",
            baseline_started.elapsed().as_secs_f64(),
            baseline_completed
        );
    }
}
