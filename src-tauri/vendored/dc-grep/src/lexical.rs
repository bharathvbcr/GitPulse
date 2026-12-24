//! The ranked lexical tier: *which files are about this*, rather than *which
//! lines contain this*.
//!
//! The exact matcher answers a question with a yes or a no. This one answers
//! a question that has no yes: a reader asking about "json response parsing"
//! is not asking for a substring, and every file in the repository is a worse
//! or better answer rather than a match or a miss. So this returns files in
//! rank order, and the caller decides how far down to read.
//!
//! ## What it is built on
//!
//! One inverted index, written in the same pass and the same published slot as
//! the trigram index ([`crate::index`]), read under the same shared lock and
//! the same integrity stamps. The weights on disk are the document side of a
//! score; the query side is applied here. That split is the whole reason this
//! module can serve two very different rankers without a branch in the reader:
//!
//!   - **`code-v1`** — this crate's tokeniser, BM25 weights, no model, no
//!     download, nothing to configure. It is what a build produces today.
//!   - **`wordpiece-30522`** — the term space every
//!     `opensearch-neural-sparse-encoding-doc-*` model and SPLADE emit. The
//!     document weights come from running that encoder offline; the query side
//!     is the model's own token weights. Nothing in this module needs to
//!     change to read one, which is the point of storing the vocabulary in
//!     the file rather than assuming it.
//!
//! A reader that finds a vocabulary it cannot supply query weights for refuses
//! the index by name. Scoring model weights with BM25's query side would
//! produce a plausible ranking that means nothing, and no field of the answer
//! would say so.
//!
//! ## What it is not
//!
//! It is not a replacement for the exact matcher and it is not a summariser.
//! It proposes files. Anything that needs lines still reads them, which is
//! also why a hash collision in the term space is survivable here: the worst a
//! collision does is propose a file that turns out not to matter.

pub(crate) mod ingest;
pub(crate) mod store;
pub(crate) mod token;
pub(crate) mod wordpiece;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tgrep_core::meta::{FileEvidence, file_version};

use crate::index::{
    MAX_WINDOWED_FILE_BYTES, OpenFault, Published, is_admitted_text, read_and_tokenize_oversized,
};
use crate::{DEFAULT_MAX_FILE_BYTES, build_walker, open_for_search, resolve_roots, slashed};
use store::{Reader, Vocabulary};

/// Bounded streaming fallback byte cap for `Vocabulary::CodeV1`.
const MAX_FALLBACK_BYTES: u64 = 16 * 1024 * 1024;

/// The term spaces a ranked index in this build may be published in.
///
/// A capability of the binary, not a property of any repository: `health` has
/// no root to ask. What one repository's index actually speaks is on every
/// `rank` response, which is where a caller should read it.
pub fn ranked_vocabularies() -> Vec<&'static str> {
    Vocabulary::ALL.iter().map(|v| v.as_str()).collect()
}

/// Where a ranked index's weights can come from, in the same order.
///
/// `code-v1` computes BM25 here from the repository's own text. A model
/// vocabulary carries weights a learned sparse encoder produced offline; no
/// model runs in this process for either.
pub fn ranked_engines() -> Vec<&'static str> {
    Vocabulary::ALL
        .iter()
        .map(|vocabulary| match vocabulary {
            Vocabulary::CodeV1 => "bm25",
            Vocabulary::WordPiece30522 => "learned-sparse",
        })
        .collect()
}

/// The first `max_tokens` WordPiece ids of `text` against `vocab` (token to
/// id), by the same tokeniser a `wordpiece-30522` query is split with.
///
/// Public so the document side can use it: `dc-sparse-encode` tokenises every
/// document through this function, which makes the documents and the queries
/// one implementation rather than two that the build-time parity gate has to
/// reconcile. Agreement with the model's own tokeniser is held by the
/// conformance fixture `the_tokeniser_reproduces_the_model_s_own` checks,
/// including the 98 codepoints of `TABLE_SKEW` where this build's newer
/// Unicode tables deliberately differ.
pub fn wordpiece_ids(text: &str, vocab: &HashMap<String, u32>, max_tokens: usize) -> Vec<u32> {
    wordpiece::token_ids_up_to(text, vocab, max_tokens)
}

