//! Process-wide pool of warm [`gix::ThreadSafeRepository`] handles plus
//! in-process `gix` readers for `symbolic-ref`, `remote`, and `for-each-ref`.
//!
//! Every pooled open enforces [`crate::repository_trust::require_git_safe`] and
//! [`crate::engine::process::check_in_process_admission`] before returning a
//! handle, keys entries by canonical worktree checkout path, invalidates on
//! config-file changes, scales dynamically between [`MIN_POOLED_REPOS`] and
//! [`MAX_POOLED_REPOS_CEILING`] based on active watched worktrees, and supports
//! immediate eviction on trust revocation or hibernation.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Instant;

use gix::bstr::ByteSlice;

use crate::engine::ref_cache::{user_config_paths, FileIdentity};
use crate::ipc_error::CommandError;

/// Floor for pooled [`gix::ThreadSafeRepository`] handles.
pub(crate) const MIN_POOLED_REPOS: usize = 128;

/// Hard upper bound for pooled [`gix::ThreadSafeRepository`] handles so memory
/// and open file descriptors stay bounded.
pub(crate) const MAX_POOLED_REPOS_CEILING: usize = 256;

/// Safety cap on commits visited during a single in-process `ahead-behind` walk
/// before falling back to `git_cli`.
const MAX_AHEAD_BEHIND_WALK: usize = 50_000;

static ACTIVE_WORKTREES: AtomicUsize = AtomicUsize::new(0);

/// Updates the active watched worktree count used to dynamically size the pool
/// and `diff_stamp` cache.
pub(crate) fn set_active_worktrees(count: usize) {
    ACTIVE_WORKTREES.store(count, Ordering::Relaxed);
}

/// Returns the last reported active watched worktree count.
pub(crate) fn active_worktrees() -> usize {
    ACTIVE_WORKTREES.load(Ordering::Relaxed)
}

/// Effective pool capacity, scaled dynamically from active watched worktrees
/// between [`MIN_POOLED_REPOS`] and [`MAX_POOLED_REPOS_CEILING`].
pub(crate) fn effective_capacity() -> usize {
    active_worktrees()
        .saturating_mul(2)
        .clamp(MIN_POOLED_REPOS, MAX_POOLED_REPOS_CEILING)
}

/// Observability snapshot of pool activity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PoolStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub len: usize,
    pub capacity: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ConfigStamp {
    entries: Vec<(PathBuf, Option<FileIdentity>)>,
}

impl ConfigStamp {
    fn read(private: &Path, common: &Path) -> Self {
        let mut entries = Vec::with_capacity(12);
        for file in [
            private.join("config.worktree"),
            common.join("config"),
            common.join("objects").join("info").join("alternates"),
        ] {
            let id = FileIdentity::at(&file);
            entries.push((file, id));
        }
        for file in user_config_paths() {
            let id = FileIdentity::at(&file);
            entries.push((file, id));
        }
        Self { entries }
    }
}

struct PooledEntry {
    repo: gix::ThreadSafeRepository,
    common_dir: PathBuf,
    config_stamp: ConfigStamp,
    last_used_seq: u64,
    last_used_at: Instant,
}

#[derive(Default)]
struct PoolState {
    entries: HashMap<PathBuf, PooledEntry>,
    seq: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
}

fn pool() -> &'static Mutex<PoolState> {
    static POOL: OnceLock<Mutex<PoolState>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(PoolState::default()))
}

fn canonical_key(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Returns current pool statistics.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn stats() -> PoolStats {
    let state = pool().lock().unwrap_or_else(PoisonError::into_inner);
    PoolStats {
        hits: state.hits,
        misses: state.misses,
        evictions: state.evictions,
        len: state.entries.len(),
        capacity: effective_capacity(),
    }
}

/// Returns whether `path` is currently cached in the pool.
#[cfg(test)]
pub(crate) fn contains(path: &Path) -> bool {
    let key = canonical_key(path);
    pool()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entries
        .contains_key(&key)
}

/// Opens a thread-local [`gix::Repository`] backed by the process-wide pool.
///
/// Always enforces repository trust (`require_git_safe`) and in-process
/// admission (`check_in_process_admission`) before returning a handle.
/// Returns `Ok(None)` when the repository uses features that must fall back to
/// `git_cli` (such as reftables or unsupported extensions).
pub(crate) fn open(dir: &Path) -> Result<Option<gix::Repository>, CommandError> {
    crate::repository_trust::require_git_safe(dir)?;
    crate::engine::process::check_in_process_admission("gix_pool")?;

    // Respect thread-local forced spawn failures in tests so tests exercising
    // `with_forced_spawn_failure_of(...)` continue to observe git_cli refusals.
    #[cfg(test)]
    if crate::engine::process::forced_failure_active() {
        return Ok(None);
    }

    let key = canonical_key(dir);
    let Ok((private, common)) = crate::repository_trust::git_directories(&key) else {
        return Ok(None);
    };
    if common.join("reftable").exists() {
        return Ok(None);
    }
    let common_key = canonical_key(&common);
    let stamp = ConfigStamp::read(&private, &common);

    {
        let mut state = pool().lock().unwrap_or_else(PoisonError::into_inner);
        state.seq = state.seq.wrapping_add(1);
        let seq = state.seq;
        if let Some(entry) = state.entries.get_mut(&key) {
            if entry.config_stamp == stamp && entry.common_dir == common_key {
                entry.last_used_seq = seq;
                entry.last_used_at = Instant::now();
                let handle = entry.repo.to_thread_local();
                state.hits = state.hits.saturating_add(1);
                return Ok(Some(handle));
            }
        }
    }

    // Open outside the lock so concurrent readers on other worktrees are not blocked.
    let Ok(ts_repo) = gix::ThreadSafeRepository::open(&key) else {
        return Ok(None);
    };
    let handle = ts_repo.to_thread_local();

    let cap = effective_capacity();
    let mut state = pool().lock().unwrap_or_else(PoisonError::into_inner);
    state.misses = state.misses.saturating_add(1);
    while state.entries.len() >= cap && !state.entries.contains_key(&key) {
        let lru = state
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.last_used_seq)
            .map(|(k, _)| k.clone());
        if let Some(lru) = lru {
            state.entries.remove(&lru);
            state.evictions = state.evictions.saturating_add(1);
        } else {
            break;
        }
    }
    state.seq = state.seq.wrapping_add(1);
    let seq = state.seq;
    state.entries.insert(
        key,
        PooledEntry {
            repo: ts_repo,
            common_dir: common_key,
            config_stamp: stamp,
            last_used_seq: seq,
            last_used_at: Instant::now(),
        },
    );
    Ok(Some(handle))
}

