//! Bounded in-memory per-file blame summary cache for ownership reports.
//!
//! Modeled on `lang_cache` (in `git_reader.rs`) and `ref_cache` byte bounds:
//! each repository entry stores compact per-file summaries (blob OID, author
//! line counts, commit timestamp histogram, latest commit timestamp, primary
//! author) rather than raw `git blame --porcelain` text.
//!
//! Nothing here is a source of truth: a miss or invalidation is always
//! recomputed via `git blame`, and age buckets / half-life / orphaned-file
//! thresholds are recomputed against the current `now_secs` on every report
//! build.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock, PoisonError};

use crate::engine::ref_cache::BlameEnvStamp;

/// Maximum number of repositories retained at once, oldest-first eviction.
pub(crate) const MAX_REPOS: usize = 8;

/// Maximum cached files per repository (twice the max ownership sample cap of 512).
pub(crate) const MAX_FILES_PER_REPO: usize = 1024;

/// Maximum approximate memory bytes across all repositories (16 MiB).
pub(crate) const MAX_TOTAL_BYTES: usize = 16 * 1024 * 1024;

/// Maximum approximate memory bytes for a single repository (8 MiB).
pub(crate) const MAX_REPO_BYTES: usize = 8 * 1024 * 1024;

/// Author line contribution within one blamed file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AuthorLineCount {
    pub author_name: String,
    pub author_email: String,
    pub lines: usize,
}

impl AuthorLineCount {
    fn approx_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.author_name.len() + self.author_email.len()
    }
}

/// Compact per-file blame summary stored in memory.
///
/// Commit timestamps are stored as `(timestamp, line_count)` pairs so age
/// buckets, `line_ages_days`, and `half_life_days` can be recomputed exactly
/// against any `now_secs` without storing one timestamp per line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileBlameSummary {
    pub blob_oid: String,
    pub total_lines: usize,
    pub author_lines: Vec<AuthorLineCount>,
    pub commit_timestamps: Vec<(i64, usize)>,
    pub latest_commit_timestamp: i64,
    pub primary_author: Option<(String, String, usize)>,
}

impl FileBlameSummary {
    /// Approximate heap + inline memory footprint of this entry including its
    /// map key path.
    pub(crate) fn approx_bytes(&self, path: &str) -> usize {
        let authors_bytes: usize = self
            .author_lines
            .iter()
            .map(AuthorLineCount::approx_bytes)
            .sum();
        let timestamps_bytes = self.commit_timestamps.len() * std::mem::size_of::<(i64, usize)>();
        let primary_bytes = self
            .primary_author
            .as_ref()
            .map_or(0, |(name, email, _)| name.len() + email.len());
        std::mem::size_of::<Self>()
            + path.len()
            + self.blob_oid.len()
            + authors_bytes
            + timestamps_bytes
            + primary_bytes
    }
}

/// Environment key under which a repository's cached per-file summaries are valid.
/// Any change to `blame_cap`, mailmap inputs, or config/replace/shallow/grafts
/// invalidates the repository's cached summaries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RepoBlameKey {
    pub blame_cap: usize,
    pub mailmap: String,
    pub env_stamp: BlameEnvStamp,
}

/// Cached per-file blame state for a single repository at a recorded `HEAD`.
#[derive(Clone, Debug)]
pub(crate) struct RepoBlameState {
    pub key: RepoBlameKey,
    pub head: String,
    pub files: HashMap<String, FileBlameSummary>,
    pub approx_bytes: usize,
}

impl RepoBlameState {
    pub(crate) fn new(
        key: RepoBlameKey,
        head: String,
        files: HashMap<String, FileBlameSummary>,
    ) -> Self {
        let files_bytes: usize = files
            .iter()
            .map(|(path, summary)| summary.approx_bytes(path))
            .sum();
        let approx_bytes =
            std::mem::size_of::<Self>() + key.mailmap.len() + head.len() + files_bytes;
        Self {
            key,
            head,
            files,
            approx_bytes,
        }
    }
}

#[derive(Default)]
struct Store {
    /// Oldest-inserted repository first.
    order: Vec<PathBuf>,
    repos: HashMap<PathBuf, RepoBlameState>,
    total_bytes: usize,
}

impl Store {
    fn remove_repo(&mut self, repo: &PathBuf) -> Option<RepoBlameState> {
        self.order.retain(|key| key != repo);
        let removed = self.repos.remove(repo)?;
        self.total_bytes = self.total_bytes.saturating_sub(removed.approx_bytes);
        Some(removed)
    }

