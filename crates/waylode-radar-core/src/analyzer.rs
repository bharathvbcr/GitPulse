//! Headless subset of `analyzer` needed by `engine` without pulling
//! coverage-runner terminal path validators into `waylode-radar-core`.

#[path = "../../../src-tauri/src/analyzer/cargo_supply.rs"]
pub mod cargo_supply;
#[path = "../../../src-tauri/src/analyzer/conventional.rs"]
pub mod conventional;
#[path = "../../../src-tauri/src/analyzer/deps.rs"]
pub mod deps;
#[path = "../../../src-tauri/src/analyzer/filter.rs"]
pub mod filter;
#[path = "../../../src-tauri/src/analyzer/language.rs"]
pub mod language;
#[path = "../../../src-tauri/src/analyzer/loc_counter.rs"]
pub mod loc_counter;

pub use conventional::{ConventionalCommit, ConventionalCommitParser};
pub use deps::{DepsHealthReport, DepsScanner};
pub use filter::CommitFilter;
pub use language::{LanguageDetector, LanguageInfo, LinguistAttrs};
pub use loc_counter::{CommentSyntax, DiffChurn, LineCounts, LocCounter, StringSyntax};