/// Ranked files returned when the caller does not say.
///
/// Smaller than the exact searcher's fifty because a ranked list is read from
/// the top: past twenty the scores are usually indistinguishable and the rows
/// are context spent on files nobody will open.
pub const DEFAULT_MAX_RANKED: usize = 20;

/// The ceiling on `max_results`, whatever the caller asks for.
pub const MAX_MAX_RANKED: usize = 1_000;

/// Longest query accepted, in bytes.
///
/// A ranked query is a phrase, not a program. The exact searcher's four
/// kilobytes exist because a regex can legitimately be long; nothing here can.
pub const MAX_QUERY_BYTES: usize = 1_024;

/// Distinct terms taken from one query.
///
/// Every term walks a posting list, so an unbounded query is an unbounded
/// number of list walks. Terms past this are reported, never dropped quietly.
pub const MAX_QUERY_TERMS: usize = 64;

/// Default maximum files live-scored during fallback when an index is missing,
/// partial, or has stale/new files.
pub const DEFAULT_FALLBACK_MAX_FILES: usize = 5_000;

/// Hard ceiling on `fallback_max_files`.
pub const HARD_FALLBACK_MAX_FILES: usize = 100_000;

/// Default maximum wall-clock duration for live fallback scoring, in milliseconds.
pub const DEFAULT_FALLBACK_MAX_DURATION_MS: u64 = 2_000;

/// Hard ceiling on `fallback_max_duration_ms`.
pub const HARD_FALLBACK_MAX_DURATION_MS: u64 = 30_000;

/// One ranked search.
#[derive(Debug, Deserialize)]
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
pub struct RankedRequest {
    /// The words to rank by. Not a regular expression: it is tokenised by the
    /// same tokeniser that built the index, because a query split differently
    /// from the documents does not find fewer files, it finds wrong ones.
    pub query: String,
    /// The repository root. Every path is relative to it.
    pub root: PathBuf,
    /// Where under `root` to rank. Empty or "." means the whole repository.
    #[serde(default)]
    pub path: String,
    /// How many files to return before reporting truncation.
    #[serde(default)]
    pub max_results: usize,
    /// Optional cap on files live-scored during fallback. Zero uses the default (5,000).
    #[serde(default)]
    pub fallback_max_files: usize,
    /// Optional time budget in milliseconds for live fallback scoring. Zero uses the default (2,000ms).
    #[serde(default)]
    pub fallback_max_duration_ms: u64,
}

/// One ranked file.
#[derive(Debug, Serialize)]
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
pub struct RankedHit {
    pub path: String,
    pub score: f32,
    pub terms_present: usize,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
    /// True when this hit was scored on demand by bounded streaming fallback
    /// (newly created, stale, or unindexed file).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fallback: bool,
    /// True when this hit was indexed via windowed tokenization (exceeding
    /// `DEFAULT_MAX_FILE_BYTES` or `MAX_TERMS_PER_DOCUMENT`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub windowed: bool,
}

