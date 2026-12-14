//! The collision scan, remembered for a few seconds.
//!
//! `gitpulse-hook collision-guard` runs as a fresh process on every Edit and
//! Write, and each run read `git worktree list` and then `git status` in every
//! worktree of the repository. With a dozen agent worktrees that is a dozen
//! `git` children per edit, from a process that can keep nothing between calls;
//! on 2026-10-17 that fan-out was most of the exec traffic that saturated
//! syspolicyd (every exec is checked). The running app answers instead
//! ([`crate::hooks::serve_collision`]), and it can remember: this is the
//! memory.
//!
//! What is remembered, and what is not:
//!
//! - The worktree listing is kept for [`TTL`], and each worktree's changed-path
//!   read is accepted from the worktree's shared status cell
//!   ([`worktree::read_status_since`]) when it began within [`TTL`]. Nothing
//!   cheaper can stamp them: a sibling's unstaged edit moves neither its index
//!   nor its HEAD, so (unlike `ref_cache`'s ref listings) there is no file to
//!   compare, and the age is the whole invalidation rule. The cell is the one
//!   owner of the read: the memo keeps none of its own, and a read the app's
//!   listing or snapshot just made serves the hook too.
//! - **A read that failed is never kept**, and a failure seen while the listing
//!   came from memory throws the listing away and scans once more: a worktree
//!   removed in the last [`TTL`] must not leave the notice "1 worktree could
//!   not be read" behind.
//! - **A positive is never served from memory.** A scan that finds the edited
//!   file dirty in another worktree is re-read in exactly the worktrees it
//!   names before it is believed. `collision-guard` turns a positive into an
//!   `ask`, which a headless agent's host turns into a deny; a stale claim that
//!   another worktree "already has uncommitted changes" would block an edit on
//!   evidence that no longer holds. The re-read costs one `status` per named
//!   worktree, and only for a file that really is contended. The symbol
//!   verdict that refines that positive (shared symbol or disjoint symbols; a
//!   DevMap open and two diffs per worktree) is kept for [`TTL`] while the
//!   same worktrees are the parties: a hunk that moved in the last few seconds
//!   can leave it one verdict behind, the file-level claim never.
//! - What a *negative* answer can have missed is bounded by [`TTL`]: a sibling
//!   that dirtied the same file in the last few seconds. The unmemoized scan
//!   has the same blind spot over the scan's own duration (the sibling can edit
//!   a moment after it was read), so the memo widens a window that already
//!   existed rather than opening one, and the age is reported in the reply so
//!   the hook can refuse an answer older than it was promised.
//! - Concurrent callers for one worktree share one read: the cell holds one
//!   read at a time, so a burst of hooks costs one scan, not one each.

use crate::ipc_error::CommandError;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::{
    collision_from_list_reading_with_committed, empty_collisions, entity_collision, live_in,
    live_sessions, read_committed_diffs_batch, CollisionRisk, CollisionScope, CommittedDiffEntry,
    PathsRead,
};
use crate::engine::git_writer::is_full_oid;
use crate::engine::process::read_cancel;
use crate::engine::worktree::{self, changed_paths_since, WorktreeInfo};
use std::path::Path;

/// How long a listing or a worktree's changed paths are served from memory.
///
/// Short on purpose: dirty state has no stamp (see the module note), so this is
/// the longest a sibling's new edit can go unseen by a *negative* answer.
/// `ref_cache`'s 60 s is right for ref listings and far too long for this.
pub const TTL: Duration = Duration::from_secs(5);

/// Repositories whose listing is kept at once when no changed-path read from
/// that listing is still cached. A listing is not dropped while one of its
/// worktrees still has a status read in the shared cell younger than [`TTL`]:
/// the next scan would pay for `git worktree list` and find `git status`
/// already remembered. Those listings may outgrow this cap, and they become
/// eligible again when the read expires or the cell evicts it
/// ([`worktree::STATUS_CELL_CAP`]), so the extra listings stay within the
/// cell's own bound.
const MAX_LISTS: usize = 32;
/// Symbol verdicts kept at once.
const MAX_VERDICTS: usize = 128;
/// Immutable `(base_oid, head_oid)` committed diff sets kept at once.
const MAX_COMMITTED_DIFFS: usize = 256;

