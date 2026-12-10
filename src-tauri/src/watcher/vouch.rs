//! A live watch's word about a worktree, for the engine's status cell.
//!
//! The status cell (`engine::worktree::status_cell`) keeps one `git status` of
//! each worktree for every reader in the process. A caller that opted in
//! ([`crate::engine::process::read_cancel::with_reuse_unchanged`]) may be
//! handed that kept read with no new read when the watch on the worktree says
//! nothing at all has happened since the read began. This module is how the
//! cell finds that watch and asks it; every rule it asks by is
//! [`super::skip::PollSkip`]'s, unchanged (see that module).
//!
//! Only watcher states the app installed are consulted ([`install`]): the tab
//! watches and the scan watches ([`super::scan_watch`]). A process with none
//! (`waylode-mcp`, hooks, headless, every unit test that installs nothing)
//! finds no voucher and reads exactly as before. A session is found only once
//! its native stream was registered (its filter is published after the stream
//! starts), so no read is kept under a watch that could not yet see an event.

use super::filter::EventFilter;
use super::WatcherState;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Instant;

/// Shared map of canonical directory paths to live recursive directory-watch
/// filters (used for `<common>`, `<git_dir>`, and the persistent trust store).
pub(crate) type DirWatchMap = Arc<Mutex<HashMap<PathBuf, Arc<EventFilter>>>>;

/// The watcher states whose sessions may vouch: at most the app's tab watches
/// and its scan watches.
fn installed() -> &'static Mutex<Vec<WatcherState>> {
    static INSTALLED: OnceLock<Mutex<Vec<WatcherState>>> = OnceLock::new();
    INSTALLED.get_or_init(|| Mutex::new(Vec::new()))
}

/// Installed lightweight recursive directory watches (from [`super::scan_watch`]).
fn installed_dir_watches() -> &'static Mutex<Vec<DirWatchMap>> {
    static DIR_WATCHES: OnceLock<Mutex<Vec<DirWatchMap>>> = OnceLock::new();
    DIR_WATCHES.get_or_init(|| Mutex::new(Vec::new()))
}

/// Lets `state`'s live watches vouch for the worktrees they cover. Installing
/// the same state twice is a no-op.
pub(crate) fn install(state: &WatcherState) {
    let mut installed = installed().lock().unwrap_or_else(PoisonError::into_inner);
    if !installed
        .iter()
        .any(|known| Arc::ptr_eq(&known.sessions, &state.sessions))
    {
        installed.push(state.clone());
    }
}

/// Lets `watches`'s live recursive directory watches vouch for the directories
/// (and subtrees) they cover. Installing the same map twice is a no-op.
pub(crate) fn install_dir_watches(watches: &DirWatchMap) {
    let mut installed = installed_dir_watches()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if !installed.iter().any(|known| Arc::ptr_eq(known, watches)) {
        installed.push(Arc::clone(watches));
    }
}

/// The live watch on one worktree root, as the status cell holds it.
#[derive(Clone)]
pub(crate) struct Voucher(Arc<EventFilter>);

impl std::fmt::Debug for Voucher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Voucher")
    }
}

/// The recursive watch whose root is `canonical` (a canonical worktree path),
/// if a live one exists. Non-recursive watches (Linux, Windows) never vouch.
pub(crate) fn voucher_for(canonical: &Path) -> Option<Voucher> {
    #[cfg(test)]
    if let Some(filter) = test_seam::armed(canonical) {
        return filter.recursive().then_some(Voucher(filter));
    }
    let key = canonical.to_string_lossy();
    let states = installed()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    states
        .iter()
        .find_map(|state| state.filter_for(&key).filter(|filter| filter.recursive()))
        .map(Voucher)
}

