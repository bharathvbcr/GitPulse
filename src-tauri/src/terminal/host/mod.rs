//! The terminal host: PTYs held by a process of their own, `gitpulse-ptyd`,
//! so that a GitPulse app that quits or dies takes no terminal with it.
//!
//! `docs/TERMINAL_HOST.md` is the design. In short: [`server`] runs the same
//! engine the app runs in-process and answers one connected app over a private
//! unix socket ([`proto`]); [`client`] is the app's side, behind the unchanged
//! `terminal::` functions; [`receipts`] keeps every exit on disk until an app
//! has recorded it; [`transcripts`] keeps each session's output on disk, bounded,
//! so it can be read after the session is gone. [`legacy`] reaches the host of
//! the previous protocol through [`compat_v4`], a frozen copy of its frames, so
//! a protocol bump does not orphan the sessions that host still holds.

pub mod client;
pub mod compat_v4;
pub mod legacy;
pub mod proto;
mod receipts;
pub mod server;
mod transcripts;

use std::path::PathBuf;

pub use proto::PROTOCOL;

/// The host's executable, found beside the app's own (`Contents/MacOS`).
pub const BINARY: &str = "waylode-ptyd";
/// An explicit path to the host executable, for development builds and tests.
pub const BINARY_ENV: &str = "WAYLODE_PTYD";
/// Legacy environment variable for [`BINARY_ENV`].
pub const LEGACY_BINARY_ENV: &str = "GITPULSE_PTYD";
/// Where receipts live inside the host directory.
const RECEIPTS_DIR: &str = "receipts";
/// Where each session's saved output lives inside the host directory.
const TRANSCRIPTS_DIR: &str = "transcripts";

/// The host directory in Waylode's config directory.
pub fn default_dir() -> Option<PathBuf> {
    crate::tool_config::default_config_dir().map(|dir| dir.join("pty-host"))
}

/// The pre-rename `gitpulse-ptyd` host directory (`GitPulse/pty-host` or `gitpulse/pty-host`).
pub fn legacy_dir() -> Option<PathBuf> {
    crate::tool_config::legacy_config_dir().map(|dir| dir.join("pty-host"))
}

/// The controller socket a host of `protocol` listens on. Versioned, so an app
/// never speaks to a host of another protocol by accident.
///
/// Known limitation: while this path lives on disk rather than being passed via
/// an inherited file descriptor, another same-UID process could still connect
/// directly to it. Full token-based controller authentication is tracked as a
/// follow-up.
pub fn socket_name(protocol: u32) -> String {
    format!("ptyd-v{protocol}.sock")
}

/// The dedicated read-only observer socket a host of `protocol` listens on.
/// Every connection accepted here is pinned to read-only observer mode by the
/// server and cannot run mutating PTY commands.
pub fn observer_socket_name(protocol: u32) -> String {
    format!("ptyd-v{protocol}-observer.sock")
}

/// The one-owner lock a host of `protocol` holds.
pub fn lock_name(protocol: u32) -> String {
    format!("ptyd-v{protocol}.lock")
}

/// The protocol a socket name in the host directory is for.
pub fn socket_protocol(name: &str) -> Option<u32> {
    name.strip_prefix("ptyd-v")?
        .strip_suffix(".sock")?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_names_carry_their_protocol_and_nothing_else_parses_as_one() {
        assert_eq!(socket_name(1), "ptyd-v1.sock");
        assert_eq!(observer_socket_name(5), "ptyd-v5-observer.sock");
        assert_eq!(socket_protocol(&socket_name(7)), Some(7));
        assert_eq!(socket_protocol(&observer_socket_name(7)), None);
        for other in [
            "ptyd-v.sock",
            "ptyd-vx.sock",
            "ptyd-v1.lock",
            "agent-notify.sock",
            "ptyd-v1.sock.tmp",
        ] {
            assert_eq!(socket_protocol(other), None, "{other}");
        }
    }
}
