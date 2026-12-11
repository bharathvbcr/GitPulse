//! Core pure-Rust commit, language, and LOC analyzers shared between `waylode-core` and `src-tauri`.

pub mod conventional;
pub mod filter;
pub mod language;
pub mod loc_counter;

pub use conventional::{ConventionalCommit, ConventionalCommitParser};
pub use language::{LanguageDetector, LanguageInfo, LinguistAttrs};
pub use loc_counter::{CommentSyntax, DiffChurn, LocCounter};
