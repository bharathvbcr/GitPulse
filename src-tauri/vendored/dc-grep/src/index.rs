//! Segmented, bounded tgrep + lexical snapshots with append-only delta indexing,
//! per-segment shared reader leases, and LSM-style compaction. The live walker
//! still owns membership, and a file is excluded only when its opened descriptor
//! matches the newest non-tombstoned version read into the index. Missing
//! evidence always means running the matcher.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File, Metadata, TryLockError};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tgrep_core::PostingEntry;
use tgrep_core::meta::{FileEvidence, file_version};
use tgrep_core::query::{build_literal_plan, build_query_plan, execute_plan};
use tgrep_core::reader::IndexReader;

use crate::lexical;
use crate::{DEFAULT_MAX_FILE_BYTES, build_walker, open_for_search, resolve_roots, slashed};

// Bumped to 5 on main for configurable budgets, per-slot locks, and incremental
// reuse.
//
// Bumped to 6 for segmented immutable directories (`segments/seg-{ulid}/`)
// referenced by an atomically swapped `manifest.json` and Schema 6 raw-tf
// `lexical.bin`. Older monolithic `current.json` / `slot-a` / `slot-b` caches
// are refused early with an actionable rebuild message.
pub const CACHE_SCHEMA: u32 = 6;

const _: () = assert!(
    CACHE_SCHEMA >= crate::lexical::store::SCHEMA,
    "lexical::store::SCHEMA is ahead of CACHE_SCHEMA; bump CACHE_SCHEMA so a \
     stale cache is refused where the message is useful"
);

#[cfg(test)]
const MAX_INDEX_DURATION: Duration = Duration::from_secs(30);
const HARD_MAX_INDEX_FILES: usize = 1_000_000;
const HARD_MAX_INDEX_INPUT_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const HARD_MAX_INDEX_DURATION_SECS: u64 = 3_600;
const MAX_CACHE_FILE_BYTES: u64 = 64 * 1024 * 1024;
pub(crate) const HARD_MAX_CACHE_FILE_BYTES: u64 = 1024 * 1024 * 1024;
pub(crate) const HARD_MAX_TERMS_PER_DOCUMENT: usize = 500_000;

/// Maximum file size admitted for windowed lexical tokenization (32 MiB).
pub(crate) const MAX_WINDOWED_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// Chunk size used when streaming oversized UTF-8 files for windowed tokenization.
const WINDOW_READ_BYTES: usize = 512 * 1024;

/// Segment count threshold that triggers automatic compaction after a delta write.
pub(crate) const COMPACTION_SEGMENT_THRESHOLD: usize = 8;
/// Hard cap on live uncompacted segments to keep query fan-out latency predictable.
pub(crate) const MAX_LIVE_SEGMENTS: usize = 16;

/// Bytes one posting takes in `index.bin`: `file_id` (4) + `loc_mask` (1) +
/// `next_mask` (1).
const TRIGRAM_POSTING_BYTES: u64 = 6;
/// Bytes one entry takes in `lookup.bin`: `hash` (4) + `offset` (8) +
/// `length` (4).
const TRIGRAM_LOOKUP_BYTES: u64 = 16;

/// Per-segment trigram postings ceiling (4,194,304) so every segment's
/// `index.bin` and `lookup.bin` stay strictly within `MAX_CACHE_FILE_BYTES`.
const MAX_INDEX_POSTINGS: usize = {
    let entry = if TRIGRAM_POSTING_BYTES > TRIGRAM_LOOKUP_BYTES {
        TRIGRAM_POSTING_BYTES
    } else {
        TRIGRAM_LOOKUP_BYTES
    };
    (MAX_CACHE_FILE_BYTES / entry) as usize
};

const INDEX_FILES: &[&str] = &[
    "index.bin",
    "lookup.bin",
    "files.bin",
    "meta.json",
    "filestamps.json",
    "lexical.bin",
];