    fn put_with_limits(
        &mut self,
        repo: PathBuf,
        state: RepoBlameState,
        max_repos: usize,
        max_files_per_repo: usize,
        max_repo_bytes: usize,
        max_total_bytes: usize,
    ) {
        self.remove_repo(&repo);
        if state.files.is_empty()
            || state.files.len() > max_files_per_repo
            || state.approx_bytes > max_repo_bytes
            || state.approx_bytes > max_total_bytes
        {
            return;
        }
        while self.repos.len() >= max_repos
            || self.total_bytes.saturating_add(state.approx_bytes) > max_total_bytes
        {
            let Some(oldest) = self.order.first().cloned() else {
                break;
            };
            self.remove_repo(&oldest);
        }
        self.total_bytes = self.total_bytes.saturating_add(state.approx_bytes);
        self.order.push(repo.clone());
        self.repos.insert(repo, state);
    }
}

fn store() -> &'static Mutex<Store> {
    static STORE: OnceLock<Mutex<Store>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(Store::default()))
}

/// Takes `repo`'s cached state out of the store so `measure_ownership` holds
/// no lock while running `git blame`.
pub(crate) fn take(repo: &PathBuf) -> Option<RepoBlameState> {
    let mut store = store().lock().unwrap_or_else(PoisonError::into_inner);
    store.remove_repo(repo)
}

/// Stores `state` for `repo`, evicting oldest repositories first until both
/// `MAX_REPOS` and `MAX_TOTAL_BYTES` hold.
pub(crate) fn put(repo: PathBuf, state: RepoBlameState) {
    let mut store = store().lock().unwrap_or_else(PoisonError::into_inner);
    store.put_with_limits(
        repo,
        state,
        MAX_REPOS,
        MAX_FILES_PER_REPO,
        MAX_REPO_BYTES,
        MAX_TOTAL_BYTES,
    );
}

/// Forgets one repository's cached blame summaries, as a cold start would.
#[cfg(test)]
pub(crate) fn forget(repo: &std::path::Path) {
    let key = repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf());
    let _ = take(&key);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::ref_cache::blame_env_stamp;
    use crate::procguard::LockedSpawn;

    fn sample_summary(blob_oid: &str, extra_authors: usize) -> FileBlameSummary {
        let author_lines: Vec<AuthorLineCount> = (0..extra_authors.max(1))
            .map(|i| AuthorLineCount {
                author_name: format!("Author {i}"),
                author_email: format!("author{i}@example.com"),
                lines: 10,
            })
            .collect();
        FileBlameSummary {
            blob_oid: blob_oid.to_string(),
            total_lines: 10 * author_lines.len(),
            author_lines,
            commit_timestamps: vec![(1_700_000_000, 10)],
            latest_commit_timestamp: 1_700_000_000,
            primary_author: Some(("Author 0".into(), "author0@example.com".into(), 10)),
        }
    }

    fn make_state(head: &str, files_count: usize, authors_per_file: usize) -> RepoBlameState {
        let dir = tempfile::tempdir().unwrap();
        std::process::Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(dir.path())
            .status_locked()
            .unwrap();
        let env_stamp = blame_env_stamp(dir.path()).expect("stamp");
        let mut files = HashMap::new();
        for i in 0..files_count {
            files.insert(
                format!("src/file_{i}.rs"),
                sample_summary(&format!("{i:040x}"), authors_per_file),
            );
        }
        RepoBlameState::new(
            RepoBlameKey {
                blame_cap: 16 * 1024 * 1024,
                mailmap: "tree=absent".to_string(),
                env_stamp,
            },
            head.to_string(),
            files,
        )
    }

    #[test]
    fn evicts_oldest_repository_when_repo_count_exceeded() {
        let mut store = Store::default();
        let base = make_state("head0", 1, 1);
        for i in 0..4 {
            store.put_with_limits(
                PathBuf::from(format!("/repo/{i}")),
                base.clone(),
                2,
                MAX_FILES_PER_REPO,
                MAX_REPO_BYTES,
                MAX_TOTAL_BYTES,
            );
        }
        assert_eq!(store.repos.len(), 2);
        assert!(!store.repos.contains_key(&PathBuf::from("/repo/0")));
        assert!(!store.repos.contains_key(&PathBuf::from("/repo/1")));
        assert!(store.repos.contains_key(&PathBuf::from("/repo/2")));
        assert!(store.repos.contains_key(&PathBuf::from("/repo/3")));
    }

    #[test]
    fn evicts_oldest_repository_when_total_byte_budget_exceeded() {
        let mut store = Store::default();
        let state = make_state("head0", 4, 4);
        let single_bytes = state.approx_bytes;
        assert!(single_bytes > 0);
        // Budget fits at most 2 repositories.
        let budget = single_bytes * 2 + 16;
        for i in 0..3 {
            store.put_with_limits(
                PathBuf::from(format!("/repo/{i}")),
                state.clone(),
                MAX_REPOS,
                MAX_FILES_PER_REPO,
                budget,
                budget,
            );
        }
        assert_eq!(store.repos.len(), 2);
        assert!(store.total_bytes <= budget);
        assert!(!store.repos.contains_key(&PathBuf::from("/repo/0")));
        assert!(store.repos.contains_key(&PathBuf::from("/repo/1")));
        assert!(store.repos.contains_key(&PathBuf::from("/repo/2")));
    }
}