/// A live recursive watch covering `canonical` (either rooted at `canonical`
/// itself, or an unnarrowed recursive directory watch on a component-wise
/// ancestor of `canonical`, such as `<common>` covering
/// `<common>/worktrees/<name>`). Non-recursive watches never vouch.
pub(crate) fn voucher_covering(canonical: &Path) -> Option<Voucher> {
    #[cfg(test)]
    if let Some(filter) = test_seam::armed_covering(canonical) {
        return filter.recursive().then_some(Voucher(filter));
    }
    let dir_maps = installed_dir_watches()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    // 1. Exact match in lightweight recursive directory watches.
    for map in &dir_maps {
        if let Some(filter) = map
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(canonical)
            .filter(|filter| filter.recursive())
            .cloned()
        {
            return Some(Voucher(filter));
        }
    }
    // 2. Exact match in tab or scan worktree watches.
    if let Some(voucher) = voucher_for(canonical) {
        return Some(voucher);
    }
    // 3. Ancestor match in unnarrowed recursive directory watches (e.g.
    //    `<common>` covering `<common>/worktrees/<name>`).
    for ancestor in canonical.ancestors().skip(1) {
        for map in &dir_maps {
            if let Some(filter) = map
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(ancestor)
                .filter(|filter| filter.recursive() && filter.excluded().is_empty())
                .cloned()
            {
                return Some(Voucher(filter));
            }
        }
    }
    None
}

impl Voucher {
    /// The epoch a read starting now is kept under; `None` when the watch
    /// vouches for nothing.
    pub(crate) fn cover(&self, now: Instant) -> Option<u64> {
        self.0.skip().cover_for_cell(now)
    }

    /// The epoch a trust admission starting now may be keyed under; `None`
    /// when the watch is non-recursive, ended, moved, overflowed, suspect, or
    /// convicted.
    pub(crate) fn trust_epoch(&self, now: Instant) -> Option<u64> {
        self.0.skip().trust_epoch(now)
    }

    /// Whether a trust admission cached under `epoch` is still vouched for at
    /// `now` (exact epoch match, live stream, no overflow/suspicion/conviction).
    pub(crate) fn vouches_trust(&self, epoch: u64, now: Instant) -> bool {
        self.0.skip().vouch_trust(epoch, now)
    }

    /// Whether the read kept under `epoch`, really read at `read_at`, is still
    /// the worktree's status at `now`. A conviction this decides widens a
    /// narrowed watch, as the poll's does.
    pub(crate) fn vouches(&self, epoch: u64, read_at: Instant, now: Instant) -> bool {
        let vouched = self.0.skip().vouch_for_cell(epoch, read_at, now);
        self.0.note_conviction();
        vouched
    }

    /// See [`super::skip::PollSkip::witness_cell_read`].
    pub(crate) fn witness(&self, previous: u64, epoch: u64, same: bool, now: Instant) {
        self.0.skip().witness_cell_read(previous, epoch, same, now);
    }

    /// Whether a read with these `git status --porcelain=v1 -z` bytes may be
    /// kept under this watch. A row under a directory the stream leaves out
    /// proves the narrowing wrong (git never reports inside a directory it
    /// ignores): the watch is widened and the read is not kept under it. Bytes
    /// that cannot be parsed are not kept under it either.
    pub(crate) fn may_keep(&self, porcelain: &[u8]) -> bool {
        let Some(paths) = porcelain_paths(porcelain) else {
            return false;
        };
        match self.0.path_under_excluded(paths.iter().map(String::as_str)) {
            Some(dir) => {
                self.0
                    .widen_for_evidence(&format!("a status row lies under the excluded `{dir}`"));
                false
            }
            None => true,
        }
    }

    /// The same watch session as `other`.
    pub(crate) fn same_watch(&self, other: &Voucher) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// Every path of `git status --porcelain=v1 -z` output, both sides of a rename
/// or copy included. `None` for bytes that are not that format or not UTF-8.
fn porcelain_paths(bytes: &[u8]) -> Option<Vec<String>> {
    let mut paths = Vec::new();
    let mut i = 0usize;
    let field = |from: usize| -> Option<(String, usize)> {
        let n = bytes.get(from..)?.iter().position(|&b| b == 0)?;
        let text = std::str::from_utf8(&bytes[from..from + n]).ok()?;
        Some((text.to_string(), from + n + 1))
    };
    while i < bytes.len() {
        if i + 3 > bytes.len() || bytes[i + 2] != b' ' {
            return None;
        }
        let (x, y) = (bytes[i], bytes[i + 1]);
        let (path, next) = field(i + 3)?;
        paths.push(path);
        i = next;
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            let (origin, next) = field(i)?;
            paths.push(origin);
            i = next;
        }
    }
    Some(paths)
}