/// The answer to one `RankedRequest`.
#[derive(Debug, Serialize)]
#[cfg_attr(any(test, feature = "schema"), derive(schemars::JsonSchema))]
pub struct RankedResponse {
    pub ok: bool,
    pub schema_version: u32,
    pub query: String,
    pub count: usize,
    pub files: Vec<RankedHit>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    pub vocabulary: String,
    pub files_indexed: usize,
    pub files_seen: usize,
    pub complete: bool,
    pub lexical_limit_reason: Option<String>,
    pub walk_errors: usize,
    pub lexical_unindexed: usize,
    pub index_postings: usize,
    pub terms_unknown: usize,
    pub terms_total: usize,
    #[serde(skip_serializing_if = "crate::is_zero_usize")]
    pub terms_dropped: usize,
    pub stale_files: usize,
    /// Whether live fallback scoring ran to cover missing, partial, stale, or
    /// newly created files (only for `code-v1`, never `wordpiece-30522`).
    pub fallback_used: bool,
    /// Number of files scored live from disk during this query (including
    /// stale files rescored and newly created or unindexed files).
    pub fallback_files_scored: usize,
    /// Number of indexed files whose disk version changed and were rescored
    /// live from disk during this query.
    pub stale_files_rescored: usize,
    /// Newly created, stale, or unindexed files scanned on demand by streaming fallback.
    #[serde(default, skip_serializing_if = "crate::is_zero_usize")]
    pub fallback_files_scanned: usize,
    /// Returned hits scored via streaming fallback rather than indexed segments.
    #[serde(default, skip_serializing_if = "crate::is_zero_usize")]
    pub fallback_hits: usize,
    /// Set when live fallback stopped early because its file, byte, or time budget
    /// was reached.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fallback_truncated: bool,
    /// Live documents in the index that were indexed via windowed tokenization.
    #[serde(default, skip_serializing_if = "crate::is_zero_usize")]
    pub windowed_files: usize,
}

struct FallbackDoc {
    doc_len: u32,
    term_tfs: HashMap<u32, f32>,
    was_stale: bool,
    was_windowed: bool,
}

/// Scans newly created, stale, or unindexed files within `target` under strict
/// file/byte/duration bounds for `Vocabulary::CodeV1`.
fn scan_streaming_fallback(
    root: &std::path::Path,
    target: &std::path::Path,
    live_evidence: &FileEvidence,
    query_term_ids: &HashSet<u32>,
    fallback_max_files: usize,
    fallback_max_duration: Duration,
) -> (BTreeMap<String, FallbackDoc>, usize, bool) {
    let started = Instant::now();
    let mut candidates: Vec<(String, PathBuf, bool)> = Vec::new();
    let Ok(walker) = build_walker(root, target, true, false) else {
        return (BTreeMap::new(), 0, false);
    };
    for entry in walker.build() {
        if started.elapsed() >= fallback_max_duration {
            return (BTreeMap::new(), 0, true);
        }
        let Ok(entry) = entry else {
            continue;
        };
        if !entry.file_type().is_some_and(|k| k.is_file()) {
            continue;
        }
        let Some(rel) = entry
            .path()
            .strip_prefix(root)
            .ok()
            .and_then(|p| slashed(p, false))
        else {
            continue;
        };
        if !crate::contained_relative(&rel) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let current_ver = file_version(&meta);
        match live_evidence.version(&rel) {
            Some(recorded) if *recorded == current_ver => {
                // Up to date in the segmented index; no fallback scan needed.
                continue;
            }
            Some(_) => {
                candidates.push((rel, entry.path().to_path_buf(), true));
            }
            None => {
                candidates.push((rel, entry.path().to_path_buf(), false));
            }
        }
    }

    // Sort deterministically by relative path so truncation and scoring order
    // are identical across runs.
    candidates.sort_unstable_by(|a, b| a.0.cmp(&b.0));

    let mut fallback_docs: BTreeMap<String, FallbackDoc> = BTreeMap::new();
    let mut scanned = 0usize;
    let mut bytes_scanned = 0u64;
    let mut truncated = false;

    for (rel, full_path, was_stale) in candidates {
        if scanned >= fallback_max_files
            || bytes_scanned >= MAX_FALLBACK_BYTES
            || started.elapsed() >= fallback_max_duration
        {
            truncated = true;
            break;
        }
        let Ok(file) = open_for_search(&full_path) else {
            continue;
        };
        let Ok(meta) = file.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let len = meta.len();
        if len > MAX_WINDOWED_FILE_BYTES {
            continue;
        }
        if bytes_scanned.saturating_add(len) > MAX_FALLBACK_BYTES && scanned > 0 {
            truncated = true;
            break;
        }

        if len >= DEFAULT_MAX_FILE_BYTES {
            match read_and_tokenize_oversized(&file) {
                Ok(Some((read_len, total_terms, weights, _hit_cap))) => {
                    bytes_scanned = bytes_scanned.saturating_add(read_len);
                    scanned += 1;
                    let mut term_tfs = HashMap::new();
                    for (tid, tf) in weights {
                        if query_term_ids.contains(&tid) {
                            term_tfs.insert(tid, tf);
                        }
                    }
                    fallback_docs.insert(
                        rel,
                        FallbackDoc {
                            doc_len: total_terms,
                            term_tfs,
                            was_stale,
                            was_windowed: true,
                        },
                    );
                }
                _ => continue,
            }
            continue;
        }

        let mut bytes = Vec::new();
        if (&file)
            .take(DEFAULT_MAX_FILE_BYTES)
            .read_to_end(&mut bytes)
            .is_err()
        {
            continue;
        }
        bytes_scanned = bytes_scanned.saturating_add(bytes.len() as u64);
        if !is_admitted_text(&bytes, false) {
            continue;
        }
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        scanned += 1;
        let mut term_tfs = HashMap::new();
        let mut total_terms: u32 = 0;
        let res = token::terms_of_windowed(text, token::MAX_WINDOWS_PER_FILE, |term| {
            let tid = token::term_id(term);
            if query_term_ids.contains(&tid) {
                *term_tfs.entry(tid).or_insert(0.0) += 1.0;
            }
            total_terms = total_terms.saturating_add(1);
        });
        fallback_docs.insert(
            rel,
            FallbackDoc {
                doc_len: total_terms,
                term_tfs,
                was_stale,
                was_windowed: res.windowed,
            },
        );
    }

    (fallback_docs, scanned, truncated)
}

