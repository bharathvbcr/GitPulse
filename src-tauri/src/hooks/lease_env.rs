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

/// Set on the sessions Waylode launches to the folder of `cargo` / `go`
/// links, which their PATH starts with.
pub const BIN_ENV: &str = "WAYLODE_LEASE_BIN";
pub const LEGACY_BIN_ENV: &str = "GITPULSE_LEASE_BIN";

/// Waylode-managed local CAS root directory injected into leased builds.
pub const CACHE_ROOT_ENV: &str = "WAYLODE_CACHE_ROOT";
/// Local Unix domain socket path for the Waylode build/test cache daemon.
pub const CACHE_SOCK_ENV: &str = "WAYLODE_CACHE_SOCK";
/// Set to `1` / `true` to opt out of Waylode-managed local compiler/JS cache
/// injection and run uncached.
pub const CACHE_DISABLED_ENV: &str = "WAYLODE_CACHE_DISABLE";
/// Optional explicit override for the `sccache` or `waylode-rustc` wrapper binary.
pub const SCCACHE_BIN_ENV: &str = "WAYLODE_SCCACHE_BIN";
/// Optional explicit override for the `ccache` wrapper binary.
pub const CCACHE_BIN_ENV: &str = "WAYLODE_CCACHE_BIN";

/// Standard Rust, C/C++, and JS/TS local cache environment variable names
/// managed per-invocation by `lease_wrapper` without altering global user
/// config files such as `~/.cargo/config.toml`.
pub const RUSTC_WRAPPER_ENV: &str = "RUSTC_WRAPPER";
pub const SCCACHE_DIR_ENV: &str = "SCCACHE_DIR";
pub const SCCACHE_CACHE_SIZE_ENV: &str = "SCCACHE_CACHE_SIZE";
pub const CCACHE_DIR_ENV: &str = "CCACHE_DIR";
pub const TURBO_CACHE_DIR_ENV: &str = "TURBO_CACHE_DIR";
pub const NX_CACHE_DIRECTORY_ENV: &str = "NX_CACHE_DIRECTORY";
