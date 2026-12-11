//! Core diff and conflict resolution utilities shared between `waylode-core` and `src-tauri`.

pub mod conflict;
pub mod conflict_fs;
pub mod conflict_session;
pub mod patch_builder;
pub mod word_diff;

pub use conflict_fs::*;