/// Runs one ranked search across all active segments (with bounded streaming
/// fallback for `Vocabulary::CodeV1`).
pub fn ranked_search(request: &RankedRequest) -> Result<RankedResponse, String> {
    if request.query.trim().is_empty() {
        return Err("query is required".to_string());
    }
    if request.query.len() > MAX_QUERY_BYTES {
        return Err(format!(
            "query is {} bytes, over the {MAX_QUERY_BYTES}-byte limit — \
             this is not a negative result, no search ran",
            request.query.len()
        ));
    }
    let (root, target) = resolve_roots(&request.root, &request.path)?;
    let scope = target
        .strip_prefix(&root)
        .ok()
        .and_then(|p| crate::slashed(p, false))
        .unwrap_or_default();

    let limit = match request.max_results {
        0 => DEFAULT_MAX_RANKED,
        n => n.min(MAX_MAX_RANKED),
    };
    let fallback_max_files = match request.fallback_max_files {
        0 => DEFAULT_FALLBACK_MAX_FILES,
        n => n.min(HARD_FALLBACK_MAX_FILES),
    };
    let fallback_max_duration = Duration::from_millis(match request.fallback_max_duration_ms {
        0 => DEFAULT_FALLBACK_MAX_DURATION_MS,
        ms => ms.min(HARD_FALLBACK_MAX_DURATION_MS),
    });

    // A missing index falls back to bounded live `code-v1` scoring; a busy or
    // corrupted/tampered/incompatible index is refused with its specific remedy.
    let published = match Published::open(&root) {
        Ok(published) => published,
        Err(OpenFault::Missing(_)) => {
            return ranked_search_live_only(
                &root,
                &target,
                &scope,
                request,
                limit,
                fallback_max_files,
                fallback_max_duration,
            );
        }
        Err(OpenFault::Busy(message)) => return Err(message),
        Err(OpenFault::Unusable(message)) => return Err(unusable_index(&message)),
    };

    let expected_vocab = Vocabulary::from_str_name(&published.manifest.vocabulary)
        .ok_or_else(|| format!("unknown vocabulary {:?}", published.manifest.vocabulary))?;
    let read_limit = published
        .manifest
        .max_cache_file_bytes
        .max(store::MAX_FILE_BYTES);

    let mut readers: Vec<Reader> = Vec::with_capacity(published.segments.len());
    let mut live_owner: HashMap<String, (usize, u32)> = HashMap::new();
    let mut live_evidence = FileEvidence::default();
    let mut live_windowed: HashSet<String> = HashSet::new();

    for (seg_idx, seg) in published.segments.iter().enumerate() {
        let bytes = crate::index::read_bounded(&seg.dir.join("lexical.bin"), read_limit)?;
        let reader = Reader::open(bytes)?;
        if reader.vocabulary() != expected_vocab {
            return Err(format!(
                "mixed vocabulary manifest: segment {} speaks {}, expected {}",
                seg.meta.id,
                reader.vocabulary(),
                expected_vocab
            ));
        }
        let seg_ev = tgrep_core::meta::read_file_evidence(&seg.dir)
            .map_err(|err| format!("ranked index evidence is unreadable: {err}"))?;

        for tomb in &seg.meta.tombstones {
            live_owner.remove(tomb);
            live_evidence.stamps.remove(tomb);
            live_evidence.versions.remove(tomb);
            live_evidence.content_ids.remove(tomb);
            live_windowed.remove(tomb);
        }
        for file_id in 0..reader.files() as u32 {
            if let Some(path) = reader.path(file_id) {
                live_owner.insert(path.to_string(), (seg_idx, file_id));
                if let Some(ver) = seg_ev.version(path) {
                    live_evidence.insert_verified(
                        path.to_string(),
                        ver.stamp().clone(),
                        None,
                        Some(ver.clone()),
                    );
                }
            }
        }
        for path in &seg.meta.windowed_paths {
            live_windowed.insert(path.clone());
        }
        readers.push(reader);
    }

    let (ordered, terms_total, terms_dropped) = match expected_vocab {
        Vocabulary::CodeV1 => parse_code_v1_query(&request.query)?,
        Vocabulary::WordPiece30522 => parse_wordpiece_query(&request.query, &readers[0])?,
    };
    let query_term_ids: HashSet<u32> = ordered.iter().map(|(id, _)| *id).collect();

    // Bounded streaming fallback for Vocabulary::CodeV1 only (never WordPiece30522).
    let (fallback_docs, fallback_files_scanned, fallback_truncated) =
        if expected_vocab == Vocabulary::CodeV1 {
            scan_streaming_fallback(
                &root,
                &target,
                &live_evidence,
                &query_term_ids,
                fallback_max_files,
                fallback_max_duration,
            )
        } else {
            (BTreeMap::new(), 0, false)
        };
    let fallback_files_scored = fallback_docs.len();
    let stale_files_rescored = fallback_docs.values().filter(|d| d.was_stale).count();
    let fallback_used = fallback_files_scored > 0 || fallback_truncated;

    // Build per-segment live masks (excluding tombstoned/superseded docs and
    // stale docs that were re-scored via streaming fallback).
    let mut live_masks: Vec<Vec<bool>> = Vec::with_capacity(readers.len());
    let mut global_live_docs = 0usize;
    let mut global_total_doc_len = 0u64;
    for (seg_idx, reader) in readers.iter().enumerate() {
        let mut mask = vec![false; reader.files()];
        for file_id in 0..reader.files() as u32 {
            let Some(path) = reader.path(file_id) else {
                continue;
            };
            if live_owner.get(path) == Some(&(seg_idx, file_id))
                && !fallback_docs.contains_key(path)
            {
                mask[file_id as usize] = true;
                global_live_docs += 1;
                global_total_doc_len += u64::from(reader.doc_len(file_id).unwrap_or(0));
            }
        }
        live_masks.push(mask);
    }
    for doc in fallback_docs.values() {
        global_live_docs += 1;
        global_total_doc_len += u64::from(doc.doc_len);
    }
    let global_avg_doc_len = if global_live_docs == 0 {
        1.0
    } else {
        (global_total_doc_len as f64 / global_live_docs as f64) as f32
    };

    // Multi-segment + fallback scoring in deterministic term_id and segment order.
    let mut scores: HashMap<String, (f32, usize)> = HashMap::new();
    let mut terms_unknown = 0usize;
    for (term, query_tf) in &ordered {
        let mut seg_postings: Vec<(usize, Vec<store::Posting>)> = Vec::new();
        let mut df = 0usize;
        for (seg_idx, reader) in readers.iter().enumerate() {
            if let Some((postings, _)) = reader.postings_for(*term) {
                let mask = &live_masks[seg_idx];
                let live_for_seg: Vec<store::Posting> = postings
                    .into_iter()
                    .filter(|p| mask.get(p.file_id as usize).copied().unwrap_or(false))
                    .collect();
                if !live_for_seg.is_empty() {
                    df += live_for_seg.len();
                    seg_postings.push((seg_idx, live_for_seg));
                }
            }
        }
        for doc in fallback_docs.values() {
            if doc.term_tfs.contains_key(term) {
                df += 1;
            }
        }
        if df == 0 {
            terms_unknown += 1;
            continue;
        }
        let query_side = match expected_vocab {
            Vocabulary::CodeV1 => store::bm25_idf(global_live_docs, df),
            Vocabulary::WordPiece30522 => readers[0].query_weight(*term),
        };
        if query_side <= 0.0 {
            continue;
        }
        for (seg_idx, postings) in seg_postings {
            let reader = &readers[seg_idx];
            for posting in postings {
                let Some(path) = reader.path(posting.file_id) else {
                    continue;
                };
                let doc_weight = match expected_vocab {
                    Vocabulary::CodeV1 => {
                        let dl = reader.doc_len(posting.file_id).unwrap_or(0);
                        store::bm25_doc_factor(posting.weight, dl, global_avg_doc_len)
                    }
                    Vocabulary::WordPiece30522 => posting.weight,
                };
                let entry = scores.entry(path.to_string()).or_insert((0.0, 0));
                entry.0 += query_side * doc_weight * query_tf;
                entry.1 += 1;
            }
        }
        for (path, doc) in &fallback_docs {
            if let Some(&tf) = doc.term_tfs.get(term) {
                let doc_weight = store::bm25_doc_factor(tf, doc.doc_len, global_avg_doc_len);
                let entry = scores.entry(path.clone()).or_insert((0.0, 0));
                entry.0 += query_side * doc_weight * query_tf;
                entry.1 += 1;
            }
        }
    }

    let mut ranked: Vec<(String, f32, usize)> = Vec::new();
    for (path, (score, present)) in scores {
        // An index written before a folder was excluded still names its files.
        if !crate::contained_relative(&path) || crate::is_excluded_machinery_rel(&path, false) {
            continue;
        }
        if !scope.is_empty() && !in_scope(&path, &scope) {
            continue;
        }
        if score > 0.0 {
            ranked.push((path, score, present));
        }
    }

    ranked.sort_unstable_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
    let truncated = ranked.len() > limit;
    ranked.truncate(limit);

    let mut stale_files = 0usize;
    let mut fallback_hits = 0usize;
    let mut files = Vec::with_capacity(ranked.len());
    for (path, score, terms_present) in ranked {
        if let Some(fb) = fallback_docs.get(&path) {
            fallback_hits += 1;
            if fb.was_stale {
                stale_files += 1;
            }
            files.push(RankedHit {
                path,
                score,
                terms_present,
                stale: fb.was_stale,
                fallback: true,
                windowed: fb.was_windowed,
            });
        } else {
            let Some(stale) = is_stale(&root, &path, &live_evidence) else {
                continue;
            };
            if stale {
                stale_files += 1;
            }
            let windowed = live_windowed.contains(&path);
            files.push(RankedHit {
                path,
                score,
                terms_present,
                stale,
                fallback: false,
                windowed,
            });
        }
    }

    let manifest = &published.manifest;
    let complete = manifest.lexical_limit_reason.is_none()
        && manifest.walk_errors == 0
        && manifest.lexical_unindexed == 0;

    Ok(RankedResponse {
        ok: true,
        schema_version: crate::SCHEMA_VERSION,
        query: request.query.clone(),
        count: files.len(),
        files,
        truncated,
        limit: truncated.then_some(limit),
        vocabulary: expected_vocab.to_string(),
        files_indexed: manifest.lexical_files,
        files_seen: manifest.files_seen,
        complete,
        walk_errors: manifest.walk_errors,
        lexical_unindexed: manifest.lexical_unindexed,
        lexical_limit_reason: manifest.lexical_limit_reason.clone(),
        index_postings: manifest.lexical_postings,
        terms_unknown,
        terms_total,
        terms_dropped,
        stale_files,
        fallback_used,
        fallback_files_scored,
        stale_files_rescored,
        fallback_files_scanned,
        fallback_hits,
        fallback_truncated,
        windowed_files: manifest.lexical_windowed_files,
    })
}

