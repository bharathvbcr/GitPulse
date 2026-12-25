// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Native port of the desktop diff engine and its GPUI viewer.
//!
//! | Rust module      | Ported from                   |
//! | ---------------- | ----------------------------- |
//! | [`parse`]        | `src/lib/diff/wordDiff.ts`    |
//! | [`word_diff`]    | `src/lib/diff/wordDiff.ts`    |
//! | [`row_model`]    | `src/lib/diff/rowModel.ts`    |
//! | [`outline`]      | `src/lib/diff/outline.ts`     |
//! | [`git_paths`]    | `src/lib/diff/gitPaths.ts`    |
//! | [`minimap`]      | `src/lib/diff/minimap.ts`     |
//! | [`presentation`] | wording and tones, in Rune    |
//! | [`view`]         | core of `DiffViewer.svelte`   |
//!
//! The TypeScript stays the shipping implementation. Both sides run
//! `fixtures/diff-parity-fixtures.json`, so a change to either one that the
//! other does not follow fails a test.

pub mod bench;
pub mod git_paths;
pub mod minimap;
pub mod outline;
pub mod parse;
pub mod presentation;
pub mod row_model;
pub mod view;
pub mod word_diff;

/// Whitespace as JavaScript's `\s` and `trim()` define it, which is not
/// Rust's `char::is_whitespace`: JS has U+FEFF and lacks U+0085.
pub(crate) fn is_js_space(ch: char) -> bool {
    ch == '\u{feff}' || (ch != '\u{85}' && ch.is_whitespace())
}
