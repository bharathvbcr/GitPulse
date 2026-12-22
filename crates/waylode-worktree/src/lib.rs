// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Library surface for `waylode-worktree` and `waylode-rustc`.
//!
//! Exposes the shared zero-copy content-addressed Rust build cache (`build_cache`)
//! used by both the `waylode-rustc` `RUSTC_WRAPPER` binary and the
//! `waylode-worktree build` / `cache-stats` subcommands.

pub use waylode_lib::build_cache;
pub mod campaign_formal;