type ParsedQuery = (Vec<(u32, f32)>, usize, usize);

fn parse_code_v1_query(query: &str) -> Result<ParsedQuery, String> {
    let mut query_terms: HashMap<u32, f32> = HashMap::new();
    let mut terms_total = 0usize;
    let mut terms_dropped = 0usize;
    token::terms_of(query, |term| {
        terms_total += 1;
        let id = token::term_id(term);
        if query_terms.len() >= MAX_QUERY_TERMS && !query_terms.contains_key(&id) {
            terms_dropped += 1;
            return;
        }
        *query_terms.entry(id).or_insert(0.0) += 1.0;
    });
    if query_terms.is_empty() {
        return Err(format!(
            "query {query:?} produced no indexable terms — every word was shorter than \
             {} characters or longer than {} bytes, so no ranking was produced",
            token::MIN_TERM_CHARS,
            token::MAX_TERM_BYTES
        ));
    }
    let mut ordered: Vec<(u32, f32)> = query_terms.into_iter().collect();
    ordered.sort_unstable_by_key(|(term, _)| *term);
    Ok((ordered, terms_total, terms_dropped))
}

fn parse_wordpiece_query(query: &str, reader: &Reader) -> Result<ParsedQuery, String> {
    let mut query_terms: HashMap<u32, f32> = HashMap::new();
    let mut terms_total = 0usize;
    let mut terms_dropped = 0usize;
    for id in wordpiece::token_ids(query, reader) {
        terms_total += 1;
        if query_terms.len() >= MAX_QUERY_TERMS && !query_terms.contains_key(&id) {
            terms_dropped += 1;
            continue;
        }
        *query_terms.entry(id).or_insert(0.0) += 1.0;
    }
    if query_terms.is_empty() {
        return Err(format!(
            "query {query:?} produced no tokens in this index's vocabulary, so no \
             ranking was produced"
        ));
    }
    let mut ordered: Vec<(u32, f32)> = query_terms.into_iter().collect();
    ordered.sort_unstable_by_key(|(term, _)| *term);
    Ok((ordered, terms_total, terms_dropped))
}

