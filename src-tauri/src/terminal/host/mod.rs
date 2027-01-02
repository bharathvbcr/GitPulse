// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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

#[cfg(unix)]
pub mod bridge;
#[cfg(unix)]
pub mod client;
#[cfg(unix)]
pub mod compat_v4;
#[cfg(unix)]
pub mod legacy;
pub mod proto;
#[cfg(unix)]
mod receipts;
#[cfg(unix)]
pub mod server;
pub mod takeover;
#[cfg(unix)]
pub mod transcripts;

#[cfg(unix)]
use std::path::PathBuf;

pub use proto::PROTOCOL;

/// The host's executable, found beside the app's own (`Contents/MacOS`).
pub const BINARY: &str = "waylode-ptyd";
/// An explicit path to the host executable, for development builds and tests.
pub const BINARY_ENV: &str = "WAYLODE_PTYD";
/// Legacy environment variable for [`BINARY_ENV`].
pub const LEGACY_BINARY_ENV: &str = "GITPULSE_PTYD";
/// The host's folder inside a profile.
#[cfg(unix)]
const DIR: &str = "pty-host";
/// Where receipts live inside the host directory.
#[cfg(unix)]
const RECEIPTS_DIR: &str = "receipts";
/// Where each session's saved output lives inside the host directory.
#[cfg(unix)]
const TRANSCRIPTS_DIR: &str = "transcripts";

/// The host directory in Waylode's runtime directory.
#[cfg(unix)]
pub fn default_dir() -> Option<PathBuf> {
    crate::path_layout::runtime_subdir_validated(DIR, 24)
}

/// The folders of the one-owner lock of the host in `dir`
/// (`daemon_lock::acquire_in`): the person's own host locks in
/// `path_layout::lock_dir`, any other in `dir`.
///
/// Not the [`settings_dir`], where the app and the daemon do look: a host there
/// keeps its sessions, receipts, saved output and key in its own folder and
/// shares none with this one, and to refuse beside it would leave the person
/// without terminals until its last session ended. It is one of the
/// [`earlier_dirs`] instead.
#[cfg(unix)]
pub fn lock_dirs(dir: &std::path::Path) -> Vec<PathBuf> {
    let settings = settings_dir();
    let mut dirs = crate::path_layout::owner_lock_dirs(dir, default_dir(), DIR);
    dirs.retain(|place| place == dir || Some(place) != settings.as_ref());
    dirs
}

/// Where 0.2.0-beta.2 has its host on Linux: in the settings folder. `None` where
/// that is the folder of this version's host.
#[cfg(unix)]
pub(crate) fn settings_dir() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        return None;
    }
    crate::path_layout::config_dir()
        .map(|dir| dir.join(DIR))
        .filter(|dir| default_dir().as_ref() != Some(dir))
}

/// The folders where a host of an earlier version may still run sessions. One
/// speaks to it as to any host it leaves behind: it is listed and can be
/// stopped, or asked to exit when idle. The settings folder is held to the same
/// rule as this version's own (`local_socket::private_dir`).
#[cfg(unix)]
#[derive(Debug, Default)]
pub struct EarlierDirs {
    pub dirs: Vec<PathBuf>,
    /// Folders that are there, or may be, and are not looked in, each with why.
    /// Not the same as empty: a host there may run sessions.
    pub unusable: Vec<(PathBuf, String)>,
}

/// See [`EarlierDirs`].
#[cfg(unix)]
pub fn earlier_dirs() -> EarlierDirs {
    let mut found = EarlierDirs::default();
    if let Some(dir) = settings_dir() {
        let usable = match std::fs::symlink_metadata(&dir) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => Some(Err(error.to_string())),
            Ok(_) => Some(crate::local_socket::private_dir(&dir)),
        };
        match usable {
            None => {}
            Some(Ok(())) => found.dirs.push(dir),
            Some(Err(why)) => found.unusable.push((dir, why)),
        }
    }
    found.dirs.extend(legacy_dir());
    found
}

/// The pre-rename `gitpulse-ptyd` host directory (`GitPulse/pty-host` or `gitpulse/pty-host`).
#[cfg(unix)]
pub fn legacy_dir() -> Option<PathBuf> {
    crate::tool_config::legacy_config_dir().map(|dir| dir.join("pty-host"))
}

/// The socket a host of `protocol` listens on. Versioned, so an app never
/// speaks to a host of another protocol by accident.
#[cfg(unix)]
pub fn socket_name(protocol: u32) -> String {
    format!("ptyd-v{protocol}.sock")
}

/// The one-owner lock a host of `protocol` holds.
#[cfg(unix)]
pub fn lock_name(protocol: u32) -> String {
    format!("ptyd-v{protocol}.lock")
}

/// The protocol a socket name in the host directory is for.
#[cfg(unix)]
pub fn socket_protocol(name: &str) -> Option<u32> {
    name.strip_prefix("ptyd-v")?
        .strip_suffix(".sock")?
        .parse()
        .ok()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn socket_names_carry_their_protocol_and_nothing_else_parses_as_one() {
        assert_eq!(socket_name(1), "ptyd-v1.sock");
        assert_eq!(socket_protocol(&socket_name(7)), Some(7));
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
