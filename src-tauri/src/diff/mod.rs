// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

pub mod conflict;
mod conflict_fs;
pub(crate) use conflict_fs::{content_token, write_regular_expecting, Expect, WriteFailure};
pub mod conflict_session;
pub mod index_entry;
pub mod patch_builder;
pub mod word_diff;

pub use conflict::{
    ConflictChunk, ConflictDocument, ConflictResolutionChoice, ConflictResolver, FileSegment,
};
pub use index_entry::IndexEntry;
pub use patch_builder::{DiffLineType, FilePatch, PatchBuilder, UnifiedDiffHunk, UnifiedDiffLine};
pub use word_diff::{compute_word_diff, DiffChunkKind, DiffSegment, IntraLineDiff};