/// Evicts the checkout at `path` and every sibling linked worktree sharing the
/// same Git common directory.
pub(crate) fn evict_repository(path: &Path) -> usize {
    let key = canonical_key(path);
    let common_key = crate::repository_trust::git_directories(&key)
        .ok()
        .map(|(_, common)| canonical_key(&common));
    let mut state = pool().lock().unwrap_or_else(PoisonError::into_inner);
    let before = state.entries.len();
    state.entries.retain(|entry_key, entry| {
        if entry_key == &key || entry.common_dir == key {
            return false;
        }
        if let Some(common) = &common_key {
            if &entry.common_dir == common {
                return false;
            }
        }
        true
    });
    before.saturating_sub(state.entries.len())
}

/// Evicts all pooled repository handles and shrinks backing storage.
pub(crate) fn evict_all() -> usize {
    let mut state = pool().lock().unwrap_or_else(PoisonError::into_inner);
    let evicted = state.entries.len();
    if evicted > 0 {
        state.entries.clear();
        state.entries.shrink_to_fit();
    }
    evicted
}

/// Releases pooled handles during hibernation / idle memory trim.
pub(crate) fn trim_idle() -> usize {
    evict_all()
}

/// In-process equivalent of `git symbolic-ref --quiet <refname>`.
///
/// Returns:
/// - `Ok(Some(Some(target)))` when `refname` is a symbolic ref pointing to `target`.
/// - `Ok(Some(None))` when `refname` is detached / direct object / absent.
/// - `Ok(None)` when the caller must fall back to `git_cli`.
/// - `Err(e)` when trust or admission rejected the read.
pub(crate) fn symbolic_ref_target(
    repo_path: &Path,
    refname: &str,
) -> Result<Option<Option<String>>, CommandError> {
    let Some(repo) = open(repo_path)? else {
        return Ok(None);
    };
    if refname == "HEAD" {
        let Ok(head) = repo.head() else {
            return Ok(None);
        };
        let target = head
            .referent_name()
            .map(|name| String::from_utf8_lossy(name.as_bstr().as_bytes()).into_owned());
        return Ok(Some(target));
    }

    let Ok(found) = repo.try_find_reference(refname) else {
        return Ok(None);
    };
    let Some(reference) = found else {
        return Ok(Some(None));
    };
    match reference.target() {
        gix::refs::TargetRef::Symbolic(target) => Ok(Some(Some(
            String::from_utf8_lossy(target.as_bstr().as_bytes()).into_owned(),
        ))),
        gix::refs::TargetRef::Object(_) => Ok(Some(None)),
    }
}

/// In-process equivalent of `git rev-parse HEAD` (when HEAD is born).
///
/// Returns `Ok(Some(oid_hex))` on a born HEAD, or `Ok(None)` when HEAD is
/// unborn/unresolvable or `gix_pool::open` declined (so `git_cli` produces the
/// exact error message).
pub(crate) fn head_oid(repo_path: &Path) -> Result<Option<String>, CommandError> {
    let Some(repo) = open(repo_path)? else {
        return Ok(None);
    };
    let Ok(id) = repo.head_id() else {
        return Ok(None);
    };
    Ok(Some(id.detach().to_string()))
}

fn resolve_rev_oid(repo: &gix::Repository, rev: &str) -> Option<gix::ObjectId> {
    if let Ok(oid) = gix::ObjectId::from_hex(rev.as_bytes()) {
        return Some(oid);
    }
    if rev == "HEAD" {
        return repo.head_id().ok().map(|id| id.detach());
    }
    let mut reference = repo.try_find_reference(rev).ok()??;
    resolve_ref_object_id(&mut reference)
}

