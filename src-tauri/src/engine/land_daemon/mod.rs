//! Local-socket land coordinator daemon (`wayloded --land-daemon`).
//!
//! Hosts one authoritative [`crate::engine::land_queue::LandQueueRegistry`]
//! behind a user-private Unix domain socket (or Windows local named pipe)
//! backed by a SQLite write-ahead log (`land_wal.sqlite`).
//!
//! Both desktop (`cmd_worktree_merge_batch`) and `waylode-mcp`
//! (`waylode_worktree_merge_batch`) connect as thin RPC clients so concurrent
//! requests coalesce in a single 10ms AIMD batch window, in-flight batches
//! survive client disconnect, and unfinished WAL entries recover on restart
//! without duplicating commits already recorded in `land_identities`.

pub mod client;
pub mod proto;
pub mod server;
#[cfg(all(test, unix))]
mod tests;
pub mod wal;

use std::path::{Path, PathBuf};
use std::time::Duration;

pub use proto::PROTOCOL;

/// Executable name for the headless daemon that hosts `--land-daemon`.
pub const BINARY: &str = "wayloded";
/// Explicit path override for the coordinator daemon binary (tests/dev).
pub const BINARY_ENV: &str = "WAYLODE_LAND_DAEMON_BIN";
/// Explicit directory override for the coordinator daemon socket/lock/WAL.
pub const DIR_ENV: &str = "WAYLODE_LAND_DAEMON_DIR";

/// Default idle timeout before an idle coordinator exits cleanly.
pub const DEFAULT_IDLE_EXIT: Duration = Duration::from_secs(30);
/// Minimum allowed `--idle-exit-ms`.
pub const MIN_IDLE_EXIT: Duration = Duration::from_millis(500);
/// Maximum allowed `--idle-exit-ms`.
pub const MAX_IDLE_EXIT: Duration = Duration::from_secs(60 * 60);

/// Default directory for the land daemon socket, lock, and WAL.
pub fn default_dir() -> Option<PathBuf> {
    if let Some(override_dir) = std::env::var_os(DIR_ENV) {
        let path = PathBuf::from(override_dir);
        if path.is_absolute() {
            return Some(path);
        }
    }
    crate::tool_config::default_config_dir().map(|dir| dir.join("land-daemon"))
}

/// Versioned Unix domain socket filename inside the daemon directory.
pub fn socket_name(protocol: u32) -> String {
    format!("landd-v{protocol}.sock")
}

/// Full path to the Unix domain socket inside `dir`.
pub fn socket_path(dir: &Path, protocol: u32) -> PathBuf {
    dir.join(socket_name(protocol))
}

/// Single-owner lock filename inside the daemon directory.
pub fn lock_name(protocol: u32) -> String {
    format!("landd-v{protocol}.lock")
}

/// Full path to the single-owner lock file inside `dir`.
pub fn lock_path(dir: &Path, protocol: u32) -> PathBuf {
    dir.join(lock_name(protocol))
}

/// SQLite write-ahead log path inside `dir`.
pub fn wal_path(dir: &Path) -> PathBuf {
    dir.join("land_wal.sqlite")
}

/// User-private Windows named pipe path scoped to `dir` and protocol version.
#[cfg(windows)]
pub fn named_pipe_path(dir: &Path, protocol: u32) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(dir.to_string_lossy().as_bytes());
    if let Ok(user) = std::env::var("USERNAME") {
        hasher.update(b"\0");
        hasher.update(user.as_bytes());
    }
    let digest = hasher.finalize();
    let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!(r"\\.\pipe\waylode-landd-v{protocol}-{hex}")
}
