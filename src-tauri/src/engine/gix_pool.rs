//! Bounded pool of warm [`gix::ThreadSafeRepository`] handles.
//!
//! Opening a repository cold with `gix::open(dir)` parses git config, probes
//! extensions, and initializes the object/ref stores on every call. Keeping a
//! small LRU pool of [`gix::ThreadSafeRepository`] handles keyed by canonical
//! checkout path avoids repeated cold opens across status scans, `HEAD`
//! resolution, and worktree enumeration, while returning a cheap thread-local
//! [`gix::Repository`] handle via [`gix::ThreadSafeRepository::to_thread_local`].
//!
//! # Invariants
//!
//! - **Trust boundary:** Every lookup calls [`crate::repository_trust::require_git_safe`]
//!   before returning a cached or newly opened handle. A refused path is also
//!   evicted immediately so no handle outlives a revocation.
//! - **Admission boundary:** Every lookup calls
//!   [`crate::engine::process::check_in_process_admission`] so host-load shedding
//!   applies identically to pooled in-process reads.
//! - **Config freshness:** Cached entries record a lightweight stat stamp of
//!   `common_dir/config` (and `git_dir/config.worktree` when present) so any
//!   `git config` edit invalidates the entry and triggers a fresh open.
//! - **Bounded memory:** Pool size is capped at [`MAX_POOLED_REPOS`] with LRU
//!   eviction, and [`trim_idle`] clears the pool when the app hibernates.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::SystemTime;

use crate::engine::process;
use crate::engine::ref_cache;
use crate::ipc_error::CommandError;
use crate::repository_trust;

/// Maximum number of warm `gix::ThreadSafeRepository` handles kept in the
/// process-wide pool. Sized to match `MAX_DIRTY_SCANS` (64) and
/// `MAX_DIFF_STAMPS` (64) so large multi-worktree workspaces stay warm without
/// LRU thrashing while keeping idle memory and open descriptors bounded.
const MAX_POOLED_REPOS: usize = 64;

/// Lightweight filesystem stamp for a single config file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl FileStamp {
    fn read(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Some(Self {
                len: meta.len(),
                modified: meta.modified().ok(),
                dev: meta.dev(),
                ino: meta.ino(),
            })
        }
        #[cfg(not(unix))]
        {
            Some(Self {
                len: meta.len(),
                modified: meta.modified().ok(),
            })
        }
    }
}

/// Config-file and environment stamp checked on every pool hit so `git config`
/// edits, hermetic `HOME`/`GIT_CONFIG_*` overrides, or repository replacement
/// never serve a stale `gix::ThreadSafeRepository`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ConfigStamp {
    common_config_path: PathBuf,
    common_config: Option<FileStamp>,
    worktree_config_path: PathBuf,
    worktree_config: Option<FileStamp>,
    user_configs: Vec<(PathBuf, Option<FileStamp>)>,
    env: [Option<OsString>; 8],
}

impl ConfigStamp {
    fn read_env() -> [Option<OsString>; 8] {
        [
            std::env::var_os("HOME"),
            std::env::var_os("XDG_CONFIG_HOME"),
            std::env::var_os("USERPROFILE"),
            std::env::var_os("GIT_CONFIG_GLOBAL"),
            std::env::var_os("GIT_CONFIG_SYSTEM"),
            std::env::var_os("GIT_CONFIG_NOSYSTEM"),
            std::env::var_os("GIT_CONFIG_COUNT"),
            std::env::var_os("GIT_CONFIG_PARAMETERS"),
        ]
    }

    fn capture(common_dir: &Path, git_dir: &Path) -> Self {
        let common_config_path = common_dir.join("config");
        let worktree_config_path = git_dir.join("config.worktree");
        let user_configs = ref_cache::user_config_paths()
            .into_iter()
            .map(|path| {
                let stamp = FileStamp::read(&path);
                (path, stamp)
            })
            .collect();
        Self {
            common_config: FileStamp::read(&common_config_path),
            worktree_config: FileStamp::read(&worktree_config_path),
            common_config_path,
            worktree_config_path,
            user_configs,
            env: Self::read_env(),
        }
    }

    fn is_fresh(&self) -> bool {
        Self::read_env() == self.env
            && FileStamp::read(&self.common_config_path) == self.common_config
            && FileStamp::read(&self.worktree_config_path) == self.worktree_config
            && self
                .user_configs
                .iter()
                .all(|(path, stamp)| &FileStamp::read(path) == stamp)
    }
}

struct PooledEntry {
    repo: gix::ThreadSafeRepository,
    common_dir: PathBuf,
    config_stamp: ConfigStamp,
    last_used_seq: u64,
}

struct PoolState {
    entries: HashMap<PathBuf, PooledEntry>,
    next_seq: u64,
}

impl PoolState {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            next_seq: 0,
        }
    }

    fn bump_seq(&mut self) -> u64 {
        self.next_seq = self.next_seq.wrapping_add(1);
        self.next_seq
    }
}

struct GixPool {
    capacity: usize,
    state: Mutex<PoolState>,
}

impl GixPool {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            state: Mutex::new(PoolState::new()),
        }
    }

    fn canonical_key(dir: &Path) -> PathBuf {
        process::canonicalize_plain(dir).unwrap_or_else(|_| dir.to_path_buf())
    }

    fn open(
        &self,
        dir: &Path,
        admission_label: &str,
    ) -> Result<Option<gix::Repository>, CommandError> {
        if let Err(err) = repository_trust::require_git_safe(dir) {
            self.evict_path(dir);
            return Err(err);
        }
        process::check_in_process_admission(admission_label)?;
        #[cfg(test)]
        if process::forced_failure_active() {
            return Ok(None);
        }

        let key = Self::canonical_key(dir);

        // Fast path: warm handle hit with fresh config stamp.
        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let hit = state.entries.get(&key).map(|e| e.config_stamp.is_fresh());
            match hit {
                Some(true) => {
                    let seq = state.bump_seq();
                    if let Some(entry) = state.entries.get_mut(&key) {
                        entry.last_used_seq = seq;
                        return Ok(Some(entry.repo.to_thread_local()));
                    }
                }
                Some(false) => {
                    state.entries.remove(&key);
                }
                None => {}
            }
        }

        // Cold open outside the pool lock so concurrent readers are never blocked
        // on filesystem I/O.
        let Ok(thread_safe) = gix::ThreadSafeRepository::open(&key) else {
            return Ok(None);
        };
        let local = thread_safe.to_thread_local();
        let git_dir = local.git_dir().to_path_buf();
        let common_dir = Self::canonical_key(local.common_dir());
        let config_stamp = ConfigStamp::capture(&common_dir, &git_dir);

        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if !state.entries.contains_key(&key) && state.entries.len() >= self.capacity {
                if let Some(oldest_key) = state
                    .entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.last_used_seq)
                    .map(|(k, _)| k.clone())
                {
                    state.entries.remove(&oldest_key);
                }
            }
            let seq = state.bump_seq();
            state.entries.insert(
                key,
                PooledEntry {
                    repo: thread_safe,
                    common_dir,
                    config_stamp,
                    last_used_seq: seq,
                },
            );
        }

        Ok(Some(local))
    }

    fn evict_path(&self, dir: &Path) {
        let key = Self::canonical_key(dir);
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.entries.remove(&key);
        if key != dir {
            state.entries.remove(dir);
        }
    }

    fn evict_repository(&self, common_dir: Option<&Path>, checkout: &Path) {
        let canonical_checkout = Self::canonical_key(checkout);
        let canonical_common = common_dir.map(Self::canonical_key);
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.entries.retain(|key, entry| {
            let matches_checkout = key == checkout || key == &canonical_checkout;
            let matches_common = canonical_common
                .as_deref()
                .is_some_and(|c| entry.common_dir == c)
                || common_dir.is_some_and(|c| entry.common_dir == c);
            !matches_checkout && !matches_common
        });
    }

    fn evict_all(&self) -> usize {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let evicted = state.entries.len();
        if evicted > 0 {
            state.entries.clear();
            state.entries.shrink_to_fit();
        }
        evicted
    }

    fn trim_idle(&self) -> usize {
        let Ok(mut state) = self.state.try_lock() else {
            return 0;
        };
        let evicted = state.entries.len();
        if evicted > 0 {
            state.entries.clear();
            state.entries.shrink_to_fit();
        }
        evicted
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entries
            .len()
    }

    #[cfg(test)]
    fn contains(&self, dir: &Path) -> bool {
        let key = Self::canonical_key(dir);
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entries
            .contains_key(&key)
    }
}