/// In-process equivalent of `git merge-base --is-ancestor <ancestor> <descendant>`
/// when both arguments resolve to commit object IDs and the repository has no
/// shallow/graft/replace alterations.
///
/// Returns `Ok(None)` when either argument cannot be resolved, history is altered,
/// or the walk exceeds [`MAX_AHEAD_BEHIND_WALK`], so the caller falls back to `git_cli`.
pub(crate) fn is_ancestor(
    repo_path: &Path,
    ancestor_rev: &str,
    descendant_rev: &str,
) -> Result<Option<bool>, CommandError> {
    let Some(repo) = open(repo_path)? else {
        return Ok(None);
    };
    if has_history_alterations(&repo) {
        return Ok(None);
    }
    let Some(ancestor) = resolve_rev_oid(&repo, ancestor_rev) else {
        return Ok(None);
    };
    let Some(descendant) = resolve_rev_oid(&repo, descendant_rev) else {
        return Ok(None);
    };
    let mut cache = CommitGraphCache::default();
    // Verify both are commit objects (non-commits fall back to git_cli).
    if cache.parents_of(&repo, ancestor).is_none() || cache.parents_of(&repo, descendant).is_none()
    {
        return Ok(None);
    }
    if ancestor == descendant {
        return Ok(Some(true));
    }
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    visited.insert(descendant);
    queue.push_back(descendant);
    while let Some(current) = queue.pop_front() {
        let Some(parents) = cache.parents_of(&repo, current).map(|p| p.to_vec()) else {
            return Ok(None);
        };
        for parent in parents {
            if parent == ancestor {
                return Ok(Some(true));
            }
            if visited.insert(parent) {
                if visited.len() > MAX_AHEAD_BEHIND_WALK {
                    return Ok(None);
                }
                queue.push_back(parent);
            }
        }
    }
    Ok(Some(false))
}

/// In-process equivalent of `git rev-list --left-right --count <base>...<tip>`,
/// returning `(ahead, behind)` where `ahead` is commits reachable from `tip`
/// only and `behind` is commits reachable from `base` only.
pub(crate) fn ahead_behind_revs(
    repo_path: &Path,
    tip_rev: &str,
    base_rev: &str,
) -> Result<Option<(usize, usize)>, CommandError> {
    let Some(repo) = open(repo_path)? else {
        return Ok(None);
    };
    if has_history_alterations(&repo) {
        return Ok(None);
    }
    let Some(tip) = resolve_rev_oid(&repo, tip_rev) else {
        return Ok(None);
    };
    let Some(base) = resolve_rev_oid(&repo, base_rev) else {
        return Ok(None);
    };
    let mut cache = CommitGraphCache::default();
    Ok(ahead_behind(&repo, tip, base, &mut cache))
}

/// In-process equivalent of `git config --list -z` parsed into a last-value-wins
/// map keyed by lowercased `section[.subsection].key` (preserving subsection case).
pub(crate) fn config_snapshot(
    repo_path: &Path,
) -> Result<Option<HashMap<String, String>>, CommandError> {
    let Some(repo) = open(repo_path)? else {
        return Ok(None);
    };
    let snapshot = repo.config_snapshot();
    let file = snapshot.plumbing();
    let mut map = HashMap::new();
    for section in file.sections() {
        let header = section.header();
        let section_name = header.name().to_str_lossy().to_ascii_lowercase();
        let subsection = header
            .subsection_name()
            .map(|s| s.to_str_lossy().into_owned());
        let body = section.body();
        for key in body.value_names() {
            if let Some(opt_val) = body.value_implicit(&key) {
                let key_lower = key.to_ascii_lowercase();
                let full_key = match &subsection {
                    Some(sub) => format!("{section_name}.{sub}.{key_lower}"),
                    None => format!("{section_name}.{key_lower}"),
                };
                let val_str = opt_val
                    .map(|v| v.to_str_lossy().into_owned())
                    .unwrap_or_default();
                map.insert(full_key, val_str);
            }
        }
    }
    Ok(Some(map))
}

/// In-process equivalent of `git remote` (configured remote names).
///
/// Returns `Ok(None)` when legacy `.git/remotes` or `.git/branches` entries
/// exist or `gix_pool::open` declines, preserving exact `git_cli` fallback.
pub(crate) fn remote_names(repo_path: &Path) -> Result<Option<Vec<String>>, CommandError> {
    if has_legacy_remotes_dir(repo_path) {
        return Ok(None);
    }
    let Some(repo) = open(repo_path)? else {
        return Ok(None);
    };
    let names: Vec<String> = repo
        .remote_names()
        .into_iter()
        .map(|name| String::from_utf8_lossy(name.as_ref()).into_owned())
        .filter(|name| !name.is_empty())
        .collect();
    Ok(Some(names))
}

fn has_legacy_remotes_dir(repo: &Path) -> bool {
    let Ok((_private, common)) = crate::repository_trust::git_directories(repo) else {
        return true;
    };
    ["remotes", "branches"].iter().any(|dir| {
        std::fs::read_dir(common.join(dir)).is_ok_and(|mut entries| entries.next().is_some())
    })
}

fn has_history_alterations(repo: &gix::Repository) -> bool {
    let common = repo.common_dir();
    if common.join("shallow").exists() || common.join("info").join("grafts").exists() {
        return true;
    }
    std::fs::read_dir(common.join("refs").join("replace"))
        .is_ok_and(|mut entries| entries.next().is_some())
}

/// In-process equivalent of:
/// `git for-each-ref --format=%(refname)%00%(objectname) <patterns...>`
///
/// Returns `Ok(Some(output))` on success, or `Ok(None)` to fall back to `git_cli`.
pub(crate) fn for_each_ref_name_oid(
    repo_path: &Path,
    patterns: &[&str],
) -> Result<Option<String>, CommandError> {
    let Some(repo) = open(repo_path)? else {
        return Ok(None);
    };
    let Some(refs) = collect_matching_refs(&repo, patterns) else {
        return Ok(None);
    };
    let mut out = String::new();
    for (refname, oid) in refs {
        out.push_str(&refname);
        out.push('\0');
        out.push_str(&oid.to_string());
        out.push('\n');
    }
    Ok(Some(out))
}

