// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0
//
// What `conflict_resolver.rs` and the old resolver expect around them, for
// `run.mjs`. Nothing here decides how a conflict is resolved.
// --- devmap-extract/src/lib.rs ---
pub mod model {
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Span {
        pub start_byte: usize,
        pub end_byte: usize,
    }

    impl Span {
        pub fn line_range(&self, source: &str) -> (u32, u32) {
            let line = |offset: usize| {
                let before = &source.as_bytes()[..offset.min(source.len())];
                before.iter().filter(|byte| **byte == b'\n').count() as u32 + 1
            };
            (line(self.start_byte), line(self.end_byte))
        }
    }
}

pub fn is_indexable_source(_: &str) -> bool {
    true
}

pub fn source_identity(text: &str) -> u64 {
    text.len() as u64
}
// --- devmap-store/src/lib.rs ---
#[derive(Debug, Clone)]
pub struct StoredSymbol {
    pub name: String,
    pub kind: String,
    pub span_start: usize,
    pub span_end: usize,
    pub content_hash: u64,
}

pub struct Page {
    pub rows: Vec<StoredSymbol>,
}

/// Holds the functions the generator wrote into the base version.
pub struct Store {
    pub functions: Vec<StoredSymbol>,
}

impl Store {
    pub fn latest_symbols_for_file(&self, _: &str) -> Result<Option<Page>, String> {
        Ok(Some(Page {
            rows: self.functions.clone(),
        }))
    }

    pub fn symbols_for_file_by_content_hash(
        &self,
        _: &str,
        _: u64,
    ) -> Result<Option<Vec<StoredSymbol>>, String> {
        Ok(None)
    }
}
// --- resolver-comparison/src/codeintel.rs ---
thread_local! {
    pub static FUNCTIONS: std::cell::RefCell<Vec<devmap_store::StoredSymbol>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

pub fn open_repo_map(_: &str) -> Result<devmap_store::Store, String> {
    let functions = FUNCTIONS.with(|functions| functions.borrow().clone());
    Ok(devmap_store::Store { functions })
}
// --- resolver-comparison/src/devmap.rs ---
pub mod cli {
    pub fn extract_file_symbols_in_dir(
        _: &std::path::Path,
        _: &str,
        _: u64,
        _: std::time::Duration,
    ) -> Result<Vec<devmap_store::StoredSymbol>, String> {
        Err("no devmap in the comparison".into())
    }
}
// --- resolver-comparison/src/diff/mod.rs ---
pub mod conflict;

pub mod conflict_session {
    pub fn conflict_marker_size(_: &std::path::Path, _: &str) -> Result<usize, String> {
        Ok(7)
    }
}
// --- resolver-comparison/src/engine/mod.rs ---
pub mod conflict_resolver;
pub mod land_proposals;
// --- resolver-comparison/src/engine/land_proposals.rs ---
pub const MAX_PROPOSAL_FILE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictFileKey {
    pub path: String,
    pub base_oid: String,
    pub ours_oid: String,
    pub theirs_oid: String,
    pub base_mode: String,
    pub ours_mode: String,
    pub theirs_mode: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolutionOrigin {
    Rule,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileResolutionVerdict {
    pub resolved_bytes: Option<Vec<u8>>,
}

impl FileResolutionVerdict {
    pub fn unresolved(_: ConflictFileKey, _: ResolutionOrigin) -> Self {
        Self {
            resolved_bytes: None,
        }
    }

    pub fn resolved_by_rule(
        _: ConflictFileKey,
        _: Option<String>,
        resolved_bytes: Option<Vec<u8>>,
    ) -> Self {
        Self { resolved_bytes }
    }
}

pub struct ExtractedConflictFile {
    pub key: ConflictFileKey,
}

pub fn is_full_lowercase_oid(_: &str) -> bool {
    true
}

pub struct Output {
    pub success: bool,
    pub stdout: Vec<u8>,
}

impl Output {
    pub fn require_complete(self, _: &str) -> Result<Self, String> {
        Ok(self)
    }
}

// Only `try_resolve_mechanical_conflict` reads Git, and it is not called:
// the comparison starts from the three versions of the file.
pub fn git_captured(_: &std::path::Path, _: &[&str]) -> Result<Output, String> {
    Err("no Git in the comparison".into())
}

pub fn without_lazy_fetch<T>(run: impl FnOnce() -> T) -> T {
    run()
}

include!("mechanical_resolver.rs");
