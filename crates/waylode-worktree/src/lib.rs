// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Library surface for `waylode-worktree` and `waylode-rustc`.
//!
//! Exposes the shared zero-copy content-addressed Rust build cache (`build_cache`)
//! used by both the `waylode-rustc` `RUSTC_WRAPPER` binary and the
//! `waylode-worktree build` / `cache-stats` subcommands.

/// The test home, set up before `main`: this target links the library without
/// its test-only stores, so without it a test writes to the real profile.
#[cfg(test)]
#[path = "../../../src-tauri/src/test_support/env.rs"]
mod hermetic_env;

pub use waylode_lib::build_cache;
pub mod campaign_formal;