/// In-process `for-each-ref` implementation supporting the exact atom sets used
/// by `GitReader::list_branches`, `TIP_QUERY`, `worktree::batch_divergence`,
/// and `worktree::batch_head_divergence`.
///
/// Returns `Ok(Some(output))` when all atoms are supported and computed cleanly,
/// or `Ok(None)` when the caller must fall back to `git_cli`.
pub(crate) fn for_each_ref_formatted(
    repo_path: &Path,
    fields: &str,
    patterns: &[&str],
    base_oid: Option<&str>,
) -> Result<Option<String>, CommandError> {
    let atoms: Vec<&str> = fields.split("%00").collect();
    if !atoms.iter().all(|atom| is_supported_atom(atom)) {
        return Ok(None);
    }
    let Some(repo) = open(repo_path)? else {
        return Ok(None);
    };

    let needs_ahead_behind = base_oid.is_some() || atoms.contains(&"%(upstream:track)");
    if needs_ahead_behind && has_history_alterations(&repo) {
        return Ok(None);
    }

    let parsed_base: Option<gix::ObjectId> = match base_oid {
        Some(hex) => match gix::ObjectId::from_hex(hex.as_bytes()) {
            Ok(oid) => Some(oid),
            Err(_) => return Ok(None),
        },
        None => None,
    };

    let Some(refs) = collect_matching_refs(&repo, patterns) else {
        return Ok(None);
    };

    let head_symref: Option<String> = if atoms.contains(&"%(HEAD)") {
        let Ok(head) = repo.head() else {
            return Ok(None);
        };
        head.referent_name()
            .map(|name| String::from_utf8_lossy(name.as_bstr().as_bytes()).into_owned())
    } else {
        None
    };

    let needs_upstream =
        atoms.contains(&"%(upstream:track)") || atoms.contains(&"%(upstream:short)");
    let needs_commit_meta = atoms.contains(&"%(committerdate:unix)")
        || atoms.contains(&"%(authorname)")
        || atoms.contains(&"%(contents:subject)");

    let mut graph_cache = CommitGraphCache::default();
    let config = repo.config_snapshot();
    let mut out = String::new();

    for (refname, oid) in &refs {
        let commit_meta = if needs_commit_meta {
            let Some(meta) = read_commit_meta(&repo, *oid) else {
                return Ok(None);
            };
            Some(meta)
        } else {
            None
        };

        let upstream_info = if needs_upstream {
            match resolve_upstream(&repo, &config, refname, *oid, &mut graph_cache) {
                Some(info) => Some(info),
                None => return Ok(None),
            }
        } else {
            None
        };

        for (idx, atom) in atoms.iter().enumerate() {
            if idx > 0 {
                out.push('\0');
            }
            match *atom {
                "%(HEAD)" => {
                    if head_symref.as_deref() == Some(refname.as_str()) {
                        out.push('*');
                    } else {
                        out.push(' ');
                    }
                }
                "%(refname)" => out.push_str(refname),
                "%(objectname)" => out.push_str(&oid.to_string()),
                "%(upstream:track)" => {
                    if let Some(info) = &upstream_info {
                        out.push_str(&info.track);
                    }
                }
                "%(upstream:short)" => {
                    if let Some(info) = &upstream_info {
                        out.push_str(&info.short);
                    }
                }
                "%(committerdate:unix)" => {
                    if let Some(meta) = &commit_meta {
                        out.push_str(&meta.committer_unix.to_string());
                    }
                }
                "%(authorname)" => {
                    if let Some(meta) = &commit_meta {
                        out.push_str(&meta.author_name);
                    }
                }
                "%(contents:subject)" => {
                    if let Some(meta) = &commit_meta {
                        out.push_str(&meta.subject);
                    }
                }
                _ => return Ok(None),
            }
        }

        if let Some(base) = parsed_base {
            out.push('\0');
            let Some((ahead, behind)) = ahead_behind(&repo, *oid, base, &mut graph_cache) else {
                return Ok(None);
            };
            out.push_str(&format!("{ahead} {behind}"));
        }
        out.push('\n');
    }

    Ok(Some(out))
}

fn is_supported_atom(atom: &str) -> bool {
    matches!(
        atom,
        "%(HEAD)"
            | "%(refname)"
            | "%(objectname)"
            | "%(upstream:track)"
            | "%(upstream:short)"
            | "%(committerdate:unix)"
            | "%(authorname)"
            | "%(contents:subject)"
    )
}