/// A collision scan and how old the oldest part of it was.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoizedCollision {
    pub risk: CollisionRisk,
    /// Age in milliseconds of the oldest read the answer was assembled from;
    /// 0 when everything was read for this call.
    pub age_ms: u64,
}

struct Slot<T> {
    held: Mutex<Option<(Instant, T)>>,
}

/// Each key's slot and the tick it was last asked for at.
type Slots<T> = HashMap<String, (u64, Arc<Slot<T>>)>;

/// Keyed answers that expire by age, filled one caller at a time per key.
struct Memo<T> {
    cap: usize,
    slots: Mutex<Slots<T>>,
    touched: AtomicU64,
}

impl<T: Clone> Memo<T> {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            slots: Mutex::new(HashMap::new()),
            touched: AtomicU64::new(0),
        }
    }

    /// The slot for `key`. A cached value for which `retain` is true is not
    /// the eviction victim. When every other slot is retained the map grows
    /// past `cap` instead of dropping one that is still in use.
    fn slot_retaining(&self, key: &str, retain: impl Fn(&T) -> bool) -> Arc<Slot<T>> {
        let tick = self.touched.fetch_add(1, Ordering::Relaxed);
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((last, slot)) = slots.get_mut(key) {
            *last = tick;
            return Arc::clone(slot);
        }
        if slots.len() >= self.cap {
            let mut victim: Option<(String, u64)> = None;
            for (other, (last, slot)) in slots.iter() {
                if other == key {
                    continue;
                }
                let keep = match slot.held.try_lock() {
                    Ok(held) => match held.as_ref() {
                        Some((_, value)) => retain(value),
                        None => false,
                    },
                    // A fill in progress is still in use.
                    Err(TryLockError::WouldBlock) => true,
                    Err(TryLockError::Poisoned(poisoned)) => match poisoned.into_inner().as_ref() {
                        Some((_, value)) => retain(value),
                        None => false,
                    },
                };
                if keep {
                    continue;
                }
                match &victim {
                    Some((_, oldest)) if last >= oldest => {}
                    _ => victim = Some((other.clone(), *last)),
                }
            }
            if let Some((stale, _)) = victim {
                slots.remove(&stale);
            }
        }
        let slot = Arc::new(Slot {
            held: Mutex::new(None),
        });
        slots.insert(key.to_string(), (tick, Arc::clone(&slot)));
        slot
    }

    /// The kept answer while it is younger than `ttl`, else `fill`'s, which is
    /// kept only when it succeeded and its asker had not left while it ran. Returns the answer's age: zero when `fill`
    /// ran.
    fn get_or_fill(
        &self,
        key: &str,
        ttl: Duration,
        fill: impl FnOnce() -> Result<T, CommandError>,
    ) -> (Result<T, CommandError>, Duration) {
        self.get_or_fill_retaining(key, ttl, fill, |_| false)
    }

    fn get_or_fill_retaining(
        &self,
        key: &str,
        ttl: Duration,
        fill: impl FnOnce() -> Result<T, CommandError>,
        retain: impl Fn(&T) -> bool,
    ) -> (Result<T, CommandError>, Duration) {
        let (result, age, _) = self.get_or_fill_retaining_hit(key, ttl, fill, retain);
        (result, age)
    }

    fn get_or_fill_retaining_hit(
        &self,
        key: &str,
        ttl: Duration,
        fill: impl FnOnce() -> Result<T, CommandError>,
        retain: impl Fn(&T) -> bool,
    ) -> (Result<T, CommandError>, Duration, bool) {
        let slot = self.slot_retaining(key, retain);
        // Held across the fill: a second caller for this key waits for the
        // first and then finds its answer, which is the single flight.
        let mut held = slot.held.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((at, value)) = held.as_ref() {
            let age = at.elapsed();
            if age < ttl {
                return (Ok(value.clone()), age, true);
            }
        }
        match fill() {
            // A fill made while this thread's own asker has left was formed
            // from reads that were refused or killed for that asker, not from
            // the repository: it answers the asker that is gone and nobody
            // else. The next caller of the key fills for itself.
            Ok(value) if read_cancel::current().is_some_and(|flag| flag.is_cancelled()) => {
                *held = None;
                (Ok(value), Duration::ZERO, false)
            }
            Ok(value) => {
                *held = Some((Instant::now(), value.clone()));
                (Ok(value), Duration::ZERO, false)
            }
            Err(error) => {
                *held = None;
                (Err(error), Duration::ZERO, false)
            }
        }
    }

    fn forget(&self, key: &str) {
        let slot = self
            .slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
            .map(|(_, slot)| Arc::clone(slot));
        if let Some(slot) = slot {
            *slot.held.lock().unwrap_or_else(PoisonError::into_inner) = None;
        }
    }
}

