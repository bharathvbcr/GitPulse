// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! In-process unfiltered topological commit-history walk via `gix_pool`.
//!
//! Replaces `git log --topo-order --all` (and `RefScope::Named`) for standard
//! unfiltered history pages in [`crate::engine::git_reader::GitReader::history_chunk`],
//! eliminating subprocess spawns on steady-state and active single-repo refreshes.
//!
//! Falls back transparently to `git_cli` for shallow repositories, grafts,
//! replace refs, non-UTF-8 commit encodings, oversized commit graphs exceeding
//! [`MAX_INPROCESS_HISTORY_WALK_COMMITS`], pages past the caller's byte cap, or
//! any unreadable object/ref. A walk whose caller has gone is refused, as a
//! `git log` child would be stopped.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use gix::bstr::ByteSlice;

use crate::engine::gix_pool;
use crate::engine::gix_refs::GixRead;
use crate::engine::process::read_cancel;
use crate::graph::RefScope;
use crate::ipc_error::CommandError;

/// Cap on total commits discovered during an in-process topological walk before
/// falling back to `git_cli`. Bounds traversal memory and latency on giant
/// monorepos.
pub(crate) const MAX_INPROCESS_HISTORY_WALK_COMMITS: usize = 50_000;

#[cfg(not(test))]
fn max_walk_commits() -> usize {
    MAX_INPROCESS_HISTORY_WALK_COMMITS
}

#[cfg(test)]
thread_local! {
    static MAX_WALK_OVERRIDE: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn max_walk_commits() -> usize {
    MAX_WALK_OVERRIDE
        .with(|cell| cell.get())
        .unwrap_or(MAX_INPROCESS_HISTORY_WALK_COMMITS)
}

/// Runs `body` with a custom visited-commit cap on the current thread so tests
/// can verify the oversized-walk fallback without creating 50,000 commits.
#[cfg(test)]
pub(crate) fn with_max_walk_commits<T>(cap: usize, body: impl FnOnce() -> T) -> T {
    let _restore = std::mem::DropGuard::new(
        MAX_WALK_OVERRIDE.with(|cell| cell.replace(Some(cap))),
        |prev| {
            MAX_WALK_OVERRIDE.with(|cell| cell.set(prev));
        },
    );
    body()
}

/// Every in-process history walk that was started, answered or not: it leaves
/// nothing in the process spawn log, so a test counting walks adds these to the
/// `git log` children.
#[cfg(test)]
pub(crate) mod walk_log {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, PoisonError};

    /// The `(skip, count)` of each walk, by directory.
    type Walks = HashMap<PathBuf, Vec<(usize, usize)>>;
    static WALKS: Mutex<Option<Walks>> = Mutex::new(None);

    thread_local! {
        static HOOK: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
    }

    fn key(dir: &Path) -> PathBuf {
        crate::engine::process::canonicalize_plain(dir).unwrap_or_else(|_| dir.to_path_buf())
    }

    pub(super) fn record(dir: &Path, skip: usize, count: usize) {
        WALKS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert_default()
            .entry(key(dir))
            .or_default()
            .push((skip, count));
        HOOK.with(|slot| {
            if let Some(hook) = slot.borrow().as_ref() {
                hook();
            }
        });
    }

    /// The walks started in `dir` so far, in order.
    pub(crate) fn walks_in(dir: &Path) -> Vec<(usize, usize)> {
        WALKS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .and_then(|walks| walks.get(&key(dir)))
            .cloned()
            .unwrap_or_default()
    }

    /// Runs `body`, calling `hook` as each of this thread's walks starts.
    pub(crate) fn with_hook<T>(hook: impl Fn() + 'static, body: impl FnOnce() -> T) -> T {
        HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        let _clear = std::mem::DropGuard::new((), |()| {
            HOOK.with(|slot| slot.borrow_mut().take());
        });
        body()
    }
}