/// Bounded live `code-v1` fallback when no published index exists yet.
fn ranked_search_live_only(
    root: &Path,
    target: &Path,
    scope: &str,
    request: &RankedRequest,
    limit: usize,
    fallback_max_files: usize,
    fallback_max_duration: Duration,
) -> Result<RankedResponse, String> {
    let (ordered, terms_total, terms_dropped) = parse_code_v1_query(&request.query)?;
    let query_term_ids: HashSet<u32> = ordered.iter().map(|(term, _)| *term).collect();

    let empty_evidence = FileEvidence::default();
    let (fallback_docs, fallback_files_scanned, fallback_truncated) = scan_streaming_fallback(
        root,
        target,
        &empty_evidence,
        &query_term_ids,
        fallback_max_files,
        fallback_max_duration,
    );
    let fallback_files_scored = fallback_docs.len();
    let windowed_files = fallback_docs.values().filter(|d| d.was_windowed).count();

    let corpus_files = fallback_docs.len();
    let avg_doc_len = if corpus_files > 0 {
        let total: u64 = fallback_docs.values().map(|d| u64::from(d.doc_len)).sum();
        (total as f64 / corpus_files as f64) as f32
    } else {
        1.0
    };

    let mut scores: HashMap<String, (f32, usize)> = HashMap::new();
    let mut terms_unknown = 0usize;
    for (term, query_tf) in &ordered {
        let df = fallback_docs
            .values()
            .filter(|doc| doc.term_tfs.contains_key(term))
            .count();
        if df == 0 {
            terms_unknown += 1;
            continue;
        }
        let query_side = store::bm25_idf(corpus_files.max(1), df);
        if query_side <= 0.0 {
            continue;
        }
        for (path, doc) in &fallback_docs {
            if let Some(&tf) = doc.term_tfs.get(term) {
                let weight = store::bm25_doc_factor(tf, doc.doc_len, avg_doc_len);
                let entry = scores.entry(path.clone()).or_insert((0.0, 0));
                entry.0 += query_side * weight * query_tf;
                entry.1 += 1;
            }
        }
    }

    let mut ranked: Vec<(String, f32, usize)> = Vec::new();
    for (path, (score, present)) in scores {
        if !crate::contained_relative(&path) {
            continue;
        }
        if !scope.is_empty() && !in_scope(&path, scope) {
            continue;
        }
        if score > 0.0 {
            ranked.push((path, score, present));
        }
    }

    ranked.sort_unstable_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
    let truncated = ranked.len() > limit;
    ranked.truncate(limit);

    let files: Vec<RankedHit> = ranked
        .into_iter()
        .map(|(path, score, terms_present)| {
            let windowed = fallback_docs.get(&path).is_some_and(|d| d.was_windowed);
            RankedHit {
                path,
                score,
                terms_present,
                stale: false,
                fallback: true,
                windowed,
            }
        })
        .collect();
    let fallback_hits = files.len();

    Ok(RankedResponse {
        ok: true,
        schema_version: crate::SCHEMA_VERSION,
        query: request.query.clone(),
        count: files.len(),
        files,
        truncated,
        limit: truncated.then_some(limit),
        vocabulary: Vocabulary::CodeV1.to_string(),
        files_indexed: 0,
        files_seen: fallback_files_scanned,
        complete: false,
        walk_errors: 0,
        lexical_unindexed: 0,
        lexical_limit_reason: None,
        index_postings: 0,
        terms_unknown,
        terms_total,
        terms_dropped,
        stale_files: 0,
        fallback_used: true,
        fallback_files_scored,
        stale_files_rescored: 0,
        fallback_files_scanned,
        fallback_hits,
        fallback_truncated,
        windowed_files,
    })
}