fn collect_matching_refs(
    repo: &gix::Repository,
    patterns: &[&str],
) -> Option<Vec<(String, gix::ObjectId)>> {
    let platform = repo.references().ok()?;
    let mut seen: HashMap<Vec<u8>, gix::ObjectId> = HashMap::new();

    if patterns.is_empty() {
        let iter = platform.all().ok()?;
        for item in iter {
            let mut r = item.ok()?;
            let name_bytes = r.name().as_bstr().as_bytes().to_vec();
            let oid = resolve_ref_object_id(&mut r)?;
            seen.insert(name_bytes, oid);
        }
    } else {
        for &pattern in patterns {
            let trimmed = pattern.trim_end_matches('/');
            // Check exact ref match first (needed when pattern is e.g. `refs/heads/main`
            // without a trailing slash, since `prefixed("refs/heads/main")` in gix may
            // require a directory prefix).
            if let Ok(Some(mut exact)) = repo.try_find_reference(trimmed) {
                let name_bytes = exact.name().as_bstr().as_bytes().to_vec();
                let oid = resolve_ref_object_id(&mut exact)?;
                seen.insert(name_bytes, oid);
            }
            let dir_prefix = if trimmed.is_empty() {
                String::new()
            } else {
                format!("{trimmed}/")
            };
            let iter = if dir_prefix.is_empty() {
                platform.all().ok()?
            } else {
                platform.prefixed(dir_prefix.as_str()).ok()?
            };
            for item in iter {
                let mut r = item.ok()?;
                let name_bytes = r.name().as_bstr().as_bytes().to_vec();
                let oid = resolve_ref_object_id(&mut r)?;
                seen.insert(name_bytes, oid);
            }
        }
    }

    let mut rows: Vec<(Vec<u8>, gix::ObjectId)> = seen.into_iter().collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    Some(
        rows.into_iter()
            .map(|(bytes, oid)| (String::from_utf8_lossy(&bytes).into_owned(), oid))
            .collect(),
    )
}

fn resolve_ref_object_id(r: &mut gix::Reference<'_>) -> Option<gix::ObjectId> {
    // Follow symbolic refs to their target object id without peeling annotated tags,
    // matching `%(objectname)` in `git for-each-ref`.
    if let Some(id) = r.try_id() {
        return Some(id.detach());
    }
    r.follow_to_object().ok().map(|id| id.detach())
}

struct CommitMeta {
    committer_unix: i64,
    author_name: String,
    subject: String,
}

fn read_commit_meta(repo: &gix::Repository, oid: gix::ObjectId) -> Option<CommitMeta> {
    let obj = repo.find_object(oid).ok()?;
    let commit = obj.try_into_commit().ok()?;
    let decoded = commit.decode().ok()?;
    let committer_unix = decoded.committer().ok()?.time().ok()?.seconds;
    let author_name = decoded.author().ok()?.name.to_str_lossy().into_owned();
    let subject = format_commit_subject(decoded.message.as_bytes());
    Some(CommitMeta {
        committer_unix,
        author_name,
        subject,
    })
}

/// Formats commit message subject to match `git for-each-ref %(contents:subject)`:
/// skips leading blank lines, unfolds lines of the first paragraph separated by
/// a single space, and stops at the first blank line.
fn format_commit_subject(message: &[u8]) -> String {
    let text = String::from_utf8_lossy(message);
    let mut parts: Vec<&str> = Vec::new();
    let mut started = false;
    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.trim().is_empty() {
            if started {
                break;
            }
            continue;
        }
        started = true;
        parts.push(line);
    }
    parts.join(" ")
}

struct UpstreamInfo {
    short: String,
    track: String,
}

fn resolve_upstream(
    repo: &gix::Repository,
    config: &gix::config::Snapshot<'_>,
    refname: &str,
    tip: gix::ObjectId,
    graph_cache: &mut CommitGraphCache,
) -> Option<UpstreamInfo> {
    let Some(local_branch) = refname.strip_prefix("refs/heads/") else {
        return Some(UpstreamInfo {
            short: String::new(),
            track: String::new(),
        });
    };

    let remote_key = format!("branch.{local_branch}.remote");
    let merge_key = format!("branch.{local_branch}.merge");
    let Some(remote_raw) = config.string(remote_key.as_str()) else {
        return Some(UpstreamInfo {
            short: String::new(),
            track: String::new(),
        });
    };
    let Some(merge_raw) = config.string(merge_key.as_str()) else {
        return Some(UpstreamInfo {
            short: String::new(),
            track: String::new(),
        });
    };
    let remote = String::from_utf8_lossy(remote_raw.as_ref());
    let merge = String::from_utf8_lossy(merge_raw.as_ref());
    if remote.is_empty() || merge.is_empty() {
        return Some(UpstreamInfo {
            short: String::new(),
            track: String::new(),
        });
    }

    let (upstream_full, upstream_short): (String, String) = if remote == "." {
        let full = if merge.starts_with("refs/") {
            merge.into_owned()
        } else {
            format!("refs/heads/{merge}")
        };
        let short = full
            .strip_prefix("refs/heads/")
            .unwrap_or(&full)
            .to_string();
        (full, short)
    } else {
        // Verify standard fetch refspec or fall back to git_cli for custom mappings.
        let expected_fetch = format!("+refs/heads/*:refs/remotes/{remote}/*");
        let expected_fetch_no_plus = format!("refs/heads/*:refs/remotes/{remote}/*");
        let fetch_key = format!("remote.{remote}.fetch");
        let fetch_specs = config.strings(fetch_key.as_str());
        let standard_fetch = fetch_specs.as_ref().is_some_and(|specs| {
            specs.len() == 1 && {
                let s = String::from_utf8_lossy(specs[0].as_ref());
                s == expected_fetch || s == expected_fetch_no_plus
            }
        });
        if !standard_fetch {
            return None;
        }
        let remote_branch = merge.strip_prefix("refs/heads/")?;
        let full = format!("refs/remotes/{remote}/{remote_branch}");
        let short = format!("{remote}/{remote_branch}");
        (full, short)
    };

    // If the short name would be ambiguous with another ref namespace, fall
    // back to git_cli so `%(upstream:short)` disambiguation matches git exactly.
    if is_ambiguous_short_name(repo, &upstream_full, &upstream_short) {
        return None;
    }

    let upstream_ref = repo.try_find_reference(upstream_full.as_str()).ok()?;
    let Some(mut upstream_ref) = upstream_ref else {
        return Some(UpstreamInfo {
            short: upstream_short,
            track: "[gone]".to_string(),
        });
    };
    let Some(upstream_oid) = resolve_ref_object_id(&mut upstream_ref) else {
        return Some(UpstreamInfo {
            short: upstream_short,
            track: "[gone]".to_string(),
        });
    };

    let (ahead, behind) = ahead_behind(repo, tip, upstream_oid, graph_cache)?;
    let track = match (ahead, behind) {
        (0, 0) => String::new(),
        (a, 0) => format!("[ahead {a}]"),
        (0, b) => format!("[behind {b}]"),
        (a, b) => format!("[ahead {a}, behind {b}]"),
    };
    Some(UpstreamInfo {
        short: upstream_short,
        track,
    })
}