/// Bounded LRU cache of immutable committed diff path sets keyed by
/// `(base_oid, head_oid)`. Entries never expire on a wall-clock TTL because
/// Git commit OIDs are content-addressed and immutable.
struct OidDiffCache {
    cap: usize,
    entries: Mutex<HashMap<(String, String), (u64, CommittedDiffEntry)>>,
    touched: AtomicU64,
}

impl OidDiffCache {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            entries: Mutex::new(HashMap::new()),
            touched: AtomicU64::new(0),
        }
    }

    fn get_batch(
        &self,
        repo: &Path,
        base_oid: &str,
        heads: &[String],
        deadline: Option<&worktree::ScanDeadline>,
    ) -> Result<HashMap<String, CommittedDiffEntry>, CommandError> {
        let mut out: HashMap<String, CommittedDiffEntry> = HashMap::new();
        let mut misses: Vec<String> = Vec::new();
        {
            let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
            for head in heads {
                if head == base_oid || !is_full_oid(head) || out.contains_key(head) {
                    continue;
                }
                let key = (base_oid.to_string(), head.clone());
                if let Some((last, entry)) = entries.get_mut(&key) {
                    *last = self.touched.fetch_add(1, Ordering::Relaxed);
                    out.insert(head.clone(), entry.clone());
                } else if !misses.iter().any(|m| m == head) {
                    misses.push(head.clone());
                }
            }
        }

        if misses.is_empty() {
            return Ok(out);
        }

        let fetched = read_committed_diffs_batch(repo, base_oid, &misses, deadline)?;
        let cancelled = read_cancel::current().is_some_and(|flag| flag.is_cancelled());
        if !cancelled {
            let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
            for (head, entry) in &fetched {
                let key = (base_oid.to_string(), head.clone());
                let tick = self.touched.fetch_add(1, Ordering::Relaxed);
                if !entries.contains_key(&key) && entries.len() >= self.cap && self.cap > 0 {
                    if let Some(victim) = entries
                        .iter()
                        .min_by_key(|(_, (last, _))| *last)
                        .map(|(k, _)| k.clone())
                    {
                        entries.remove(&victim);
                    }
                }
                if self.cap > 0 {
                    entries.insert(key, (tick, entry.clone()));
                }
            }
        }
        out.extend(fetched);
        Ok(out)
    }
}

pub(crate) struct CollisionMemo {
    ttl: Duration,
    lists: Memo<Vec<WorktreeInfo>>,
    verdicts: Memo<entity_collision::EntityCollisionVerdict>,
    committed_diffs: OidDiffCache,
}

