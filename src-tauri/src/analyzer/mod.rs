// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

pub mod cargo_supply;
pub mod conventional;
pub mod coverage;
pub mod deps;
pub mod diff_coverage;
pub mod filter;
pub mod language;
pub mod loc_counter;

pub use conventional::{ConventionalCommit, ConventionalCommitParser};
pub use coverage::{CoverageReport, CoverageScanner, FileCoverage};
pub use deps::{DepsHealthReport, DepsScanner};
pub use diff_coverage::{ChangedFileCoverage, DiffCoverageSummary, DiffCoverageVerdict};
pub use filter::CommitFilter;
pub use language::{LanguageDetector, LanguageInfo, LinguistAttrs};
pub use loc_counter::{CommentSyntax, DiffChurn, LineCounts, LocCounter, StringSyntax};