fn is_ambiguous_short_name(repo: &gix::Repository, full: &str, short: &str) -> bool {
    let candidates = [
        format!("refs/{short}"),
        format!("refs/tags/{short}"),
        format!("refs/heads/{short}"),
        format!("refs/remotes/{short}"),
    ];
    candidates.iter().any(|cand| {
        cand != full
            && repo
                .try_find_reference(cand.as_str())
                .ok()
                .flatten()
                .is_some()
    })
}

#[derive(Default)]
struct CommitGraphCache {
    parents: HashMap<gix::ObjectId, Vec<gix::ObjectId>>,
}

impl CommitGraphCache {
    fn parents_of(
        &mut self,
        repo: &gix::Repository,
        oid: gix::ObjectId,
    ) -> Option<&[gix::ObjectId]> {
        if let std::collections::hash_map::Entry::Vacant(e) = self.parents.entry(oid) {
            let obj = repo.find_object(oid).ok()?;
            let commit = obj.try_into_commit().ok()?;
            let ps: Vec<gix::ObjectId> = commit.parent_ids().map(|id| id.detach()).collect();
            e.insert(ps);
        }
        self.parents.get(&oid).map(Vec::as_slice)
    }
}

/// Computes `(ahead, behind)` of `tip` relative to `base`:
/// - `ahead`: commits reachable from `tip` and not from `base`
/// - `behind`: commits reachable from `base` and not from `tip`
///
/// Uses a bounded two-side reachability walk; returns `None` if either side is
/// not a commit or exceeds [`MAX_AHEAD_BEHIND_WALK`], causing caller fallback.
fn ahead_behind(
    repo: &gix::Repository,
    tip: gix::ObjectId,
    base: gix::ObjectId,
    cache: &mut CommitGraphCache,
) -> Option<(usize, usize)> {
    if tip == base {
        // Verify it's actually a commit object (tag/blob/tree should fall back).
        cache.parents_of(repo, tip)?;
        return Some((0, 0));
    }

    let tip_ancestors = collect_ancestors(repo, tip, cache)?;
    let base_ancestors = collect_ancestors(repo, base, cache)?;

    let ahead = tip_ancestors
        .iter()
        .filter(|oid| !base_ancestors.contains(*oid))
        .count();
    let behind = base_ancestors
        .iter()
        .filter(|oid| !tip_ancestors.contains(*oid))
        .count();
    Some((ahead, behind))
}