impl CollisionMemo {
    pub(crate) fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            lists: Memo::new(MAX_LISTS),
            verdicts: Memo::new(MAX_VERDICTS),
            committed_diffs: OidDiffCache::new(MAX_COMMITTED_DIFFS),
        }
    }

    /// The collision scan for an edit of `focus` in `repo_path`, with the
    /// symbol verdict for `focus` attached when it is contended.
    pub(crate) fn risk_for_path(
        &self,
        repo_path: &str,
        focus: &str,
        observation: &live_sessions::Observation,
    ) -> MemoizedCollision {
        let key = memo_key(repo_path);
        let oldest = AtomicU64::new(0);
        let (mut risk, mut list_age, mut list_from_cache) =
            self.assemble(&key, repo_path, focus, observation, &oldest, &[]);

        // A failure beside a listing served from memory may be the listing
        // itself being out of date. One scan from scratch settles it; a failure
        // that survives is real and is reported as it always was.
        if !risk.ok && (list_age > Duration::ZERO || list_from_cache) {
            self.lists.forget(&key);
            let rerun = self.assemble(&key, repo_path, focus, observation, &oldest, &[]);
            risk = rerun.0;
            list_age = rerun.1;
            list_from_cache = rerun.2;
        }

        // A positive is re-read where it was found before it is believed.
        let contended: Vec<String> = risk
            .items
            .iter()
            .filter(|item| item.path == focus)
            .flat_map(|item| item.worktrees.iter().map(|party| party.path.clone()))
            .collect();
        if !contended.is_empty() {
            let has_committed_contention = risk.items.iter().any(|item| {
                item.path == focus
                    && item
                        .worktrees
                        .iter()
                        .any(|party| party.state.has_committed())
            });
            // A committed collision depends on each contended worktree's HEAD
            // OID from the worktree listing. If that listing came from memory,
            // refresh it before returning a positive so a freshly reset or
            // rebased branch never triggers a stale warning.
            if has_committed_contention && (list_from_cache || list_age > Duration::ZERO) {
                self.lists.forget(&key);
            }
            risk = self
                .assemble(&key, repo_path, focus, observation, &oldest, &contended)
                .0;
        }

        // The symbol verdict costs a DevMap open and two diffs per party. The
        // file-level positive above was just re-read, so what is kept here is
        // only the refinement of it (shared symbol, or disjoint symbols), and
        // only while the same worktrees are the parties.
        if let Some(item) = risk
            .items
            .iter_mut()
            .find(|item| item.path == focus && item.worktrees.len() > 1)
        {
            let mut parties: Vec<String> = item
                .worktrees
                .iter()
                .map(|p| format!("{}:{:?}", p.path, p.state))
                .collect();
            parties.sort_unstable();
            let verdict_key = format!("{key}\0{focus}\0{}", parties.join("\0"));
            let (verdict, age) = self.verdicts.get_or_fill(&verdict_key, self.ttl, || {
                entity_collision::try_classify_overlapping_path(item)
            });
            oldest.fetch_max(age.as_millis() as u64, Ordering::Relaxed);
            item.entity = verdict.ok();
        }

        MemoizedCollision {
            risk,
            age_ms: oldest.load(Ordering::Relaxed),
        }
    }

    /// The worktree listing of `repo_path` (`key` is its canonical path) and
    /// its age: from memory while younger than the TTL, else read now. The
    /// one owner of the listing memo, for the collision scan and the insights
    /// facets alike. A memory hit skips the listing's own trust check, so a
    /// caller that answers a peer validates the repository first.
    pub(super) fn listing(
        &self,
        key: &str,
        repo_path: &str,
    ) -> (Result<Vec<WorktreeInfo>, CommandError>, Duration) {
        let (listed, age, _) = self.listing_with_hit(key, repo_path);
        (listed, age)
    }

    fn listing_with_hit(
        &self,
        key: &str,
        repo_path: &str,
    ) -> (Result<Vec<WorktreeInfo>, CommandError>, Duration, bool) {
        let ttl = self.ttl;
        self.lists.get_or_fill_retaining_hit(
            key,
            ttl,
            || worktree::list_worktrees_lite(repo_path),
            |list| {
                list.iter().any(|wt| {
                    worktree::status_age(std::path::Path::new(&wt.path))
                        .is_some_and(|age| age < ttl)
                })
            },
        )
    }

    /// Throws the kept listing of `key` away.
    pub(super) fn forget_listing(&self, key: &str) {
        self.lists.forget(key);
    }

    fn assemble(
        &self,
        key: &str,
        repo_path: &str,
        focus: &str,
        observation: &live_sessions::Observation,
        oldest: &AtomicU64,
        refresh: &[String],
    ) -> (CollisionRisk, Duration, bool) {
        let ttl = self.ttl;
        let (listed, list_age, list_from_cache) = self.listing_with_hit(key, repo_path);
        oldest.fetch_max(list_age.as_millis() as u64, Ordering::Relaxed);
        let list = match listed {
            Ok(list) => list,
            Err(error) => {
                return (
                    empty_collisions(error.into_message()),
                    list_age,
                    list_from_cache,
                )
            }
        };
        let read = |path: &str, _deadline: Option<&worktree::ScanDeadline>| -> PathsRead {
            // No deadline: a shared read must not end at one caller's clock.
            // A worktree named in `refresh` is read for this call, whatever the
            // cell holds.
            // Any other worktree may be answered from a kept read its live
            // watch vouches for (no event since it was read); a named one is
            // always a real read.
            let now = Instant::now();
            let read = if refresh.iter().any(|named| named == path) {
                read_cancel::without_reuse(|| changed_paths_since(path, None, now))?
            } else {
                let not_before = now.checked_sub(ttl).unwrap_or(now);
                read_cancel::with_reuse_unchanged(|| changed_paths_since(path, None, not_before))?
            };
            oldest.fetch_max(read.age.as_millis() as u64, Ordering::Relaxed);
            let mut paths = read.paths;
            crate::engine::worktree::fold_status_paths_for_focus(
                std::path::Path::new(path),
                focus,
                &mut paths,
            );
            Ok((paths, read.truncated))
        };
        let read_committed =
            |repo: &Path,
             base_oid: &str,
             heads: &[String],
             deadline: Option<&worktree::ScanDeadline>| {
                self.committed_diffs
                    .get_batch(repo, base_oid, heads, deadline)
            };
        let live = live_in(observation, &list);
        (
            collision_from_list_reading_with_committed(
                &list,
                &live,
                None,
                &read,
                &read_committed,
                CollisionScope {
                    focus: Some(focus),
                    involving: None,
                },
            ),
            list_age,
            list_from_cache,
        )
    }
}

