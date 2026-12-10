//! Deterministic per-worktree 10-port lease allocator and hook environment builder.
//!
//! Each worktree receives a collision-free 10-port block (`WAYLODE_PORT`..=`WAYLODE_PORT_END`)
//! keyed by the repository's common git directory and the worktree's lane identity.
//! Leases are persisted in `worktree-port-leases-v1.json` beside `worktree-hook-approvals-v1`
//! under Waylode's configuration directory, verified against active leases and currently
//! bound localhost TCP ports, and released when the worktree is removed.

use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// File name under Waylode's configuration directory, beside `worktree-hook-approvals-v1`.
const PORT_LEASES_FILE: &str = "worktree-port-leases-v1.json";

/// Size of each allocated port block (inclusive range: `start..=start + PORT_BLOCK_SIZE - 1`).
pub const PORT_BLOCK_SIZE: u16 = 10;

/// Base port for worktree blocks. Chosen above common dev server ports (3000–9999)
/// and below Linux's default ephemeral range (32768–60999).
const PORT_POOL_BASE: u16 = 10_000;

/// Number of 10-port blocks in the pool (`10000..=31999`, 2,200 blocks).
const PORT_POOL_BLOCKS: u16 = 2_200;

/// Allocated 10-port block for a worktree.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorktreePortRange {
    pub start: u16,
    pub end: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct PortLeaseRecord {
    repository: String,
    lane: String,
    start: u16,
    end: u16,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PortLeaseStore {
    #[serde(default)]
    leases: Vec<PortLeaseRecord>,
}

fn lease_mutex() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn lease_store_path() -> Result<PathBuf, CommandError> {
    #[cfg(test)]
    {
        Ok(crate::test_support::hermetic_config_dir().join(PORT_LEASES_FILE))
    }
    #[cfg(not(test))]
    {
        crate::tool_config::default_config_dir()
            .map(|dir| dir.join(PORT_LEASES_FILE))
            .ok_or_else(|| "Cannot resolve Waylode port lease storage".to_string())
            .map_err(CommandError::from)
    }
}

fn lease_key(repo_root: &Path, worktree_dir: &Path) -> Result<(String, String), CommandError> {
    let (_, common) = crate::repository_trust::git_directories(repo_root)?;
    let repository = common.to_string_lossy().into_owned();
    let lane = crate::engine::worktree::lane_identity(worktree_dir)
        .to_string_lossy()
        .into_owned();
    Ok((repository, lane))
}

fn read_store(path: &Path) -> PortLeaseStore {
    let Ok(text) = fs::read_to_string(path) else {
        return PortLeaseStore::default();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

fn write_store(path: &Path, store: &PortLeaseStore) -> Result<(), CommandError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Cannot create port lease storage directory: {e}"))?;
    }
    let json = serde_json::to_string_pretty(store).map_err(|e| e.to_string())?;
    let staged = path.with_extension("json.tmp");
    fs::write(&staged, json).map_err(|e| format!("Cannot write port lease store: {e}"))?;
    fs::rename(&staged, path)
        .map_err(|e| format!("Cannot commit port lease store: {e}"))
        .map_err(CommandError::from)
}

fn ranges_overlap(a_start: u16, a_end: u16, b_start: u16, b_end: u16) -> bool {
    a_start <= b_end && b_start <= a_end
}

fn block_ports_available(start: u16) -> bool {
    for offset in 0..PORT_BLOCK_SIZE {
        let port = start + offset;
        if TcpListener::bind(("127.0.0.1", port)).is_err() {
            return false;
        }
    }
    true
}

fn deterministic_start_block(repository: &str, lane: &str) -> u16 {
    let mut key = Vec::with_capacity(repository.len() + 1 + lane.len());
    key.extend_from_slice(repository.as_bytes());
    key.push(0);
    key.extend_from_slice(lane.as_bytes());
    let hash = crate::ledger::ids::fnv1a64(&key);
    (hash % u64::from(PORT_POOL_BLOCKS)) as u16
}

/// Acquires or returns the existing deterministic 10-port lease for `worktree_dir` in `repo_root`.
pub fn acquire_port_lease(
    repo_root: &Path,
    worktree_dir: &Path,
) -> Result<WorktreePortRange, CommandError> {
    let store_path = lease_store_path()?;
    acquire_port_lease_in(&store_path, repo_root, worktree_dir, block_ports_available)
}

fn acquire_port_lease_in<F>(
    store_path: &Path,
    repo_root: &Path,
    worktree_dir: &Path,
    is_block_free: F,
) -> Result<WorktreePortRange, CommandError>
where
    F: Fn(u16) -> bool,
{
    let (repository, lane) = lease_key(repo_root, worktree_dir)?;
    let _guard = lease_mutex()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut store = read_store(store_path);

    if let Some(existing) = store
        .leases
        .iter()
        .find(|r| r.repository == repository && r.lane == lane)
    {
        return Ok(WorktreePortRange {
            start: existing.start,
            end: existing.end,
        });
    }

    let first_block = deterministic_start_block(&repository, &lane);
    for step in 0..PORT_POOL_BLOCKS {
        let block_idx = (first_block + step) % PORT_POOL_BLOCKS;
        let start = PORT_POOL_BASE + block_idx * PORT_BLOCK_SIZE;
        let end = start + PORT_BLOCK_SIZE - 1;
        let collides_lease = store
            .leases
            .iter()
            .any(|r| ranges_overlap(r.start, r.end, start, end));
        if collides_lease {
            continue;
        }
        if !is_block_free(start) {
            continue;
        }
        store.leases.push(PortLeaseRecord {
            repository,
            lane,
            start,
            end,
        });
        write_store(store_path, &store)?;
        return Ok(WorktreePortRange { start, end });
    }

    Err("No free 10-port block available for worktree".into())
}

/// Looks up an existing port lease without allocating or probing TCP ports.
pub fn lookup_port_lease(repo_root: &Path, worktree_dir: &Path) -> Option<WorktreePortRange> {
    let store_path = lease_store_path().ok()?;
    let (repository, lane) = lease_key(repo_root, worktree_dir).ok()?;
    let _guard = lease_mutex()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let store = read_store(&store_path);
    store
        .leases
        .iter()
        .find(|r| r.repository == repository && r.lane == lane)
        .map(|r| WorktreePortRange {
            start: r.start,
            end: r.end,
        })
}

/// Releases the port lease held by `worktree_dir` in `repo_root`, if any.
pub fn release_port_lease(repo_root: &Path, worktree_dir: &Path) -> Result<(), CommandError> {
    let store_path = lease_store_path()?;
    release_port_lease_in(&store_path, repo_root, worktree_dir)
}

fn release_port_lease_in(
    store_path: &Path,
    repo_root: &Path,
    worktree_dir: &Path,
) -> Result<(), CommandError> {
    let (repository, lane) = lease_key(repo_root, worktree_dir)?;
    let _guard = lease_mutex()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut store = read_store(store_path);
    let before = store.leases.len();
    store
        .leases
        .retain(|r| !(r.repository == repository && r.lane == lane));
    if store.leases.len() != before {
        write_store(store_path, &store)?;
    }
    Ok(())
}

/// Builds the full environment variable list for worktree lifecycle hooks and
/// manual Run actions, including `WAYLODE_*` primary variables and `GITPULSE_*`
/// compatibility aliases.
pub fn build_hook_env(
    repo_root: &Path,
    worktree_dir: &Path,
    branch: &str,
    target_branch: Option<&str>,
    port_range: Option<WorktreePortRange>,
) -> Vec<(String, String)> {
    let root_path = crate::engine::process::plain_path_text(&repo_root.to_string_lossy());
    let worktree_path = crate::engine::process::plain_path_text(&worktree_dir.to_string_lossy());
    let workspace_name = worktree_dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if branch.is_empty() {
                "worktree".to_string()
            } else {
                branch.to_string()
            }
        });

    let mut env = vec![
        ("WAYLODE_ROOT_PATH".to_string(), root_path.clone()),
        ("GITPULSE_ROOT_PATH".to_string(), root_path),
        ("WAYLODE_WORKSPACE_NAME".to_string(), workspace_name.clone()),
        ("GITPULSE_WORKSPACE_NAME".to_string(), workspace_name),
        ("WAYLODE_WORKTREE_PATH".to_string(), worktree_path.clone()),
        ("GITPULSE_WORKTREE_PATH".to_string(), worktree_path),
        ("WAYLODE_BRANCH".to_string(), branch.to_string()),
        ("GITPULSE_BRANCH".to_string(), branch.to_string()),
    ];

    if let Some(target) = target_branch {
        env.push(("WAYLODE_TARGET_BRANCH".to_string(), target.to_string()));
        env.push(("GITPULSE_TARGET_BRANCH".to_string(), target.to_string()));
    }

    if let Some(ports) = port_range {
        let start = ports.start.to_string();
        let end = ports.end.to_string();
        env.push(("WAYLODE_PORT".to_string(), start.clone()));
        env.push(("GITPULSE_PORT".to_string(), start));
        env.push(("WAYLODE_PORT_END".to_string(), end.clone()));
        env.push(("GITPULSE_PORT_END".to_string(), end));
    }

    env
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn leases_are_deterministic_and_non_overlapping_across_worktrees() {
        let repo = crate::test_support::git_repo();
        let store_dir = tempdir().unwrap();
        let store_path = store_dir.path().join(PORT_LEASES_FILE);

        let wt_a = repo.path().join("wt-alpha");
        let wt_b = repo.path().join("wt-beta");
        fs::create_dir_all(&wt_a).unwrap();
        fs::create_dir_all(&wt_b).unwrap();

        let first = acquire_port_lease_in(&store_path, repo.path(), &wt_a, |_| true).unwrap();
        assert_eq!(first.end - first.start + 1, PORT_BLOCK_SIZE);

        // Idempotent re-acquire returns the same range.
        let again = acquire_port_lease_in(&store_path, repo.path(), &wt_a, |_| true).unwrap();
        assert_eq!(first, again);

        // A second worktree never overlaps the first.
        let second = acquire_port_lease_in(&store_path, repo.path(), &wt_b, |_| true).unwrap();
        assert_eq!(second.end - second.start + 1, PORT_BLOCK_SIZE);
        assert!(!ranges_overlap(
            first.start,
            first.end,
            second.start,
            second.end
        ));
    }

    #[test]
    fn skips_blocks_with_bound_localhost_tcp_ports() {
        let repo = crate::test_support::git_repo();
        let store_dir = tempdir().unwrap();
        let store_path = store_dir.path().join(PORT_LEASES_FILE);
        let wt = repo.path().join("wt-bound");
        fs::create_dir_all(&wt).unwrap();

        let (repo_key, lane_key) = lease_key(repo.path(), &wt).unwrap();
        let preferred_start =
            PORT_POOL_BASE + deterministic_start_block(&repo_key, &lane_key) * PORT_BLOCK_SIZE;

        // Bind one port inside the preferred block on localhost.
        let listener = TcpListener::bind(("127.0.0.1", preferred_start + 3));
        if let Ok(_guard) = listener {
            let leased =
                acquire_port_lease_in(&store_path, repo.path(), &wt, block_ports_available)
                    .unwrap();
            assert_ne!(leased.start, preferred_start);
            assert!(!ranges_overlap(
                preferred_start,
                preferred_start + PORT_BLOCK_SIZE - 1,
                leased.start,
                leased.end
            ));
        } else {
            // Even if preferred_start + 3 was already busy in the host, mock test proves skipping.
            let leased = acquire_port_lease_in(&store_path, repo.path(), &wt, |start| {
                start != preferred_start
            })
            .unwrap();
            assert_ne!(leased.start, preferred_start);
        }
    }

    #[test]
    fn releasing_a_lease_frees_its_slot() {
        let repo = crate::test_support::git_repo();
        let store_dir = tempdir().unwrap();
        let store_path = store_dir.path().join(PORT_LEASES_FILE);
        let wt = repo.path().join("wt-release");
        fs::create_dir_all(&wt).unwrap();

        let leased = acquire_port_lease_in(&store_path, repo.path(), &wt, |_| true).unwrap();
        release_port_lease_in(&store_path, repo.path(), &wt).unwrap();
        let store = read_store(&store_path);
        assert!(store.leases.is_empty());

        // Re-acquiring after release gets the same deterministic block back.
        let reacquired = acquire_port_lease_in(&store_path, repo.path(), &wt, |_| true).unwrap();
        assert_eq!(leased, reacquired);
    }

    #[test]
    fn build_hook_env_includes_waylode_and_gitpulse_aliases() {
        let env = build_hook_env(
            Path::new("/repo/main"),
            Path::new("/repo/wt-feature"),
            "feature/x",
            Some("main"),
            Some(WorktreePortRange {
                start: 12000,
                end: 12009,
            }),
        );
        let map: std::collections::HashMap<_, _> = env.into_iter().collect();
        assert_eq!(
            map.get("WAYLODE_ROOT_PATH").map(String::as_str),
            Some("/repo/main")
        );
        assert_eq!(
            map.get("GITPULSE_ROOT_PATH").map(String::as_str),
            Some("/repo/main")
        );
        assert_eq!(
            map.get("WAYLODE_WORKSPACE_NAME").map(String::as_str),
            Some("wt-feature")
        );
        assert_eq!(
            map.get("GITPULSE_WORKSPACE_NAME").map(String::as_str),
            Some("wt-feature")
        );
        assert_eq!(
            map.get("WAYLODE_WORKTREE_PATH").map(String::as_str),
            Some("/repo/wt-feature")
        );
        assert_eq!(
            map.get("GITPULSE_WORKTREE_PATH").map(String::as_str),
            Some("/repo/wt-feature")
        );
        assert_eq!(
            map.get("WAYLODE_BRANCH").map(String::as_str),
            Some("feature/x")
        );
        assert_eq!(
            map.get("GITPULSE_BRANCH").map(String::as_str),
            Some("feature/x")
        );
        assert_eq!(
            map.get("WAYLODE_TARGET_BRANCH").map(String::as_str),
            Some("main")
        );
        assert_eq!(
            map.get("GITPULSE_TARGET_BRANCH").map(String::as_str),
            Some("main")
        );
        assert_eq!(map.get("WAYLODE_PORT").map(String::as_str), Some("12000"));
        assert_eq!(map.get("GITPULSE_PORT").map(String::as_str), Some("12000"));
        assert_eq!(
            map.get("WAYLODE_PORT_END").map(String::as_str),
            Some("12009")
        );
        assert_eq!(
            map.get("GITPULSE_PORT_END").map(String::as_str),
            Some("12009")
        );
    }
}