fn collect_ancestors(
    repo: &gix::Repository,
    start: gix::ObjectId,
    cache: &mut CommitGraphCache,
) -> Option<HashSet<gix::ObjectId>> {
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    visited.insert(start);
    queue.push_back(start);

    while let Some(current) = queue.pop_front() {
        let parents = cache.parents_of(repo, current)?.to_vec();
        for parent in parents {
            if visited.insert(parent) {
                if visited.len() > MAX_AHEAD_BEHIND_WALK {
                    return None;
                }
                queue.push_back(parent);
            }
        }
    }
    Some(visited)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::git_cli::{git_captured, git_text};
    use crate::engine::git_reader::{self, GitReader};
    use crate::engine::process::{spawn_log, with_forced_deferral};
    use crate::engine::worktree::{self, diff_stamp_evict_all, diff_stamp_stats, WorktreeDiffStat};
    use crate::test_support::{git_in, write};
    use std::sync::Arc;

    fn count_subcommand_spawns(repo: &Path, subcommand: &str) -> usize {
        spawn_log::spawns_in(repo)
            .iter()
            .filter(|argv| argv.iter().any(|arg| arg == subcommand))
            .count()
    }

    #[test]
    fn dynamic_capacity_scales_with_active_worktrees_within_bounds() {
        let prev = active_worktrees();
        set_active_worktrees(0);
        assert_eq!(effective_capacity(), MIN_POOLED_REPOS);
        set_active_worktrees(90);
        assert_eq!(effective_capacity(), 180);
        set_active_worktrees(500);
        assert_eq!(effective_capacity(), MAX_POOLED_REPOS_CEILING);
        set_active_worktrees(prev);
    }

    /// Acceptance criterion 1: opening 72 distinct worktrees in two consecutive
    /// sweeps must produce 0 evictions in `gix_pool` and `diff_stamp` on the
    /// second sweep (fails before fix when caps were 32 and 64).
    #[cfg(unix)]
    #[test]
    fn seventy_two_worktrees_stay_warm_across_two_sweeps_with_zero_evictions() {
        evict_all();
        diff_stamp_evict_all();

        let tmp = tempfile::tempdir().expect("tempdir");
        let main = tmp.path().join("main");
        std::fs::create_dir_all(&main).unwrap();
        git_in(&main, &["init", "-q", "-b", "main"]);
        write(&main, "file.txt", "base\n");
        git_in(&main, &["add", "."]);
        git_in(&main, &["commit", "-q", "-m", "initial"]);

        let mut worktrees = Vec::with_capacity(72);
        worktrees.push(main.canonicalize().unwrap());
        for i in 0..71 {
            let wt = tmp.path().join(format!("wt-{i:03}"));
            let branch = format!("lane-{i:03}");
            git_in(
                &main,
                &["worktree", "add", "-q", "-b", &branch, wt.to_str().unwrap()],
            );
            worktrees.push(wt.canonicalize().unwrap());
        }
        // Let timestamps age out of the racy window so diff_stamp stores entries.
        std::thread::sleep(std::time::Duration::from_secs(4));

        let status: Arc<str> = Arc::from("");
        let sweep = || {
            for wt in &worktrees {
                let opened = open(wt).expect("gix_pool::open");
                assert!(opened.is_some(), "expected pooled gix handle for {wt:?}");
                let measured = worktree::diff_stamp_through_for_test(wt, &status, || {
                    Some(WorktreeDiffStat {
                        files_changed: 1,
                        insertions: 1,
                        deletions: 0,
                    })
                });
                assert!(measured.is_some());
            }
        };

        // Sweep 1 warms all 72 worktrees.
        sweep();
        let pool_after_first = stats();
        let diff_after_first = diff_stamp_stats();
        assert!(
            pool_after_first.len >= 72,
            "expected >=72 pooled repos, got {}",
            pool_after_first.len
        );
        assert!(
            diff_after_first.len >= 72,
            "expected >=72 diff_stamp entries, got {}",
            diff_after_first.len
        );

        // Sweep 2 must hit all 72 worktrees with 0 evictions in both caches.
        sweep();
        let pool_after_second = stats();
        let diff_after_second = diff_stamp_stats();
        assert_eq!(
            pool_after_second.evictions, pool_after_first.evictions,
            "gix_pool evicted entries during second sweep of 72 worktrees"
        );
        assert_eq!(
            diff_after_second.evictions, diff_after_first.evictions,
            "diff_stamp evicted entries during second sweep of 72 worktrees"
        );
        assert!(
            pool_after_second.hits >= pool_after_first.hits + 72,
            "expected 72 gix_pool hits on second sweep"
        );
        assert!(
            diff_after_second.hits >= diff_after_first.hits + 72,
            "expected 72 diff_stamp hits on second sweep"
        );

        // Revoking trust must evict the main checkout AND every sibling linked worktree.
        let main_str = main.to_str().unwrap();
        crate::repository_trust::revoke(main_str).expect("revoke trust");
        for wt in &worktrees {
            assert!(
                !contains(wt),
                "revoking trust must evict main and all sibling worktrees from gix_pool (still present: {wt:?})"
            );
            assert!(
                !worktree::diff_stamp_contains(wt),
                "revoking trust must evict main and all sibling worktrees from diff_stamp (still present: {wt:?})"
            );
        }
    }

    #[test]
    fn gix_pool_enforces_admission_shedding_and_trim_idle() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().canonicalize().unwrap();
        git_in(&repo, &["init", "-q", "-b", "main"]);
        write(&repo, "a.txt", "hello\n");
        git_in(&repo, &["add", "."]);
        git_in(&repo, &["commit", "-q", "-m", "init"]);

        // Under forced deferral, gix_pool::open must reject before returning a handle.
        let deferred = with_forced_deferral(|| open(&repo));
        assert!(
            deferred.is_err(),
            "expected admission shedding error under forced deferral"
        );

        // Normal open populates pool; trim_idle clears it.
        assert!(open(&repo).expect("open").is_some());
        assert!(contains(&repo));
        let trimmed = trim_idle();
        assert!(trimmed >= 1);
        assert!(!contains(&repo));
    }

    /// Acceptance criterion 3: spawn-counting parity tests comparing in-process
    /// `gix` against `git_cli` for `for-each-ref`, `remote`, and `symbolic-ref`
    /// across born, unborn, detached, multi-remote, non-ASCII/slash branch, and
    /// linked-worktree repos while asserting 0 git spawns for those shapes.
    #[test]
    fn inprocess_ref_and_remote_parity_with_zero_git_spawns() {
        let tmp = tempfile::tempdir().expect("tempdir");

        // 1. Unborn repository.
        let unborn = tmp.path().join("unborn");
        std::fs::create_dir_all(&unborn).unwrap();
        git_in(&unborn, &["init", "-q", "-b", "main"]);
        let unborn = unborn.canonicalize().unwrap();
        let cli_sym = git_captured(&unborn, &["symbolic-ref", "--quiet", "HEAD"]).unwrap();
        let cli_sym_str = String::from_utf8_lossy(&cli_sym.stdout).trim().to_string();
        let cli_fer = git_text(
            &unborn,
            &[
                "for-each-ref",
                "--format=%(refname)%00%(objectname)",
                "refs/heads/",
                "refs/remotes/",
            ],
        )
        .unwrap();
        let before_sym = count_subcommand_spawns(&unborn, "symbolic-ref");
        let before_fer = count_subcommand_spawns(&unborn, "for-each-ref");
        let before_rem = count_subcommand_spawns(&unborn, "remote");
        assert_eq!(
            git_reader::symbolic_ref_target(&unborn, "HEAD").unwrap(),
            Some(cli_sym_str)
        );
        assert_eq!(
            for_each_ref_name_oid(&unborn, &["refs/heads/", "refs/remotes/"])
                .unwrap()
                .unwrap(),
            cli_fer
        );
        assert_eq!(
            remote_names(&unborn).unwrap().unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(count_subcommand_spawns(&unborn, "symbolic-ref"), before_sym);
        assert_eq!(count_subcommand_spawns(&unborn, "for-each-ref"), before_fer);
        assert_eq!(count_subcommand_spawns(&unborn, "remote"), before_rem);

        // 2. Born repository with slashes, non-ASCII branch name, multi-remotes, and worktree.
        let born = tmp.path().join("born");
        std::fs::create_dir_all(&born).unwrap();
        git_in(&born, &["init", "-q", "-b", "main"]);
        write(&born, "a.txt", "v1\n");
        git_in(&born, &["add", "."]);
        git_in(&born, &["commit", "-q", "-m", "initial commit"]);
        write(&born, "a.txt", "v2\n");
        git_in(&born, &["add", "."]);
        git_in(&born, &["commit", "-q", "-m", "second commit"]);
        git_in(&born, &["branch", "feature/nested/topic"]);
        git_in(&born, &["branch", "café/résumé"]);
        git_in(
            &born,
            &["remote", "add", "origin", "https://example.com/origin.git"],
        );
        git_in(
            &born,
            &[
                "remote",
                "add",
                "upstream",
                "https://example.com/upstream.git",
            ],
        );
        let head_oid = git_text(&born, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        git_in(
            &born,
            &["update-ref", "refs/remotes/origin/main", &head_oid],
        );
        git_in(
            &born,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        );
        let wt = tmp.path().join("born-wt");
        git_in(
            &born,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "wt/lane",
                wt.to_str().unwrap(),
            ],
        );
        let born = born.canonicalize().unwrap();
        let wt = wt.canonicalize().unwrap();

        // Capture git_cli oracles BEFORE counting in-process spawns.
        let cli_fer_simple = git_text(
            &born,
            &[
                "for-each-ref",
                "--format=%(refname)%00%(objectname)",
                "refs/heads/",
                "refs/remotes/",
            ],
        )
        .unwrap();
        let branch_fmt = "%(HEAD)%00%(refname)%00%(objectname)%00%(upstream:track)%00%(upstream:short)%00%(committerdate:unix)%00%(authorname)%00%(contents:subject)";
        let cli_fer_full = git_text(
            &born,
            &[
                "for-each-ref",
                &format!("--format={branch_fmt}%00%(ahead-behind:{head_oid})"),
                "refs/heads/",
                "refs/remotes/",
            ],
        )
        .unwrap();
        let mut cli_remotes: Vec<String> = git_text(&born, &["remote"])
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        cli_remotes.sort();

        let before_sym = count_subcommand_spawns(&born, "symbolic-ref");
        let before_fer = count_subcommand_spawns(&born, "for-each-ref");
        let before_rem = count_subcommand_spawns(&born, "remote");

        assert_eq!(
            git_reader::symbolic_ref_target(&born, "HEAD").unwrap(),
            Some("refs/heads/main".to_string())
        );
        assert_eq!(
            git_reader::symbolic_ref_target(&born, "refs/remotes/origin/HEAD").unwrap(),
            Some("refs/remotes/origin/main".to_string())
        );
        assert_eq!(
            for_each_ref_name_oid(&born, &["refs/heads/", "refs/remotes/"])
                .unwrap()
                .unwrap(),
            cli_fer_simple
        );
        assert_eq!(
            for_each_ref_formatted(
                &born,
                branch_fmt,
                &["refs/heads/", "refs/remotes/"],
                Some(&head_oid)
            )
            .unwrap()
            .unwrap(),
            cli_fer_full
        );
        let mut gix_remotes = remote_names(&born).unwrap().unwrap();
        gix_remotes.sort();
        assert_eq!(gix_remotes, cli_remotes);
        assert_eq!(
            GitReader::current_branch(wt.to_str().unwrap()).unwrap(),
            Some("wt/lane".to_string())
        );

        assert_eq!(count_subcommand_spawns(&born, "symbolic-ref"), before_sym);
        assert_eq!(count_subcommand_spawns(&born, "for-each-ref"), before_fer);
        assert_eq!(count_subcommand_spawns(&born, "remote"), before_rem);

        // 3. Detached HEAD parity with 0 symbolic-ref spawns.
        git_in(&born, &["checkout", "-q", "--detach", "HEAD"]);
        let before_sym = count_subcommand_spawns(&born, "symbolic-ref");
        assert_eq!(
            git_reader::symbolic_ref_target(&born, "HEAD").unwrap(),
            None
        );
        assert_eq!(
            GitReader::current_branch(born.to_str().unwrap()).unwrap(),
            None
        );
        assert_eq!(count_subcommand_spawns(&born, "symbolic-ref"), before_sym);

        // 4. Unsupported atom falls back cleanly (returns Ok(None)).
        assert_eq!(
            for_each_ref_formatted(&born, "%(push:remotename)", &["refs/heads/"], None).unwrap(),
            None
        );

        // 5. Legacy `.git/remotes` triggers fallback (returns Ok(None)).
        let legacy_dir = born.join(".git").join("remotes");
        std::fs::create_dir_all(&legacy_dir).unwrap();
        std::fs::write(
            legacy_dir.join("legacy"),
            "URL: https://example.com/legacy.git\n",
        )
        .unwrap();
        assert_eq!(remote_names(&born).unwrap(), None);
    }
}
