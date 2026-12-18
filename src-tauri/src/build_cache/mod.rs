//! Local content-addressed build and test cache daemon (`waylode-cache`).
//!
//! Parallel worktree lanes keep isolated `CARGO_TARGET_DIR` folders so
//! concurrent builds never contend on `.cargo-lock` or corrupt build scripts.
//! This module provides the shared, strictly local layer underneath them:
//!
//! * [`cas::LocalCas`]: content-addressed blob storage with atomic write+rename,
//!   logical and physical byte tracking, hard LRU disk-cap eviction, and a
//!   settled passing test-verdict index.
//! * [`daemon`]: a same-user local Unix domain socket daemon serving build
//!   artifacts, test verdicts, eviction, and health telemetry (`waylode-cache/v1`).
//! * [`verdict_digest`]: fail-closed input-digest hashing and package-graph
//!   incremental invalidation for [`crate::workbench::verification_gate`].
//!
//! All storage, hashing, and IPC stay strictly on the developer's machine. If
//! the daemon is unavailable or the cache directory is unwritable, callers
//! degrade gracefully to uncached local execution.

pub mod cas;
pub mod daemon;
pub mod verdict_digest;

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Default hard LRU disk cap for the local Waylode build/test cache: 20 GiB.
pub const DEFAULT_CACHE_MAX_BYTES: u64 = 20 * 1024 * 1024 * 1024;
/// Minimum configurable cache cap (1 MiB) so eviction math always has headroom.
pub const MIN_CACHE_MAX_BYTES: u64 = 1024 * 1024;
/// Maximum configurable cache cap (1 PiB), matching [`crate::storage::hygiene::global::CloneBudget`].
pub const MAX_CACHE_MAX_BYTES: u64 = 1024u64.pow(5);

/// Filesystem layout rooted at a Waylode-managed local cache directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheLayout {
    pub root: PathBuf,
    pub blobs_dir: PathBuf,
    pub tmp_dir: PathBuf,
    pub index_path: PathBuf,
    pub socket_path: PathBuf,
    pub sccache_dir: PathBuf,
    pub ccache_dir: PathBuf,
    pub turbo_cache_dir: PathBuf,
    pub nx_cache_dir: PathBuf,
}

impl CacheLayout {
    /// Derives every Waylode-managed local cache path under `root`.
    #[must_use]
    pub fn under(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            blobs_dir: root.join("blobs"),
            tmp_dir: root.join("tmp"),
            index_path: root.join("index.sqlite"),
            socket_path: root.join("cache.sock"),
            sccache_dir: root.join("sccache"),
            ccache_dir: root.join("ccache"),
            turbo_cache_dir: root.join("turbo"),
            nx_cache_dir: root.join("nx"),
            root,
        }
    }

    /// Default per-user cache layout under Waylode's config directory.
    #[must_use]
    pub fn default_user() -> Option<Self> {
        crate::tool_config::default_config_dir().map(|dir| Self::under(dir.join("build-cache")))
    }

    /// Ensures the cache root and its managed tool subdirectories exist and are
    /// writable by this user.
    pub fn ensure_dirs(&self) -> Result<(), String> {
        for dir in [
            &self.root,
            &self.blobs_dir,
            &self.tmp_dir,
            &self.sccache_dir,
            &self.ccache_dir,
            &self.turbo_cache_dir,
            &self.nx_cache_dir,
        ] {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("failed to create cache dir {}: {e}", dir.display()))?;
        }
        Ok(())
    }
}

/// Health and capacity telemetry for the local Waylode build/test cache,
/// surfaced through [`crate::storage::hygiene::global::CleanerState`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CacheHealthTelemetry {
    pub root: String,
    pub daemon_running: bool,
    pub max_bytes: u64,
    pub logical_bytes: u64,
    pub physical_bytes: u64,
    pub artifact_count: u64,
    pub verdict_count: u64,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_eviction_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub degraded_reason: Option<String>,
}

/// Collects best-effort health telemetry for the local cache at `root` using
/// `max_bytes` as the configured LRU cap. Never panics or blocks builds: if the
/// daemon is down or the index cannot be opened, reports `daemon_running: false`
/// and records `degraded_reason`.
#[must_use]
pub fn collect_health(root: &Path, max_bytes: u64) -> CacheHealthTelemetry {
    let layout = CacheLayout::under(root.to_path_buf());
    if let Ok(telemetry) = daemon::CacheClient::new(&layout.socket_path).health() {
        return CacheHealthTelemetry {
            max_bytes,
            ..telemetry
        };
    }
    if !layout.index_path.exists() {
        return CacheHealthTelemetry {
            root: layout.root.display().to_string(),
            daemon_running: false,
            max_bytes,
            degraded_reason: Some("local cache daemon is not running".into()),
            ..CacheHealthTelemetry::default()
        };
    }
    match cas::LocalCas::open_with_cap(&layout.root, max_bytes) {
        Ok(store) => store.health(false, Some("local cache daemon is not running".into())),
        Err(err) => CacheHealthTelemetry {
            root: layout.root.display().to_string(),
            daemon_running: false,
            max_bytes,
            degraded_reason: Some(err),
            ..CacheHealthTelemetry::default()
        },
    }
}

pub use cas::{EvictionReport, LocalCas, StoredArtifact, StoredVerdict};
pub use daemon::{CacheClient, CacheDaemonHandle, PROTOCOL_VERSION};
pub use verdict_digest::{
    compute_input_digest, resolve_subtree_oid, PackageGraph, PackageNode, TargetInputSpec,
};
