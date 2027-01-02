// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the host answers. Field names are those of the Rust types behind the
//! commands in `src-tauri/src`, so the host adapter is a plain conversion.

use serde::{Deserialize, Serialize};

/// `engine::git_reader::FileStatus`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileStatus {
    pub path: String,
    pub old_path: Option<String>,
    pub status_code: String,
    pub is_staged: bool,
    pub is_conflicted: bool,
    pub additions: usize,
    pub deletions: usize,
    pub staged_additions: Option<usize>,
    pub staged_deletions: Option<usize>,
    pub unstaged_additions: Option<usize>,
    pub unstaged_deletions: Option<usize>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderFileListing {
    pub folder_path: String,
    pub files: Vec<String>,
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ResolvedPathTarget {
    pub exists: bool,
    /// `file`, `directory` or `missing`.
    pub target_kind: String,
    pub canonical_path: String,
    pub folder_path: Option<String>,
    pub file_name: Option<String>,
    pub git_root: Option<String>,
    pub relative_to_git_root: Option<String>,
}

/// `engine::text_shape::LineEnding`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LineEnding {
    Lf,
    Crlf,
    Mixed,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileBlob {
    pub path: String,
    pub is_binary: bool,
    pub is_image: bool,
    pub mime: String,
    pub text: Option<String>,
    pub base64: Option<String>,
    pub invalid_utf8_bytes: usize,
    pub eol: Option<LineEnding>,
    pub disk_base: Option<String>,
    /// Set when only the start of the file is here.
    pub prefix_stamp: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum FileWriteError {
    AlreadyExists {
        message: String,
        path: String,
    },
    ChangedOnDisk {
        message: String,
        path: String,
        expected: Option<String>,
        actual: String,
    },
    Refused {
        message: String,
    },
}

impl FileWriteError {
    pub fn message(&self) -> &str {
        match self {
            Self::AlreadyExists { message, .. }
            | Self::ChangedOnDisk { message, .. }
            | Self::Refused { message } => message,
        }
    }
}

/// What came of an action the write gate judged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Guarded<T> {
    /// False when no gate was there to ask. The action then ran unchecked,
    /// which is not an approval.
    pub checked: bool,
    pub output: T,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteOutcome {
    pub path: String,
    pub tracked_removed: bool,
    pub untracked_removed: bool,
    pub left_behind: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BlameLine {
    pub line_no: usize,
    pub commit_id: String,
    pub author_name: String,
    pub author_email: String,
    pub timestamp: i64,
    pub content: String,
    pub previous_commit: Option<String>,
    pub previous_path: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CoverageTotals {
    pub lines_found: usize,
    pub lines_hit: usize,
    pub percentage: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoveredLine {
    pub line_no: usize,
    pub hits: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileCoverage {
    pub path: String,
    pub language: String,
    pub color_hex: String,
    pub lines: Vec<CoveredLine>,
    pub totals: CoverageTotals,
    pub truncated: bool,
    pub lines_truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContentSearchOptions {
    pub fixed_strings: bool,
    pub ignore_case: bool,
    pub word_regexp: bool,
    pub include_globs: Vec<String>,
    pub exclude_globs: Vec<String>,
    pub revision: Option<String>,
    pub max_matches: Option<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentMatch {
    pub path: String,
    pub line: u64,
    pub column: u64,
    pub text: String,
    pub text_clipped: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContentSearchReport {
    pub matches: Vec<ContentMatch>,
    pub files: usize,
    pub truncated: bool,
    /// `match_limit`, `output_cap`, `deadline` or `cancelled`.
    pub truncated_reason: Option<String>,
    pub revision: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetPreview {
    #[default]
    None,
    Audio,
    Video,
    Image,
    Texture,
    Model,
    Font,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetFact {
    pub label: String,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetEntry {
    pub name: String,
    pub size_bytes: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetListing {
    pub entries: Vec<AssetEntry>,
    pub total: Option<u64>,
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AssetInspection {
    pub kind: String,
    pub format: String,
    pub mime: String,
    pub size_bytes: u64,
    pub preview: AssetPreview,
    pub facts: Vec<AssetFact>,
    pub listing: Option<AssetListing>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanguageInfo {
    pub name: String,
    pub color_hex: String,
    pub category: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscardKind {
    Modified,
    Deleted,
    /// Not in Git: discarding removes the file from the folder.
    New,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscardFile {
    pub path: String,
    pub kind: DiscardKind,
    /// Names the content that was shown.
    pub token: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftFile {
    pub path: String,
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscardPlan {
    pub checkout: String,
    pub files: Vec<DiscardFile>,
    pub left: Vec<LeftFile>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShownFile {
    pub path: String,
    pub token: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Discarded {
    pub discarded: usize,
    pub new_files: usize,
    pub stash_message: String,
    pub stash_oid: Option<String>,
    pub holds_staged: bool,
    /// `None` when what is left could not be read.
    pub remaining: Option<Vec<String>>,
}

/// The part of `engine::stash::StashEntry` an undo needs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StashEntry {
    pub index: usize,
    pub oid: String,
}

/// `markdev_vault::Backlink`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Backlink {
    pub path: String,
    pub title: String,
    pub context: String,
    pub line: u32,
    pub offset: u32,
}

/// `codeintel::CodeintelFileSymbol`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileSymbol {
    pub symbol_name: String,
    pub qualified_name: String,
    pub kind: String,
    pub span_start_line: u32,
    pub span_end_line: u32,
}

/// `codeintel::CodeintelFileSymbols`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileSymbols {
    pub available: bool,
    pub reason: Option<String>,
    pub file_path: String,
    pub generation_head_sha: Option<String>,
    /// The index was built at the commit asked about.
    pub head_matches: bool,
    pub items: Vec<FileSymbol>,
    pub total: u32,
    pub shown: u32,
    pub truncated: bool,
}

/// `engine::git_reader::DiffPayload`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffPayload {
    pub text: String,
    pub truncated: bool,
    pub truncation_reason: Option<String>,
}

/// `engine::remotes::RemoteInfo`, without what this surface has no use for.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remote {
    pub name: String,
    /// Without any password or token.
    pub fetch_url: Option<String>,
    pub is_default: bool,
}

/// `engine::restore_loss::RestoreLoss`: what a restore would overwrite.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreLoss {
    /// The file as it is called on disk, which may differ in case.
    pub path: String,
    /// Git holds this very content.
    pub saved: bool,
    pub tracked: bool,
    pub ignored: bool,
    /// Names what is there. A restore runs only with the token of what it finds.
    pub token: String,
}
