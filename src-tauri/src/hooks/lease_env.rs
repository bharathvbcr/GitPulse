//! The lease wrapper's environment names, on every platform.
//!
//! The wrapper itself (`lease_wrapper`) is Unix-only, but the names it sets
//! are read everywhere: memory relief recognises a leased build by them and a
//! launched session has a stale inherited value removed. `lease_wrapper`
//! re-exports these, so both spellings name one constant.

/// Set to the slot number for everything a leased build starts, so a nested
/// `cargo` passes straight through instead of waiting on its own parent.
pub const HELD_ENV: &str = "WAYLODE_LEASE_HELD";
pub const LEGACY_HELD_ENV: &str = "GITPULSE_LEASE_HELD";

/// The shell shim's own "already gated" marker (`~/.claude-bin/cargo`).
pub const SHIM_HELD_ENV: &str = "CARGO_SLOT_HELD";

/// Set on the sessions Waylode launches to the folder of `cargo` / `go` / `git`
/// links, which their PATH starts with.
pub const BIN_ENV: &str = "WAYLODE_LEASE_BIN";
pub const LEGACY_BIN_ENV: &str = "GITPULSE_LEASE_BIN";

/// Set by the `PATH` `git` shim before delegating to the real `git` binary (and
/// by Waylode's internal `git_cli`), so nested or internal `git` invocations
/// pass straight through without recursing.
pub const GIT_SHIM_HELD_ENV: &str = "WAYLODE_GIT_SHIM_HELD";
pub const LEGACY_GIT_SHIM_HELD_ENV: &str = "GITPULSE_GIT_SHIM_HELD";

/// Set on Waylode-launched terminals and worktree shells to the folder
/// containing the `git` shim link so it is always stripped when resolving the
/// real `git` binary.
pub const GIT_SHIM_BIN_ENV: &str = "WAYLODE_GIT_SHIM_BIN";
pub const LEGACY_GIT_SHIM_BIN_ENV: &str = "GITPULSE_GIT_SHIM_BIN";