#[derive(Debug, Default, Deserialize)]
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct IndexRequest {
    pub root: PathBuf,
    /// Optional file budget. Zero indexes the full repository across bounded segments; hard ceiling is 1,000,000.
    #[serde(default)]
    pub max_files: usize,
    /// Optional total input byte budget. Zero indexes across bounded segments; hard ceiling is 4 GiB.
    #[serde(default)]
    pub max_input_bytes: u64,
    /// Optional build duration budget in seconds. Zero uses no global duration cap; hard ceiling is 3,600s.
    #[serde(default)]
    pub max_duration_secs: u64,
    /// Optional per-segment cache file byte budget. Zero uses the default (64 MiB); hard ceiling is 1 GiB.
    #[serde(default)]
    pub max_cache_file_bytes: u64,
    /// Optional per-file byte limit for standard single-window indexing. Zero uses the default (2 MiB); hard ceiling is 64 MiB.
    #[serde(default)]
    pub max_file_bytes: u64,
    /// Optional per-document term limit before windowed tokenization. Zero uses the default (20,000); hard ceiling is 500,000.
    #[serde(default)]
    pub max_terms_per_document: usize,
    /// Output of a learned sparse encoder, run offline against this repository.
    /// Absent means the ranked index is built from this crate's own tokeniser
    /// and BM25.
    #[serde(default)]
    pub sparse: Option<PathBuf>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
pub struct IndexResponse {
    pub ok: bool,
    pub schema_version: u32,
    pub engine: &'static str,
    pub files_seen: usize,
    pub files_indexed: usize,
    pub files_unindexed: usize,
    pub walk_errors: usize,
    pub traversal_complete: bool,
    pub limit_reason: Option<&'static str>,
    pub input_bytes: u64,
    pub postings: usize,
    pub cache_warning: Option<String>,
    pub lexical_files: usize,
    pub lexical_postings: usize,
    pub lexical_unindexed: usize,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub lexical_unindexed_by_class: BTreeMap<&'static str, LeftOut>,
    pub lexical_limit_reason: Option<&'static str>,
    pub lexical_vocabulary: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lexical_model: Option<String>,
    #[serde(skip_serializing_if = "is_zero")]
    pub lexical_unmatched: usize,
    /// Unchanged files reused directly from existing segments during an
    /// incremental delta build without re-reading or re-tokenising from disk.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub files_reused: usize,
    /// Files indexed via windowed tokenization (exceeding `DEFAULT_MAX_FILE_BYTES`
    /// or `MAX_TERMS_PER_DOCUMENT`).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub lexical_windowed_files: usize,
    /// Number of live immutable segments referenced by the published manifest.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub segments: usize,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct CompactRequest {
    pub root: PathBuf,
}

#[derive(Debug, Serialize)]
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
pub struct CompactResponse {
    pub ok: bool,
    pub schema_version: u32,
    pub segments_before: usize,
    pub segments_after: usize,
    pub tombstones_purged: usize,
    pub files_indexed: usize,
    pub lexical_files: usize,
    pub lexical_postings: usize,
    pub segments_reclaimed: usize,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

const LEFT_OUT_SAMPLE: usize = 50;

#[derive(Debug, Default, Serialize)]
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
pub struct LeftOut {
    pub count: usize,
    pub sample: Vec<String>,
}

impl IndexResponse {
    fn left_out(&mut self, class: &'static str, path: &str) {
        self.lexical_unindexed += 1;
        let entry = self.lexical_unindexed_by_class.entry(class).or_default();
        entry.count += 1;
        if entry.sample.len() < LEFT_OUT_SAMPLE {
            entry.sample.push(path.to_string());
        }
    }
}

#[derive(Debug, Serialize)]
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
pub struct SearchIndex {
    pub status: &'static str,
    pub reason: Option<String>,
    pub files_indexed: usize,
    pub files_filtered: u64,
    pub files_stale: u64,
}

impl SearchIndex {
    fn scan(reason: impl Into<String>) -> Self {
        Self {
            status: "scan",
            reason: Some(reason.into()),
            files_indexed: 0,
            files_filtered: 0,
            files_stale: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SegmentMeta {
    pub(crate) id: String,
    pub(crate) trigram_files: usize,
    pub(crate) lexical_files: usize,
    pub(crate) lexical_postings: usize,
    pub(crate) vocabulary: String,
    #[serde(default)]
    pub(crate) tombstones: Vec<String>,
    #[serde(default)]
    pub(crate) windowed_paths: Vec<String>,
}

fn default_max_cache_file_bytes() -> u64 {
    MAX_CACHE_FILE_BYTES
}

fn default_max_file_bytes() -> u64 {
    DEFAULT_MAX_FILE_BYTES
}

fn default_max_terms_per_document() -> usize {
    lexical::token::MAX_TERMS_PER_DOCUMENT
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    pub(crate) schema: u32,
    pub(crate) root: PathBuf,
    pub(crate) vocabulary: String,
    pub(crate) generation: u64,
    pub(crate) files_seen: usize,
    pub(crate) files_indexed: usize,
    pub(crate) lexical_files: usize,
    pub(crate) lexical_postings: usize,
    pub(crate) walk_errors: usize,
    pub(crate) lexical_unindexed: usize,
    #[serde(default)]
    pub(crate) lexical_windowed_files: usize,
    #[serde(default)]
    pub(crate) limit_reason: Option<String>,
    #[serde(default)]
    pub(crate) lexical_limit_reason: Option<String>,
    #[serde(default = "default_max_cache_file_bytes")]
    pub(crate) max_cache_file_bytes: u64,
    #[serde(default = "default_max_file_bytes")]
    pub(crate) max_file_bytes: u64,
    #[serde(default = "default_max_terms_per_document")]
    pub(crate) max_terms_per_document: usize,
    pub(crate) segments: Vec<SegmentMeta>,
}

/// Generates a monotonic, sortable Crockford-base32 ULID prefixed with `seg-`.
fn next_segment_id() -> String {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    static SEQ: AtomicU64 = AtomicU64::new(0);

    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = u64::from(std::process::id());
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos() as u64;

    // 48-bit timestamp (10 base32 chars) + 80-bit entropy/monotonic (16 base32 chars)
    let mut out = String::with_capacity(30);
    out.push_str("seg-");
    for shift in (0..10).rev() {
        let idx = ((now_ms >> (shift * 5)) & 0x1f) as usize;
        out.push(ALPHABET[idx] as char);
    }
    let hi: u64 = (pid << 32) ^ (nanos << 12) ^ (seq >> 16);
    let lo: u64 = (seq & 0xffff) ^ (nanos.wrapping_mul(0x9e37_79b9_7f4a_7c15) << 16);
    for i in 0..16 {
        let bits = if i < 8 {
            ((hi >> ((7 - i) * 5)) & 0x1f) as usize
        } else {
            ((lo >> ((15 - i) * 5)) & 0x1f) as usize
        };
        out.push(ALPHABET[bits] as char);
    }
    out
}

fn is_valid_segment_id(id: &str) -> bool {
    let Some(rest) = id.strip_prefix("seg-") else {
        return false;
    };
    !rest.is_empty()
        && rest.len() <= 64
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The reader leases keep every referenced segment from being garbage-collected
/// while a search uses it. Readers never acquire `writer.lock`.
pub(crate) struct Candidates {
    _locks: Vec<File>,
    evidence: FileEvidence,
    absent: HashSet<String>,
}

/// Why a published index could not be opened.
pub(crate) enum OpenFault {
    /// No published index exists yet (`.devcouncil/dcgrep` or `manifest.json` absent).
    Missing(String),
    /// A segment lock is held exclusively (reclamation/compaction). Nothing is
    /// wrong and the condition clears on retry.
    Busy(String),
    /// A schema that this build cannot read, mixed vocabularies, or an artifact
    /// that failed its integrity check.
    Unusable(String),
}

impl OpenFault {
    pub(crate) fn message(self) -> String {
        match self {
            OpenFault::Missing(message)
            | OpenFault::Busy(message)
            | OpenFault::Unusable(message) => message,
        }
    }
}

pub(crate) struct PublishedSegment {
    /// Shared lease on `segment.lock` held for as long as the caller reads.
    pub(crate) _lock: File,
    pub(crate) dir: PathBuf,
    pub(crate) meta: SegmentMeta,
}

pub(crate) struct Published {
    pub(crate) manifest: Manifest,
    pub(crate) segments: Vec<PublishedSegment>,
}

impl Published {
    pub(crate) fn open(root: &Path) -> Result<Self, OpenFault> {
        let cache = cache_directory_for_read(root)?;
        let manifest_path = cache.join("manifest.json");
        let segments_root = cache.join("segments");

        // Retry briefly if a concurrent compactor/GC swapped `manifest.json`
        // and reclaimed an old segment right between reading `manifest.json`
        // and acquiring the shared lease on `segment.lock`.
        for attempt in 0..8 {
            if !manifest_path
                .try_exists()
                .map_err(|e| OpenFault::Unusable(error(e)))?
            {
                if cache
                    .join("current.json")
                    .try_exists()
                    .map_err(|e| OpenFault::Unusable(error(e)))?
                {
                    return Err(OpenFault::Unusable(
                        "cache identity or schema differs; rebuild with dcgrep index".into(),
                    ));
                }
                return Err(OpenFault::Missing(
                    "manifest.json does not exist; rebuild with dcgrep index".into(),
                ));
            }
            let manifest: Manifest =
                read_json(&manifest_path, MAX_CACHE_FILE_BYTES).map_err(OpenFault::Unusable)?;
            if manifest.schema != CACHE_SCHEMA
                || manifest.root != root
                || manifest.max_cache_file_bytes == 0
                || manifest.max_cache_file_bytes > HARD_MAX_CACHE_FILE_BYTES
            {
                return Err(OpenFault::Unusable(
                    "cache identity or schema differs; rebuild with dcgrep index".into(),
                ));
            }
            if lexical::store::Vocabulary::from_str_name(&manifest.vocabulary).is_none() {
                return Err(OpenFault::Unusable(format!(
                    "manifest names unknown vocabulary {:?}; rebuild with dcgrep index",
                    manifest.vocabulary
                )));
            }
            if manifest.segments.is_empty() {
                return Err(OpenFault::Unusable(
                    "manifest lists no segments; rebuild with dcgrep index".into(),
                ));
            }
            for seg in &manifest.segments {
                if !is_valid_segment_id(&seg.id) {
                    return Err(OpenFault::Unusable(format!(
                        "manifest contains invalid segment id {:?}; rebuild with dcgrep index",
                        seg.id
                    )));
                }
                if seg.vocabulary != manifest.vocabulary {
                    return Err(OpenFault::Unusable(format!(
                        "mixed vocabulary manifest: segment {} speaks {:?}, expected {:?}",
                        seg.id, seg.vocabulary, manifest.vocabulary
                    )));
                }
            }
            require_directory(&segments_root).map_err(OpenFault::Unusable)?;

            let mut opened_segments = Vec::with_capacity(manifest.segments.len());
            let mut retry_needed = false;
            for seg_meta in &manifest.segments {
                let seg_dir = segments_root.join(&seg_meta.id);
                let lock_path = seg_dir.join("segment.lock");
                let lock = match open_for_search(&lock_path) {
                    Ok(f) => f,
                    Err(err) if err.kind() == io::ErrorKind::NotFound && attempt < 7 => {
                        retry_needed = true;
                        break;
                    }
                    Err(err) => return Err(OpenFault::Unusable(error(err))),
                };
                match lock.try_lock_shared() {
                    Ok(()) => {}
                    Err(TryLockError::WouldBlock) if attempt < 7 => {
                        retry_needed = true;
                        break;
                    }
                    Err(TryLockError::WouldBlock) => {
                        return Err(OpenFault::Busy(format!(
                            "segment {} is being reclaimed; retry the query",
                            seg_meta.id
                        )));
                    }
                    Err(TryLockError::Error(err)) => {
                        return Err(OpenFault::Unusable(format!(
                            "the segment lock could not be taken: {err}"
                        )));
                    }
                }
                verify_segment_integrity(&seg_dir, manifest.max_cache_file_bytes)
                    .map_err(OpenFault::Unusable)?;
                opened_segments.push(PublishedSegment {
                    _lock: lock,
                    dir: seg_dir,
                    meta: seg_meta.clone(),
                });
            }
            if retry_needed {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            return Ok(Published {
                manifest,
                segments: opened_segments,
            });
        }
        Err(OpenFault::Unusable(
            "manifest changed repeatedly while opening segments; retry the query".into(),
        ))
    }
}

fn verify_segment_integrity(seg_dir: &Path, max_cache_file_bytes: u64) -> Result<(), String> {
    require_directory(seg_dir)?;
    require_directory(&seg_dir.join("integrity"))?;
    bounded_regular_file(&seg_dir.join("integrity/filestamps.json"), 16 * 1024)?;
    let integrity =
        tgrep_core::meta::read_file_evidence(&seg_dir.join("integrity")).map_err(error)?;
    let limit = max_cache_file_bytes.max(MAX_CACHE_FILE_BYTES);
    for name in INDEX_FILES {
        let metadata = bounded_regular_file(&seg_dir.join(name), limit)?;
        if integrity.version(name) != Some(&file_version(&metadata)) {
            return Err(format!(
                "{name} changed after publication; rebuild with dcgrep index"
            ));
        }
    }
    Ok(())
}

impl Candidates {
    pub(crate) fn load(
        root: &Path,
        pattern: &str,
        case_insensitive: bool,
        fixed_strings: bool,
    ) -> (Option<Self>, SearchIndex) {
        if !cfg!(unix) {
            return (None, SearchIndex::scan("precise_file_versions_unavailable"));
        }
        if case_insensitive || (!fixed_strings && pattern.contains("(?")) {
            return (None, SearchIndex::scan("pattern_requires_live_scan"));
        }
        let plan = if fixed_strings {
            let plan = build_literal_plan(pattern, false);
            if plan.is_match_all() {
                return (None, SearchIndex::scan("pattern_has_no_safe_trigrams"));
            }
            plan
        } else {
            match build_query_plan(pattern, false) {
                Ok(plan) if !plan.is_match_all() => plan,
                _ => return (None, SearchIndex::scan("pattern_has_no_safe_trigrams")),
            }
        };
        match Self::open(root, &plan) {
            Ok((candidates, count)) => (
                Some(candidates),
                SearchIndex {
                    status: "used",
                    reason: None,
                    files_indexed: count,
                    files_filtered: 0,
                    files_stale: 0,
                },
            ),
            Err(err) => (None, SearchIndex::scan(format!("index unavailable: {err}"))),
        }
    }

    fn open(root: &Path, plan: &tgrep_core::query::QueryPlan) -> Result<(Self, usize), String> {
        let published = Published::open(root).map_err(OpenFault::message)?;
        let mut readers = Vec::with_capacity(published.segments.len());
        let mut seg_evidences = Vec::with_capacity(published.segments.len());
        let mut locks = Vec::with_capacity(published.segments.len());

        // Determine the newest non-tombstoned segment owning each trigram-indexed path.
        let mut live_owner: HashMap<String, usize> = HashMap::new();
        for (seg_idx, seg) in published.segments.into_iter().enumerate() {
            let reader = IndexReader::open(&seg.dir).map_err(error)?;
            reader.validate_lookup()?;
            if reader.num_files() != seg.meta.trigram_files {
                return Err("index file count disagrees with its manifest".into());
            }
            let ev = tgrep_core::meta::read_file_evidence(&seg.dir).map_err(error)?;
            for tomb in &seg.meta.tombstones {
                live_owner.remove(tomb);
            }
            for path in reader.all_paths() {
                live_owner.insert(path.clone(), seg_idx);
            }
            readers.push(reader);
            seg_evidences.push(ev);
            locks.push(seg._lock);
        }

        let mut evidence = FileEvidence::default();
        let mut absent = HashSet::new();
        let mut live_count = 0usize;

        for (seg_idx, reader) in readers.iter().enumerate() {
            let matching: HashSet<u32> = execute_plan(plan, &|hash| reader.lookup_trigram(hash))
                .into_iter()
                .collect();
            let seg_ev = &seg_evidences[seg_idx];
            for (id, path) in reader.all_paths().iter().enumerate() {
                if live_owner.get(path) != Some(&seg_idx) {
                    continue;
                }
                live_count += 1;
                let id = u32::try_from(id).map_err(error)?;
                if !crate::contained_relative(path) || !root.join(path).starts_with(root) {
                    continue;
                }
                if let Some(version) = seg_ev.version(path) {
                    evidence.insert_verified(
                        path.clone(),
                        version.stamp().clone(),
                        None,
                        Some(version.clone()),
                    );
                    if !matching.contains(&id) {
                        absent.insert(path.clone());
                    }
                }
            }
        }

        Ok((
            Self {
                _locks: locks,
                evidence,
                absent,
            },
            live_count,
        ))
    }

    pub(crate) fn verdict(&self, path: &str, metadata: &Metadata) -> Candidate {
        if !crate::contained_relative(path) {
            return Candidate::Search;
        }
        let Some(version) = self.evidence.version(path) else {
            return Candidate::Search;
        };
        if *version != file_version(metadata) {
            return Candidate::Stale;
        }
        if self.absent.contains(path) {
            return Candidate::Excluded;
        }
        Candidate::Search
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Candidate {
    Excluded,
    Stale,
    Search,
}

/// Build or incrementally update the segmented search index.
pub fn build_index(request: &IndexRequest) -> Result<IndexResponse, String> {
    if request.max_files > HARD_MAX_INDEX_FILES {
        return Err(format!(
            "max_files exceeds the {HARD_MAX_INDEX_FILES}-file index ceiling"
        ));
    }
    if request.max_input_bytes > HARD_MAX_INDEX_INPUT_BYTES {
        return Err(format!(
            "max_input_bytes exceeds the {HARD_MAX_INDEX_INPUT_BYTES}-byte index ceiling"
        ));
    }
    if request.max_duration_secs > HARD_MAX_INDEX_DURATION_SECS {
        return Err(format!(
            "max_duration_secs exceeds the {HARD_MAX_INDEX_DURATION_SECS}-second index ceiling"
        ));
    }
    if request.max_cache_file_bytes > HARD_MAX_CACHE_FILE_BYTES {
        return Err(format!(
            "max_cache_file_bytes exceeds the {HARD_MAX_CACHE_FILE_BYTES}-byte index ceiling"
        ));
    }
    if request.max_file_bytes > crate::MAX_FILE_BYTES_CEILING {
        return Err(format!(
            "max_file_bytes exceeds the {}-byte index ceiling",
            crate::MAX_FILE_BYTES_CEILING
        ));
    }
    if request.max_terms_per_document > HARD_MAX_TERMS_PER_DOCUMENT {
        return Err(format!(
            "max_terms_per_document exceeds the {HARD_MAX_TERMS_PER_DOCUMENT}-term index ceiling"
        ));
    }
    let max_files = if request.max_files == 0 {
        usize::MAX
    } else {
        request.max_files
    };
    let max_input_bytes = if request.max_input_bytes == 0 {
        u64::MAX
    } else {
        request.max_input_bytes
    };
    let max_duration = if request.max_duration_secs == 0 {
        Duration::MAX
    } else {
        Duration::from_secs(request.max_duration_secs)
    };
    let max_cache_file_bytes = if request.max_cache_file_bytes == 0 {
        MAX_CACHE_FILE_BYTES
    } else {
        request.max_cache_file_bytes
    };
    let max_file_bytes = if request.max_file_bytes == 0 {
        DEFAULT_MAX_FILE_BYTES
    } else {
        request.max_file_bytes
    };
    let max_terms_per_document = if request.max_terms_per_document == 0 {
        lexical::token::MAX_TERMS_PER_DOCUMENT
    } else {
        request.max_terms_per_document
    };
    let max_postings = if request.max_cache_file_bytes == 0 {
        MAX_INDEX_POSTINGS
    } else {
        (max_cache_file_bytes / TRIGRAM_LOOKUP_BYTES) as usize
    };
    let lexical_postings = if request.max_cache_file_bytes == 0 {
        lexical::store::MAX_POSTINGS
    } else {
        ((max_cache_file_bytes / 16) as usize).clamp(
            lexical::store::MAX_POSTINGS,
            lexical::store::HARD_MAX_POSTINGS,
        )
    };
    build_with_all_limits(
        request,
        max_files,
        max_postings,
        lexical_postings,
        max_cache_file_bytes,
        max_input_bytes,
        max_duration,
        max_file_bytes,
        max_terms_per_document,
    )
}

/// Compact active segments into consolidated segment(s), purging tombstones
/// and reclaiming unreferenced segment directories once reader leases release.
pub fn compact_index(request: &CompactRequest) -> Result<CompactResponse, String> {
    let (root, _) = resolve_roots(&request.root, "")?;
    if !root.is_dir() {
        return Err("compact root must be a directory".into());
    }
    let cache = cache_directory(&root, false)?;
    let writer_lock = open_cache_writer(&cache.join("writer.lock"), true)?;
    acquire_writer_lock(&writer_lock)?;
    let manifest_path = cache.join("manifest.json");
    let manifest: Manifest = read_json(&manifest_path, MAX_CACHE_FILE_BYTES)?;
    if manifest.schema != CACHE_SCHEMA || manifest.root != root {
        return Err("cache identity or schema differs; rebuild with dcgrep index".into());
    }
    let max_cache_file_bytes = manifest.max_cache_file_bytes.max(MAX_CACHE_FILE_BYTES);
    let max_postings = (max_cache_file_bytes / TRIGRAM_LOOKUP_BYTES) as usize;
    let lexical_postings = ((max_cache_file_bytes / 16) as usize).clamp(
        lexical::store::MAX_POSTINGS,
        lexical::store::HARD_MAX_POSTINGS,
    );
    compact_manifest_locked(
        &root,
        &cache,
        &manifest,
        max_postings,
        lexical_postings,
        max_cache_file_bytes,
    )
}

fn root_relative(root: &Path, path: &Path) -> String {
    path.trim_prefix(root).to_string_lossy().into_owned()
}

const OVERSIZED_PROBE_BYTES: u64 = 8 * 1024;

pub(crate) fn is_admitted_text(bytes: &[u8], truncated: bool) -> bool {
    if bytes.contains(&0) || bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
        return false;
    }
    match std::str::from_utf8(bytes) {
        Ok(_) => true,
        Err(err) => truncated && err.error_len().is_none(),
    }
}

fn oversized_is_text(file: &File) -> bool {
    let mut prefix = Vec::new();
    match file.take(OVERSIZED_PROBE_BYTES).read_to_end(&mut prefix) {
        Ok(_) => is_admitted_text(&prefix, true),
        Err(_) => true,
    }
}

/// Reads and tokenizes a UTF-8 file larger than `DEFAULT_MAX_FILE_BYTES` (up to
/// `MAX_WINDOWED_FILE_BYTES`) in UTF-8-aligned windows.
///
pub(crate) type OversizedTokenization = (u64, u32, Vec<(u32, f32)>, bool);

/// Returns:
/// - `Ok(None)` if the file is binary/non-UTF-8 (not admissible text)
/// - `Ok(Some((bytes_read, total_terms, weights, hit_term_cap)))` if admitted text
/// - `Err(reason)` if unreadable
pub(crate) fn read_and_tokenize_oversized(
    file: &File,
) -> Result<Option<OversizedTokenization>, String> {
    let mut term_freqs: HashMap<u32, f32> = HashMap::new();
    let mut total_terms: u32 = 0;
    let mut total_emitted: usize = 0;
    let term_cap =
        lexical::token::MAX_TERMS_PER_DOCUMENT.saturating_mul(lexical::token::MAX_WINDOWS_PER_FILE);
    let mut hit_cap = false;

    let mut carry: Vec<u8> = Vec::new();
    let mut buf = vec![0u8; WINDOW_READ_BYTES];
    let mut bytes_read: u64 = 0;
    let mut first_chunk = true;
    let mut reader = file.take(MAX_WINDOWED_FILE_BYTES + 1);

    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|err| format!("read error: {err}"))?;
        if n == 0 {
            break;
        }
        bytes_read += n as u64;
        if bytes_read > MAX_WINDOWED_FILE_BYTES {
            return Err("oversized_text".into());
        }
        carry.extend_from_slice(&buf[..n]);
        if first_chunk {
            if carry.starts_with(&[0xef, 0xbb, 0xbf]) {
                return Ok(None);
            }
            first_chunk = false;
        }
        if carry.contains(&0) {
            return Ok(None);
        }

        // Find the valid UTF-8 prefix and split on a non-alphanumeric boundary
        // so identifiers are not cut in half across windows.
        let valid_end = match std::str::from_utf8(&carry) {
            Ok(_) => carry.len(),
            Err(err) => {
                if err.error_len().is_some() {
                    return Ok(None);
                }
                err.valid_up_to()
            }
        };
        let valid_str = match std::str::from_utf8(&carry[..valid_end]) {
            Ok(s) => s,
            Err(_) => return Ok(None),
        };
        let split_at = valid_str
            .rfind(|c: char| !c.is_alphanumeric())
            .map(|idx| idx + valid_str[idx..].chars().next().map_or(0, char::len_utf8))
            .unwrap_or(0);

        if split_at > 0 && !hit_cap {
            let chunk = &valid_str[..split_at];
            let res = lexical::token::terms_of_windowed(
                chunk,
                lexical::token::MAX_WINDOWS_PER_FILE,
                |term| {
                    if total_emitted < term_cap {
                        *term_freqs
                            .entry(lexical::token::term_id(term))
                            .or_insert(0.0) += 1.0;
                        total_terms = total_terms.saturating_add(1);
                        total_emitted += 1;
                    }
                },
            );
            if !res.complete || total_emitted >= term_cap {
                hit_cap = true;
            }
            carry.drain(..split_at);
        } else if carry.len() > WINDOW_READ_BYTES * 2 {
            // Very long single unbroken token (> 1 MiB) — drain safely as it
            // exceeds `MAX_TERM_BYTES` anyway.
            carry.drain(..valid_end);
        }
    }

    if !carry.is_empty() {
        let Ok(tail) = std::str::from_utf8(&carry) else {
            return Ok(None);
        };
        if !hit_cap {
            let res = lexical::token::terms_of_windowed(
                tail,
                lexical::token::MAX_WINDOWS_PER_FILE,
                |term| {
                    if total_emitted < term_cap {
                        *term_freqs
                            .entry(lexical::token::term_id(term))
                            .or_insert(0.0) += 1.0;
                        total_terms = total_terms.saturating_add(1);
                        total_emitted += 1;
                    }
                },
            );
            if !res.complete || total_emitted >= term_cap {
                hit_cap = true;
            }
        }
    }

    let weights: Vec<(u32, f32)> = term_freqs.into_iter().collect();
    Ok(Some((bytes_read, total_terms, weights, hit_cap)))
}

fn walk_ended(
    limit: lexical::store::Limit,
    trigram_full: bool,
    response: &mut IndexResponse,
    walk_stop: &mut Option<lexical::store::Limit>,
) {
    *walk_stop = Some(limit);
    if !trigram_full {
        response.limit_reason = Some(limit.as_str());
    }
}

struct SegmentBuilder {
    vocabulary: lexical::store::Vocabulary,
    paths: Vec<String>,
    inverted: HashMap<u32, Vec<PostingEntry>>,
    trigram_postings: usize,
    evidence: FileEvidence,
    lexical: lexical::store::Builder,
    windowed_paths: Vec<String>,
    tombstones: Vec<String>,
    max_trigram_postings: usize,
    max_cache_file_bytes: u64,
}

impl SegmentBuilder {
    fn new(
        vocabulary: lexical::store::Vocabulary,
        max_trigram_postings: usize,
        max_lexical_postings: usize,
        max_lexical_bytes: u64,
        query_side: Option<(&[String], &[f32])>,
    ) -> Result<Self, String> {
        let mut lexical = lexical::store::Builder::with_ceiling(
            vocabulary,
            max_lexical_postings,
            max_lexical_bytes,
        );
        if let Some((vocab, weights)) = query_side {
            lexical
                .set_query_side(vocab.to_vec(), weights.to_vec())
                .map_err(|err| format!("the encoder's query side cannot be stored: {err}"))?;
        }
        Ok(Self {
            vocabulary,
            paths: Vec::new(),
            inverted: HashMap::new(),
            trigram_postings: 0,
            evidence: FileEvidence::default(),
            lexical,
            windowed_paths: Vec::new(),
            tombstones: Vec::new(),
            max_trigram_postings,
            max_cache_file_bytes: max_lexical_bytes.max(MAX_CACHE_FILE_BYTES),
        })
    }

    fn is_empty(&self) -> bool {
        self.paths.is_empty() && self.lexical.documents() == 0 && self.tombstones.is_empty()
    }

    #[allow(clippy::too_many_arguments)]
    fn flush(
        mut self,
        root: &Path,
        segments_root: &Path,
        files_seen: usize,
        walk_stop: Option<lexical::store::Limit>,
        walk_errors: usize,
        unindexed: usize,
        parity: &[(String, Vec<u32>)],
    ) -> Result<SegmentMeta, String> {
        let seg_id = next_segment_id();
        let seg_dir = segments_root.join(&seg_id);
        fs::create_dir(&seg_dir).map_err(error)?;
        // Create `segment.lock` before publishing so readers can lease it.
        let lock_file = open_cache_writer(&seg_dir.join("segment.lock"), true)?;
        lock_file.sync_all().map_err(error)?;
        drop(lock_file);

        let trigram_files = self.paths.len();
        tgrep_core::builder::write_index_from_snapshot(
            root,
            &seg_dir,
            &self.paths,
            &self.inverted,
            walk_stop.is_none() && walk_errors == 0 && unindexed == 0,
        )
        .map_err(error)?;
        tgrep_core::meta::write_file_evidence(&self.evidence, &seg_dir).map_err(error)?;

        let lexical_files = self.lexical.documents();
        let lexical_postings = self.lexical.postings();
        self.lexical.record_walk(
            files_seen.max(lexical_files),
            walk_stop,
            walk_errors,
            unindexed,
        );
        let rendered = self.lexical.finish();
        let opened = lexical::store::Reader::open(rendered.clone())
            .map_err(|err| format!("the ranked index this build produced does not open: {err}"))?;
        if !parity.is_empty() {
            lexical::wordpiece::check_parity(parity, &opened)?;
        }
        drop(opened);

        let mut lexical_file = File::create_new(seg_dir.join("lexical.bin")).map_err(error)?;
        lexical_file.write_all(&rendered).map_err(error)?;
        lexical_file.sync_all().map_err(error)?;
        drop(lexical_file);
        drop(rendered);
        drop(self.inverted);

        let check = IndexReader::open(&seg_dir).map_err(error)?;
        check.validate_lookup()?;
        if check.num_files() != trigram_files {
            return Err("written index lost file entries".into());
        }
        drop(check);

        let mut integrity = FileEvidence::default();
        for name in INDEX_FILES {
            let file = open_cache_writer(&seg_dir.join(name), false)?;
            file.sync_all().map_err(error)?;
            let version = file_version(&bounded_regular_file(
                &seg_dir.join(name),
                self.max_cache_file_bytes,
            )?);
            integrity.insert_verified((*name).into(), version.stamp().clone(), None, Some(version));
        }
        fs::create_dir(seg_dir.join("integrity")).map_err(error)?;
        tgrep_core::meta::write_file_evidence(&integrity, &seg_dir.join("integrity"))
            .map_err(error)?;
        open_cache_writer(&seg_dir.join("integrity/filestamps.json"), false)?
            .sync_all()
            .map_err(error)?;

        Ok(SegmentMeta {
            id: seg_id,
            trigram_files,
            lexical_files,
            lexical_postings,
            vocabulary: self.vocabulary.as_str().to_string(),
            tombstones: self.tombstones,
            windowed_paths: self.windowed_paths,
        })
    }
}

type LiveManifestState = (
    HashMap<String, tgrep_core::meta::FileVersion>,
    HashSet<String>,
    HashSet<String>,
);

/// Loads live non-tombstoned file versions and windowed-path set from an
/// existing validated manifest for incremental delta indexing.
fn load_live_state_from_manifest(
    cache: &Path,
    manifest: &Manifest,
) -> Result<LiveManifestState, String> {
    let segments_root = cache.join("segments");
    let mut live_versions: HashMap<String, tgrep_core::meta::FileVersion> = HashMap::new();
    let mut live_trigram_paths: HashSet<String> = HashSet::new();
    let mut live_windowed: HashSet<String> = HashSet::new();

    for seg in &manifest.segments {
        let seg_dir = segments_root.join(&seg.id);
        verify_segment_integrity(&seg_dir, manifest.max_cache_file_bytes)?;
        let ev = tgrep_core::meta::read_file_evidence(&seg_dir).map_err(error)?;
        let idx_reader = IndexReader::open(&seg_dir).map_err(error)?;
        for tomb in &seg.tombstones {
            live_versions.remove(tomb);
            live_trigram_paths.remove(tomb);
            live_windowed.remove(tomb);
        }
        for (path, ver) in &ev.versions {
            live_versions.insert(path.clone(), ver.clone());
        }
        for path in idx_reader.all_paths() {
            live_trigram_paths.insert(path.clone());
        }
        for path in &seg.windowed_paths {
            live_windowed.insert(path.clone());
        }
    }
    Ok((live_versions, live_trigram_paths, live_windowed))
}

fn publish_manifest_atomically(cache: &Path, manifest: &Manifest) -> Result<(), String> {
    let pending = cache.join("manifest.tmp");
    match fs::remove_file(&pending) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(error(err)),
    }
    let mut publish = File::create_new(&pending).map_err(error)?;
    publish
        .write_all(&serde_json::to_vec(manifest).map_err(error)?)
        .map_err(error)?;
    publish.sync_all().map_err(error)?;
    drop(publish);
    fs::rename(pending, cache.join("manifest.json")).map_err(error)?;
    // Remove legacy current.json if present after migrating to manifest.json.
    let _ = fs::remove_file(cache.join("current.json"));
    Ok(())
}

/// Safely removes unreferenced segment directories whose `segment.lock` is not
/// held by any active reader.
fn gc_unreferenced_segments(cache: &Path, active: &Manifest) -> usize {
    let segments_root = cache.join("segments");
    let live_ids: HashSet<&str> = active.segments.iter().map(|s| s.id.as_str()).collect();
    let Ok(entries) = fs::read_dir(&segments_root) else {
        return 0;
    };
    let mut reclaimed = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !is_valid_segment_id(name_str) || live_ids.contains(name_str) {
            continue;
        }
        let seg_dir = entry.path();
        if !seg_dir.is_dir() {
            continue;
        }
        let lock_path = seg_dir.join("segment.lock");
        let can_delete = match open_cache_writer(&lock_path, false) {
            Ok(lock_file) => match lock_file.try_lock() {
                Ok(()) => {
                    // Hold exclusive lock until removal finishes, then drop.
                    let removed = fs::remove_dir_all(&seg_dir).is_ok();
                    drop(lock_file);
                    removed
                }
                Err(TryLockError::WouldBlock) => false,
                Err(TryLockError::Error(_)) => false,
            },
            // Incomplete segment directory that never created segment.lock
            Err(_) => fs::remove_dir_all(&seg_dir).is_ok(),
        };
        if can_delete {
            reclaimed += 1;
        }
    }
    reclaimed
}

#[cfg(test)]
fn build_with_limits(
    request: &IndexRequest,
    max_files: usize,
    max_postings: usize,
    lexical_postings: usize,
    lexical_bytes: u64,
    max_bytes: u64,
    max_duration: Duration,
) -> Result<IndexResponse, String> {
    build_with_all_limits(
        request,
        max_files,
        max_postings,
        lexical_postings,
        lexical_bytes,
        max_bytes,
        max_duration,
        DEFAULT_MAX_FILE_BYTES,
        lexical::token::MAX_TERMS_PER_DOCUMENT,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_with_all_limits(
    request: &IndexRequest,
    max_files: usize,
    max_postings: usize,
    lexical_postings: usize,
    lexical_bytes: u64,
    max_bytes: u64,
    max_duration: Duration,
    max_file_bytes: u64,
    max_terms_per_document: usize,
) -> Result<IndexResponse, String> {
    let (root, _) = resolve_roots(&request.root, "")?;
    if !root.is_dir() {
        return Err("index root must be a directory".into());
    }
    let encoded = match &request.sparse {
        Some(path) => Some(lexical::ingest::read(path)?),
        None => None,
    };
    let vocabulary = match &encoded {
        Some(enc) => enc.vocabulary,
        None => lexical::store::Vocabulary::CodeV1,
    };

    let cache = cache_directory(&root, true)?;
    let segments_root = cache.join("segments");
    match fs::create_dir(&segments_root) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
        Err(err) => return Err(error(err)),
    }
    require_directory(&segments_root)?;

    let writer_lock = open_cache_writer(&cache.join("writer.lock"), true)?;
    acquire_writer_lock(&writer_lock)?;

    let manifest_path = cache.join("manifest.json");
    let (previous_manifest, cache_warning) = if manifest_path.try_exists().map_err(error)? {
        match read_json::<Manifest>(&manifest_path, MAX_CACHE_FILE_BYTES) {
            Ok(m) if m.schema == CACHE_SCHEMA && m.root == root => (Some(m), None),
            Ok(_) => (None, None),
            Err(err) => (
                None,
                Some(format!("replaced unreadable cache manifest: {err}")),
            ),
        }
    } else if cache.join("current.json").try_exists().map_err(error)? {
        // Legacy monolithic pointer: cleanly migrate to segmented manifest.
        let _ = fs::remove_dir_all(cache.join("slot-a"));
        let _ = fs::remove_dir_all(cache.join("slot-b"));
        (None, None)
    } else {
        (None, None)
    };

    // Determine whether we can perform an append-only incremental delta build.
    let can_delta = encoded.is_none()
        && max_files == usize::MAX
        && max_bytes == u64::MAX
        && max_duration == Duration::MAX
        && previous_manifest.as_ref().is_some_and(|m| {
            m.vocabulary == vocabulary.as_str()
                && !m.segments.is_empty()
                && m.max_cache_file_bytes == lexical_bytes
                && m.max_file_bytes == max_file_bytes
                && m.max_terms_per_document == max_terms_per_document
        });

    let (base_manifest, live_versions, live_trigram_paths, live_windowed) = if can_delta {
        let prev = previous_manifest.as_ref().unwrap();
        match load_live_state_from_manifest(&cache, prev) {
            Ok((versions, tri_paths, win_paths)) => {
                (Some(prev.clone()), versions, tri_paths, win_paths)
            }
            Err(_) => (None, HashMap::new(), HashSet::new(), HashSet::new()),
        }
    } else {
        (None, HashMap::new(), HashSet::new(), HashSet::new())
    };
    let is_delta = base_manifest.is_some();

    let query_side_ref: Option<(&[String], &[f32])> = encoded
        .as_ref()
        .map(|e| (e.vocab.as_slice(), e.query_weights.as_slice()));
    let parity: Vec<(String, Vec<u32>)> = encoded
        .as_ref()
        .map(|e| e.parity.clone())
        .unwrap_or_default();

    let mut response = IndexResponse {
        ok: true,
        schema_version: crate::SCHEMA_VERSION,
        engine: "tgrep-core",
        files_seen: 0,
        files_indexed: 0,
        files_unindexed: 0,
        walk_errors: 0,
        traversal_complete: true,
        limit_reason: None,
        input_bytes: 0,
        postings: 0,
        cache_warning,
        lexical_files: 0,
        lexical_postings: 0,
        lexical_unindexed: 0,
        lexical_unindexed_by_class: BTreeMap::new(),
        lexical_limit_reason: None,
        lexical_vocabulary: vocabulary.as_str(),
        lexical_model: encoded.as_ref().map(|e| e.model.clone()),
        lexical_unmatched: 0,
        files_reused: 0,
        lexical_windowed_files: 0,
        segments: 0,
    };

    let started = Instant::now();
    let mut seg = SegmentBuilder::new(
        vocabulary,
        max_postings,
        lexical_postings,
        lexical_bytes,
        query_side_ref,
    )?;
    let mut flushed_segments: Vec<SegmentMeta> = Vec::new();
    let mut trigram_full = false;
    let mut lexical_permanently_full = false;
    let mut lexical_limit_reason: Option<lexical::store::Limit> = None;
    let mut walk_stop: Option<lexical::store::Limit> = None;
    let mut lexical_terms: HashMap<u32, f32> = HashMap::new();
    let mut lexical_used: usize = 0;

    let mut total_trigram_files_added = 0usize;
    let mut total_lexical_files_added = 0usize;
    let mut total_lexical_postings_added = 0usize;
    let mut total_windowed_added = 0usize;

    // For delta mode: track which previously live paths were seen on disk,
    // which were unchanged, and which were modified/deleted.
    let mut seen_on_disk: HashSet<String> = HashSet::new();
    let mut unchanged_trigram = 0usize;
    let mut unchanged_lexical = 0usize;
    let mut unchanged_windowed = 0usize;
    let mut tombstones: Vec<String> = Vec::new();

    for entry in build_walker(&root, &root, true, false)?.build() {
        if started.elapsed() >= max_duration {
            walk_ended(
                lexical::store::Limit::Duration,
                trigram_full,
                &mut response,
                &mut walk_stop,
            );
            break;
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => {
                response.walk_errors += 1;
                continue;
            }
        };
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        response.files_seen += 1;
        if trigram_full && lexical_permanently_full {
            continue;
        }
        let Some(path) = entry
            .path()
            .strip_prefix(&root)
            .ok()
            .and_then(|p| slashed(p, false))
        else {
            response.left_out("unrepresentable_name", &root_relative(&root, entry.path()));
            continue;
        };
        let file = match open_for_search(entry.path()) {
            Ok(file) => file,
            Err(_) => {
                response.left_out("unopenable", &path);
                continue;
            }
        };
        let metadata = match file.metadata() {
            Ok(metadata) if metadata.is_file() => metadata,
            _ => {
                response.left_out("not_a_regular_file", &path);
                continue;
            }
        };
        let before = file_version(&metadata);
        if !before.is_trusted() {
            response.left_out("untrusted_version", &path);
            continue;
        }

        // Incremental delta fast path: unchanged files stay in their existing
        // base segments without re-reading or re-tokenizing.
        if is_delta {
            if let Some(prev_ver) = live_versions.get(&path)
                && *prev_ver == before
            {
                seen_on_disk.insert(path.clone());
                unchanged_lexical += 1;
                if live_trigram_paths.contains(&path) {
                    unchanged_trigram += 1;
                }
                if live_windowed.contains(&path) {
                    unchanged_windowed += 1;
                }
                continue;
            }
            if live_versions.contains_key(&path) {
                seen_on_disk.insert(path.clone());
                tombstones.push(path.clone());
            }
        }

        // Handle oversized files (>= max_file_bytes) via windowed
        // tokenization for CodeV1 when admitted as UTF-8 text.
        if metadata.len() >= max_file_bytes {
            if !oversized_is_text(&file) {
                continue;
            }
            if encoded.is_some() || metadata.len() > MAX_WINDOWED_FILE_BYTES.max(max_file_bytes) {
                response.left_out("oversized_text", &path);
                continue;
            }
            if response.input_bytes.saturating_add(metadata.len()) > max_bytes {
                walk_ended(
                    lexical::store::Limit::InputBytes,
                    trigram_full,
                    &mut response,
                    &mut walk_stop,
                );
                break;
            }
            if total_trigram_files_added.max(total_lexical_files_added) >= max_files {
                walk_ended(
                    lexical::store::Limit::Files,
                    trigram_full,
                    &mut response,
                    &mut walk_stop,
                );
                break;
            }
            // Re-open from offset 0 since `oversized_is_text` read the first 8 KiB.
            let fresh_file = match open_for_search(entry.path()) {
                Ok(f) => f,
                Err(_) => {
                    response.left_out("unopenable", &path);
                    continue;
                }
            };
            let (read_len, total_terms, weights, hit_cap) =
                match read_and_tokenize_oversized(&fresh_file) {
                    Ok(Some(res)) => res,
                    Ok(None) => continue,
                    Err(reason) if reason == "oversized_text" => {
                        response.left_out("oversized_text", &path);
                        continue;
                    }
                    Err(_) => {
                        response.left_out("unreadable", &path);
                        continue;
                    }
                };
            response.input_bytes = response.input_bytes.saturating_add(read_len);
            let after = match fresh_file.metadata() {
                Ok(meta) => file_version(&meta),
                Err(_) => {
                    response.left_out("no_metadata_after_read", &path);
                    continue;
                }
            };
            if before != after {
                response.left_out("changed_while_read", &path);
                continue;
            }
            if hit_cap {
                response.left_out("term_cap", &path);
                continue;
            }
            if !lexical_permanently_full {
                let mut added = seg.lexical.add(path.clone(), total_terms, &weights);
                if !added && !seg.is_empty() {
                    // Roll over to a fresh immutable segment!
                    let flushed = seg.flush(
                        &root,
                        &segments_root,
                        response.files_seen,
                        None,
                        0,
                        0,
                        &parity,
                    )?;
                    flushed_segments.push(flushed);
                    seg = SegmentBuilder::new(
                        vocabulary,
                        max_postings,
                        lexical_postings,
                        lexical_bytes,
                        query_side_ref,
                    )?;
                    added = seg.lexical.add(path.clone(), total_terms, &weights);
                }
                if added {
                    total_lexical_files_added += 1;
                    total_lexical_postings_added += weights.len();
                    total_windowed_added += 1;
                    seg.windowed_paths.push(path.clone());
                    seg.evidence
                        .insert_verified(path, before.stamp().clone(), None, Some(before));
                } else {
                    lexical_permanently_full = true;
                    lexical_limit_reason = seg.lexical.stopped_by();
                }
            }
            continue;
        }

        if response.input_bytes.saturating_add(metadata.len()) > max_bytes {
            walk_ended(
                lexical::store::Limit::InputBytes,
                trigram_full,
                &mut response,
                &mut walk_stop,
            );
            break;
        }
        let mut bytes = Vec::new();
        let read = (&file).take(max_file_bytes).read_to_end(&mut bytes);
        response.input_bytes = response.input_bytes.saturating_add(bytes.len() as u64);
        if bytes.len() as u64 >= max_file_bytes || response.input_bytes > max_bytes {
            walk_ended(
                lexical::store::Limit::InputBytes,
                trigram_full,
                &mut response,
                &mut walk_stop,
            );
            break;
        }
        if read.is_err() {
            response.left_out("unreadable", &path);
            continue;
        }
        if !is_admitted_text(&bytes, false) {
            continue;
        }
        if total_trigram_files_added.max(total_lexical_files_added) >= max_files {
            walk_ended(
                lexical::store::Limit::Files,
                trigram_full,
                &mut response,
                &mut walk_stop,
            );
            break;
        }
        let trigrams = (!trigram_full).then(|| tgrep_core::trigram::extract_merged_masks(&bytes));
        let after = match file.metadata() {
            Ok(meta) => file_version(&meta),
            Err(_) => {
                response.left_out("no_metadata_after_read", &path);
                continue;
            }
        };
        if before != after {
            response.left_out("changed_while_read", &path);
            continue;
        }

        // Check if trigram postings would overflow the current non-empty segment
        // and roll over before adding either lexical or trigram entries for this file.
        if let Some(ref tri) = trigrams
            && seg.trigram_postings.saturating_add(tri.len()) > seg.max_trigram_postings
            && !seg.is_empty()
        {
            let flushed = seg.flush(
                &root,
                &segments_root,
                response.files_seen,
                None,
                0,
                0,
                &parity,
            )?;
            flushed_segments.push(flushed);
            seg = SegmentBuilder::new(
                vocabulary,
                max_postings,
                lexical_postings,
                lexical_bytes,
                query_side_ref,
            )?;
        }

        let mut ranked = false;
        let mut was_windowed = false;
        if let Ok(text) = std::str::from_utf8(&bytes)
            && !lexical_permanently_full
        {
            let doc_weights: Option<(u32, Vec<(u32, f32)>)> = match &encoded {
                Some(encoded) => match encoded.documents.get(&path) {
                    Some((total_terms, weights)) => {
                        lexical_used += 1;
                        Some((*total_terms, weights.clone()))
                    }
                    None => {
                        response.left_out("not_in_encoding", &path);
                        None
                    }
                },
                None => {
                    lexical_terms.clear();
                    let mut total_terms: u32 = 0;
                    if max_terms_per_document > lexical::token::MAX_TERMS_PER_DOCUMENT {
                        let complete = lexical::token::terms_of_with_cap(
                            text,
                            max_terms_per_document,
                            |term| {
                                *lexical_terms
                                    .entry(lexical::token::term_id(term))
                                    .or_insert(0.0) += 1.0;
                                total_terms = total_terms.saturating_add(1);
                            },
                        );
                        if complete {
                            was_windowed = false;
                            let weights: Vec<(u32, f32)> =
                                lexical_terms.iter().map(|(id, tf)| (*id, *tf)).collect();
                            Some((total_terms, weights))
                        } else {
                            lexical_terms.clear();
                            total_terms = 0;
                            let res = lexical::token::terms_of_windowed(
                                text,
                                lexical::token::MAX_WINDOWS_PER_FILE,
                                |term| {
                                    *lexical_terms
                                        .entry(lexical::token::term_id(term))
                                        .or_insert(0.0) += 1.0;
                                    total_terms = total_terms.saturating_add(1);
                                },
                            );
                            if res.complete {
                                was_windowed = res.windowed;
                                let weights: Vec<(u32, f32)> =
                                    lexical_terms.iter().map(|(id, tf)| (*id, *tf)).collect();
                                Some((total_terms, weights))
                            } else {
                                response.left_out("term_cap", &path);
                                None
                            }
                        }
                    } else {
                        let res = lexical::token::terms_of_windowed(
                            text,
                            lexical::token::MAX_WINDOWS_PER_FILE,
                            |term| {
                                *lexical_terms
                                    .entry(lexical::token::term_id(term))
                                    .or_insert(0.0) += 1.0;
                                total_terms = total_terms.saturating_add(1);
                            },
                        );
                        if res.complete {
                            was_windowed = res.windowed;
                            let weights: Vec<(u32, f32)> =
                                lexical_terms.iter().map(|(id, tf)| (*id, *tf)).collect();
                            Some((total_terms, weights))
                        } else {
                            response.left_out("term_cap", &path);
                            None
                        }
                    }
                }
            };

            if let Some((total_terms, weights)) = doc_weights {
                let weight_count = weights.len();
                let mut added = seg.lexical.add(path.clone(), total_terms, &weights);
                if !added && !seg.is_empty() {
                    let flushed = seg.flush(
                        &root,
                        &segments_root,
                        response.files_seen,
                        None,
                        0,
                        0,
                        &parity,
                    )?;
                    flushed_segments.push(flushed);
                    seg = SegmentBuilder::new(
                        vocabulary,
                        max_postings,
                        lexical_postings,
                        lexical_bytes,
                        query_side_ref,
                    )?;
                    added = seg.lexical.add(path.clone(), total_terms, &weights);
                }
                if added {
                    ranked = true;
                    total_lexical_files_added += 1;
                    total_lexical_postings_added += weight_count;
                    if was_windowed {
                        total_windowed_added += 1;
                        seg.windowed_paths.push(path.clone());
                    }
                } else {
                    lexical_permanently_full = true;
                    lexical_limit_reason = seg.lexical.stopped_by();
                }
            }
        }

        let trigrams = match trigrams {
            Some(tri)
                if seg.trigram_postings.saturating_add(tri.len()) <= seg.max_trigram_postings =>
            {
                tri
            }
            overflow => {
                if overflow.is_some() {
                    response.limit_reason = Some("postings");
                    trigram_full = true;
                }
                if ranked {
                    seg.evidence
                        .insert_verified(path, before.stamp().clone(), None, Some(before));
                }
                continue;
            }
        };
        let file_id = u32::try_from(seg.paths.len()).map_err(error)?;
        seg.trigram_postings += trigrams.len();
        response.postings += trigrams.len();
        for (hash, masks) in trigrams {
            seg.inverted.entry(hash).or_default().push(PostingEntry {
                file_id,
                loc_mask: masks.loc_mask,
                next_mask: masks.next_mask,
            });
        }
        seg.evidence
            .insert_verified(path.clone(), before.stamp().clone(), None, Some(before));
        seg.paths.push(path);
        total_trigram_files_added += 1;
    }

    // In delta mode, any previously live path not seen on disk was deleted or
    // became ignored, so record a tombstone for it.
    if is_delta {
        for old_path in live_versions.keys() {
            if !seen_on_disk.contains(old_path) {
                tombstones.push(old_path.clone());
            }
        }
        tombstones.sort_unstable();
        tombstones.dedup();
    }

    if let Some(enc) = &encoded {
        response.lexical_unmatched = enc.documents.len().saturating_sub(lexical_used);
    }

    let effective_lexical_limit = lexical_limit_reason.or(walk_stop);
    response.lexical_limit_reason = effective_lexical_limit.map(lexical::store::Limit::as_str);

    // Attach tombstones to the final delta segment (or first flushed delta).
    if is_delta && !tombstones.is_empty() {
        if let Some(first_delta) = flushed_segments.first_mut() {
            first_delta.tombstones = tombstones;
        } else {
            seg.tombstones = tombstones;
        }
    }

    let mut all_segments = if let Some(ref base) = base_manifest {
        base.segments.clone()
    } else {
        Vec::new()
    };

    // Flush the trailing segment if it has content, or if this is a fresh build
    // with zero segments so every manifest has at least one valid segment.
    if !seg.is_empty() || (all_segments.is_empty() && flushed_segments.is_empty()) {
        let flushed = seg.flush(
            &root,
            &segments_root,
            response.files_seen,
            effective_lexical_limit,
            response.walk_errors,
            response.lexical_unindexed,
            &parity,
        )?;
        flushed_segments.push(flushed);
    }
    all_segments.extend(flushed_segments);

    let live_trigram_total = if is_delta {
        unchanged_trigram + total_trigram_files_added
    } else {
        total_trigram_files_added
    };
    let live_lexical_total = if is_delta {
        unchanged_lexical + total_lexical_files_added
    } else {
        total_lexical_files_added
    };
    let live_windowed_total = if is_delta {
        unchanged_windowed + total_windowed_added
    } else {
        total_windowed_added
    };
    let total_lexical_postings: usize = all_segments.iter().map(|s| s.lexical_postings).sum();

    response.files_indexed = live_trigram_total;
    response.files_unindexed = response.files_seen.saturating_sub(live_trigram_total);
    response.files_reused = if is_delta {
        unchanged_lexical.max(unchanged_trigram)
    } else {
        0
    };
    response.traversal_complete = response.limit_reason.is_none();
    response.lexical_files = live_lexical_total;
    response.lexical_postings = if is_delta {
        total_lexical_postings
    } else {
        total_lexical_postings_added
    };
    response.lexical_windowed_files = live_windowed_total;

    let next_gen = previous_manifest
        .as_ref()
        .map_or(1, |m| m.generation.saturating_add(1));
    let mut manifest = Manifest {
        schema: CACHE_SCHEMA,
        root: root.clone(),
        vocabulary: vocabulary.as_str().to_string(),
        generation: next_gen,
        files_seen: response.files_seen,
        files_indexed: response.files_indexed,
        lexical_files: response.lexical_files,
        lexical_postings: response.lexical_postings,
        walk_errors: response.walk_errors,
        lexical_unindexed: response.lexical_unindexed,
        lexical_windowed_files: response.lexical_windowed_files,
        limit_reason: response.limit_reason.map(str::to_string),
        lexical_limit_reason: response.lexical_limit_reason.map(str::to_string),
        max_cache_file_bytes: lexical_bytes,
        max_file_bytes,
        max_terms_per_document,
        segments: all_segments,
    };

    publish_manifest_atomically(&cache, &manifest)?;

    // Auto-compact if live segment count exceeds threshold (for delta builds or
    // manifests with tombstones) or exceeds the hard live-segment cap.
    let has_tombstones = manifest.segments.iter().any(|s| !s.tombstones.is_empty());
    let should_auto_compact = (manifest.segments.len() > COMPACTION_SEGMENT_THRESHOLD
        && (is_delta || has_tombstones))
        || (manifest.segments.len() > MAX_LIVE_SEGMENTS && (is_delta || has_tombstones));
    if should_auto_compact
        && max_postings >= MAX_INDEX_POSTINGS
        && lexical_postings >= lexical::store::MAX_POSTINGS
    {
        if let Ok(compacted) = compact_manifest_locked(
            &root,
            &cache,
            &manifest,
            max_postings,
            lexical_postings,
            lexical_bytes,
        ) {
            manifest.segments.truncate(compacted.segments_after);
            response.lexical_postings = compacted.lexical_postings;
        }
    } else {
        gc_unreferenced_segments(&cache, &manifest);
    }

    // Read back current segment count from published manifest.
    if let Ok(published) = read_json::<Manifest>(&manifest_path, MAX_CACHE_FILE_BYTES) {
        response.segments = published.segments.len();
    } else {
        response.segments = manifest.segments.len();
    }
    Ok(response)
}

/// Decodes `lookup.bin` + `index.bin` for one segment into `(trigram_hash, PostingEntry)`
/// filtered to `live_ids` and remapped to new file IDs.
fn read_segment_trigrams(
    seg_dir: &Path,
    remap: &HashMap<u32, u32>,
    out: &mut HashMap<u32, Vec<PostingEntry>>,
    max_cache_file_bytes: u64,
) -> Result<usize, String> {
    if remap.is_empty() {
        return Ok(0);
    }
    let limit = max_cache_file_bytes.max(MAX_CACHE_FILE_BYTES);
    let lookup_bytes = read_bounded(&seg_dir.join("lookup.bin"), limit)?;
    let postings_bytes = read_bounded(&seg_dir.join("index.bin"), limit)?;
    if lookup_bytes.is_empty() || postings_bytes.is_empty() {
        return Ok(0);
    }
    if !lookup_bytes
        .len()
        .is_multiple_of(TRIGRAM_LOOKUP_BYTES as usize)
    {
        return Err("lookup.bin size is not a multiple of 16 bytes".into());
    }
    let mut added = 0usize;
    for chunk in lookup_bytes
        .as_chunks::<{ TRIGRAM_LOOKUP_BYTES as usize }>()
        .0
    {
        let hash = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let offset = u64::from_le_bytes([
            chunk[4], chunk[5], chunk[6], chunk[7], chunk[8], chunk[9], chunk[10], chunk[11],
        ]) as usize;
        let length = u32::from_le_bytes([chunk[12], chunk[13], chunk[14], chunk[15]]) as usize;
        let end = offset
            .checked_add(length.saturating_mul(TRIGRAM_POSTING_BYTES as usize))
            .ok_or("trigram posting slice overflows")?;
        if end > postings_bytes.len() {
            return Err("lookup.bin points past end of index.bin".into());
        }
        let slice = &postings_bytes[offset..end];
        for p in slice.as_chunks::<{ TRIGRAM_POSTING_BYTES as usize }>().0 {
            let old_file_id = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
            if let Some(&new_file_id) = remap.get(&old_file_id) {
                out.entry(hash).or_default().push(PostingEntry {
                    file_id: new_file_id,
                    loc_mask: p[4],
                    next_mask: p[5],
                });
                added += 1;
            }
        }
    }
    Ok(added)
}

fn compact_manifest_locked(
    root: &Path,
    cache: &Path,
    manifest: &Manifest,
    max_trigram_postings: usize,
    max_lexical_postings: usize,
    max_lexical_bytes: u64,
) -> Result<CompactResponse, String> {
    let segments_root = cache.join("segments");
    let segments_before = manifest.segments.len();
    let vocabulary = lexical::store::Vocabulary::from_str_name(&manifest.vocabulary)
        .ok_or_else(|| format!("unknown vocabulary {:?}", manifest.vocabulary))?;

    // Validate and open all active segments.
    let mut lex_readers = Vec::with_capacity(segments_before);
    let mut tri_readers = Vec::with_capacity(segments_before);
    let mut seg_evidences = Vec::with_capacity(segments_before);
    let mut seg_dirs = Vec::with_capacity(segments_before);
    let mut tombstones_purged = 0usize;

    let mut live_lex_owner: HashMap<String, (usize, u32)> = HashMap::new();
    let mut live_tri_owner: HashMap<String, (usize, u32)> = HashMap::new();
    let mut live_windowed: HashSet<String> = HashSet::new();

    for (seg_idx, seg) in manifest.segments.iter().enumerate() {
        if seg.vocabulary != manifest.vocabulary {
            return Err(format!(
                "mixed vocabulary manifest: segment {} speaks {:?}, expected {:?}",
                seg.id, seg.vocabulary, manifest.vocabulary
            ));
        }
        let seg_dir = segments_root.join(&seg.id);
        let read_limit = max_lexical_bytes
            .max(manifest.max_cache_file_bytes)
            .max(MAX_CACHE_FILE_BYTES);
        verify_segment_integrity(&seg_dir, read_limit)?;
        let lex_bytes = read_bounded(&seg_dir.join("lexical.bin"), read_limit)?;
        let lex_reader = lexical::store::Reader::open(lex_bytes)?;
        if lex_reader.vocabulary() != vocabulary {
            return Err(format!(
                "segment {} lexical vocabulary disagrees with manifest",
                seg.id
            ));
        }
        let tri_reader = IndexReader::open(&seg_dir).map_err(error)?;
        tri_reader.validate_lookup()?;
        let ev = tgrep_core::meta::read_file_evidence(&seg_dir).map_err(error)?;

        tombstones_purged += seg.tombstones.len();
        for tomb in &seg.tombstones {
            live_lex_owner.remove(tomb);
            live_tri_owner.remove(tomb);
            live_windowed.remove(tomb);
        }
        for file_id in 0..lex_reader.files() as u32 {
            if let Some(path) = lex_reader.path(file_id)
                && live_lex_owner
                    .insert(path.to_string(), (seg_idx, file_id))
                    .is_some()
            {
                tombstones_purged += 1;
            }
        }
        for (file_id, path) in tri_reader.all_paths().iter().enumerate() {
            live_tri_owner.insert(path.clone(), (seg_idx, file_id as u32));
        }
        for path in &seg.windowed_paths {
            live_windowed.insert(path.clone());
        }

        lex_readers.push(lex_reader);
        tri_readers.push(tri_reader);
        seg_evidences.push(ev);
        seg_dirs.push(seg_dir);
    }

    // Collect live per-document lexical weights by iterating each segment's terms once.
    let mut doc_weights: HashMap<String, (u32, Vec<(u32, f32)>)> =
        HashMap::with_capacity(live_lex_owner.len());
    for (path, &(seg_idx, file_id)) in &live_lex_owner {
        let doc_len = lex_readers[seg_idx].doc_len(file_id).unwrap_or(0);
        doc_weights.insert(path.clone(), (doc_len, Vec::new()));
    }
    for (seg_idx, reader) in lex_readers.iter().enumerate() {
        for (term_id, postings) in reader.iter_terms() {
            for posting in postings {
                let Some(path) = reader.path(posting.file_id) else {
                    continue;
                };
                if live_lex_owner.get(path) == Some(&(seg_idx, posting.file_id))
                    && let Some((_, weights)) = doc_weights.get_mut(path)
                {
                    weights.push((term_id, posting.weight));
                }
            }
        }
    }

    // Collect live per-document trigrams by reading lookup.bin + index.bin from
    // each source segment once.
    let mut live_paths_sorted: Vec<String> = live_lex_owner
        .keys()
        .chain(live_tri_owner.keys())
        .cloned()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    live_paths_sorted.sort_unstable();

    let mut path_to_global_id: HashMap<&str, u32> = HashMap::with_capacity(live_paths_sorted.len());
    for (idx, path) in live_paths_sorted.iter().enumerate() {
        path_to_global_id.insert(path.as_str(), idx as u32);
    }

    // Extract live trigram postings keyed by global_id.
    let mut doc_trigrams: HashMap<u32, Vec<(u32, u8, u8)>> = HashMap::new();
    for (seg_idx, seg_dir) in seg_dirs.iter().enumerate() {
        let mut remap: HashMap<u32, u32> = HashMap::new();
        for (path, &(owner_seg, old_id)) in &live_tri_owner {
            if owner_seg == seg_idx
                && let Some(&gid) = path_to_global_id.get(path.as_str())
            {
                remap.insert(old_id, gid);
            }
        }
        let mut seg_tri: HashMap<u32, Vec<PostingEntry>> = HashMap::new();
        read_segment_trigrams(
            seg_dir,
            &remap,
            &mut seg_tri,
            max_lexical_bytes.max(manifest.max_cache_file_bytes),
        )?;
        for (hash, entries) in seg_tri {
            for entry in entries {
                doc_trigrams.entry(entry.file_id).or_default().push((
                    hash,
                    entry.loc_mask,
                    entry.next_mask,
                ));
            }
        }
    }

    let query_side_owned: Option<(Vec<String>, Vec<f32>)> =
        if vocabulary == lexical::store::Vocabulary::WordPiece30522 {
            let first = &lex_readers[0];
            Some((first.vocab_clone(), first.query_weights().to_vec()))
        } else {
            None
        };
    let query_side_ref = query_side_owned
        .as_ref()
        .map(|(v, w)| (v.as_slice(), w.as_slice()));

    let mut seg = SegmentBuilder::new(
        vocabulary,
        max_trigram_postings,
        max_lexical_postings,
        max_lexical_bytes,
        query_side_ref,
    )?;
    let mut new_segments: Vec<SegmentMeta> = Vec::new();
    let mut total_tri_files = 0usize;
    let mut total_lex_files = 0usize;
    let mut total_lex_postings = 0usize;

    let stop_limit = manifest
        .lexical_limit_reason
        .as_deref()
        .and_then(|s| match s {
            "lexical_postings" => Some(lexical::store::Limit::Postings),
            "files" => Some(lexical::store::Limit::Files),
            "duration" => Some(lexical::store::Limit::Duration),
            "input_bytes" => Some(lexical::store::Limit::InputBytes),
            "lexical_bytes" => Some(lexical::store::Limit::Bytes),
            _ => None,
        });

    for (gid_usize, path) in live_paths_sorted.iter().enumerate() {
        let gid = gid_usize as u32;
        let tri_list = doc_trigrams.remove(&gid);
        let tri_count = tri_list.as_ref().map_or(0, Vec::len);
        if tri_count > 0
            && seg.trigram_postings.saturating_add(tri_count) > seg.max_trigram_postings
            && !seg.is_empty()
        {
            let flushed = seg.flush(
                root,
                &segments_root,
                manifest.files_seen,
                stop_limit,
                manifest.walk_errors,
                manifest.lexical_unindexed,
                &[],
            )?;
            new_segments.push(flushed);
            seg = SegmentBuilder::new(
                vocabulary,
                max_trigram_postings,
                max_lexical_postings,
                max_lexical_bytes,
                query_side_ref,
            )?;
        }

        if let Some((doc_len, weights)) = doc_weights.remove(path) {
            let wlen = weights.len();
            let mut added = seg.lexical.add(path.clone(), doc_len, &weights);
            if !added && !seg.is_empty() {
                let flushed = seg.flush(
                    root,
                    &segments_root,
                    manifest.files_seen,
                    stop_limit,
                    manifest.walk_errors,
                    manifest.lexical_unindexed,
                    &[],
                )?;
                new_segments.push(flushed);
                seg = SegmentBuilder::new(
                    vocabulary,
                    max_trigram_postings,
                    max_lexical_postings,
                    max_lexical_bytes,
                    query_side_ref,
                )?;
                added = seg.lexical.add(path.clone(), doc_len, &weights);
            }
            if added {
                total_lex_files += 1;
                total_lex_postings += wlen;
                if live_windowed.contains(path) {
                    seg.windowed_paths.push(path.clone());
                }
            }
        }

        // Preserve verified FileVersion from the owning segment.
        let owner_seg_idx = live_tri_owner
            .get(path)
            .map(|(s, _)| *s)
            .or_else(|| live_lex_owner.get(path).map(|(s, _)| *s));
        if let Some(owner_idx) = owner_seg_idx
            && let Some(ver) = seg_evidences[owner_idx].version(path)
        {
            seg.evidence.insert_verified(
                path.clone(),
                ver.stamp().clone(),
                None,
                Some(ver.clone()),
            );
        }

        if let Some(entries) = tri_list
            && seg.trigram_postings.saturating_add(entries.len()) <= seg.max_trigram_postings
        {
            let file_id = u32::try_from(seg.paths.len()).map_err(error)?;
            seg.trigram_postings += entries.len();
            for (hash, loc_mask, next_mask) in entries {
                seg.inverted.entry(hash).or_default().push(PostingEntry {
                    file_id,
                    loc_mask,
                    next_mask,
                });
            }
            seg.paths.push(path.clone());
            total_tri_files += 1;
        }
    }

    if !seg.is_empty() || new_segments.is_empty() {
        let flushed = seg.flush(
            root,
            &segments_root,
            manifest.files_seen,
            stop_limit,
            manifest.walk_errors,
            manifest.lexical_unindexed,
            &[],
        )?;
        new_segments.push(flushed);
    }

    let segments_after = new_segments.len();
    let new_manifest = Manifest {
        schema: CACHE_SCHEMA,
        root: root.to_path_buf(),
        vocabulary: manifest.vocabulary.clone(),
        generation: manifest.generation.saturating_add(1),
        files_seen: manifest.files_seen,
        files_indexed: total_tri_files,
        lexical_files: total_lex_files,
        lexical_postings: total_lex_postings,
        walk_errors: manifest.walk_errors,
        lexical_unindexed: manifest.lexical_unindexed,
        lexical_windowed_files: live_windowed.len(),
        limit_reason: manifest.limit_reason.clone(),
        lexical_limit_reason: manifest.lexical_limit_reason.clone(),
        max_cache_file_bytes: manifest.max_cache_file_bytes,
        max_file_bytes: manifest.max_file_bytes,
        max_terms_per_document: manifest.max_terms_per_document,
        segments: new_segments,
    };

    publish_manifest_atomically(cache, &new_manifest)?;
    let segments_reclaimed = gc_unreferenced_segments(cache, &new_manifest);

    Ok(CompactResponse {
        ok: true,
        schema_version: crate::SCHEMA_VERSION,
        segments_before,
        segments_after,
        tombstones_purged,
        files_indexed: total_tri_files,
        lexical_files: total_lex_files,
        lexical_postings: total_lex_postings,
        segments_reclaimed,
    })
}

pub(crate) fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let file =
        open_for_search(path).map_err(|err| format!("{} is unreadable: {err}", path.display()))?;
    let mut bytes = Vec::new();
    let read = (&file)
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| format!("{} could not be read: {err}", path.display()))?;
    if read as u64 > limit {
        return Err(format!(
            "{} is larger than the {limit}-byte limit",
            path.display()
        ));
    }
    Ok(bytes)
}

const WRITER_LOCK_SETTLES: Duration = Duration::from_millis(250);

fn acquire_writer_lock(lock: &File) -> Result<(), String> {
    let deadline = Instant::now() + WRITER_LOCK_SETTLES;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(()),
            Err(TryLockError::Error(err)) => {
                return Err(format!("index busy or locking unavailable: {err}"));
            }
            Err(err @ TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return Err(format!("index busy or locking unavailable: {err}"));
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }
}

fn error(err: impl std::fmt::Display) -> String {
    err.to_string()
}

fn require_directory(path: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path).map_err(error)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(format!(
            "cache path must be a real directory: {}",
            path.display()
        ));
    }
    Ok(())
}

fn cache_directory_for_read(root: &Path) -> Result<PathBuf, OpenFault> {
    let mut path = root.to_path_buf();
    for part in [".devcouncil", "dcgrep"] {
        path.push(part);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(OpenFault::Missing(error(err)));
            }
            Err(err) => return Err(OpenFault::Unusable(error(err))),
        };
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(OpenFault::Unusable(format!(
                "cache path must be a real directory: {}",
                path.display()
            )));
        }
    }
    Ok(path)
}