/// Runs an unfiltered topological history walk for `scope` and emits the
/// `\x01`/`\x00`-delimited wire payload matching
/// `git log --topo-order --skip=<skip> -n<count> --format=format:%H%x01%P%x01%ct%x01%s%x01%an%x01%ae%x00`.
///
/// A page of more than `max_bytes` is not returned but left to `git_cli`, which
/// cuts it at that cap. `Err` when trust or admission refuses the read, or when
/// the caller is gone before the walk ends.
pub(crate) fn topo_history_payload(
    repo: &Path,
    skip: usize,
    count: usize,
    scope: RefScope,
    max_bytes: usize,
) -> Result<GixRead<String>, CommandError> {
    #[cfg(test)]
    if crate::engine::process::forced_failure_matches_arg("log") {
        return Ok(GixRead::Fallback("forced_spawn_failure"));
    }

    let Some(gix_repo) = gix_pool::open_unaltered_repo(repo, "gix log")? else {
        return Ok(GixRead::Fallback("gix_open_or_altered"));
    };

    if count == 0 {
        return Ok(GixRead::Value(String::new()));
    }

    let Some(tips) = collect_starting_tips(&gix_repo, scope) else {
        return Ok(GixRead::Fallback("collect_tips"));
    };
    if tips.is_empty() {
        return Ok(GixRead::Value(String::new()));
    }

    #[cfg(test)]
    walk_log::record(repo, skip, count);

    let walk_cap = max_walk_commits();
    let mut parents_map: HashMap<gix::ObjectId, Vec<gix::ObjectId>> = HashMap::new();
    let mut committer_ts: HashMap<gix::ObjectId, i64> = HashMap::new();
    let mut indegree: HashMap<gix::ObjectId, u32> = HashMap::new();
    let mut discovery_stack: Vec<gix::ObjectId> = Vec::with_capacity(tips.len());

    for &tip in &tips {
        if !parents_map.contains_key(&tip) {
            discovery_stack.push(tip);
        }
    }

    // Phase 1: Discover reachable commits, recording parent edges, committer
    // timestamps, and indegrees.
    while let Some(oid) = discovery_stack.pop() {
        if parents_map.contains_key(&oid) {
            continue;
        }
        read_cancel::check()?;
        if parents_map.len() >= walk_cap {
            return Ok(GixRead::Fallback("walk_cap_exceeded"));
        }
        let Ok(obj) = gix_repo.find_object(oid) else {
            return Ok(GixRead::Fallback("commit_lookup"));
        };
        let Ok(commit_ref) = obj.try_to_commit_ref() else {
            return Ok(GixRead::Fallback("non_commit_in_graph"));
        };
        let Ok(committer) = commit_ref.committer() else {
            return Ok(GixRead::Fallback("committer_parse"));
        };
        let Ok(ts) = committer.time() else {
            return Ok(GixRead::Fallback("committer_time_parse"));
        };
        let parents: Vec<gix::ObjectId> = commit_ref.parents().collect();
        indegree.entry(oid).or_insert(0);
        for &parent in &parents {
            *indegree.entry(parent).or_insert(0) += 1;
            if !parents_map.contains_key(&parent) {
                discovery_stack.push(parent);
            }
        }
        committer_ts.insert(oid, ts.seconds);
        parents_map.insert(oid, parents);
    }

    // Phase 2: Seed the LIFO topological stack with all zero-indegree tips,
    // ordered by committer timestamp ascending (so newest is popped first),
    // breaking ties by earlier ref discovery order (matching git --topo-order).
    let mut ready: Vec<(i64, usize, gix::ObjectId)> = tips
        .iter()
        .enumerate()
        .filter(|(_, oid)| indegree.get(*oid).copied().unwrap_or(0) == 0)
        .map(|(idx, &oid)| (committer_ts.get(&oid).copied().unwrap_or(0), idx, oid))
        .collect();
    ready.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));

    let mut topo_stack: Vec<gix::ObjectId> = ready.into_iter().map(|(_, _, oid)| oid).collect();

    // Phase 3: LIFO Kahn emit loop — pops newest/most-recent-branch commit,
    // pushes parents in forward parent order as their indegree hits 0.
    let mut selected: Vec<gix::ObjectId> = Vec::with_capacity(count.min(parents_map.len()));
    let mut emitted_so_far: usize = 0;

    while let Some(oid) = topo_stack.pop() {
        if emitted_so_far >= skip {
            selected.push(oid);
            if selected.len() >= count {
                break;
            }
        }
        emitted_so_far += 1;

        if let Some(parents) = parents_map.get(&oid) {
            for &parent in parents {
                if let Some(deg) = indegree.get_mut(&parent) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        topo_stack.push(parent);
                    }
                }
            }
        }
    }

    // Phase 4: Format only the selected page commits into the exact wire format
    // parsed by `git_reader::parse_history_record`.
    let mut out = String::with_capacity(selected.len() * 160);
    for (idx, oid) in selected.iter().enumerate() {
        read_cancel::check()?;
        let Ok(obj) = gix_repo.find_object(*oid) else {
            return Ok(GixRead::Fallback("commit_lookup"));
        };
        let Ok(commit_ref) = obj.try_to_commit_ref() else {
            return Ok(GixRead::Fallback("commit_parse"));
        };
        if let Some(enc) = commit_ref.encoding {
            let enc_str = enc.to_str().unwrap_or("");
            if !enc_str.is_empty()
                && !enc_str.eq_ignore_ascii_case("utf-8")
                && !enc_str.eq_ignore_ascii_case("utf8")
            {
                return Ok(GixRead::Fallback("non_utf8_encoding"));
            }
        }
        let Ok(author) = commit_ref.author() else {
            return Ok(GixRead::Fallback("author_parse"));
        };
        let ts = committer_ts.get(oid).copied().unwrap_or(0);
        let summary = commit_ref.message_summary();

        if idx > 0 {
            out.push('\n');
        }
        out.push_str(&oid.to_hex().to_string());
        out.push('\x01');
        if let Some(parents) = parents_map.get(oid) {
            for (p_idx, parent) in parents.iter().enumerate() {
                if p_idx > 0 {
                    out.push(' ');
                }
                out.push_str(&parent.to_hex().to_string());
            }
        }
        out.push('\x01');
        out.push_str(&ts.to_string());
        out.push('\x01');
        out.push_str(&String::from_utf8_lossy(summary.as_ref()));
        out.push('\x01');
        out.push_str(&String::from_utf8_lossy(author.name.as_ref()));
        out.push('\x01');
        out.push_str(&String::from_utf8_lossy(author.email.as_ref()));
        out.push('\x00');
        if out.len() > max_bytes {
            return Ok(GixRead::Fallback("output_cap"));
        }
    }

    Ok(GixRead::Value(out))
}

