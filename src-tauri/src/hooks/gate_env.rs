//! The command-gate PATH wrapper's environment names and launch helper, on every platform.
//!
//! The wrapper itself (`gate_wrapper`) is Unix-only because it relies on
//! symlinks in `<config>/gate-bin`, but its constants and `launch_env` helper
//! are compiled everywhere so terminal spawn clears stale recursion markers on
//! every OS and reports ungated status honestly on Windows.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// Subcommand mode: `waylode-hook gate -- <program> [args]`.
pub const SUBCOMMAND: &str = "gate";

/// Recursion guard set by `gate_wrapper` before invoking `gate_child_command`
/// and before `exec`ing the real binary, so nested helper calls (such as `git`
/// spawned during policy checks) never loop back through `gate-bin`.
pub const HELD_ENV: &str = "WAYLODE_GATE_HELD";

/// Set on agent sessions Waylode launches to `<config>/gate-bin`, which their
/// `PATH` starts with on Unix.
pub const BIN_ENV: &str = "WAYLODE_GATE_BIN";

/// High-risk binaries symlinked into `<config>/gate-bin` pointing to
/// `waylode-hook`.
pub const PROGRAMS: [&str; 11] = [
    "git", "rm", "mv", "dd", "chmod", "chown", "kill", "pkill", "killall", "curl", "wget",
];

/// `<config>/gate-bin`: the folder of high-risk binary symlinks prepended to
/// launched agent sessions' `PATH` on Unix.
#[must_use]
pub fn bin_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("gate-bin")
}

/// Environment mutations for a launched agent terminal session so high-risk
/// binaries go through `<config>/gate-bin` first on `PATH`.
///
/// `None` removes a variable so a stale inherited `WAYLODE_GATE_BIN` or
/// `WAYLODE_GATE_HELD` from a parent process never masks or bypasses gating.
/// Nothing is added to `PATH` unless `enabled` is true and every expected link
/// in `gate-bin` exists on disk.
#[must_use]
pub fn launch_env(
    config_dir: Option<&Path>,
    existing_path: Option<&OsStr>,
    enabled: bool,
) -> Vec<(&'static str, Option<OsString>)> {
    #[cfg(unix)]
    {
        let bin = config_dir.map(bin_dir);
        let usable = enabled && bin.as_deref().is_some_and(super::gate_wrapper::links_ready);
        if let (true, Some(bin)) = (usable, bin) {
            return vec![
                (
                    "PATH",
                    Some(crate::sysload::lease::path_with_bin_first(
                        &bin,
                        existing_path,
                    )),
                ),
                (BIN_ENV, Some(bin.into_os_string())),
                (HELD_ENV, None),
            ];
        }
    }
    #[cfg(not(unix))]
    let _ = (config_dir, existing_path, enabled);

    vec![(BIN_ENV, None), (HELD_ENV, None)]
}