/// The key a repository's memory is kept under: its common git directory when
/// trusted (so linked worktrees share the family's listing memo), or its
/// canonical path otherwise. Trust is validated before resolving the common
/// directory so an untrusted path cannot collide with a trusted slot.
pub(super) fn memo_key(repo_path: &str) -> String {
    if let Ok(repo) = crate::engine::git_cli::validate_repo_git_safe(repo_path) {
        if let Ok(common) = crate::engine::git_cli::resolve_git_common_dir(&repo) {
            return common.to_string_lossy().into_owned();
        }
        return repo.to_string_lossy().into_owned();
    }
    std::fs::canonicalize(repo_path)
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| repo_path.to_string())
}

pub(super) fn shared() -> &'static CollisionMemo {
    static MEMO: OnceLock<CollisionMemo> = OnceLock::new();
    MEMO.get_or_init(|| CollisionMemo::new(TTL))
}

/// [`super::collision_for_path`], answered from the app's memory where it
/// is young enough. Only the running app calls this: a hook process has no
/// memory between calls, so for it this would be the unmemoized scan.
pub fn collision_for_path_memoized(repo_path: &str, path: &str) -> MemoizedCollision {
    shared().risk_for_path(repo_path, path, &live_sessions::observe())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kept_answer_is_served_until_it_is_old_and_a_failure_is_never_kept() {
        let memo: Memo<u32> = Memo::new(4);
        let fills = std::cell::Cell::new(0u32);
        let fill = |value: Result<u32, String>| {
            fills.set(fills.get() + 1);
            value
        };
        let ttl = Duration::from_secs(60);

        assert_eq!(
            memo.get_or_fill("a", ttl, || fill(Ok(1)).map_err(CommandError::from))
                .0,
            Ok(1)
        );
        let (again, age) = memo.get_or_fill("a", ttl, || fill(Ok(2)).map_err(CommandError::from));
        assert_eq!(again, Ok(1), "served from memory");
        assert!(age < ttl);
        assert_eq!(fills.get(), 1);

        // Past its age it is read again.
        assert_eq!(
            memo.get_or_fill("a", Duration::ZERO, || fill(Ok(3))
                .map_err(CommandError::from))
                .0,
            Ok(3)
        );

        // A failure is returned, not kept, and drops what was there.
        assert!(memo
            .get_or_fill("a", Duration::ZERO, || fill(Err("x".into()))
                .map_err(CommandError::from))
            .0
            .is_err());
        assert_eq!(
            memo.get_or_fill("a", ttl, || fill(Ok(4)).map_err(CommandError::from))
                .0,
            Ok(4)
        );

        memo.forget("a");
        assert_eq!(
            memo.get_or_fill("a", ttl, || fill(Ok(5)).map_err(CommandError::from))
                .0,
            Ok(5)
        );
    }

    /// A fill made while the asker's own flag is set is returned to that asker
    /// and kept for nobody: the next caller fills for itself.
    #[test]
    fn a_fill_made_after_its_asker_left_is_not_kept() {
        use crate::engine::process::read_cancel::{enter, ReadCancel};
        let memo: Memo<u32> = Memo::new(4);
        let ttl = Duration::from_secs(60);
        let cancel = ReadCancel::new();
        {
            let _asker = enter(Some(&cancel));
            cancel.cancel();
            assert_eq!(memo.get_or_fill("a", ttl, || Ok(1)).0, Ok(1));
        }
        let (next, age) = memo.get_or_fill("a", ttl, || Ok(2));
        assert_eq!(next, Ok(2), "the cancelled fill was served");
        assert_eq!(age, Duration::ZERO);
        assert_eq!(memo.get_or_fill("a", ttl, || Ok(3)).0, Ok(2), "kept");
    }

    /// One repository past the old listing cap, each with its status read still
    /// inside the shared cell cap. The pre-fix LRU dropped the first listing and the
    /// next read spawned `git worktree list` while `git status` stayed cached.
    #[test]
    fn a_listing_survives_past_the_old_cap_while_its_status_read_is_cached() {
        let memo = CollisionMemo::new(Duration::from_secs(30));
        let observation = Vec::new();
        let kept = crate::test_support::git_repo();
        let kept_path = kept.path().to_path_buf();
        memo.risk_for_path(&kept_path.to_string_lossy(), "src/planned.rs", &observation);

        let others: Vec<_> = (0..MAX_LISTS)
            .map(|_| crate::test_support::git_repo())
            .collect();
        assert!(
            1 + others.len() > MAX_LISTS && others.len() < worktree::STATUS_CELL_CAP,
            "the status cache still has room"
        );
        for other in &others {
            memo.risk_for_path(
                &other.path().to_string_lossy(),
                "src/planned.rs",
                &observation,
            );
        }

        let before = crate::engine::process::spawn_log::spawns_in(&kept_path);
        memo.risk_for_path(&kept_path.to_string_lossy(), "src/planned.rs", &observation);
        let after = crate::engine::process::spawn_log::spawns_in(&kept_path);
        assert!(
            after.len() >= before.len(),
            "spawn log dropped {kept_path:?}; cannot prove the listing was kept"
        );
        let spawned = &after[before.len()..];
        let worktree_list = spawned
            .iter()
            .filter(|argv| argv.iter().any(|arg| arg == "worktree"))
            .count();
        assert_eq!(worktree_list, 0, "listing refill: {spawned:?}");
    }

    #[test]
    fn the_memo_is_bounded_and_drops_the_key_asked_for_longest_ago() {
        let memo: Memo<u32> = Memo::new(2);
        let ttl = Duration::from_secs(60);
        let _ = memo.get_or_fill("old", ttl, || Ok(1));
        let _ = memo.get_or_fill("mid", ttl, || Ok(2));
        let _ = memo.get_or_fill("old", ttl, || Ok(9)); // touch: "mid" is now the stale one
        let _ = memo.get_or_fill("new", ttl, || Ok(3));
        assert_eq!(memo.slots.lock().unwrap().len(), 2);
        assert_eq!(memo.get_or_fill("old", ttl, || Ok(7)).0, Ok(1), "kept");
        assert_eq!(memo.get_or_fill("mid", ttl, || Ok(8)).0, Ok(8), "evicted");
    }

    #[test]
    fn concurrent_callers_for_one_key_share_one_fill() {
        let memo: Arc<Memo<u32>> = Arc::new(Memo::new(4));
        let fills = Arc::new(AtomicU64::new(0));
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let (memo, fills) = (Arc::clone(&memo), Arc::clone(&fills));
                std::thread::spawn(move || {
                    memo.get_or_fill("k", Duration::from_secs(60), || {
                        fills.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(30));
                        Ok(1)
                    })
                    .0
                })
            })
            .collect();
        for worker in workers {
            assert_eq!(worker.join().unwrap(), Ok(1));
        }
        assert_eq!(fills.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn committed_diff_cache_reuses_unchanged_oids_invalidates_on_change_and_rereads_positives() {
        use crate::test_support::{git_in, git_repo, trust_repo, write};

        let main = git_repo();
        let root = main.path().canonicalize().unwrap();
        write(&root, "foo.rs", "fn foo() {}\n");
        write(&root, "bar.rs", "fn bar() {}\n");
        git_in(&root, &["add", "."]);
        git_in(&root, &["commit", "-q", "-m", "seed"]);

        let parent = tempfile::tempdir().unwrap();
        let wt_a = parent.path().join("wt-a");
        worktree::add_worktree(
            root.to_str().unwrap(),
            wt_a.to_str().unwrap(),
            Some("feat/a"),
            Some("main"),
            false,
        )
        .expect("add wt_a");
        trust_repo(&wt_a);

        // Commit a change to foo.rs in wt_a.
        write(&wt_a, "foo.rs", "fn foo() { /* committed */ }\n");
        git_in(&wt_a, &["add", "foo.rs"]);
        git_in(&wt_a, &["commit", "-q", "-m", "edit foo"]);

        let memo = CollisionMemo::new(Duration::from_secs(30));
        let observation = Vec::new();
        let repo_str = root.to_str().unwrap();

        // First call populates the OID diff cache and reports foo.rs as Committed.
        let first = memo.risk_for_path(repo_str, "foo.rs", &observation);
        assert!(first.risk.ok, "{first:?}");
        assert!(
            first.risk.items.iter().any(|item| item.path == "foo.rs"
                && item
                    .worktrees
                    .iter()
                    .any(|p| p.state == super::super::CollisionHoldState::Committed)),
            "expected committed collision on foo.rs: {first:?}"
        );

        // Even after forgetting the worktree listing (simulating expiry past the 5s TTL),
        // unchanged (base_oid, head_oid) must reuse the OID cache with ZERO git diff-tree spawns.
        let key = memo_key(repo_str);
        memo.forget_listing(&key);
        let before = crate::engine::process::spawn_log::spawns_in(&root);
        let second = memo.risk_for_path(repo_str, "foo.rs", &observation);
        let after = crate::engine::process::spawn_log::spawns_in(&root);
        assert!(after.len() >= before.len());
        let diff_tree_count = after[before.len()..]
            .iter()
            .filter(|argv| argv.iter().any(|arg| arg == "diff-tree"))
            .count();
        assert_eq!(
            diff_tree_count,
            0,
            "unchanged (base_oid, head_oid) must reuse OID cache: {:?}",
            &after[before.len()..]
        );
        assert!(second.risk.items.iter().any(|item| item.path == "foo.rs"));

        // A new commit in wt_a changes head_oid and invalidates immediately.
        write(&wt_a, "bar.rs", "fn bar() { /* committed */ }\n");
        git_in(&wt_a, &["add", "bar.rs"]);
        git_in(&wt_a, &["commit", "-q", "-m", "edit bar"]);
        memo.forget_listing(&key);
        let before = crate::engine::process::spawn_log::spawns_in(&root);
        let third = memo.risk_for_path(repo_str, "bar.rs", &observation);
        let after = crate::engine::process::spawn_log::spawns_in(&root);
        let diff_tree_count = after[before.len()..]
            .iter()
            .filter(|argv| argv.iter().any(|arg| arg == "diff-tree"))
            .count();
        assert_eq!(
            diff_tree_count,
            1,
            "new head_oid must trigger exactly one diff-tree: {:?}",
            &after[before.len()..]
        );
        assert!(third.risk.items.iter().any(|item| item.path == "bar.rs"));

        // Positive re-read guarantee: reset wt_a back to main WITHOUT forgetting the listing.
        // `risk_for_path` must refresh the cached listing/HEAD before returning a positive
        // committed collision, so no stale warning is emitted.
        git_in(&wt_a, &["reset", "--hard", "main"]);
        let fourth = memo.risk_for_path(repo_str, "foo.rs", &observation);
        assert!(fourth.risk.ok, "{fourth:?}");
        assert!(
            fourth.risk.items.is_empty(),
            "positive re-read must clear stale committed collision after reset: {fourth:?}"
        );
    }
}
