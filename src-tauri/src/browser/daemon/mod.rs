//! Standalone loopback browser daemon (`waylode-browserd`).
//!
//! Manages isolated, non-persistent headless browser contexts over a user-only
//! Unix socket inside [`crate::browser::profile_dir`], scoped by canonical
//! `repo_path` worktree root and caller session ownership (`owner_key`).

pub mod cdp;
pub mod client;
pub mod proto;
#[cfg(unix)]
pub mod server;

use std::path::PathBuf;
use std::time::Duration;

/// Wire protocol version spoken between `waylode-mcp` / `waylode` and `waylode-browserd`.
pub const PROTOCOL: u32 = 1;

/// Executable name for the browser daemon.
pub const BINARY: &str = "waylode-browserd";

/// Environment variable override for the `waylode-browserd` binary path.
pub const BINARY_ENV: &str = "WAYLODE_BROWSERD";

/// Environment variable override for the Chrome/Chromium binary path.
pub const CHROME_ENV: &str = "WAYLODE_CHROME";

/// Global cap on simultaneous headless browser contexts across all worktrees.
pub const MAX_DAEMON_SESSIONS: usize = crate::browser::MAX_PANES;

/// Default cap on simultaneous headless browser contexts per canonical worktree.
pub const MAX_SESSIONS_PER_REPO: usize = 4;

/// Default idle timeout before `waylode-browserd` exits when no sessions remain.
pub const DEFAULT_IDLE_EXIT: Duration = Duration::from_secs(60);

/// Default interval for reaping orphaned sessions whose owner process has exited.
pub const DEFAULT_REAP_INTERVAL: Duration = Duration::from_secs(1);

/// Default viewport width in CSS pixels for newly opened headless sessions.
pub const DEFAULT_VIEWPORT_WIDTH: u32 = 1280;

/// Default viewport height in CSS pixels for newly opened headless sessions.
pub const DEFAULT_VIEWPORT_HEIGHT: u32 = 800;

/// Default directory where `waylode-browserd` places its socket and lock file:
/// [`crate::browser::profile_dir`].
pub fn default_dir() -> Option<PathBuf> {
    crate::browser::profile_dir()
}

/// Versioned Unix socket filename inside `profile_dir()`.
pub fn socket_name(protocol: u32) -> String {
    format!("browserd-v{protocol}.sock")
}

/// Versioned single-owner lock filename inside `profile_dir()`.
pub fn lock_name(protocol: u32) -> String {
    format!("browserd-v{protocol}.lock")
}

/// Whether `waylode-browserd` is supported on this platform.
pub const SUPPORTED: bool = cfg!(unix);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_and_lock_names_are_versioned() {
        assert_eq!(socket_name(1), "browserd-v1.sock");
        assert_eq!(lock_name(1), "browserd-v1.lock");
    }
}