/// The refusal for an index that cannot be used: what is wrong, and the remedy.
///
/// The remedy is added only when the cause does not already give it. A slot
/// from an older schema is refused with "rebuild with dcgrep index", and
/// appending "build one with `dcgrep index`" to that told the reader the same
/// instruction twice in one sentence.
fn unusable_index(cause: &str) -> String {
    if cause.contains("dcgrep index") {
        format!("no ranked index for this repository ({cause})")
    } else {
        format!("no ranked index for this repository ({cause}); build one with `dcgrep index`")
    }
}

/// Whether `path` is inside `scope`, by path component and not by prefix.
///
/// A plain `starts_with` puts `src/lib_old.rs` inside a scope of `src/lib`,
/// which is a different directory and usually a different answer.
fn in_scope(path: &str, scope: &str) -> bool {
    path == scope
        || path
            .strip_prefix(scope)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Whether the file on disk still matches what the index read.
///
/// A file the index has no evidence for is not called stale: the index never
/// claimed to have read it, and reporting "changed" about something never seen
/// would be an assertion from an absence.
/// `None` when `path` is not inside `root`. The caller drops it.
/// `Some(true)` when the file is gone or no longer the indexed bytes.
fn is_stale(
    root: &std::path::Path,
    path: &str,
    evidence: &tgrep_core::meta::FileEvidence,
) -> Option<bool> {
    if !crate::contained_relative(path) {
        return None;
    }
    let Some(recorded) = evidence.version(path) else {
        return Some(false);
    };
    let file = match crate::open_inside_root(root, path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::InvalidInput => return None,
        // Gone, or no longer openable. It is not what the index read.
        Err(_) => return Some(true),
    };
    match file.metadata() {
        Ok(metadata) => Some(*recorded != tgrep_core::meta::file_version(&metadata)),
        Err(_) => Some(true),
    }
}
