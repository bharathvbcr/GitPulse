//! The command-guard shim's environment names and policy constants, on every
//! platform.
//!
//! The shim itself (`guard_shim`) is Unix-only, matching `lease_wrapper`, but
//! the environment names and launcher classifications are read everywhere:
//! PTY spawns scrub stale inherited values on every platform and `agent_bus`
//! uses the guarded-launcher table to distinguish `shim_gated` sessions from
//! `ungated` ones.

/// Subcommand name for explicit invocation: `waylode-hook guard-shim -- <program> [args]`.
pub const SUBCOMMAND: &str = "guard-shim";

/// Re-entry guard set to `"1"` before `exec`-ing the real binary (and before
/// running policy evaluation in-process), so nested child invocations bypass
/// the shim and never recurse infinitely.
pub const HELD_ENV: &str = "WAYLODE_GUARD_HELD";

/// Set on Waylode-launched non-Claude agent PTYs (`codex`, `agy`, `grok`) to
/// the managed `guard-bin` directory prepended to their `PATH`.
pub const BIN_ENV: &str = "WAYLODE_GUARD_BIN";

/// Optional fail-closed policy override: when set to `"1"` or `"true"`, an
/// `Ask` verdict (or internal policy-evaluation failure) refuses execution
/// instead of emitting a warning to stderr and proceeding.
pub const FAIL_CLOSED_ENV: &str = "WAYLODE_GUARD_FAIL_CLOSED";

/// Initial set of high-risk binaries wrapped by symlinks in `guard-bin`.
pub const PROGRAMS: [&str; 6] = ["pkill", "killall", "git", "rm", "chmod", "chown"];

/// Non-Claude agent PTY launchers that receive the `guard-bin` PATH shim.
/// Claude Code already receives native `PreToolUse` hook injection via
/// `workbench::claude_hook`.
pub const GUARDED_LAUNCHERS: [&str; 3] = ["codex", "agy", "grok"];

/// Returns `true` when `launcher` is one of the non-Claude agent CLIs that
/// Waylode protects with the `guard-bin` PATH shim (`codex`, `agy`, `grok`).
#[must_use]
pub fn is_guarded_launcher(launcher: &str) -> bool {
    GUARDED_LAUNCHERS.contains(&launcher)
}

/// Whether a Waylode-launched PTY for `launcher` should have `guard-bin`
/// prepended to its `PATH` and `WAYLODE_GUARD_BIN` exported.
#[must_use]
pub fn should_inject_guard_bin(launcher: Option<&str>) -> bool {
    launcher.is_some_and(is_guarded_launcher)
}
