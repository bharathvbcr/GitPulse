//! Pure-Rust desktop integration helpers shared by headless binaries and the
//! desktop shell: action descriptors, sleep-awake coordinator, identity
//! migration, macOS single-instance IPC client/server, and launch-agent checks.

pub mod actions;
pub mod awake;
pub mod identity_migration;
#[cfg(target_os = "macos")]
pub mod instance;
pub mod launch_agent;
