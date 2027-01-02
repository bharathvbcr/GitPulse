// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the host answers. The field names are those of the Rust types behind the
//! commands in `src-tauri/src`, so the host adapter is a plain conversion.
//!
//! A field the host left out reads as its default, so a view must not take a
//! default for a measurement: the host marks "not measured" with `None` or a
//! flag, and the models check it.

mod campaign;
mod conflict;
mod history;
mod policy;
mod restack;
mod stack;
mod tasks;
mod work;
mod worktree;

pub use campaign::*;
pub use conflict::*;
pub use history::*;
pub use policy::*;
pub use restack::*;
pub use stack::*;
pub use tasks::*;
pub use work::*;
pub use worktree::*;