/// Tests arm a watch for a root without a native stream: the filter is real
/// (its [`super::skip::PollSkip`] makes every decision) and the test moves its
/// epoch with `.skip().event()`.
#[cfg(test)]
pub(crate) mod test_seam {
    use super::EventFilter;
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex, OnceLock, PoisonError};

    fn armed_map() -> &'static Mutex<HashMap<PathBuf, Arc<EventFilter>>> {
        static ARMED: OnceLock<Mutex<HashMap<PathBuf, Arc<EventFilter>>>> = OnceLock::new();
        ARMED.get_or_init(|| Mutex::new(HashMap::new()))
    }

    pub(super) fn armed(canonical: &Path) -> Option<Arc<EventFilter>> {
        armed_map()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(canonical)
            .cloned()
    }

    pub(super) fn armed_covering(canonical: &Path) -> Option<Arc<EventFilter>> {
        let map = armed_map().lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(filter) = map.get(canonical) {
            return Some(Arc::clone(filter));
        }
        for ancestor in canonical.ancestors().skip(1) {
            if let Some(filter) = map
                .get(ancestor)
                .filter(|filter| filter.recursive() && filter.excluded().is_empty())
            {
                return Some(Arc::clone(filter));
            }
        }
        None
    }

    /// A recursive watch on `root` for as long as the guard lives.
    #[cfg(unix)]
    pub(crate) struct Armed {
        root: PathBuf,
        pub(crate) filter: Arc<EventFilter>,
    }

    #[cfg(unix)]
    impl Drop for Armed {
        fn drop(&mut self) {
            self.filter.skip().end();
            armed_map()
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&self.root);
        }
    }

    #[cfg(unix)]
    pub(crate) fn arm(root: &Path) -> Armed {
        arm_with_mode(root, notify::RecursiveMode::Recursive)
    }

    #[cfg(unix)]
    pub(crate) fn arm_non_recursive(root: &Path) -> Armed {
        arm_with_mode(root, notify::RecursiveMode::NonRecursive)
    }

    #[cfg(unix)]
    fn arm_with_mode(root: &Path, mode: notify::RecursiveMode) -> Armed {
        let root = root.canonicalize().expect("an armed root exists");
        let filter = EventFilter::new(Some(&root), Vec::new(), mode);
        armed_map()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(root.clone(), Arc::clone(&filter));
        Armed { root, filter }
    }
}

#[cfg(test)]
mod tests {
    use super::porcelain_paths;

    #[test]
    fn porcelain_paths_reads_both_sides_of_a_rename_and_refuses_garbage() {
        let bytes = b" M a.txt\0R  new.txt\0old.txt\0?? dir/u\0";
        assert_eq!(
            porcelain_paths(bytes).unwrap(),
            ["a.txt", "new.txt", "old.txt", "dir/u"]
        );
        assert_eq!(porcelain_paths(b"").unwrap(), Vec::<String>::new());
        assert!(porcelain_paths(b" M a.txt").is_none(), "no terminator");
        assert!(porcelain_paths(b"Mx").is_none(), "not the format");
        assert!(porcelain_paths(b" M \xff\0").is_none(), "not UTF-8");
    }

    #[cfg(unix)]
    #[test]
    fn voucher_covering_matches_exact_and_recursive_ancestor_and_rejects_non_recursive() {
        let temp = tempfile::TempDir::new().unwrap();
        let common = temp.path().join("common");
        let worktree_git = common.join("worktrees/wt1");
        std::fs::create_dir_all(&worktree_git).unwrap();
        let canonical_common = common.canonicalize().unwrap();
        let canonical_wt = worktree_git.canonicalize().unwrap();

        let _guard = super::test_seam::arm(&canonical_common);
        assert!(super::voucher_covering(&canonical_common).is_some());
        assert!(super::voucher_covering(&canonical_wt).is_some());

        let non_rec_dir = temp.path().join("non_rec");
        std::fs::create_dir_all(&non_rec_dir).unwrap();
        let canonical_non_rec = non_rec_dir.canonicalize().unwrap();
        let _non_rec = super::test_seam::arm_non_recursive(&canonical_non_rec);
        assert!(super::voucher_for(&canonical_non_rec).is_none());
        assert!(super::voucher_covering(&canonical_non_rec).is_none());
    }
}