fn global_pool() -> &'static GixPool {
    static POOL: OnceLock<GixPool> = OnceLock::new();
    POOL.get_or_init(|| GixPool::with_capacity(MAX_POOLED_REPOS))
}

/// Borrows a warm thread-local [`gix::Repository`] for `dir` after enforcing
/// [`repository_trust::require_git_safe`] and
/// [`process::check_in_process_admission`].
///
/// Returns:
/// - `Ok(Some(repo))` when trust and admission pass and `gix` opened `dir`.
/// - `Ok(None)` when trust and admission pass but `gix` cannot open `dir`
///   (e.g., reftable or unsupported extension), signalling the caller to fall
///   back to `git_cli`.
/// - `Err(err)` when trust or host-load admission refuses the read.
pub(crate) fn open(
    dir: &Path,
    admission_label: &str,
) -> Result<Option<gix::Repository>, CommandError> {
    global_pool().open(dir, admission_label)
}

/// Evicts all pooled handles belonging to a revoked repository (both the
/// revoked checkout and any sibling linked worktrees sharing `common_dir`).
pub(crate) fn evict_repository(common_dir: Option<&Path>, checkout: &Path) {
    global_pool().evict_repository(common_dir, checkout);
}

/// Evicts all pooled handles (called when a trusted folder is revoked so no
/// handle granted through that folder stays cached).
pub(crate) fn evict_all() -> usize {
    global_pool().evict_all()
}

/// Evicts cached `gix` handles and shrinks the backing map when idle.
///
/// Non-blocking (`try_lock`) so an active reader is never stalled, and returns
/// the number of handles evicted.
pub fn trim_idle() -> usize {
    global_pool().trim_idle()
}

/// Checks whether `repo` uses reftable ref storage (which falls back to `git_cli`).
fn has_reftable_storage(repo: &gix::Repository) -> bool {
    if repo.common_dir().join("reftable").exists() {
        return true;
    }
    let config = repo.config_snapshot();
    let is_reftable = config.string("extensions.refStorage").is_some_and(|v| {
        let v: &gix::bstr::BStr = v.as_ref();
        v.eq_ignore_ascii_case(b"reftable")
    });
    is_reftable
}

/// Checks whether any `filter.*` section defines an external `clean`, `smudge`,
/// or `process` filter.
fn has_external_filters(repo: &gix::Repository) -> bool {
    let config = repo.config_snapshot();
    let found = config
        .plumbing()
        .sections_by_name("filter")
        .into_iter()
        .flatten()
        .any(|section| {
            section.value("clean").is_some()
                || section.value("smudge").is_some()
                || section.value("process").is_some()
        });
    found
}

/// Checks whether any custom `diff.*` driver (`command`, `textconv`, `binary`,
/// `external`) is configured. Falling back on custom drivers ensures `git_cli`
/// applies `--no-ext-diff --no-textconv` and any driver-specific binary rules.
fn has_custom_diff_driver(repo: &gix::Repository) -> bool {
    let config = repo.config_snapshot();
    if config.string("diff.external").is_some() {
        return true;
    }
    let found = config
        .plumbing()
        .sections_by_name("diff")
        .into_iter()
        .flatten()
        .any(|section| {
            section.header().subsection_name().is_some()
                && (section.value("command").is_some()
                    || section.value("textconv").is_some()
                    || section.value("binary").is_some())
        });
    found
}

/// Checks whether `GIT_CONFIG_COUNT` or `GIT_CONFIG_PARAMETERS` is set in the
/// environment (command-line config injection handled by `git_cli`).
fn has_env_config_overrides() -> bool {
    std::env::var_os("GIT_CONFIG_COUNT").is_some_and(|v| !v.is_empty())
        || std::env::var_os("GIT_CONFIG_PARAMETERS").is_some_and(|v| !v.is_empty())
}

/// Checks whether any repository-level or global attributes file exists and is
/// non-empty, used by tree-to-tree shortstat diffs to fall back cleanly when
/// custom attributes rules may apply.
fn has_non_empty_external_attributes(repo: &gix::Repository) -> bool {
    let mut paths = vec![repo.common_dir().join("info").join("attributes")];
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        paths.push(PathBuf::from(xdg).join("git").join("attributes"));
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        paths.push(
            PathBuf::from(home)
                .join(".config")
                .join("git")
                .join("attributes"),
        );
    }
    #[cfg(windows)]
    if let Some(profile) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
        paths.push(
            PathBuf::from(profile)
                .join(".config")
                .join("git")
                .join("attributes"),
        );
    }
    if repo
        .config_snapshot()
        .string("core.attributesFile")
        .is_some()
    {
        return true;
    }
    paths
        .into_iter()
        .any(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() > 0))
}

/// Git's binary heuristic (`buffer_is_binary` in `xdiff-interface.c`):
/// a buffer is binary if its first `min(len, 8000)` bytes contain a NUL byte.
fn buffer_is_binary(bytes: &[u8]) -> bool {
    let check_len = bytes.len().min(8000);
    bytes[..check_len].contains(&0)
}

/// Lists references under `prefixes` in-process via the warm `gix` pool,
/// formatted identically to `git for-each-ref --format=%(refname)%00%(objectname)`.
///
/// Returns `Ok(None)` on bare repos, reftables, dangling symbolic refs, or
/// non-UTF-8 refnames so the caller falls back cleanly to `git_cli`.
pub(crate) fn list_refs_for_prefixes(
    dir: &Path,
    prefixes: &[&str],
) -> Result<Option<String>, CommandError> {
    let Some(repo) = open(dir, "git for-each-ref")? else {
        return Ok(None);
    };
    if repo.is_bare() || has_reftable_storage(&repo) {
        return Ok(None);
    }
    let Ok(refs) = repo.references() else {
        return Ok(None);
    };

    let mut rows: Vec<(String, String)> = Vec::new();
    for prefix in prefixes {
        let Ok(iter) = refs.prefixed(*prefix) else {
            return Ok(None);
        };
        for item in iter {
            let Ok(reference) = item else {
                return Ok(None);
            };
            let Ok(name) = std::str::from_utf8(reference.name().as_bstr().as_ref()) else {
                return Ok(None);
            };
            let name = name.to_string();

            // Resolve symbolic refs without peeling annotated tags, matching
            // `%(objectname)` in `git for-each-ref`.
            let mut cur = reference;
            let mut hops = 0usize;
            let oid = loop {
                match cur.target() {
                    gix::refs::TargetRef::Object(id) => break id.to_owned(),
                    gix::refs::TargetRef::Symbolic(_) => {
                        if hops >= 16 {
                            return Ok(None);
                        }
                        hops += 1;
                        match cur.follow() {
                            Some(Ok(next)) => cur = next,
                            _ => return Ok(None),
                        }
                    }
                }
            };
            rows.push((name, oid.to_string()));
        }
    }

    rows.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    rows.dedup_by(|a, b| a.0 == b.0);

    let mut out = String::with_capacity(rows.len() * 64);
    for (name, oid) in rows {
        out.push_str(&name);
        out.push('\0');
        out.push_str(&oid);
        out.push('\n');
    }
    Ok(Some(out))
}

