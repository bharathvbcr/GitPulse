pub mod conflict;
mod conflict_fs;
pub(crate) use conflict_fs::{content_token, write_regular_expecting, Expect, WriteFailure};
pub mod conflict_session;
pub mod context_expand;
pub mod patch_builder;
pub mod word_diff;

pub use conflict::{
    ConflictChunk, ConflictDocument, ConflictResolutionChoice, ConflictResolver, FileSegment,
};
pub use context_expand::{
    read_context_lines, slice_file_lines, ContextLine, ContextLinesSlice, MAX_CONTEXT_EXPAND_LINES,
};
pub use patch_builder::{DiffLineType, FilePatch, PatchBuilder, UnifiedDiffHunk, UnifiedDiffLine};
pub use word_diff::{compute_word_diff, DiffChunkKind, DiffSegment, IntraLineDiff};