fn cache_directory(root: &Path, create: bool) -> Result<PathBuf, String> {
    let mut path = root.to_path_buf();
    for part in [".devcouncil", "dcgrep"] {
        path.push(part);
        if create {
            match fs::create_dir(&path) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(error(err)),
            }
        }
        require_directory(&path)?;
    }
    Ok(path)
}

fn open_cache_writer(path: &Path, create: bool) -> Result<File, String> {
    let mut options = File::options();
    options
        .read(true)
        .write(true)
        .create(create)
        .truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(error)?;
    if !file.metadata().map_err(error)?.is_file() {
        return Err("cache output is not a regular file".into());
    }
    Ok(file)
}

fn bounded_regular_file(path: &Path, limit: u64) -> Result<Metadata, String> {
    let metadata = open_for_search(path)
        .map_err(error)?
        .metadata()
        .map_err(error)?;
    if !metadata.is_file() || metadata.len() > limit {
        return Err(format!(
            "cache file is not regular or exceeds {limit} bytes: {}",
            path.display()
        ));
    }
    Ok(metadata)
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path, limit: u64) -> Result<T, String> {
    bounded_regular_file(path, limit)?;
    let mut bytes = Vec::new();
    open_for_search(path)
        .map_err(error)?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(error)?;
    if bytes.len() as u64 > limit {
        return Err("cache JSON exceeded its read bound".into());
    }
    serde_json::from_slice(&bytes).map_err(error)
}

