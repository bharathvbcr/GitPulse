// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The rules of History, without a window.

pub mod announce;
pub mod author;
pub mod copy;
pub mod current;
pub mod decorations;
pub mod draw;
pub mod failure;
pub mod files;
pub mod filter;
#[cfg(test)]
pub(crate) mod fixture;
pub mod interaction;
pub mod layout;
pub mod lists;
pub mod pane;
pub mod provenance;
pub mod pull;
pub mod rebase;
pub mod reflog;
pub mod review;
pub mod scope;
pub mod selection;
pub mod suspects;
pub mod walk;
pub mod words;

/// The first letters of a hash, as Git abbreviates it.
pub fn short(hash: &str, length: usize) -> &str {
    hash.char_indices()
        .nth(length)
        .map_or(hash, |(end, _)| &hash[..end])
}
