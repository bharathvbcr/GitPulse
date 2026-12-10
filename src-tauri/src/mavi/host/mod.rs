//! The dedicated Mavi session host (`waylode-mavid`).
//!
//! Keeps Mavi `Session` instances, agent process groups, 24 MiB replay rings,
//! worktree fingerprints, and `wire::Pending` approval maps alive in a separate
//! Unix-socket daemon so quitting, restarting, or crashing Waylode never kills
//! running Mavi agents or disrupts `waylode-ptyd` terminals.

pub mod client;
pub mod proto;
pub mod server;

use std::path::PathBuf;

pub use proto::PROTOCOL;

/// The host's executable, found beside the app's own (`Contents/MacOS`).
pub const BINARY: &str = "waylode-mavid";
/// An explicit path to the host executable, for development builds and tests.
pub const BINARY_ENV: &str = "WAYLODE_MAVID";

/// The host directory in Waylode's config directory (`<config dir>/mavi-host`).
pub fn default_dir() -> Option<PathBuf> {
    crate::tool_config::default_config_dir().map(|dir| dir.join("mavi-host"))
}

/// The socket a Mavi host of `protocol` listens on (`mavid-v<PROTOCOL>.sock`).
pub fn socket_name(protocol: u32) -> String {
    format!("mavid-v{protocol}.sock")
}

/// The one-owner lock a Mavi host of `protocol` holds (`mavid-v<PROTOCOL>.lock`).
pub fn lock_name(protocol: u32) -> String {
    format!("mavid-v{protocol}.lock")
}

/// The protocol a socket name in the host directory is for.
pub fn socket_protocol(name: &str) -> Option<u32> {
    name.strip_prefix("mavid-v")?
        .strip_suffix(".sock")?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_names_carry_their_protocol_and_nothing_else_parses_as_one() {
        assert_eq!(socket_name(1), "mavid-v1.sock");
        assert_eq!(lock_name(1), "mavid-v1.lock");
        assert_eq!(socket_protocol(&socket_name(3)), Some(3));
        for other in [
            "mavid-v.sock",
            "mavid-vx.sock",
            "mavid-v1.lock",
            "ptyd-v6.sock",
            "mavid-v1.sock.tmp",
        ] {
            assert_eq!(socket_protocol(other), None, "{other}");
        }
    }
}