/// Collects deduplicated starting commit OIDs in deterministic ref discovery
/// order for `scope`. Returns `None` if an error requires falling back to `git_cli`.
fn collect_starting_tips(repo: &gix::Repository, scope: RefScope) -> Option<Vec<gix::ObjectId>> {
    let mut tips: Vec<gix::ObjectId> = Vec::new();
    let mut seen: HashSet<gix::ObjectId> = HashSet::new();

    // 1. Current worktree HEAD (tolerating unborn HEAD).
    match repo.try_find_reference("HEAD") {
        Ok(Some(mut r)) => {
            if let Some(commit_oid) = peel_ref_to_commit_oid(repo, &mut r)? {
                if seen.insert(commit_oid) {
                    tips.push(commit_oid);
                }
            }
        }
        Ok(None) => {}
        Err(_) => return None,
    }

    // 2. Refs under the scope's prefixes in sorted refname order.
    let platform = repo.references().ok()?;
    let prefixes: &[&str] = match scope {
        RefScope::All => &["refs/"],
        RefScope::Named => &["refs/heads/", "refs/remotes/", "refs/tags/"],
    };

    let mut named_refs: Vec<(String, gix::ObjectId)> = Vec::new();
    for prefix in prefixes {
        let iter = platform.prefixed(*prefix).ok()?;
        for item in iter {
            let mut r = item.ok()?;
            let name = r.name().as_bstr().to_str().ok()?.to_string();
            let Some(commit_oid) = peel_ref_to_commit_oid(repo, &mut r)? else {
                continue;
            };
            named_refs.push((name, commit_oid));
        }
    }
    named_refs.sort_by(|a, b| a.0.cmp(&b.0));
    named_refs.dedup_by(|a, b| a.0 == b.0);
    for (_, oid) in named_refs {
        if seen.insert(oid) {
            tips.push(oid);
        }
    }

    // 3. For `RefScope::All`, also include main worktree HEAD (when called from
    //    a linked worktree) and every linked worktree's HEAD and per-worktree
    //    refs (`worktrees/<name>/HEAD`, `worktrees/<name>/refs/*`), matching
    //    `git log --all`.
    if scope == RefScope::All {
        let common = repo.common_dir();
        if repo.git_dir() != common {
            if let Some(oid) = resolve_head_file_to_commit(repo, &common.join("HEAD"))? {
                if seen.insert(oid) {
                    tips.push(oid);
                }
            }
        }
        let worktrees_dir = common.join("worktrees");
        match std::fs::read_dir(&worktrees_dir) {
            Ok(entries) => {
                let mut wt_dirs: Vec<std::path::PathBuf> = Vec::new();
                for entry in entries {
                    let path = entry.ok()?.path();
                    if path.is_dir() {
                        wt_dirs.push(path);
                    }
                }
                wt_dirs.sort();
                for wt_dir in wt_dirs {
                    if let Some(oid) = resolve_head_file_to_commit(repo, &wt_dir.join("HEAD"))? {
                        if seen.insert(oid) {
                            tips.push(oid);
                        }
                    }
                    let wt_refs_dir = wt_dir.join("refs");
                    if wt_refs_dir.is_dir() {
                        collect_loose_refs_dir(repo, &wt_refs_dir, &mut seen, &mut tips)?;
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }

    Some(tips)
}

/// Peels a `gix::Reference` to a commit OID.
/// - Returns `Some(Some(oid))` when it resolves to a commit (directly or via tags).
/// - Returns `Some(None)` when the ref is unborn/dangling or points to a non-commit (tree/blob).
/// - Returns `None` when an existing target object cannot be read (caller should fall back).
fn peel_ref_to_commit_oid(
    repo: &gix::Repository,
    r: &mut gix::Reference<'_>,
) -> Option<Option<gix::ObjectId>> {
    let target_oid = match r.target() {
        gix::refs::TargetRef::Object(id) => id.to_owned(),
        gix::refs::TargetRef::Symbolic(_) => match r.follow_to_object() {
            Ok(id) => id.detach(),
            // Unborn or dangling symbolic ref (e.g. fresh orphan HEAD).
            Err(_) => return Some(None),
        },
    };
    peel_oid_to_commit(repo, target_oid)
}

fn peel_oid_to_commit(repo: &gix::Repository, oid: gix::ObjectId) -> Option<Option<gix::ObjectId>> {
    let obj = repo.find_object(oid).ok()?;
    match obj.kind {
        gix::object::Kind::Commit => Some(Some(oid)),
        gix::object::Kind::Tag => {
            let peeled = obj.peel_tags_to_end().ok()?;
            if peeled.kind == gix::object::Kind::Commit {
                Some(Some(peeled.id().detach()))
            } else {
                Some(None)
            }
        }
        // Tags/refs pointing directly to trees or blobs are skipped by `git log`.
        _ => Some(None),
    }
}

/// Resolves a worktree `HEAD` file (either a raw hex OID or `ref: <refname>`)
/// to its commit OID.
fn resolve_head_file_to_commit(
    repo: &gix::Repository,
    head_path: &Path,
) -> Option<Option<gix::ObjectId>> {
    let text = match std::fs::read_to_string(head_path) {
        Ok(t) => t,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Some(None),
        Err(_) => return None,
    };
    let trimmed = text.trim();
    if let Some(target_ref) = trimmed.strip_prefix("ref:") {
        let target_ref = target_ref.trim();
        match repo.try_find_reference(target_ref) {
            Ok(Some(mut r)) => peel_ref_to_commit_oid(repo, &mut r),
            Ok(None) => Some(None),
            Err(_) => None,
        }
    } else if let Ok(oid) = gix::ObjectId::from_hex(trimmed.as_bytes()) {
        peel_oid_to_commit(repo, oid)
    } else {
        Some(None)
    }
}

/// Recursively reads loose ref files under a linked worktree's `refs/`
/// directory (e.g. `refs/bisect/*`, `refs/worktree/*`).
fn collect_loose_refs_dir(
    repo: &gix::Repository,
    dir: &Path,
    seen: &mut HashSet<gix::ObjectId>,
    tips: &mut Vec<gix::ObjectId>,
) -> Option<()> {
    let mut entries: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    entries.sort();
    for path in entries {
        let meta = std::fs::symlink_metadata(&path).ok()?;
        if meta.file_type().is_symlink() {
            return None;
        }
        if meta.is_dir() {
            collect_loose_refs_dir(repo, &path, seen, tips)?;
        } else if meta.is_file() {
            if let Some(oid) = resolve_head_file_to_commit(repo, &path)? {
                if seen.insert(oid) {
                    tips.push(oid);
                }
            }
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::git_reader::GitReader;
    use crate::engine::process::{spawn_labels_during, with_forced_spawn_failure_of};
    use crate::test_support::{git_in, git_stdout};

    fn init_trusted_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        git_in(dir.path(), &["init", "-q", "-b", "main"]);
        git_in(dir.path(), &["config", "commit.gpgsign", "false"]);
        git_in(dir.path(), &["config", "user.name", "Test"]);
        git_in(dir.path(), &["config", "user.email", "test@example.com"]);
        for i in 1..=4 {
            std::fs::write(dir.path().join("f.txt"), format!("line {i}\n")).unwrap();
            git_in(dir.path(), &["add", "-A"]);
            git_in(dir.path(), &["commit", "-q", "-m", &format!("commit {i}")]);
        }
        let path = dir.path().to_str().unwrap();
        let preview = crate::repository_trust::inspect(path).expect("inspect");
        crate::repository_trust::grant(path, &preview.identity, false).expect("trust");
        dir
    }

    #[test]
    fn topo_history_payload_matches_git_log_and_spawns_nothing() {
        let dir = init_trusted_repo();
        let p = dir.path();
        let path_str = p.to_str().unwrap();

        let (commits, labels) = spawn_labels_during(|| {
            GitReader::read_commit_history_paged(path_str, 0, 50, None, None, RefScope::All)
                .expect("read_commit_history_paged")
        });
        assert!(
            !labels.iter().any(|l| l.contains("log")),
            "expected 0 `git log` spawns, saw {labels:?}"
        );
        let expected_oids: Vec<String> =
            git_stdout(p, &["log", "--topo-order", "--all", "--format=%H"])
                .lines()
                .map(str::to_string)
                .collect();
        let actual_oids: Vec<String> = commits.iter().map(|c| c.id.clone()).collect();
        assert_eq!(actual_oids, expected_oids);
    }

    #[test]
    fn oversized_walk_falls_back_to_git_cli() {
        let dir = init_trusted_repo();
        let p = dir.path();
        let path_str = p.to_str().unwrap();

        with_max_walk_commits(2, || {
            let res = topo_history_payload(p, 0, 50, RefScope::All, usize::MAX)
                .expect("topo_history_payload");
            assert!(matches!(res, GixRead::Fallback("walk_cap_exceeded")));

            let (commits, labels) = spawn_labels_during(|| {
                GitReader::read_commit_history_paged(path_str, 0, 50, None, None, RefScope::All)
                    .expect("read_commit_history_paged fallback")
            });
            assert_eq!(commits.len(), 4);
            assert!(
                labels.iter().any(|l| l.contains("log")),
                "expected fallback to spawn `git log`, saw {labels:?}"
            );
        });
    }

    /// The page is whole or left to git: never a prefix passed off as a page.
    #[test]
    fn a_page_past_its_byte_cap_falls_back_to_git_cli() {
        let dir = init_trusted_repo();
        let p = dir.path();
        let read = |cap| topo_history_payload(p, 0, 50, RefScope::All, cap).expect("read");
        let GixRead::Value(page) = read(usize::MAX) else {
            panic!("an uncapped page is answered in-process");
        };
        assert!(matches!(read(page.len()), GixRead::Value(text) if text == page));
        assert!(matches!(
            read(page.len() - 1),
            GixRead::Fallback("output_cap")
        ));
    }

    /// A caller that leaves while the walk runs gets the cancellation, neither
    /// rows nor a fallback that would start a `git log` for nobody.
    #[test]
    fn a_walk_whose_caller_leaves_is_cancelled() {
        let dir = init_trusted_repo();
        let p = dir.path();
        let scope = read_cancel::ReadScope::open(Some("rc-gix-history"));
        let _in = scope.enter();
        let read = walk_log::with_hook(
            || {
                read_cancel::cancel("rc-gix-history");
            },
            || topo_history_payload(p, 0, 50, RefScope::All, usize::MAX),
        );
        assert!(read.is_err_and(|err| read_cancel::is_cancelled_error(&err)));
    }

    #[test]
    fn forced_failure_hook_routes_to_git_cli() {
        let dir = init_trusted_repo();
        let p = dir.path();

        with_forced_spawn_failure_of("log", || {
            let res = topo_history_payload(p, 0, 50, RefScope::All, usize::MAX)
                .expect("topo_history_payload");
            assert!(matches!(res, GixRead::Fallback("forced_spawn_failure")));
        });
    }
}