#[cfg(test)]
mod tests {
    use super::{IndexRequest, MAX_INDEX_DURATION, build_with_limits};
    use crate::lexical::store::MAX_FILE_BYTES as LEXICAL_BYTES;
    use crate::lexical::store::MAX_POSTINGS as LEXICAL_POSTINGS;

    // The CACHE_SCHEMA/store::SCHEMA ordering was asserted here. It is a fact
    // about two constants, so it now sits beside them as a `const` assertion
    // and fails the build rather than a test run.
    use std::fs;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    #[test]
    fn resource_caps_publish_partial_evidence_without_hiding_unindexed_matches() {
        let root = std::env::temp_dir().join(format!(
            "dcgrep-budget-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        fs::write(root.join("hit.rs"), "needle\n").unwrap();
        let request = IndexRequest {
            root: root.clone(),
            ..Default::default()
        };
        for (postings, bytes, duration, reason) in [
            (0, 100, MAX_INDEX_DURATION, "postings"),
            (100, 0, MAX_INDEX_DURATION, "input_bytes"),
            (100, 100, Duration::ZERO, "duration"),
        ] {
            let built = build_with_limits(
                &request,
                100,
                postings,
                LEXICAL_POSTINGS,
                LEXICAL_BYTES,
                bytes,
                duration,
            )
            .unwrap();
            assert_eq!(built.files_indexed, 0);
            assert_eq!(built.limit_reason, Some(reason));
            assert!(!built.traversal_complete);
            let search = serde_json::from_value(serde_json::json!({
                "root": root, "pattern": "needle"
            }))
            .unwrap();
            assert_eq!(crate::search(&search).unwrap().count, 1, "{reason}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "dcgrep-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        root
    }

    /// One word per file, shared with no other, so a query for it can only be
    /// answered by that file.
    const WORDS: [&str; 12] = [
        "alpaca", "badger", "caribou", "dingo", "echidna", "ferret", "gazelle", "hamster", "ibex",
        "jackal", "kestrel", "lemming",
    ];

    /// Twelve files, each about a word of its own. Which of them the walk
    /// reaches first is the filesystem's choice, so nothing below depends on it.
    fn twelve_files(root: &std::path::Path) {
        for (n, word) in WORDS.iter().enumerate() {
            fs::write(
                root.join(format!("f{n}.rs")),
                format!("fn {word}() {{ println!(\"{word} gathers {word} stripes\"); }}\n"),
            )
            .unwrap();
        }
    }

    fn rank(root: &std::path::Path, query: &str) -> crate::lexical::RankedResponse {
        crate::lexical::ranked_search(
            &serde_json::from_value(serde_json::json!({ "root": root, "query": query })).unwrap(),
        )
        .unwrap()
    }

    /// The trigram ceiling bounds the trigram index and nothing else.
    ///
    /// It used to `break` the whole walk, so the ranked index stopped at the
    /// same file and never reached a ceiling of its own: on this repository it
    /// covered 1,139 of 2,507 files while `lexical_limit_reason` read null.
    #[test]
    fn the_trigram_ceiling_does_not_stop_the_ranked_index() {
        let root = scratch("decoupled");
        twelve_files(&root);
        let request = IndexRequest {
            root: root.clone(),
            ..Default::default()
        };
        // Room for roughly three files' trigrams, and nowhere near twelve.
        let built = build_with_limits(
            &request,
            100,
            150,
            LEXICAL_POSTINGS,
            LEXICAL_BYTES,
            1 << 20,
            MAX_INDEX_DURATION,
        )
        .unwrap();
        assert!(built.segments > 1, "expected trigram rollover: {built:?}");
        assert_eq!(built.limit_reason, None, "{built:?}");
        assert_eq!(built.files_indexed, 12, "{built:?}");
        assert_eq!(built.lexical_files, 12, "{built:?}");
        assert_eq!(built.files_seen, 12, "{built:?}");
        assert_eq!(built.lexical_limit_reason, None, "{built:?}");
        for (n, word) in WORDS.iter().enumerate() {
            let ranked = rank(&root, word);
            assert_eq!(ranked.count, 1, "{word}: {ranked:?}");
            assert_eq!(ranked.files[0].path, format!("f{n}.rs"), "{word}");
            // A ranking over every file the walk reached says so.
            assert!(ranked.complete, "{word}: {ranked:?}");
            assert_eq!(ranked.files_seen, 12, "{word}: {ranked:?}");
            assert_eq!(ranked.files_indexed, 12, "{word}: {ranked:?}");
            assert_eq!(ranked.lexical_limit_reason, None, "{word}: {ranked:?}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    /// `search` was always right about a file the trigram index does not hold:
    /// no evidence means no exclusion, so the matcher reads it. This pins that
    /// across the change, because the files that now sit only in the ranked
    /// index are exactly the ones a careless stamp would start excluding.
    #[test]
    fn search_still_finds_a_match_in_a_file_past_the_trigram_ceiling() {
        let root = scratch("search-past");
        twelve_files(&root);
        let request = IndexRequest {
            root: root.clone(),
            ..Default::default()
        };
        let built = build_with_limits(
            &request,
            100,
            150,
            LEXICAL_POSTINGS,
            LEXICAL_BYTES,
            1 << 20,
            MAX_INDEX_DURATION,
        )
        .unwrap();
        assert!(built.segments > 1, "expected segment rollover: {built:?}");
        assert_eq!(built.files_indexed, 12, "{built:?}");
        for (n, word) in WORDS.iter().enumerate() {
            let found = crate::search(
                &serde_json::from_value(serde_json::json!({
                    "root": root, "pattern": format!("{word} gathers")
                }))
                .unwrap(),
            )
            .unwrap();
            assert_eq!(found.count, 1, "{word}: {found:?}");
            assert_eq!(found.matches[0].path, format!("f{n}.rs"), "{word}");
        }
        // Edit every file. Only the trigram index's files may be called stale
        // by a search: it is that snapshot's claim, and the ranked-only files
        // are not in it.
        for n in 0..12 {
            let path = root.join(format!("f{n}.rs"));
            let mut text = fs::read_to_string(&path).unwrap();
            text.push_str("// edited after the index was built\n");
            fs::write(&path, text).unwrap();
        }
        let found = crate::search(
            &serde_json::from_value(serde_json::json!({
                "root": root, "pattern": "gathers"
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(found.count, 12, "{found:?}");
        // Off Unix a search never plans from the trigram snapshot (no precise
        // file versions, `Candidates::load`), so it has no staleness to report.
        let stale = if cfg!(unix) { built.files_indexed } else { 0 };
        assert_eq!(
            found.index.files_stale as usize, stale,
            "a search reports staleness for the trigram snapshot's files only: {:?}",
            found.index
        );
        fs::remove_dir_all(root).unwrap();
    }

    /// The other direction of the same decoupling: a ranked file the trigram
    /// index never held is still compared with the disk. Without a stamp for
    /// it `rank` could not call it stale, and would not say so.
    #[test]
    fn a_ranked_file_past_the_trigram_ceiling_is_still_called_stale_when_edited() {
        let root = scratch("stale-past");
        twelve_files(&root);
        let request = IndexRequest {
            root: root.clone(),
            ..Default::default()
        };
        build_with_limits(
            &request,
            100,
            150,
            LEXICAL_POSTINGS,
            LEXICAL_BYTES,
            1 << 20,
            MAX_INDEX_DURATION,
        )
        .unwrap();
        for (n, word) in WORDS.iter().enumerate() {
            assert!(!rank(&root, word).files[0].stale, "{word} before any edit");
            let path = root.join(format!("f{n}.rs"));
            let mut text = fs::read_to_string(&path).unwrap();
            text.push_str("// edited after the index was built\n");
            fs::write(&path, text).unwrap();
            let after = rank(&root, word);
            assert!(after.files[0].stale, "{word} after an edit: {after:?}");
            assert_eq!(after.stale_files, 1, "{word}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    /// The ranked index's own ceiling is the only thing here that leaves it
    /// short of the tree, and the answer has to say so without arithmetic.
    #[test]
    fn a_ranking_over_a_partial_index_says_so_and_names_the_ceiling() {
        let root = scratch("partial");
        twelve_files(&root);
        let request = IndexRequest {
            root: root.clone(),
            ..Default::default()
        };
        // Postings for about four of the twelve one-word-per-file documents per
        // segment: rollover splits them across multiple segments instead of
        // truncating the corpus.
        let built = build_with_limits(
            &request,
            100,
            1 << 20,
            12,
            LEXICAL_BYTES,
            1 << 20,
            MAX_INDEX_DURATION,
        )
        .unwrap();
        assert!(built.segments > 1, "expected lexical rollover: {built:?}");
        assert_eq!(built.lexical_limit_reason, None, "{built:?}");
        assert_eq!(built.lexical_files, 12, "{built:?}");
        assert_eq!(built.files_indexed, 12, "{built:?}");
        assert_eq!(built.limit_reason, None, "{built:?}");
        let mut ranked_somewhere = 0;
        for word in WORDS {
            let reply = rank(&root, word);
            assert!(reply.complete, "{word}: {reply:?}");
            assert_eq!(reply.lexical_limit_reason, None, "{word}: {reply:?}");
            assert_eq!(reply.files_seen, 12, "{word}: {reply:?}");
            assert_eq!(
                reply.files_indexed, built.lexical_files,
                "{word}: {reply:?}"
            );
            ranked_somewhere += reply.count;
        }
        assert_eq!(ranked_somewhere, built.lexical_files);
        fs::remove_dir_all(root).unwrap();
    }

    /// The walk's ceilings end the ranked build as surely as the trigram one,
    /// and used to leave `lexical_limit_reason` null while they did.
    #[test]
    fn a_walk_ceiling_is_reported_by_the_ranking_it_cut_short() {
        for (max_files, max_bytes, duration, reason) in [
            (5, 1 << 20, MAX_INDEX_DURATION, "files"),
            (100, 150, MAX_INDEX_DURATION, "input_bytes"),
            (100, 1 << 20, Duration::ZERO, "duration"),
        ] {
            let root = scratch("walk-stop");
            twelve_files(&root);
            let request = IndexRequest {
                root: root.clone(),
                ..Default::default()
            };
            let built = build_with_limits(
                &request,
                max_files,
                1 << 20,
                LEXICAL_POSTINGS,
                LEXICAL_BYTES,
                max_bytes,
                duration,
            )
            .unwrap();
            assert_eq!(built.limit_reason, Some(reason), "{built:?}");
            assert_eq!(built.lexical_limit_reason, Some(reason), "{built:?}");
            assert!(built.lexical_files < 12, "{reason}: {built:?}");
            if built.lexical_files > 0 {
                let word = WORDS
                    .iter()
                    .find(|word| rank(&root, word).count == 1)
                    .unwrap_or_else(|| panic!("{reason}: a ranked file is rankable"));
                let reply = rank(&root, word);
                assert!(!reply.complete, "{reason}: {reply:?}");
                assert_eq!(
                    reply.lexical_limit_reason.as_deref(),
                    Some(reason),
                    "{reply:?}"
                );
                assert_eq!(reply.files_seen, built.files_seen, "{reason}: {reply:?}");
            }
            fs::remove_dir_all(root).unwrap();
        }
    }

    /// Once the trigram index is full, the file budget still bounds the ranked
    /// one. It used to count trigram files only.
    #[test]
    fn the_file_budget_bounds_the_ranked_index_after_the_trigram_index_fills() {
        let root = scratch("budget-after-full");
        twelve_files(&root);
        let request = IndexRequest {
            root: root.clone(),
            ..Default::default()
        };
        let built = build_with_limits(
            &request,
            6,
            150,
            LEXICAL_POSTINGS,
            LEXICAL_BYTES,
            1 << 20,
            MAX_INDEX_DURATION,
        )
        .unwrap();
        assert_eq!(built.limit_reason, Some("files"), "{built:?}");
        assert_eq!(built.lexical_limit_reason, Some("files"), "{built:?}");
        assert_eq!(built.lexical_files, 6, "{built:?}");
        assert!(built.segments > 1, "expected trigram rollover: {built:?}");
        fs::remove_dir_all(root).unwrap();
    }

    /// Every cause records a path relative to the root. The one cause whose
    /// name cannot be spelled exactly was recording an absolute path; macOS
    /// cannot create a non-UTF-8 name to walk, so the normalisation every cause
    /// shares is tested directly, with a name that is not UTF-8.
    #[cfg(unix)]
    #[test]
    fn a_left_out_path_is_recorded_relative_to_the_root_for_every_cause() {
        use super::root_relative;
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        use std::path::Path;

        let root = Path::new("/work/repo");
        let bad = OsString::from_vec(b"src/caf\xe9.rs".to_vec());
        let shown = root_relative(root, &root.join(&bad));
        assert!(!shown.starts_with('/'), "{shown}");
        assert!(!shown.contains("work"), "{shown}");
        assert!(shown.starts_with("src/caf"), "{shown}");
        assert!(shown.contains('\u{fffd}'), "lossy, and says so: {shown}");
        // A path outside the root is shown as given rather than panicking.
        assert_eq!(
            root_relative(root, Path::new("/elsewhere/x.rs")),
            "/elsewhere/x.rs"
        );

        // And through a real build: oversized and high-term UTF-8 files are
        // windowed and indexed; an unreadable file is recorded relative to root.
        let dir = scratch("relative-paths");
        fs::write(dir.join("ok.rs"), "fn fine() {}\n").unwrap();
        fs::write(dir.join("big.txt"), "word ".repeat(500_000)).unwrap();
        let mut terms = String::new();
        for n in 0..21_000u32 {
            let word: String = (0..6)
                .map(|digit| (b'a' + ((n / 26u32.pow(digit)) % 26) as u8) as char)
                .collect();
            terms.push_str(&word);
            terms.push(' ');
        }
        fs::write(dir.join("many.txt"), terms).unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::write(dir.join("locked.txt"), "secret\n").unwrap();
        fs::set_permissions(dir.join("locked.txt"), fs::Permissions::from_mode(0o000)).unwrap();
        let request = IndexRequest {
            root: dir.clone(),
            ..Default::default()
        };
        let built = build_with_limits(
            &request,
            100,
            1 << 20,
            LEXICAL_POSTINGS,
            LEXICAL_BYTES,
            1 << 30,
            MAX_INDEX_DURATION,
        )
        .unwrap();
        fs::set_permissions(dir.join("locked.txt"), fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(built.lexical_windowed_files, 2, "{built:?}");
        let classes: Vec<&str> = built.lexical_unindexed_by_class.keys().copied().collect();
        assert_eq!(classes, ["unopenable"], "{built:?}");
        for (class, left) in &built.lexical_unindexed_by_class {
            assert!(!left.sample.is_empty(), "{class}");
            for path in &left.sample {
                assert!(!path.starts_with('/'), "{class}: {path}");
                assert!(!path.contains(dir.to_str().unwrap()), "{class}: {path}");
            }
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_admission_rule_forgives_only_a_character_cut_by_a_prefix() {
        use super::is_admitted_text;
        assert!(is_admitted_text(b"fn main() {}\n", false));
        assert!(!is_admitted_text(b"has a \0 nul", false));
        assert!(!is_admitted_text(b"\xef\xbb\xbfbom", false));
        assert!(!is_admitted_text(&[b'c', 0xe9, b' '], false), "latin-1");
        // "é" is 0xc3 0xa9. Cut after the first byte it is a prefix of text; as
        // a whole file it is not valid.
        assert!(is_admitted_text(&[b'c', b'a', b'f', 0xc3], true));
        assert!(!is_admitted_text(&[b'c', b'a', b'f', 0xc3], false));
        // A bad byte in the middle of a prefix is bad whatever the cut.
        assert!(!is_admitted_text(&[b'c', 0xe9, b' ', b'x'], true));
    }

    /// An oversized file is judged by its first bytes, and one that cannot be
    /// read at all is treated as text so the ranking reports a shortfall.
    #[test]
    fn an_oversized_file_is_classified_by_its_prefix_and_fails_closed() {
        use super::oversized_is_text;
        let root = scratch("oversized-prefix");
        let text = root.join("big.txt");
        fs::write(&text, "word ".repeat(4_000)).unwrap();
        assert!(oversized_is_text(&fs::File::open(&text).unwrap()));

        let binary = root.join("big.bin");
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0, 0, 0];
        bytes.extend(std::iter::repeat_n(b'x', 20_000));
        fs::write(&binary, bytes).unwrap();
        assert!(!oversized_is_text(&fs::File::open(&binary).unwrap()));

        // Text whose first 8 KiB ends inside a multi-byte character is text.
        let cut = root.join("cut.txt");
        let mut bytes = "a".repeat(8 * 1024 - 1).into_bytes();
        bytes.extend("é".as_bytes());
        bytes.extend(std::iter::repeat_n(b'x', 20_000));
        fs::write(&cut, bytes).unwrap();
        assert!(oversized_is_text(&fs::File::open(&cut).unwrap()));

        // A descriptor that opens and cannot be read: a directory. Unix only:
        // `File::open` on a directory is refused outright on Windows (access
        // denied), so no such descriptor exists there.
        #[cfg(unix)]
        {
            let unreadable = fs::File::open(&root).unwrap();
            assert!(
                oversized_is_text(&unreadable),
                "an unreadable prefix must count as a shortfall"
            );
        }
        fs::remove_dir_all(root).unwrap();
    }

    /// A cache written before the header grew is refused where the message
    /// says what to do, not by `Reader::open` in the middle of a query.
    #[test]
    fn a_cache_from_the_previous_schema_is_refused_with_the_remedy() {
        let root = scratch("old-schema");
        twelve_files(&root);
        let request = IndexRequest {
            root: root.clone(),
            ..Default::default()
        };
        build_with_limits(
            &request,
            100,
            1 << 20,
            LEXICAL_POSTINGS,
            LEXICAL_BYTES,
            1 << 20,
            MAX_INDEX_DURATION,
        )
        .unwrap();
        let pointer = root.join(".devcouncil/dcgrep/manifest.json");
        let text = fs::read_to_string(&pointer).unwrap();
        assert!(
            text.contains(&format!("\"schema\":{}", super::CACHE_SCHEMA)),
            "{text}"
        );
        fs::write(
            &pointer,
            text.replace(
                &format!("\"schema\":{}", super::CACHE_SCHEMA),
                "\"schema\":4",
            ),
        )
        .unwrap();
        let err = crate::lexical::ranked_search(
            &serde_json::from_value(serde_json::json!({ "root": root, "query": "alpaca" }))
                .unwrap(),
        )
        .expect_err("a schema-4 cache must not be read");
        assert!(err.contains("rebuild with dcgrep index"), "{err}");
        assert_eq!(
            err.matches("dcgrep index").count(),
            1,
            "the remedy is said once, not appended to a cause that already gives it: {err}"
        );
        // Legacy monolithic current.json without manifest.json is also refused with the remedy.
        fs::remove_file(&pointer).unwrap();
        fs::write(
            root.join(".devcouncil/dcgrep/current.json"),
            r#"{"schema":4,"slot":"slot-a"}"#,
        )
        .unwrap();
        let err2 = crate::lexical::ranked_search(
            &serde_json::from_value(serde_json::json!({ "root": root, "query": "alpaca" }))
                .unwrap(),
        )
        .expect_err("legacy current.json must be refused");
        assert!(err2.contains("rebuild with dcgrep index"), "{err2}");
        fs::remove_dir_all(root).unwrap();
    }

    /// The trigram ceiling is derived, not chosen, and the derivation holds.
    ///
    /// The two constants are tgrep's own, kept crate-private there, so they are
    /// pinned against what it actually writes: one posting is the length of an
    /// encoded `PostingEntry`, and `lookup.bin` is sixteen bytes per distinct
    /// trigram.
    #[test]
    fn the_trigram_ceiling_fits_the_cache_file_bound_by_construction() {
        use super::{
            MAX_CACHE_FILE_BYTES, MAX_INDEX_POSTINGS, TRIGRAM_LOOKUP_BYTES, TRIGRAM_POSTING_BYTES,
        };
        assert_eq!(
            tgrep_core::PostingEntry {
                file_id: 0,
                loc_mask: 0,
                next_mask: 0
            }
            .encode()
            .len() as u64,
            TRIGRAM_POSTING_BYTES
        );

        // Worst case for each file at the ceiling: every posting its own
        // trigram for `lookup.bin`, every posting an entry for `index.bin`.
        let ceiling = MAX_INDEX_POSTINGS as u64;
        assert!(ceiling * TRIGRAM_POSTING_BYTES <= MAX_CACHE_FILE_BYTES);
        assert!(ceiling * TRIGRAM_LOOKUP_BYTES <= MAX_CACHE_FILE_BYTES);
        // And it is the largest such number, so nothing is left on the table.
        assert!((ceiling + 1) * TRIGRAM_LOOKUP_BYTES > MAX_CACHE_FILE_BYTES);
        assert_eq!(MAX_INDEX_POSTINGS, 4_194_304);

        // The entry sizes against a real build.
        let root = scratch("sizes");
        twelve_files(&root);
        let request = IndexRequest {
            root: root.clone(),
            ..Default::default()
        };
        let built = build_with_limits(
            &request,
            100,
            1 << 20,
            LEXICAL_POSTINGS,
            LEXICAL_BYTES,
            1 << 20,
            MAX_INDEX_DURATION,
        )
        .unwrap();
        let mut distinct = std::collections::HashSet::new();
        for n in 0..12 {
            let bytes = fs::read(root.join(format!("f{n}.rs"))).unwrap();
            for (hash, _) in tgrep_core::trigram::extract_merged_masks(&bytes) {
                distinct.insert(hash);
            }
        }
        let slot = published_slot(&root);
        assert_eq!(
            fs::metadata(slot.join("index.bin")).unwrap().len(),
            built.postings as u64 * TRIGRAM_POSTING_BYTES
        );
        assert_eq!(
            fs::metadata(slot.join("lookup.bin")).unwrap().len(),
            distinct.len() as u64 * TRIGRAM_LOOKUP_BYTES
        );
        fs::remove_dir_all(root).unwrap();
    }

    fn published_slot(root: &std::path::Path) -> std::path::PathBuf {
        let manifest: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(root.join(".devcouncil/dcgrep/manifest.json")).unwrap(),
        )
        .unwrap();
        root.join(".devcouncil/dcgrep/segments")
            .join(manifest["segments"][0]["id"].as_str().unwrap())
    }

    /// Rewrite one published artifact and the integrity stamp that covers it.
    /// A same-directory stamp is not a trust boundary: after this, `Published::open`
    /// accepts the bytes.
    fn publish_tampered(slot: &std::path::Path, name: &str, bytes: &[u8]) {
        fs::write(slot.join(name), bytes).unwrap();
        let mut evidence = tgrep_core::meta::read_file_evidence(&slot.join("integrity")).unwrap();
        let meta = fs::metadata(slot.join(name)).unwrap();
        let content = evidence.content_id(name);
        evidence.insert_verified(
            name.to_string(),
            tgrep_core::meta::file_stamp(&meta),
            content,
            Some(tgrep_core::meta::file_version(&meta)),
        );
        tgrep_core::meta::write_file_evidence(&evidence, &slot.join("integrity")).unwrap();
    }

    fn replace_once(bytes: &mut [u8], from: &[u8], to: &[u8]) {
        assert_eq!(from.len(), to.len());
        let mut at = None;
        let mut found = 0usize;
        for index in 0..=bytes.len().saturating_sub(from.len()) {
            if &bytes[index..index + from.len()] == from {
                found += 1;
                at = Some(index);
            }
        }
        assert_eq!(found, 1, "the path bytes must be unambiguous");
        let index = at.expect("present");
        bytes[index..index + to.len()].copy_from_slice(to);
    }

    /// The snapshot may not exclude a file by a path the walk did not produce
    /// inside the root. A matching stamp is not that proof.
    #[test]
    fn an_escaping_snapshot_path_is_not_an_exclusion() {
        let root = scratch("verdict");
        fs::write(root.join("hit.rs"), b"needle\n").unwrap();
        let meta = fs::metadata(root.join("hit.rs")).unwrap();
        let mut evidence = tgrep_core::meta::FileEvidence::default();
        evidence.insert_verified(
            "../a.b".into(),
            tgrep_core::meta::file_stamp(&meta),
            None,
            Some(tgrep_core::meta::file_version(&meta)),
        );
        let candidates = super::Candidates {
            _locks: vec![fs::File::create(root.join("lock")).unwrap()],
            evidence,
            absent: std::collections::HashSet::from(["../a.b".to_string()]),
        };
        assert_eq!(
            candidates.verdict("../a.b", &meta),
            super::Candidate::Search,
            "a path outside the root must not be excluded on a stamp"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_published_escaping_path_is_not_ranked() {
        let root = scratch("rank-escape");
        fs::write(root.join("kept.rs"), "fn alpaca() { alpaca alpaca }\n").unwrap();
        super::build_index(&IndexRequest {
            root: root.clone(),
            ..Default::default()
        })
        .unwrap();
        let before = rank(&root, "alpaca");
        assert_eq!(before.files.len(), 1);
        assert_eq!(before.files[0].path, "kept.rs");

        let slot = published_slot(&root);
        let mut bytes = fs::read(slot.join("lexical.bin")).unwrap();
        replace_once(&mut bytes, b"kept.rs", b"../a.rs");
        publish_tampered(&slot, "lexical.bin", &bytes);

        let err = crate::lexical::ranked_search(
            &serde_json::from_value(serde_json::json!({ "root": root, "query": "alpaca" }))
                .unwrap(),
        )
        .expect_err("an escaping published path is not a ranking");
        assert!(
            err.contains("relative") || err.contains("repository"),
            "{err}"
        );
        assert!(
            !err.contains("../a.rs is") && !err.contains("\"../a.rs\""),
            "the escaping path must not be returned: {err}"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_files_bin_path_outside_the_root_cannot_exclude_a_real_source() {
        let root = scratch("files-bin");
        fs::write(root.join("hit.rs"), "needle\n").unwrap();
        super::build_index(&IndexRequest {
            root: root.clone(),
            ..Default::default()
        })
        .unwrap();
        let slot = published_slot(&root);
        let mut bytes = fs::read(slot.join("files.bin")).unwrap();
        replace_once(&mut bytes, b"hit.rs", b"../a.b");
        publish_tampered(&slot, "files.bin", &bytes);

        let response = crate::search(
            &serde_json::from_value(serde_json::json!({ "root": root, "pattern": "needle" }))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(response.count, 1, "{response:?}");
        // Off Unix a search is a live scan by design (`Candidates::load`).
        let status = if cfg!(unix) { "used" } else { "scan" };
        assert_eq!(
            response.index.status, status,
            "the slot is still a coherent index: {response:?}"
        );
        assert_eq!(
            response.index.files_filtered, 0,
            "the snapshot named a path the walk did not produce: {response:?}"
        );
        fs::remove_dir_all(root).unwrap();
    }
}