/// Reads the effective git config in-process via the warm `gix` pool, matching
/// `git config --list -z` parsed into a last-value-wins `HashMap<String, String>`.
///
/// Section and variable names are ASCII-lowercased while subsection names retain
/// their case (`branch.Feature.remote`). Returns `Ok(None)` on bare repos,
/// `GIT_CONFIG_COUNT`/`GIT_CONFIG_PARAMETERS` overrides, or non-UTF-8 keys/values.
pub(crate) fn config_snapshot(dir: &Path) -> Result<Option<HashMap<String, String>>, CommandError> {
    if has_env_config_overrides() {
        return Ok(None);
    }
    let Some(repo) = open(dir, "git config")? else {
        return Ok(None);
    };
    if repo.is_bare() {
        return Ok(None);
    }

    let snapshot = repo.config_snapshot();
    let plumbing = snapshot.plumbing();
    let mut map = HashMap::new();

    for section in plumbing.sections() {
        let header = section.header();
        let Ok(section_name) = std::str::from_utf8(header.name().as_ref()) else {
            return Ok(None);
        };
        let section_lower = section_name.to_ascii_lowercase();
        let subsection = match header.subsection_name() {
            Some(sub) => {
                let Ok(sub_str) = std::str::from_utf8(sub.as_ref()) else {
                    return Ok(None);
                };
                Some(sub_str)
            }
            None => None,
        };

        for value_name in section.value_names() {
            let Some(raw_val) = section.value_implicit(&value_name) else {
                continue;
            };
            let val = match raw_val {
                Some(bytes) => {
                    let Ok(s) = std::str::from_utf8(bytes.as_ref()) else {
                        return Ok(None);
                    };
                    s.to_string()
                }
                // Valueless key (`[sec]\n\tkey`): `git config --list -z` prints
                // `sec.key\0` with no `\n`, which `parse_config_list` maps to `""`.
                None => String::new(),
            };
            let key_lower = value_name.to_ascii_lowercase();
            let full_key = match subsection {
                Some(sub) => format!("{section_lower}.{sub}.{key_lower}"),
                None => format!("{section_lower}.{key_lower}"),
            };
            map.insert(full_key, val);
        }
    }

    // Match `git_cli::git_text`, which passes `PINNED_GIT_CONFIG` via `-c` on
    // every spawned `git` invocation (so these keys take highest precedence).
    for entry in crate::engine::git_cli::PINNED_GIT_CONFIG {
        if let Some((key, value)) = entry.split_once('=') {
            map.insert(key.to_ascii_lowercase(), value.to_string());
        }
    }

    Ok(Some(map))
}

