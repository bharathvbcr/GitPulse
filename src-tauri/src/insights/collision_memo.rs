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
    collision_from_list_reading, empty_collisions, entity_collision, live_in, live_sessions,
    CollisionRisk, CollisionScope, PathsRead,
};
use crate::engine::process::read_cancel;
use crate::engine::worktree::{self, changed_paths_since, WorktreeInfo};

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
        let slot = self.slot_retaining(key, retain);
        // Held across the fill: a second caller for this key waits for the
        // first and then finds its answer, which is the single flight.
        let mut held = slot.held.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((at, value)) = held.as_ref() {
            let age = at.elapsed();
            if age < ttl {
                return (Ok(value.clone()), age);
            }
        }
        match fill() {
            // A fill made while this thread's own asker has left was formed
            // from reads that were refused or killed for that asker, not from
            // the repository: it answers the asker that is gone and nobody
            // else. The next caller of the key fills for itself.
            Ok(value) if read_cancel::current().is_some_and(|flag| flag.is_cancelled()) => {
                *held = None;
                (Ok(value), Duration::ZERO)
            }
            Ok(value) => {
                *held = Some((Instant::now(), value.clone()));
                (Ok(value), Duration::ZERO)
            }
            Err(error) => {
                *held = None;
                (Err(error), Duration::ZERO)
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

pub(crate) struct CollisionMemo {
    ttl: Duration,
    lists: Memo<Vec<WorktreeInfo>>,
    verdicts: Memo<entity_collision::EntityCollisionVerdict>,
}

impl CollisionMemo {
    pub(crate) fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            lists: Memo::new(MAX_LISTS),
            verdicts: Memo::new(MAX_VERDICTS),
        }
    }

    /// The collision scan for an edit of `focus` in `repo_path`, with the
    /// symbol verdict for `focus` attached when it is contended.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn risk_for_path(
        &self,
        repo_path: &str,
        focus: &str,
        observation: &live_sessions::Observation,
    ) -> MemoizedCollision {
        self.risk_for_path_with_observer(repo_path, focus, observation, None, None)
    }

    /// [`Self::risk_for_path`] with the capture timestamp of a reused
    /// `observation` and an optional fresh-scan callback invoked during
    /// positive collision re-verification.
    pub(crate) fn risk_for_path_with_observer(
        &self,
        repo_path: &str,
        focus: &str,
        observation: &live_sessions::Observation,
        obs_captured_at: Option<Instant>,
        refresh_observation: Option<&mut dyn FnMut() -> live_sessions::Observation>,
    ) -> MemoizedCollision {
        let key = memo_key(repo_path);
        let oldest = AtomicU64::new(0);
        let (mut risk, list_age) = self.assemble(&key, repo_path, focus, observation, &oldest, &[]);

        // A failure beside a listing served from memory may be the listing
        // itself being out of date. One scan from scratch settles it; a failure
        // that survives is real and is reported as it always was.
        if !risk.ok && list_age > Duration::ZERO {
            self.lists.forget(&key);
            risk = self
                .assemble(&key, repo_path, focus, observation, &oldest, &[])
                .0;
        }

        // A positive is re-read where it was found before it is believed, and
        // any cached session observation is replaced by an explicit fresh scan.
        let contended: Vec<String> = risk
            .items
            .iter()
            .filter(|item| item.path == focus)
            .flat_map(|item| item.worktrees.iter().map(|party| party.path.clone()))
            .collect();
        let has_positive = !contended.is_empty() || !risk.shared_worktrees.is_empty();
        let mut effective_obs_captured_at = obs_captured_at;
        if has_positive {
            let fresh_obs = if let Some(refresh) = refresh_observation {
                let candidate = refresh();
                let prev_had_ok = observation.iter().any(|k| k.ok);
                let fresh_has_ok = candidate.iter().any(|k| k.ok);
                if prev_had_ok && !fresh_has_ok {
                    // Do not let an all-error recheck erase previously
                    // observed live sessions; retain the initial observation
                    // and its capture timestamp.
                    None
                } else {
                    effective_obs_captured_at = None;
                    Some(candidate)
                }
            } else {
                None
            };
            let active_obs = fresh_obs.as_ref().unwrap_or(observation);
            risk = self
                .assemble(&key, repo_path, focus, active_obs, &oldest, &contended)
                .0;
        }
        if let Some(captured_at) = effective_obs_captured_at {
            oldest.fetch_max(captured_at.elapsed().as_millis() as u64, Ordering::Relaxed);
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
            let mut parties: Vec<&str> = item.worktrees.iter().map(|p| p.path.as_str()).collect();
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
        let ttl = self.ttl;
        self.lists.get_or_fill_retaining(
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
    ) -> (CollisionRisk, Duration) {
        let ttl = self.ttl;
        let (listed, list_age) = self.listing(key, repo_path);
        oldest.fetch_max(list_age.as_millis() as u64, Ordering::Relaxed);
        let list = match listed {
            Ok(list) => list,
            Err(error) => return (empty_collisions(error.into_message()), list_age),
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
        let live = live_in(observation, &list);
        (
            collision_from_list_reading(
                &list,
                &live,
                None,
                &read,
                CollisionScope {
                    focus: Some(focus),
                    involving: None,
                },
            ),
            list_age,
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
    let memo = shared();
    let (observation, obs_captured_at) = live_sessions::observe_within(memo.ttl);
    memo.risk_for_path_with_observer(
        repo_path,
        path,
        &observation,
        obs_captured_at,
        Some(&mut live_sessions::observe_fresh),
    )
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
    fn observation_age_is_reported_on_negative_and_refreshed_on_positive() {
        use crate::procguard::LockedSpawn;
        let repo = crate::test_support::git_repo();
        let wt_dir = repo
            .path()
            .parent()
            .unwrap()
            .join(format!("collision-memo-wt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&wt_dir);
        let add = std::process::Command::new("git")
            .args([
                "-C",
                &repo.path().to_string_lossy(),
                "worktree",
                "add",
                "-b",
                "collision-memo-test-branch",
                &wt_dir.to_string_lossy(),
            ])
            .output_locked()
            .expect("git worktree add");
        assert!(
            add.status.success(),
            "worktree add failed: {}",
            String::from_utf8_lossy(&add.stderr)
        );
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(wt_dir.clone());

        let memo = CollisionMemo::new(Duration::from_secs(30));
        let observation = Vec::new();
        let mut refreshes = 0usize;
        let negative = memo.risk_for_path_with_observer(
            &repo.path().to_string_lossy(),
            "shared.txt",
            &observation,
            Instant::now().checked_sub(Duration::from_millis(850)),
            Some(&mut || {
                refreshes += 1;
                Vec::new()
            }),
        );
        assert!(negative.risk.ok);
        assert_eq!(
            refreshes, 0,
            "negative collision must not trigger a fresh session scan"
        );
        assert!(
            negative.age_ms >= 850,
            "negative collision age_ms must reflect observation age, got {}",
            negative.age_ms
        );

        // Positive case: a fresh repo + linked worktree where both dirty `shared.txt`.
        let pos_repo = crate::test_support::git_repo();
        let pos_wt_dir = pos_repo
            .path()
            .parent()
            .unwrap()
            .join(format!("collision-memo-pos-wt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&pos_wt_dir);
        let pos_add = std::process::Command::new("git")
            .args([
                "-C",
                &pos_repo.path().to_string_lossy(),
                "worktree",
                "add",
                "-b",
                "collision-memo-pos-branch",
                &pos_wt_dir.to_string_lossy(),
            ])
            .output_locked()
            .expect("git worktree add");
        assert!(
            pos_add.status.success(),
            "worktree add failed: {}",
            String::from_utf8_lossy(&pos_add.stderr)
        );
        let _pos_cleanup = Cleanup(pos_wt_dir.clone());
        std::fs::write(pos_repo.path().join("shared.txt"), "main edit\n").unwrap();
        std::fs::write(pos_wt_dir.join("shared.txt"), "wt edit\n").unwrap();

        let pos_memo = CollisionMemo::new(Duration::from_secs(30));
        let positive = pos_memo.risk_for_path_with_observer(
            &pos_repo.path().to_string_lossy(),
            "shared.txt",
            &observation,
            Instant::now().checked_sub(Duration::from_millis(850)),
            Some(&mut || {
                refreshes += 1;
                Vec::new()
            }),
        );
        assert!(positive.risk.ok);
        assert!(
            positive
                .risk
                .items
                .iter()
                .any(|item| item.path == "shared.txt" && item.worktrees.len() >= 2),
            "contended file must report a multi-worktree collision: {:?}",
            positive.risk.items
        );
        assert_eq!(
            refreshes, 1,
            "positive collision re-verification must run a fresh session scan"
        );
    }
}
