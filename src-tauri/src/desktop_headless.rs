// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `desktop` without the window shell (`--no-default-features`, spec 004 T-25).
//!
//! `desktop/mod.rs` is the Tauri shell: menus, tray, window events, the exit
//! guard. A headless build has none of it, but `waylode-hook`, `waylode-mcp` and
//! `wayloded` still speak to a running app through `desktop::instance` and read
//! the launch-agent and identity-migration state beside it. Those files name no
//! Tauri item, so this root declares exactly them, at the paths they already
//! have, instead of moving or splitting anything in `desktop/`.
//!
//! `lib.rs` selects this file when `gui` is off and `desktop/mod.rs` when it is
//! on; the two never exist in one build.

#[path = "desktop/actions.rs"]
pub mod actions;
#[path = "desktop/awake/mod.rs"]
pub mod awake;
#[path = "desktop/bridge_migration.rs"]
pub mod bridge_migration;
#[path = "desktop/identity_migration.rs"]
pub mod identity_migration;
#[cfg(unix)]
#[path = "desktop/instance.rs"]
pub mod instance;
#[path = "desktop/launch_agent.rs"]
pub mod launch_agent;
#[path = "desktop/updater.rs"]
pub mod updater;