/// Computes `(files_changed, insertions, deletions)` for uncommitted tracked
/// changes against `HEAD`, matching `git diff --no-ext-diff --no-textconv HEAD --shortstat`.
///
/// Returns `Ok(None)` on unborn `HEAD`, bare repos, split/sparse indexes,
/// submodules, external filters, custom diff drivers or attributes, symlinks,
/// typechanges, conflicts, potential rename pairs, or non-UTF-8 paths so the
/// caller falls back cleanly to `git diff HEAD --shortstat`.
pub(crate) fn measure_worktree_shortstat(
    dir: &Path,
) -> Result<Option<(usize, usize, usize)>, CommandError> {
    use gix::bstr::{BString, ByteSlice};
    use gix::diff::blob::{
        diff_with_slider_heuristics,
        pipeline::{Mode, WorktreeRoots},
        InternedInput,
    };

    let Some(repo) = open(dir, "git diff")? else {
        return Ok(None);
    };
    if repo.is_bare() || has_external_filters(&repo) || has_custom_diff_driver(&repo) {
        return Ok(None);
    }
    if repo.config_snapshot().boolean("core.splitIndex") == Some(true) {
        return Ok(None);
    }
    let Some(work_dir) = repo.workdir() else {
        return Ok(None);
    };
    let Ok(index) = repo.index_or_empty() else {
        return Ok(None);
    };
    if index.is_sparse() || index.link().is_some() {
        return Ok(None);
    }
    // Fall back if any index entry is a submodule, unmerged conflict, or
    // intent-to-add entry, since dirty submodules or conflict stages need git.
    for entry in index.entries() {
        if entry.mode == gix::index::entry::Mode::COMMIT
            || entry.stage() != gix::index::entry::Stage::Unconflicted
            || entry
                .flags
                .contains(gix::index::entry::Flags::INTENT_TO_ADD)
        {
            return Ok(None);
        }
    }

    let Ok(head_id) = repo.head_id() else {
        return Ok(None);
    };
    let Ok(head_tree) = head_id
        .object()
        .and_then(|o| o.peel_to_commit())
        .and_then(|c| c.tree())
    else {
        return Ok(None);
    };
    let Ok(algorithm) = repo.diff_algorithm() else {
        return Ok(None);
    };

    // Collect changed tracked paths without running untracked dirwalk.
    let Ok(platform) = repo.status(gix::progress::Discard) else {
        return Ok(None);
    };
    let Ok(iter) = platform
        .untracked_files(gix::status::UntrackedFiles::None)
        .into_iter(std::iter::empty::<BString>())
    else {
        return Ok(None);
    };

    let mut changed_paths: BTreeSet<BString> = BTreeSet::new();
    for item in iter {
        let Ok(item) = item else {
            return Ok(None);
        };
        match item {
            gix::status::Item::IndexWorktree(iw) => match iw {
                gix::status::index_worktree::Item::Modification { rela_path, .. } => {
                    changed_paths.insert(rela_path);
                }
                gix::status::index_worktree::Item::DirectoryContents { .. } => {}
                gix::status::index_worktree::Item::Rewrite { .. } => {
                    return Ok(None);
                }
            },
            gix::status::Item::TreeIndex(ti) => match ti {
                gix::diff::index::Change::Addition { location, .. }
                | gix::diff::index::Change::Deletion { location, .. }
                | gix::diff::index::Change::Modification { location, .. } => {
                    changed_paths.insert(location.into_owned());
                }
                gix::diff::index::Change::Rewrite { .. } => {
                    return Ok(None);
                }
            },
        }
    }

    if changed_paths.is_empty() {
        return Ok(Some((0, 0, 0)));
    }

    // Build attribute stack and ToGit resource cache for worktree normalization
    // (CRLF / autocrlf / eol). External diff & textconv drivers are already
    // guarded out above.
    let Ok(mut attr_stack) = repo.attributes_only(
        &index,
        gix::worktree::stack::state::attributes::Source::WorktreeThenIdMapping,
    ) else {
        return Ok(None);
    };
    let Ok(mut cache) = repo.diff_resource_cache(
        Mode::ToGit,
        WorktreeRoots {
            old_root: None,
            new_root: Some(work_dir.to_path_buf()),
        },
    ) else {
        return Ok(None);
    };

    let mut attr_outcome =
        attr_stack.selected_attribute_matches(["diff", "filter", "working-tree-encoding"]);

    let mut added_count = 0usize;
    let mut deleted_count = 0usize;
    let mut files_changed = 0usize;
    let mut insertions = 0usize;
    let mut deletions = 0usize;

    for rela_path in &changed_paths {
        let Ok(path_str) = std::str::from_utf8(rela_path.as_ref()) else {
            return Ok(None);
        };

        // Check attributes for this path.
        let Ok(entry_attrs) = attr_stack.at_entry(rela_path.as_bstr(), None) else {
            return Ok(None);
        };
        entry_attrs.matching_attributes(&mut attr_outcome);
        let mut attr_iter = attr_outcome.iter_selected();
        let diff_attr = attr_iter.next().map(|m| m.assignment.state);
        let filter_attr = attr_iter.next().map(|m| m.assignment.state);
        let encoding_attr = attr_iter.next().map(|m| m.assignment.state);

        // Fall back on any filter, working-tree-encoding, or named diff driver.
        if !matches!(
            filter_attr,
            None | Some(gix::attrs::StateRef::Unspecified) | Some(gix::attrs::StateRef::Unset)
        ) {
            return Ok(None);
        }
        if !matches!(
            encoding_attr,
            None | Some(gix::attrs::StateRef::Unspecified) | Some(gix::attrs::StateRef::Unset)
        ) {
            return Ok(None);
        }
        let forced_binary = match diff_attr {
            None | Some(gix::attrs::StateRef::Unspecified) => false,
            Some(gix::attrs::StateRef::Unset) => true,
            Some(gix::attrs::StateRef::Set) | Some(gix::attrs::StateRef::Value(_)) => {
                return Ok(None);
            }
        };

        // Old side: HEAD tree entry (if present).
        let old_entry = match head_tree.lookup_entry_by_path(path_str) {
            Ok(e) => e,
            Err(_) => return Ok(None),
        };
        let old_spec = match old_entry {
            Some(entry) => {
                let kind = entry.mode().kind();
                if !matches!(
                    kind,
                    gix::object::tree::EntryKind::Blob
                        | gix::object::tree::EntryKind::BlobExecutable
                ) {
                    return Ok(None);
                }
                Some((entry.id().detach(), kind))
            }
            None => None,
        };

        // New side: only tracked paths still in the index are read from the
        // worktree; paths removed from the index (`git rm --cached`) are
        // deleted in `git diff HEAD`.
        let new_spec = if let Some(idx_entry) = index.entry_by_path(rela_path.as_bstr()) {
            if !matches!(
                idx_entry.mode,
                gix::index::entry::Mode::FILE | gix::index::entry::Mode::FILE_EXECUTABLE
            ) {
                return Ok(None);
            }
            let disk_path = work_dir.join(path_str);
            match std::fs::symlink_metadata(&disk_path) {
                Ok(meta) if meta.is_file() => {
                    let kind = if idx_entry.mode == gix::index::entry::Mode::FILE_EXECUTABLE {
                        gix::object::tree::EntryKind::BlobExecutable
                    } else {
                        gix::object::tree::EntryKind::Blob
                    };
                    Some((disk_path, kind))
                }
                Ok(_) => return Ok(None), // symlink or directory typechange
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
                Err(_) => return Ok(None),
            }
        } else {
            None
        };

        if old_spec.is_none() && new_spec.is_none() {
            continue;
        }
        if old_spec.is_none() && new_spec.is_some() {
            added_count += 1;
        } else if old_spec.is_some() && new_spec.is_none() {
            deleted_count += 1;
        }
        // Potential rename pair: fall back to `git diff HEAD --shortstat` so
        // rename detection matches git exactly.
        if added_count > 0 && deleted_count > 0 {
            return Ok(None);
        }

        cache.clear_resource_cache_keep_allocation();
        if let Some((oid, kind)) = old_spec {
            if cache
                .set_resource(
                    Some(oid),
                    kind,
                    rela_path.as_bstr(),
                    gix::diff::blob::ResourceKind::OldOrSource,
                    &repo.objects,
                )
                .is_err()
            {
                return Ok(None);
            }
        }
        if let Some((_, kind)) = &new_spec {
            if cache
                .set_resource(
                    None,
                    *kind,
                    rela_path.as_bstr(),
                    gix::diff::blob::ResourceKind::NewOrDestination,
                    &repo.objects,
                )
                .is_err()
            {
                return Ok(None);
            }
        }

        let (old_bytes, old_is_binary): (&[u8], bool) = if old_spec.is_some() {
            match cache
                .resource(gix::diff::blob::ResourceKind::OldOrSource)
                .map(|r| r.data)
            {
                Some(gix::diff::blob::platform::resource::Data::Buffer {
                    buf,
                    is_derived: false,
                }) => (buf, false),
                Some(gix::diff::blob::platform::resource::Data::Binary { .. }) => (b"", true),
                _ => return Ok(None),
            }
        } else {
            (b"", false)
        };
        let (new_bytes, new_is_binary): (&[u8], bool) = if new_spec.is_some() {
            match cache
                .resource(gix::diff::blob::ResourceKind::NewOrDestination)
                .map(|r| r.data)
            {
                Some(gix::diff::blob::platform::resource::Data::Buffer {
                    buf,
                    is_derived: false,
                }) => (buf, false),
                Some(gix::diff::blob::platform::resource::Data::Binary { .. }) => (b"", true),
                _ => return Ok(None),
            }
        } else {
            (b"", false)
        };

        if old_is_binary || new_is_binary {
            if let (Some((old_oid, _)), Some((disk_path, _))) = (&old_spec, &new_spec) {
                let Ok(old_obj) = repo.find_object(*old_oid) else {
                    return Ok(None);
                };
                let Ok(new_raw) = std::fs::read(disk_path) else {
                    return Ok(None);
                };
                if old_obj.data.as_slice() == new_raw.as_slice() {
                    continue;
                }
            }
            files_changed += 1;
            continue;
        }

        // Identical content (and both sides present) means no diff in `git diff HEAD`.
        if old_spec.is_some() && new_spec.is_some() && old_bytes == new_bytes {
            continue;
        }

        files_changed += 1;
        if forced_binary || buffer_is_binary(old_bytes) || buffer_is_binary(new_bytes) {
            continue;
        }

        let input = InternedInput::new(old_bytes, new_bytes);
        let diff = diff_with_slider_heuristics(algorithm, &input);
        insertions += diff.count_additions() as usize;
        deletions += diff.count_removals() as usize;
    }

    Ok(Some((files_changed, insertions, deletions)))
}

/// Resolves a full hex OID or ref name to a commit object in `repo` without
/// requiring `gix`'s optional `revision` feature.
fn resolve_commit<'a>(repo: &'a gix::Repository, spec: &str) -> Option<gix::Commit<'a>> {
    let oid = if let Ok(id) = gix::ObjectId::from_hex(spec.as_bytes()) {
        id
    } else {
        let mut r = repo.find_reference(spec).ok()?;
        r.peel_to_id().ok()?.detach()
    };
    repo.find_object(oid).ok()?.peel_to_commit().ok()
}

/// Finds the unique merge base of two commits with a bounded BFS walk.
/// Returns `None` if histories are disjoint, there are multiple maximal merge
/// bases (criss-cross merge), or either walk exceeds `MAX_WALK` commits so the
/// caller falls back to `git_cli`.
fn unique_merge_base(
    repo: &gix::Repository,
    a: gix::ObjectId,
    b: gix::ObjectId,
) -> Option<gix::ObjectId> {
    const MAX_WALK: usize = 2048;

    let collect_ancestors = |start: gix::ObjectId| -> Option<HashSet<gix::ObjectId>> {
        let mut visited = HashSet::new();
        let mut queue = VecDeque::new();
        visited.insert(start);
        queue.push_back(start);
        while let Some(id) = queue.pop_front() {
            if visited.len() > MAX_WALK {
                return None;
            }
            let commit = repo.find_commit(id).ok()?;
            for parent in commit.parent_ids() {
                let pid = parent.detach();
                if visited.insert(pid) {
                    queue.push_back(pid);
                }
            }
        }
        Some(visited)
    };

    let ancestors_a = collect_ancestors(a)?;
    if ancestors_a.contains(&b) {
        return Some(b);
    }

    let mut seen_b = HashSet::new();
    let mut queue_b = VecDeque::new();
    let mut candidates: Vec<gix::ObjectId> = Vec::new();
    seen_b.insert(b);
    queue_b.push_back(b);

    while let Some(id) = queue_b.pop_front() {
        if seen_b.len() > MAX_WALK {
            return None;
        }
        if ancestors_a.contains(&id) {
            if !candidates.contains(&id) {
                candidates.push(id);
            }
            // Parents of a common ancestor are strictly older and cannot be
            // maximal merge bases.
            continue;
        }
        let commit = repo.find_commit(id).ok()?;
        for parent in commit.parent_ids() {
            let pid = parent.detach();
            if seen_b.insert(pid) {
                queue_b.push_back(pid);
            }
        }
    }

    if candidates.is_empty() {
        return None;
    }
    if candidates.len() == 1 {
        return Some(candidates[0]);
    }

    // Prune any candidate that is an ancestor of another candidate.
    let mut maximal = Vec::new();
    for &cand in &candidates {
        let mut is_dominated = false;
        for &other in &candidates {
            if other == cand {
                continue;
            }
            let other_ancestors = collect_ancestors(other)?;
            if other_ancestors.contains(&cand) {
                is_dominated = true;
                break;
            }
        }
        if !is_dominated {
            maximal.push(cand);
        }
    }
    if maximal.len() == 1 {
        Some(maximal[0])
    } else {
        None
    }
}

/// Computes `(files_changed, insertions, deletions)` for `<base>...<branch>`,
/// matching `git diff --no-ext-diff --no-textconv --shortstat <base>...<branch>`.
///
/// Resolves the single merge base between `base` and `branch`, diffs the merge
/// base tree against `branch`'s tree, and computes line stats in-process using
/// `gix` and `gix-diff`. Returns `Ok(None)` on bare repos, missing/multiple
/// merge bases, submodules, symlinks, typechanges, `.gitattributes` rules,
/// external filters, custom diff drivers, potential renames, or non-UTF-8 paths.
pub(crate) fn measure_branch_churn_shortstat(
    dir: &Path,
    base: &str,
    branch: &str,
) -> Result<Option<(usize, usize, usize)>, CommandError> {
    use gix::diff::blob::{diff_with_slider_heuristics, InternedInput};
    use gix::diff::tree::recorder::Change;

    let Some(repo) = open(dir, "git diff")? else {
        return Ok(None);
    };
    if repo.is_bare()
        || has_external_filters(&repo)
        || has_custom_diff_driver(&repo)
        || has_non_empty_external_attributes(&repo)
    {
        return Ok(None);
    }
    let Ok(algorithm) = repo.diff_algorithm() else {
        return Ok(None);
    };

    let Some(base_commit) = resolve_commit(&repo, base) else {
        return Ok(None);
    };
    let Some(branch_commit) = resolve_commit(&repo, branch) else {
        return Ok(None);
    };

    if base_commit.id == branch_commit.id {
        return Ok(Some((0, 0, 0)));
    }

    let Some(mb_id) = unique_merge_base(&repo, base_commit.id, branch_commit.id) else {
        return Ok(None);
    };
    if mb_id == branch_commit.id {
        return Ok(Some((0, 0, 0)));
    }

    let Ok(mb_tree) = repo
        .find_object(mb_id)
        .and_then(|o| o.peel_to_commit())
        .and_then(|c| c.tree())
    else {
        return Ok(None);
    };
    let Ok(branch_tree) = branch_commit.tree() else {
        return Ok(None);
    };

    // If either tree carries a root `.gitattributes` file, fall back so
    // `git diff -c attr.tree=<tip>` evaluates attributes identically.
    if mb_tree
        .lookup_entry_by_path(".gitattributes")
        .ok()
        .flatten()
        .is_some()
        || branch_tree
            .lookup_entry_by_path(".gitattributes")
            .ok()
            .flatten()
            .is_some()
    {
        return Ok(None);
    }

    let mut recorder = gix::diff::tree::Recorder::default();
    let mut state = gix::diff::tree::State::default();
    if gix::diff::tree(
        gix::objs::TreeRefIter::from_bytes(&mb_tree.data, mb_tree.id.kind()),
        gix::objs::TreeRefIter::from_bytes(&branch_tree.data, branch_tree.id.kind()),
        &mut state,
        &repo.objects,
        &mut recorder,
    )
    .is_err()
    {
        return Ok(None);
    }

    let is_regular_blob = |mode: gix::objs::tree::EntryMode| {
        matches!(
            mode.kind(),
            gix::objs::tree::EntryKind::Blob | gix::objs::tree::EntryKind::BlobExecutable
        )
    };

    let mut added_count = 0usize;
    let mut deleted_count = 0usize;
    let mut changes: Vec<(Option<gix::ObjectId>, Option<gix::ObjectId>)> = Vec::new();

    for record in &recorder.records {
        match record {
            Change::Addition {
                entry_mode,
                oid,
                path,
                ..
            } => {
                if entry_mode.is_tree() {
                    continue;
                }
                let Ok(path_str) = std::str::from_utf8(path.as_ref()) else {
                    return Ok(None);
                };
                if path_str.ends_with(".gitattributes") || !is_regular_blob(*entry_mode) {
                    return Ok(None);
                }
                added_count += 1;
                changes.push((None, Some(*oid)));
            }
            Change::Deletion {
                entry_mode,
                oid,
                path,
                ..
            } => {
                if entry_mode.is_tree() {
                    continue;
                }
                let Ok(path_str) = std::str::from_utf8(path.as_ref()) else {
                    return Ok(None);
                };
                if path_str.ends_with(".gitattributes") || !is_regular_blob(*entry_mode) {
                    return Ok(None);
                }
                deleted_count += 1;
                changes.push((Some(*oid), None));
            }
            Change::Modification {
                previous_entry_mode,
                previous_oid,
                entry_mode,
                oid,
                path,
            } => {
                if previous_entry_mode.is_tree() || entry_mode.is_tree() {
                    continue;
                }
                let Ok(path_str) = std::str::from_utf8(path.as_ref()) else {
                    return Ok(None);
                };
                if path_str.ends_with(".gitattributes")
                    || !is_regular_blob(*previous_entry_mode)
                    || !is_regular_blob(*entry_mode)
                {
                    return Ok(None);
                }
                if previous_oid != oid {
                    changes.push((Some(*previous_oid), Some(*oid)));
                }
            }
        }
    }

    // Potential rename pair: fall back to `git diff --shortstat` for exact
    // rename detection parity.
    if added_count > 0 && deleted_count > 0 {
        return Ok(None);
    }

    let mut files_changed = 0usize;
    let mut insertions = 0usize;
    let mut deletions = 0usize;

    for (old_oid, new_oid) in changes {
        let old_obj = match old_oid {
            Some(id) => match repo.find_object(id) {
                Ok(o) => Some(o),
                Err(_) => return Ok(None),
            },
            None => None,
        };
        let new_obj = match new_oid {
            Some(id) => match repo.find_object(id) {
                Ok(o) => Some(o),
                Err(_) => return Ok(None),
            },
            None => None,
        };
        let old_bytes = old_obj.as_ref().map_or(&[][..], |o| o.data.as_slice());
        let new_bytes = new_obj.as_ref().map_or(&[][..], |o| o.data.as_slice());

        files_changed += 1;
        if buffer_is_binary(old_bytes) || buffer_is_binary(new_bytes) {
            continue;
        }
        let input = InternedInput::new(old_bytes, new_bytes);
        let diff = diff_with_slider_heuristics(algorithm, &input);
        insertions += diff.count_additions() as usize;
        deletions += diff.count_removals() as usize;
    }

    Ok(Some((files_changed, insertions, deletions)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{git_in, git_repo};

    #[test]
    fn pool_enforces_bounded_capacity_with_lru_eviction() {
        let pool = GixPool::with_capacity(2);
        let r1 = git_repo();
        let r2 = git_repo();
        let r3 = git_repo();

        assert!(pool.open(r1.path(), "test").unwrap().is_some());
        assert!(pool.open(r2.path(), "test").unwrap().is_some());
        assert_eq!(pool.len(), 2);

        // Touch r1 so r2 becomes the least-recently-used entry.
        assert!(pool.open(r1.path(), "test").unwrap().is_some());
        assert!(pool.open(r3.path(), "test").unwrap().is_some());
        assert_eq!(pool.len(), 2);
        assert!(pool.contains(r1.path()), "r1 was recently used");
        assert!(!pool.contains(r2.path()), "r2 should have been LRU-evicted");
        assert!(pool.contains(r3.path()), "r3 was just inserted");
    }

    #[test]
    fn trim_idle_evicts_cached_handles_and_returns_count() {
        let pool = GixPool::with_capacity(4);
        let r1 = git_repo();
        let r2 = git_repo();

        assert!(pool.open(r1.path(), "test").unwrap().is_some());
        assert!(pool.open(r2.path(), "test").unwrap().is_some());
        assert_eq!(pool.len(), 2);

        assert_eq!(pool.trim_idle(), 2);
        assert_eq!(pool.len(), 0);
        assert_eq!(pool.trim_idle(), 0, "second trim finds pool empty");
    }

    #[test]
    fn config_change_invalidates_cached_handle() {
        let pool = GixPool::with_capacity(4);
        let dir = git_repo();

        let repo = pool.open(dir.path(), "test").unwrap().expect("open");
        assert_ne!(
            repo.config_snapshot().boolean("core.splitIndex"),
            Some(true)
        );

        git_in(
            dir.path(),
            &["config", "--local", "core.splitIndex", "true"],
        );

        let refreshed = pool.open(dir.path(), "test").unwrap().expect("reopen");
        assert_eq!(
            refreshed.config_snapshot().boolean("core.splitIndex"),
            Some(true),
            "pool must observe .git/config changes instead of serving stale config"
        );
    }

    #[test]
    fn trust_revocation_evicts_and_immediately_refuses_access() {
        let dir = git_repo();
        let path_str = dir.path().to_str().expect("utf8 path");

        // Warm the global pool for this trusted repository.
        assert!(
            open(dir.path(), "test").unwrap().is_some(),
            "trusted repo should open cleanly"
        );
        assert!(global_pool().contains(dir.path()));

        // Revoke trust: cached entry must be evicted and the next lookup must
        // refuse with REPOSITORY_TRUST_REQUIRED.
        repository_trust::revoke(path_str).expect("revoke trust");
        assert!(
            !global_pool().contains(dir.path()),
            "revocation must evict cached gix handle"
        );

        let err = open(dir.path(), "test").expect_err("revoked repo must be refused");
        assert!(
            err.message().contains(repository_trust::REQUIRED),
            "expected trust refusal, got: {err:?}"
        );
        assert!(!global_pool().contains(dir.path()));
    }

    #[test]
    fn admission_shedding_refuses_pooled_access() {
        let dir = git_repo();
        assert!(open(dir.path(), "test").unwrap().is_some());

        let err = process::with_forced_deferral(|| open(dir.path(), "git status"))
            .expect_err("shed admission must refuse pooled read");
        assert!(
            process::is_deferred_under_load(err.message()),
            "expected deferral error, got: {err:?}"
        );
    }

    fn git_cli_symbolic_ref(repo: &Path, refname: &str) -> Option<String> {
        let run = crate::engine::git_cli::git_captured(repo, &["symbolic-ref", "--quiet", refname])
            .expect("git symbolic-ref");
        match run.status_code {
            0 => {
                let s = String::from_utf8_lossy(&run.stdout).trim().to_string();
                (!s.is_empty()).then_some(s)
            }
            1 => None,
            code => panic!(
                "unexpected git symbolic-ref exit {code}: {}",
                String::from_utf8_lossy(&run.stderr)
            ),
        }
    }

    fn git_cli_rev_parse_head(repo: &Path) -> String {
        crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .expect("git rev-parse HEAD")
            .trim()
            .to_string()
    }

    #[test]
    fn head_resolution_parity_across_born_unborn_detached_and_remote_symrefs() {
        use crate::engine::git_reader::{
            head_branch_cached, head_id_in_process, head_is_unborn, symbolic_ref_target, GitReader,
        };

        let dir = git_repo();
        let root = dir.path();
        let root_str = root.to_str().expect("utf8");

        // 1. Unborn HEAD (freshly initialized repo, no commits).
        assert_eq!(
            symbolic_ref_target(root, "HEAD").unwrap(),
            git_cli_symbolic_ref(root, "HEAD")
        );
        assert_eq!(
            symbolic_ref_target(root, "HEAD").unwrap().as_deref(),
            Some("refs/heads/main")
        );
        assert_eq!(head_branch_cached(root).unwrap().as_deref(), Some("main"));
        assert!(head_is_unborn(
            root,
            "fatal: ambiguous argument 'HEAD': unknown revision"
        ));
        assert!(GitReader::head_id(root_str).is_err());

        // 2. Born branch with a commit and a tag of the same name (`main`).
        std::fs::write(root.join("file.txt"), "hello\n").unwrap();
        git_in(root, &["add", "file.txt"]);
        git_in(root, &["commit", "-q", "-m", "initial"]);
        git_in(root, &["tag", "main"]);

        let cli_head = git_cli_rev_parse_head(root);
        assert_eq!(
            symbolic_ref_target(root, "HEAD").unwrap(),
            git_cli_symbolic_ref(root, "HEAD")
        );
        assert_eq!(head_branch_cached(root).unwrap().as_deref(), Some("main"));
        assert_eq!(
            head_id_in_process(root).unwrap().as_deref(),
            Some(cli_head.as_str())
        );
        assert_eq!(GitReader::head_id(root_str).unwrap(), cli_head);
        assert!(!head_is_unborn(
            root,
            "fatal: ambiguous argument 'HEAD': unknown revision"
        ));

        // Absent remote HEAD symref matches exit 1 -> Ok(None).
        assert_eq!(
            symbolic_ref_target(root, "refs/remotes/origin/HEAD").unwrap(),
            git_cli_symbolic_ref(root, "refs/remotes/origin/HEAD")
        );
        assert_eq!(
            symbolic_ref_target(root, "refs/remotes/origin/HEAD").unwrap(),
            None
        );

        // Present remote HEAD symref matches exit 0 -> Ok(Some(...)).
        git_in(
            root,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        );
        assert_eq!(
            symbolic_ref_target(root, "refs/remotes/origin/HEAD").unwrap(),
            git_cli_symbolic_ref(root, "refs/remotes/origin/HEAD")
        );
        assert_eq!(
            symbolic_ref_target(root, "refs/remotes/origin/HEAD")
                .unwrap()
                .as_deref(),
            Some("refs/remotes/origin/main")
        );

        // 3. Detached HEAD.
        git_in(root, &["checkout", "-q", "--detach", "HEAD"]);
        assert_eq!(
            symbolic_ref_target(root, "HEAD").unwrap(),
            git_cli_symbolic_ref(root, "HEAD")
        );
        assert_eq!(symbolic_ref_target(root, "HEAD").unwrap(), None);
        assert_eq!(head_branch_cached(root).unwrap(), None);
        assert_eq!(
            head_id_in_process(root).unwrap().as_deref(),
            Some(cli_head.as_str())
        );
        assert_eq!(GitReader::head_id(root_str).unwrap(), cli_head);
        assert!(!head_is_unborn(
            root,
            "fatal: ambiguous argument 'HEAD': unknown revision"
        ));

        // Graph detached HEAD decoration resolves the same commit id.
        let listing =
            crate::graph::refs::list_ref_decorations(root_str, crate::graph::RefScope::All)
                .expect("list_ref_decorations");
        let head_chip = listing
            .decorations
            .iter()
            .find(|d| d.kind == crate::graph::refs::RefKind::Head)
            .expect("detached HEAD decoration");
        assert_eq!(head_chip.commit_id, cli_head);
        assert!(head_chip.is_head);

        // 4. Verify zero git subprocess spawns on standard warm-pool HEAD reads.
        let ((), labels) = process::spawn_labels_during(|| {
            assert_eq!(symbolic_ref_target(root, "HEAD").unwrap(), None);
            assert_eq!(head_branch_cached(root).unwrap(), None);
            assert_eq!(GitReader::head_id(root_str).unwrap(), cli_head);
        });
        assert!(
            labels.is_empty(),
            "HEAD fast paths should not spawn git on a standard repo, saw: {labels:?}"
        );
    }

    #[test]
    fn worktree_entries_parity_across_linked_detached_locked_prunable_and_bare() {
        use crate::engine::worktree::{read_worktree_entries, read_worktree_entries_cli};

        // 1. Unborn main repo.
        let unborn = git_repo();
        assert_eq!(
            read_worktree_entries(unborn.path()).unwrap(),
            read_worktree_entries_cli(unborn.path()).unwrap(),
            "unborn main repo parity"
        );

        // 2. Main repo + linked branch + detached + locked + prunable + locked-deleted.
        let dir = git_repo();
        let main_path = dir.path();
        std::fs::write(main_path.join("seed.txt"), "seed\n").unwrap();
        git_in(main_path, &["add", "seed.txt"]);
        git_in(main_path, &["commit", "-q", "-m", "seed"]);

        let wt_root = tempfile::tempdir().expect("wt tempdir");
        let wt_branch = wt_root.path().join("wt-branch");
        let wt_detached = wt_root.path().join("wt-detached");
        let wt_locked = wt_root.path().join("wt-locked");
        let wt_prunable = wt_root.path().join("wt-prunable");
        let wt_locked_gone = wt_root.path().join("wt-locked-gone");

        git_in(
            main_path,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat/a",
                wt_branch.to_str().unwrap(),
            ],
        );
        git_in(
            main_path,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                wt_detached.to_str().unwrap(),
            ],
        );
        git_in(
            main_path,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat/locked",
                wt_locked.to_str().unwrap(),
            ],
        );
        git_in(
            main_path,
            &[
                "worktree",
                "lock",
                "--reason",
                "pinned",
                wt_locked.to_str().unwrap(),
            ],
        );
        git_in(
            main_path,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat/prunable",
                wt_prunable.to_str().unwrap(),
            ],
        );
        std::fs::remove_dir_all(&wt_prunable).unwrap();

        git_in(
            main_path,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat/locked-gone",
                wt_locked_gone.to_str().unwrap(),
            ],
        );
        git_in(
            main_path,
            &["worktree", "lock", wt_locked_gone.to_str().unwrap()],
        );
        std::fs::remove_dir_all(&wt_locked_gone).unwrap();

        let from_main_gix = read_worktree_entries(main_path).unwrap();
        let from_main_cli = read_worktree_entries_cli(main_path).unwrap();
        assert_eq!(
            from_main_gix, from_main_cli,
            "parity when queried from main"
        );

        // Also check when queried from a linked worktree.
        let from_linked_gix = read_worktree_entries(&wt_branch).unwrap();
        let from_linked_cli = read_worktree_entries_cli(&wt_branch).unwrap();
        assert_eq!(
            from_linked_gix, from_linked_cli,
            "parity when queried from linked worktree"
        );

        // Verify zero git spawns for read_worktree_entries on standard repo.
        let ((), labels) = process::spawn_labels_during(|| {
            let entries = read_worktree_entries(main_path).unwrap();
            assert_eq!(entries.len(), 6);
        });
        assert!(
            labels.is_empty(),
            "read_worktree_entries should not spawn git on a standard repo, saw: {labels:?}"
        );

        // 3. Bare repository with a linked worktree.
        let bare_dir = tempfile::tempdir().expect("bare tempdir");
        let bare_path = bare_dir.path().join("repo.git");
        git_in(
            main_path,
            &[
                "clone",
                "--bare",
                "-q",
                main_path.to_str().unwrap(),
                bare_path.to_str().unwrap(),
            ],
        );
        crate::test_support::trust_repo(&bare_path);
        let bare_wt = bare_dir.path().join("linked-from-bare");
        git_in(
            &bare_path,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "bare-feat",
                bare_wt.to_str().unwrap(),
            ],
        );

        let bare_gix = read_worktree_entries(&bare_path).unwrap();
        let bare_cli = read_worktree_entries_cli(&bare_path).unwrap();
        assert_eq!(
            bare_gix, bare_cli,
            "bare repository + linked worktree parity"
        );
        assert!(bare_gix[0].is_bare);
        assert_eq!(bare_gix[1].branch.as_deref(), Some("bare-feat"));
    }

    #[test]
    fn pool_retains_48_distinct_worktrees_without_lru_eviction() {
        const {
            assert!(
                MAX_POOLED_REPOS >= 64,
                "MAX_POOLED_REPOS must match MAX_DIRTY_SCANS and MAX_DIFF_STAMPS (64)"
            );
        }
        let pool = GixPool::with_capacity(MAX_POOLED_REPOS);
        let main = git_repo();
        std::fs::write(main.path().join("seed.txt"), "seed\n").unwrap();
        git_in(main.path(), &["add", "seed.txt"]);
        git_in(main.path(), &["commit", "-q", "-m", "init"]);

        let wt_parent = tempfile::tempdir().expect("worktree parent");
        let mut worktrees = Vec::with_capacity(48);
        for i in 0..48 {
            let wt = wt_parent.path().join(format!("wt-{i:02}"));
            git_in(
                main.path(),
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    &format!("pool-wt-{i:02}"),
                    wt.to_str().unwrap(),
                ],
            );
            crate::test_support::trust_repo(&wt);
            worktrees.push(wt);
        }

        for wt in &worktrees {
            assert!(
                pool.open(wt, "test").unwrap().is_some(),
                "worktree {} should open cleanly",
                wt.display()
            );
        }
        assert_eq!(
            pool.len(),
            48,
            "all 48 worktrees must remain in pool without LRU eviction"
        );
        for wt in &worktrees {
            assert!(
                pool.contains(wt),
                "worktree {} should not have been evicted",
                wt.display()
            );
        }
    }

    #[test]
    fn default_remote_from_zero_remote_repo_spawns_zero_git_remote() {
        let dir = git_repo();
        std::fs::write(dir.path().join("seed.txt"), "hello\n").unwrap();
        git_in(dir.path(), &["add", "seed.txt"]);
        git_in(dir.path(), &["commit", "-q", "-m", "init"]);

        // Ensure pool is warm so config_snapshot and head_branch are also in-process.
        assert!(open(dir.path(), "test").unwrap().is_some());

        let (remote, labels) = process::spawn_labels_during(|| {
            crate::engine::git_reader::resolve_default_remote(dir.path())
        });
        assert_eq!(remote, "origin");
        assert!(
            !labels.iter().any(|l| l.contains("remote")),
            "0-remote repo without legacy remotes must spawn 0 `git remote` processes, saw: {labels:?}"
        );
    }

    #[test]
    fn ref_listing_and_config_snapshot_match_git_cli() {
        let dir = git_repo();
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        git_in(dir.path(), &["add", "a.txt"]);
        git_in(dir.path(), &["commit", "-q", "-m", "first"]);
        git_in(dir.path(), &["branch", "feat/loose"]);
        git_in(dir.path(), &["branch", "feat/packed"]);
        // Pack existing refs, then create a new loose ref alongside packed refs.
        git_in(dir.path(), &["pack-refs", "--all"]);
        git_in(dir.path(), &["branch", "feat/after-pack"]);

        // Add a remote tracking ref and symbolic remote HEAD.
        let head_oid = crate::engine::git_cli::git_text(dir.path(), &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        git_in(
            dir.path(),
            &["update-ref", "refs/remotes/origin/main", &head_oid],
        );
        git_in(
            dir.path(),
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        );

        let gix_refs = list_refs_for_prefixes(dir.path(), &["refs/heads/", "refs/remotes/"])
            .unwrap()
            .expect("gix ref listing");
        let cli_refs = crate::engine::git_cli::git_text(
            dir.path(),
            &[
                "for-each-ref",
                "--format=%(refname)%00%(objectname)",
                "refs/heads/",
                "refs/remotes/",
            ],
        )
        .unwrap();
        assert_eq!(
            gix_refs, cli_refs,
            "in-process ref listing must match `git for-each-ref`"
        );

        // Configure mixed-case subsection, multi-valued key, and worktree config override.
        git_in(
            dir.path(),
            &["config", "--local", "extensions.worktreeConfig", "true"],
        );
        git_in(
            dir.path(),
            &["config", "--local", "branch.FeatureCase.remote", "origin"],
        );
        git_in(
            dir.path(),
            &["config", "--local", "--add", "custom.multi", "first"],
        );
        git_in(
            dir.path(),
            &["config", "--local", "--add", "custom.multi", "second"],
        );
        git_in(
            dir.path(),
            &["config", "--local", "custom.override", "from-local"],
        );

        let wt_parent = tempfile::tempdir().expect("wt parent");
        let wt = wt_parent.path().join("linked");
        git_in(
            dir.path(),
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "wt-cfg",
                wt.to_str().unwrap(),
            ],
        );
        crate::test_support::trust_repo(&wt);
        git_in(
            &wt,
            &["config", "--worktree", "custom.override", "from-worktree"],
        );

        let gix_cfg = config_snapshot(&wt).unwrap().expect("gix config snapshot");
        let cli_raw = crate::engine::git_cli::git_text(&wt, &["config", "--list", "-z"]).unwrap();
        let cli_cfg: HashMap<String, String> = cli_raw
            .split('\0')
            .filter(|e| !e.is_empty())
            .map(|e| match e.split_once('\n') {
                Some((k, v)) => (k.to_string(), v.to_string()),
                None => (e.to_string(), String::new()),
            })
            .collect();

        assert_eq!(
            gix_cfg.get("branch.FeatureCase.remote").map(String::as_str),
            Some("origin")
        );
        assert_eq!(
            gix_cfg.get("custom.multi").map(String::as_str),
            Some("second")
        );
        assert_eq!(
            gix_cfg.get("custom.override").map(String::as_str),
            Some("from-worktree")
        );
        for (k, v) in &cli_cfg {
            assert_eq!(
                gix_cfg.get(k),
                Some(v),
                "config key `{k}` differed between gix and `git config --list -z`"
            );
        }
    }

    #[test]
    fn shortstat_worktree_and_branch_churn_parity_and_fallbacks() {
        let dir = git_repo();

        // 1. Unborn HEAD must fall back cleanly (Ok(None)).
        assert_eq!(
            measure_worktree_shortstat(dir.path()).unwrap(),
            None,
            "unborn HEAD must fall back to git_cli"
        );

        std::fs::write(dir.path().join("keep.txt"), "line1\nline2\nline3\n").unwrap();
        std::fs::write(dir.path().join("del.txt"), "gone1\ngone2\n").unwrap();
        std::fs::write(dir.path().join("bin.dat"), b"\x00\x01\x02\x03").unwrap();
        std::fs::write(dir.path().join("crlf.txt"), "alpha\nbeta\n").unwrap();
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-q", "-m", "base"]);

        // Clean worktree => (0, 0, 0).
        assert_eq!(
            measure_worktree_shortstat(dir.path()).unwrap(),
            Some((0, 0, 0))
        );

        let cli_worktree_stat = |p: &Path| {
            let out =
                crate::engine::git_cli::git_text(p, &["diff", "HEAD", "--shortstat"]).unwrap();
            let s = crate::engine::worktree::parse_shortstat(&out).unwrap();
            (s.files_changed, s.insertions, s.deletions)
        };

        // 2. Modified text + binary + CRLF with autocrlf=input.
        git_in(dir.path(), &["config", "--local", "core.autocrlf", "input"]);
        std::fs::write(
            dir.path().join("keep.txt"),
            "line1\nchanged\nline3\nextra\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("bin.dat"), b"\x00\x09\x08\x07\x06").unwrap();
        std::fs::write(dir.path().join("crlf.txt"), "alpha\r\nbeta\r\ngamma\r\n").unwrap();
        assert_eq!(
            measure_worktree_shortstat(dir.path()).unwrap(),
            Some(cli_worktree_stat(dir.path())),
            "modified + binary + CRLF worktree shortstat parity"
        );

        // 3. Added file (staged) without deletions.
        std::fs::write(dir.path().join("added.txt"), "a1\na2\na3\n").unwrap();
        git_in(dir.path(), &["add", "added.txt"]);
        assert_eq!(
            measure_worktree_shortstat(dir.path()).unwrap(),
            Some(cli_worktree_stat(dir.path())),
            "staged addition worktree shortstat parity"
        );

        // Commit the branch changes and test branch churn shortstat (<base>...<branch>).
        let base_oid = crate::engine::git_cli::git_text(dir.path(), &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        git_in(dir.path(), &["checkout", "-q", "-b", "feature/churn"]);
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-q", "-m", "feature changes"]);
        let tip_oid = crate::engine::git_cli::git_text(dir.path(), &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Advance main with an unrelated commit so base...tip needs merge-base.
        git_in(dir.path(), &["checkout", "-q", "-"]);
        git_in(
            dir.path(),
            &[
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "unrelated main advance",
            ],
        );
        let new_main_oid = crate::engine::git_cli::git_text(dir.path(), &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let cli_churn_raw = crate::engine::git_cli::git_text(
            dir.path(),
            &[
                "diff",
                "--shortstat",
                &format!("{new_main_oid}...{tip_oid}"),
            ],
        )
        .unwrap();
        let cli_churn = crate::engine::worktree::parse_shortstat(&cli_churn_raw).unwrap();
        assert_eq!(
            measure_branch_churn_shortstat(dir.path(), &new_main_oid, &tip_oid).unwrap(),
            Some((
                cli_churn.files_changed,
                cli_churn.insertions,
                cli_churn.deletions
            )),
            "branch churn shortstat parity across moved base"
        );

        // 4. Deleted file (no additions).
        std::fs::remove_file(dir.path().join("del.txt")).unwrap();
        assert_eq!(
            measure_worktree_shortstat(dir.path()).unwrap(),
            Some(cli_worktree_stat(dir.path())),
            "deleted file worktree shortstat parity"
        );
        git_in(dir.path(), &["checkout", "--", "del.txt"]);

        // 5. Custom diff attribute falls back cleanly (Ok(None)).
        std::fs::write(dir.path().join(".gitattributes"), "keep.txt diff=custom\n").unwrap();
        std::fs::write(dir.path().join("keep.txt"), "line1\nmodified-again\n").unwrap();
        assert_eq!(
            measure_worktree_shortstat(dir.path()).unwrap(),
            None,
            "custom diff attribute must fall back cleanly to git_cli"
        );
        std::fs::remove_file(dir.path().join(".gitattributes")).unwrap();

        // 6. Submodule (gitlink 160000 in index) falls back cleanly (Ok(None)).
        git_in(
            dir.path(),
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{base_oid},submod"),
            ],
        );
        assert_eq!(
            measure_worktree_shortstat(dir.path()).unwrap(),
            None,
            "submodule gitlink must fall back cleanly to git_cli"
        );
    }
}
