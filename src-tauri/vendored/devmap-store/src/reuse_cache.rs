//! Shared pre-pass resolution reuse cache for both `devmap-cli` and `devmap-serve`.
//!
//! Files whose content hash did not change (see [`changed_file_state`]) are
//! reused from checksummed zstd JSON blobs under
//! `<state_dir>/resolution-reuse-<epoch>-zst/` when their content hash matches,
//! every recorded resolver index-bucket fingerprint still matches the current
//! build's indexes, and the cache's `generation.json` binding names the store's
//! latest generation row. Sharing this helper between CLI builds and daemon
//! drains ensures both reuse cached resolutions for unchanged files and keep
//! the cache binding valid across interleaved runs.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use devmap_analyze::AnalysisStatus;
use devmap_extract::model::Extraction;
use devmap_resolve::lsp::{
    compute_file_site_keys, resolve_server_binary, site_is_lsp_eligible, LspFileEnrichment,
    LspSiteKey, LSP_SERVERS,
};
use devmap_resolve::resolver::{
    resolution_reuse_dir_name, ChunkFileOutput, DeltaResolutionPatch, ResolutionBudgetUsage,
    ResolutionChunkSink, ResolutionEdgesSnapshot, ResolutionMetaSnapshot, ResolutionStateSnapshot,
    ResolveReuse, ReuseBudgetReceipt, ReusedFileResolution, RESOLUTION_REUSE_EPOCH,
};
use devmap_resolve::{
    LimitPolicy, ResolutionLimits, ResolutionResult, ResolvedEdge, Resolver, UnresolvedReference,
};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::Store;

const REUSE_BLOB_MAX_BYTES: u64 = 32 * 1024 * 1024;

/// A reuse blob's file name: its JSON in a checksummed zstd frame.
const REUSE_BLOB_SUFFIX: &str = ".json.zst";

/// Sidecar file names persisted inside [`delta_reuse_dir`] and bound atomically
/// to the latest generation via `generation.json`.
pub const RESOLVER_INDEX_SIDECAR: &str = "resolver-index.bin.zst";
pub const RESOLUTION_META_SIDECAR: &str = "resolution-meta.bin.zst";
pub const RESOLUTION_STATE_SIDECAR: &str = "resolution-state.bin.zst";
pub const ANALYSIS_EXTRACTIONS_SIDECAR: &str = "analysis-extractions.bin.zst";
pub const ANALYSIS_STATE_SIDECAR: &str = "analysis-state.bin.zst";
pub const DELTA_JOURNAL_PREFIX: &str = "delta-journal-";
pub const DELTA_JOURNAL_SUFFIX: &str = ".bin.zst";
/// Maximum number of appended delta journal frames before compacting back into
/// fresh base snapshots.
pub const DELTA_JOURNAL_MAX_FRAMES: usize = 16;
/// Maximum cumulative compressed byte size of delta journal frames before
/// compacting back into fresh base snapshots.
pub const DELTA_JOURNAL_MAX_BYTES: u64 = 16 * 1024 * 1024;
const BLOBS_FINGERPRINT_FILE: &str = "blobs-fingerprint.json";
pub const SIDECAR_STAMP_FILE: &str = "sidecar-stamp.json";
/// Fast zstd compression level for generation-bound delta sidecars.
const SIDECAR_ZSTD_LEVEL: i32 = 1;
/// `02`: frames carry `prior_changed_extractions`, which the resolver's delta
/// update needs to remove a changed file's prior shared-table contributions.
const DELTA_JOURNAL_MAGIC: &[u8; 8] = b"DMJRNL02";
const ANALYSIS_STATE_MAGIC: &[u8; 8] = b"DMANST01";

fn delta_reuse_dir_name() -> String {
    format!(
        "resolution-delta-{RESOLUTION_REUSE_EPOCH}-ext{}-zst1",
        devmap_extract::cache::EXTRACTION_SCHEMA_VERSION
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeltaSidecarStamp {
    extraction_schema_version: String,
    resolution_reuse_epoch: String,
    analyzer_version: String,
    codec_version: u32,
    binary_identity: String,
}

fn current_binary_identity() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| format!("resolve current_exe: {e}"))?;
    let canonical = exe.canonicalize().unwrap_or(exe);
    let meta = std::fs::metadata(&canonical)
        .map_err(|e| format!("stat current_exe {}: {e}", canonical.display()))?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    #[cfg(unix)]
    let (ino, ctime_ns) = {
        use std::os::unix::fs::MetadataExt;
        (meta.ino(), meta.ctime_nsec())
    };
    #[cfg(not(unix))]
    let (ino, ctime_ns) = (0u64, 0i64);
    Ok(format!("{}:{}:{}:{}", meta.len(), mtime_ns, ino, ctime_ns))
}

fn current_delta_sidecar_stamp() -> Result<DeltaSidecarStamp, String> {
    Ok(DeltaSidecarStamp {
        extraction_schema_version: devmap_extract::cache::EXTRACTION_SCHEMA_VERSION.to_string(),
        resolution_reuse_epoch: RESOLUTION_REUSE_EPOCH.to_string(),
        analyzer_version: devmap_extract::cache::ANALYZER_VERSION.to_string(),
        codec_version: devmap_resolve::resolver::bincodec::BINCODEC_FORMAT_VERSION,
        binary_identity: current_binary_identity()?,
    })
}

/// Directory storing the generation-bound delta sidecars (`resolver-index.bin.zst`,
/// `resolution-state.bin.zst`, `analysis-extractions.bin.zst`).
pub fn delta_reuse_dir(repo: &Path) -> PathBuf {
    devmap_extract::paths::state_dir(repo).join(delta_reuse_dir_name())
}

/// Maximum number of `.json.zst` blobs in `reuse_dir(repo)` for which delta
/// builds still run full per-blob metadata validation (< 1 ms) to catch
/// in-place file overwrites that do not bump the parent directory's mtime.
/// Larger repositories rely on the O(1) generation-bound directory metadata
/// check and fall back to full validation on mismatch.
const SMALL_REUSE_DIR_FULL_CHECK_LIMIT: usize = 256;

/// Generation-bound directory metadata stamp for `reuse_dir(repo)`, paired with
/// the full per-blob fingerprint from the last full reuse write.
///
/// Delta builds verify `(generation_id, created_at_bits)` and `stat(reuse_dir)`
/// in O(1) instead of `stat()`-ing thousands of `.json.zst` blobs on every edit,
/// falling back to full [`reuse_blobs_fingerprint`] validation only when
/// directory metadata mismatches (or for small repos with <= 256 blobs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReuseDirStamp {
    generation_id: u32,
    created_at_bits: u64,
    dir_mtime_ns: u128,
    dir_ino: u64,
    dir_ctime_ns: i64,
    blob_count: usize,
    blobs_fingerprint: String,
}

fn dir_metadata_tuple(dir: &Path) -> Result<(u128, u64, i64), String> {
    let meta =
        std::fs::metadata(dir).map_err(|e| format!("stat reuse dir {}: {e}", dir.display()))?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    #[cfg(unix)]
    let (ino, ctime_ns) = {
        use std::os::unix::fs::MetadataExt;
        (meta.ino(), meta.ctime_nsec())
    };
    #[cfg(not(unix))]
    let (ino, ctime_ns) = (0u64, 0i64);
    Ok((mtime_ns, ino, ctime_ns))
}

/// One append-only delta journal frame persisted in [`delta_reuse_dir`] on top
/// of immutable base snapshots (`resolver-index.bin.zst`, `resolution-meta.bin.zst`,
/// `resolution-state.bin.zst`, `analysis-extractions.bin.zst`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeltaJournalFrame {
    stamp: DeltaSidecarStamp,
    pub seq: u32,
    pub changed_extractions: Vec<Extraction>,
    /// The extractions of `changed_extractions`' paths as the resolver held
    /// them before this frame. Replay passes them to
    /// `Resolver::update_extractions_delta`, which derives the prior
    /// shared-table keys from them and checks them against its stored surface
    /// digests. They cannot be fetched from the store at replay time, because
    /// the extraction cache keeps only what the retained generations reference.
    pub prior_changed_extractions: Vec<Extraction>,
    pub deleted_paths: Vec<String>,
    pub updated_file_index_deps: BTreeMap<String, Vec<u64>>,
    pub patch: DeltaResolutionPatch,
}

fn parse_delta_journal_seq(name: &str) -> Option<u32> {
    let rest = name.strip_prefix(DELTA_JOURNAL_PREFIX)?;
    let digits = rest.strip_suffix(DELTA_JOURNAL_SUFFIX)?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok()
}

fn delta_journal_frame_path(delta_dir: &Path, seq: u32) -> PathBuf {
    delta_dir.join(format!(
        "{DELTA_JOURNAL_PREFIX}{seq:06}{DELTA_JOURNAL_SUFFIX}"
    ))
}

/// Load and verify all append-only delta journal frames in [`delta_reuse_dir`],
/// returning `(frames_in_sequence_order, total_compressed_bytes)`.
///
/// Any sequence gap, corrupted/truncated zstd stream, header mismatch, or
/// `DeltaSidecarStamp` mismatch returns `Err(...)` so the caller falls back
/// cleanly to a full rebuild without damaging `devmap.sqlite`.
pub fn load_delta_journal_frames(repo: &Path) -> Result<(Vec<DeltaJournalFrame>, u64), String> {
    let delta_dir = delta_reuse_dir(repo);
    let expected_stamp = current_delta_sidecar_stamp()?;
    let entries = std::fs::read_dir(&delta_dir)
        .map_err(|e| format!("read delta dir {}: {e}", delta_dir.display()))?;
    let mut frame_files: Vec<(u32, PathBuf, u64)> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("read delta dir entry: {e}"))?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with(DELTA_JOURNAL_PREFIX) {
            continue;
        }
        let Some(seq) = parse_delta_journal_seq(name_str) else {
            return Err(format!("unexpected delta journal filename: {name_str}"));
        };
        let meta = entry
            .metadata()
            .map_err(|e| format!("stat {}: {e}", entry.path().display()))?;
        frame_files.push((seq, entry.path(), meta.len()));
    }
    frame_files.sort_by_key(|(seq, _, _)| *seq);

    let mut frames = Vec::with_capacity(frame_files.len());
    let mut total_bytes = 0u64;
    for (idx, (seq, path, len)) in frame_files.into_iter().enumerate() {
        let expected_seq =
            u32::try_from(idx + 1).map_err(|_| "delta journal sequence overflow".to_string())?;
        if seq != expected_seq {
            return Err(format!(
                "delta journal sequence gap: expected {expected_seq}, found {seq}"
            ));
        }
        let mut decoder = open_sidecar_zst_reader(&path)?;
        devmap_resolve::resolver::bincodec::verify_sidecar_header(
            &mut decoder,
            DELTA_JOURNAL_MAGIC,
        )?;
        let frame: DeltaJournalFrame = devmap_resolve::resolver::bincodec::from_reader(decoder)
            .map_err(|e| format!("delta journal frame {seq} decode failed: {e}"))?;
        if frame.seq != expected_seq {
            return Err(format!(
                "delta journal frame {seq} inner sequence mismatch: found {}",
                frame.seq
            ));
        }
        if frame.stamp != expected_stamp {
            return Err(format!("delta journal frame {seq} stamp mismatch"));
        }
        total_bytes = total_bytes.saturating_add(len);
        frames.push(frame);
    }
    Ok((frames, total_bytes))
}

/// Atomically append a checksummed zstd delta journal frame bound to the
/// current [`DeltaSidecarStamp`].
pub fn append_delta_journal_frame(
    repo: &Path,
    seq: u32,
    changed_extractions: Vec<Extraction>,
    prior_changed_extractions: Vec<Extraction>,
    deleted_paths: Vec<String>,
    updated_file_index_deps: BTreeMap<String, Vec<u64>>,
    patch: DeltaResolutionPatch,
) -> Result<PathBuf, String> {
    let delta_dir = delta_reuse_dir(repo);
    let target = delta_journal_frame_path(&delta_dir, seq);
    let frame = DeltaJournalFrame {
        stamp: current_delta_sidecar_stamp()?,
        seq,
        changed_extractions,
        prior_changed_extractions,
        deleted_paths,
        updated_file_index_deps,
        patch,
    };
    write_sidecar_zst_atomic(&target, |enc| {
        devmap_resolve::resolver::bincodec::write_sidecar_header(enc, DELTA_JOURNAL_MAGIC)?;
        devmap_resolve::resolver::bincodec::to_writer(enc, &frame).map_err(|e| e.to_string())
    })?;
    Ok(target)
}

/// Remove all append-only delta journal frames from [`delta_reuse_dir`]
/// (called on full builds and after journal compaction).
pub fn clear_delta_journal_frames(repo: &Path) -> Result<(), String> {
    let delta_dir = delta_reuse_dir(repo);
    let entries = match std::fs::read_dir(&delta_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("read delta dir {}: {e}", delta_dir.display())),
    };
    for entry in entries {
        let entry = entry.map_err(|e| format!("read delta dir entry: {e}"))?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.starts_with(DELTA_JOURNAL_PREFIX) && name_str.ends_with(DELTA_JOURNAL_SUFFIX) {
            if let Err(e) = std::fs::remove_file(entry.path()) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    return Err(format!("remove {}: {e}", entry.path().display()));
                }
            }
        }
    }
    Ok(())
}

/// Compact previous-generation analysis and architecture state persisted
/// alongside delta sidecars so standalone CLI builds can run
/// `devmap_analyze::analyze_incremental` and
/// `derive_generation_architecture_incremental`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalysisStateSnapshot {
    pub summary: devmap_analyze::AnalysisSummary,
    pub architecture: crate::architecture::StoredArchitecture,
    pub package_manifests_sha256: String,
}

/// Deterministic SHA-256 fingerprint of a [`devmap_extract::PackageManifestSet`].
pub fn package_manifests_fingerprint(
    manifests: &devmap_extract::PackageManifestSet,
) -> Result<String, String> {
    let bytes =
        serde_json::to_vec(manifests).map_err(|e| format!("encode package manifests: {e}"))?;
    Ok(sha256_hex(&bytes))
}

/// Stream-load [`AnalysisStateSnapshot`] from `delta_reuse_dir(repo)`.
pub fn load_analysis_state_snapshot(repo: &Path) -> Result<AnalysisStateSnapshot, String> {
    let path = delta_reuse_dir(repo).join(ANALYSIS_STATE_SIDECAR);
    let mut decoder = open_sidecar_zst_reader(&path)?;
    devmap_resolve::resolver::bincodec::verify_sidecar_header(&mut decoder, ANALYSIS_STATE_MAGIC)?;
    serde_json::from_reader(decoder)
        .map_err(|e| format!("analysis state sidecar decode failed: {e}"))
}

/// Stream-persist [`AnalysisStateSnapshot`] from borrowed references without
/// cloning `AnalysisSummary` or `StoredArchitecture`.
pub fn persist_analysis_state_snapshot_borrowed(
    repo: &Path,
    summary: &devmap_analyze::AnalysisSummary,
    architecture: &crate::architecture::StoredArchitecture,
    package_manifests_sha256: &str,
) -> Result<(), String> {
    #[derive(Serialize)]
    struct Borrowed<'a> {
        summary: &'a devmap_analyze::AnalysisSummary,
        architecture: &'a crate::architecture::StoredArchitecture,
        package_manifests_sha256: &'a str,
    }
    let target = delta_reuse_dir(repo).join(ANALYSIS_STATE_SIDECAR);
    let borrowed = Borrowed {
        summary,
        architecture,
        package_manifests_sha256,
    };
    write_sidecar_zst_atomic(&target, |enc| {
        devmap_resolve::resolver::bincodec::write_sidecar_header(enc, ANALYSIS_STATE_MAGIC)?;
        serde_json::to_writer(enc, &borrowed).map_err(|e| e.to_string())
    })
}

/// Apply changed and deleted extractions to `analysis_extractions` in place.
///
/// Pass `slim_changed = true` when replaying historical delta journal frames
/// (whose full payloads are already stored in SQLite) and `slim_changed = false`
/// when applying the current build's changed files so `save_generation_*`
/// persists full extraction payloads to SQLite.
pub fn apply_extractions_delta_to_analysis(
    analysis_extractions: &mut Vec<Extraction>,
    changed_extractions: &[Extraction],
    deleted_paths: &[String],
    slim_changed: bool,
) {
    if !deleted_paths.is_empty() {
        let deleted: BTreeSet<&str> = deleted_paths.iter().map(String::as_str).collect();
        analysis_extractions.retain(|ext| !deleted.contains(ext.file_path.as_str()));
    }
    if changed_extractions.is_empty() {
        return;
    }
    let mut changed_by_path: std::collections::HashMap<&str, Extraction> = changed_extractions
        .iter()
        .map(|ext| {
            let entry = if slim_changed {
                ext.for_analysis_cache()
            } else {
                ext.clone()
            };
            (ext.file_path.as_str(), entry)
        })
        .collect();
    for slot in analysis_extractions.iter_mut() {
        if let Some(updated) = changed_by_path.remove(slot.file_path.as_str()) {
            *slot = updated;
        }
    }
    if !changed_by_path.is_empty() {
        let mut extras: Vec<Extraction> = changed_by_path.into_values().collect();
        extras.sort_by(|a, b| a.file_path.cmp(&b.file_path));
        analysis_extractions.extend(extras);
    }
}

/// Lightweight fingerprint of the per-file `.json.zst` blobs in [`reuse_dir`]
/// (metadata-only: filename, byte length, modification time, and Unix inode/ctime).
/// If any `.json.zst` blob is externally deleted, corrupted, or tampered with,
/// the fingerprint mismatches and the delta path falls back to per-file reuse.
fn reuse_blobs_fingerprint(dir: &Path) -> Result<(String, usize), String> {
    let entries =
        std::fs::read_dir(dir).map_err(|e| format!("read reuse dir {}: {e}", dir.display()))?;
    let mut records: Vec<(String, u64, u128, u64, i64)> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("read reuse dir entry: {e}"))?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.ends_with(REUSE_BLOB_SUFFIX) {
            continue;
        }
        let meta = entry
            .metadata()
            .map_err(|e| format!("stat {}: {e}", entry.path().display()))?;
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        #[cfg(unix)]
        let (ino, ctime_ns) = {
            use std::os::unix::fs::MetadataExt;
            (meta.ino(), meta.ctime_nsec())
        };
        #[cfg(not(unix))]
        let (ino, ctime_ns) = (0u64, 0i64);
        records.push((name_str.to_string(), meta.len(), mtime_ns, ino, ctime_ns));
    }
    records.sort_unstable();
    let mut hasher = Sha256::new();
    hasher.update((records.len() as u64).to_le_bytes());
    for (name, len, mtime_ns, ino, ctime_ns) in &records {
        hasher.update((name.len() as u64).to_le_bytes());
        hasher.update(name.as_bytes());
        hasher.update(len.to_le_bytes());
        hasher.update(mtime_ns.to_le_bytes());
        hasher.update(ino.to_le_bytes());
        hasher.update(ctime_ns.to_le_bytes());
    }
    Ok((format!("{:x}", hasher.finalize()), records.len()))
}

const ANALYSIS_EXTRACTIONS_MAGIC: &[u8; 8] = b"DMEXAN01";

/// Stream-compress directly into a temp file in `target`'s parent directory
/// using checksummed zstd level 1, then atomically rename into place.
fn write_sidecar_zst_atomic<F>(target: &Path, write_fn: F) -> Result<(), String>
where
    F: FnOnce(
        &mut zstd::stream::Encoder<'_, std::io::BufWriter<std::fs::File>>,
    ) -> Result<(), String>,
{
    let parent = target
        .parent()
        .ok_or_else(|| format!("sidecar path {} has no parent", target.display()))?;
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    let tmp_name = format!(
        ".{}.tmp.{}",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("sidecar"),
        std::process::id()
    );
    let tmp_path = parent.join(tmp_name);
    let result = (|| -> Result<(), String> {
        let file = std::fs::File::create(&tmp_path)
            .map_err(|e| format!("create {}: {e}", tmp_path.display()))?;
        let buf = std::io::BufWriter::with_capacity(64 * 1024, file);
        let mut encoder = zstd::stream::Encoder::new(buf, SIDECAR_ZSTD_LEVEL)
            .map_err(|e| format!("zstd encoder init failed: {e}"))?;
        encoder
            .include_checksum(true)
            .map_err(|e| format!("zstd checksum enable failed: {e}"))?;
        write_fn(&mut encoder)?;
        let mut buf = encoder
            .finish()
            .map_err(|e| format!("zstd encoder finish failed: {e}"))?;
        std::io::Write::flush(&mut buf)
            .map_err(|e| format!("flush {}: {e}", tmp_path.display()))?;
        Ok(())
    })();
    if let Err(err) = result {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    std::fs::rename(&tmp_path, target).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        format!("rename {} -> {}: {e}", tmp_path.display(), target.display())
    })
}

/// Open a streaming zstd decoder over `path` with zero full-file intermediate buffers.
fn open_sidecar_zst_reader(
    path: &Path,
) -> Result<zstd::stream::Decoder<'static, std::io::BufReader<std::fs::File>>, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    zstd::stream::Decoder::new(file)
        .map_err(|e| format!("zstd decoder init for {}: {e}", path.display()))
}

static STREAM_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

type ZstdFileEncoder = zstd::stream::Encoder<'static, std::io::BufWriter<std::fs::File>>;

fn create_temp_zst_encoder(path: &Path) -> Result<ZstdFileEncoder, String> {
    let file = std::fs::File::create(path)
        .map_err(|e| format!("create temp sidecar {}: {e}", path.display()))?;
    let buf = std::io::BufWriter::with_capacity(64 * 1024, file);
    let mut encoder = zstd::stream::Encoder::new(buf, SIDECAR_ZSTD_LEVEL)
        .map_err(|e| format!("zstd encoder init for {}: {e}", path.display()))?;
    encoder
        .include_checksum(true)
        .map_err(|e| format!("zstd checksum enable for {}: {e}", path.display()))?;
    Ok(encoder)
}

fn write_framed_chunk<T: Serialize>(
    encoder: &mut ZstdFileEncoder,
    scratch: &mut Vec<u8>,
    value: &T,
) -> Result<(), String> {
    use std::io::Write;
    scratch.clear();
    devmap_resolve::resolver::bincodec::to_writer(&mut *scratch, value)
        .map_err(|e| format!("encode streamed chunk frame: {e}"))?;
    let len = u32::try_from(scratch.len()).map_err(|_| {
        format!(
            "streamed chunk frame exceeds u32 length ({} bytes)",
            scratch.len()
        )
    })?;
    if len == 0 {
        return Ok(());
    }
    encoder
        .write_all(&len.to_le_bytes())
        .map_err(|e| format!("write streamed chunk length: {e}"))?;
    encoder
        .write_all(scratch)
        .map_err(|e| format!("write streamed chunk payload: {e}"))?;
    Ok(())
}

fn finish_framed_zst_encoder(mut encoder: ZstdFileEncoder, path: &Path) -> Result<(), String> {
    use std::io::Write;
    encoder
        .write_all(&0u32.to_le_bytes())
        .map_err(|e| format!("write EOF sentinel to {}: {e}", path.display()))?;
    let mut buf = encoder
        .finish()
        .map_err(|e| format!("finish zstd stream {}: {e}", path.display()))?;
    buf.flush()
        .map_err(|e| format!("flush {}: {e}", path.display()))?;
    Ok(())
}

fn read_framed_zst_chunks<T, F>(path: &Path, mut on_chunk: F) -> Result<(), String>
where
    T: serde::de::DeserializeOwned + Send,
    F: FnMut(T),
{
    read_framed_zst_chunks_fallible(path, |chunk| {
        on_chunk(chunk);
        Ok(())
    })
}

fn read_framed_zst_chunks_fallible<T, F>(path: &Path, mut on_chunk: F) -> Result<(), String>
where
    T: serde::de::DeserializeOwned + Send,
    F: FnMut(T) -> Result<(), String>,
{
    use std::io::Read;
    let decoder = open_sidecar_zst_reader(path)?;
    let (tx, rx) = std::sync::mpsc::sync_channel::<Result<T, String>>(0);
    let res = std::thread::scope(|scope| {
        scope.spawn(move || {
            let mut decoder = decoder;
            let mut len_buf = [0u8; 4];
            let mut payload = Vec::new();
            loop {
                if let Err(e) = decoder.read_exact(&mut len_buf) {
                    let _ = tx.send(Err(format!(
                        "read frame length from {}: {e}",
                        path.display()
                    )));
                    return;
                }
                let len = u32::from_le_bytes(len_buf) as usize;
                if len == 0 {
                    return;
                }
                payload.resize(len, 0);
                if let Err(e) = decoder.read_exact(&mut payload) {
                    let _ = tx.send(Err(format!(
                        "read frame payload from {}: {e}",
                        path.display()
                    )));
                    return;
                }
                match devmap_resolve::resolver::bincodec::from_bytes::<T>(&payload) {
                    Ok(decoded) => {
                        if tx.send(Ok(decoded)).is_err() {
                            return;
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(format!("decode frame from {}: {e}", path.display())));
                        return;
                    }
                }
            }
        });
        for (chunk_idx, item) in rx.into_iter().enumerate() {
            let decoded = item?;
            on_chunk(decoded)?;
            if (chunk_idx + 1).is_multiple_of(8) {
                crate::db::release_freed_heap_pages();
            }
        }
        Ok(())
    });
    crate::db::release_freed_heap_pages();
    res
}

/// One pre-serialized Stage 1 extraction payload spilled to
/// [`SpilledExtractionPayloads`] so heavy fields (`source_code`, `literals`,
/// `clone_blocks`, `calls`, and durable JSON) can be dropped from in-memory
/// `Extraction` structs before Stage 2/3 and streamed directly into SQLite in
/// Stage 4.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SpilledFilePayload {
    pub(crate) file_path: String,
    pub(crate) parse_outcome: String,
    pub(crate) engine: String,
    pub(crate) extraction_frame: Vec<u8>,
    pub(crate) extraction_json_bytes: usize,
    pub(crate) entry_wiring: String,
    pub(crate) digest: [u8; 16],
    pub(crate) route_sites: Option<devmap_extract::route_sites::ScannedRouteSites>,
    pub(crate) literals: Vec<devmap_extract::model::ExtractedLiteral>,
    pub(crate) clone_blocks: Vec<devmap_extract::model::ExtractedCloneBlock>,
    pub(crate) source_code: Option<String>,
    pub(crate) dropped_ref_sites: Vec<(String, String, usize)>,
}

/// Pre-encoded Stage 1 payload + fast bincode Stage 2 extraction frame produced
/// on a worker thread before writing to [`SpilledExtractionPayloadsBuilder`].
pub struct EncodedStage1File {
    file_path: String,
    payload_bytes: Vec<u8>,
    resolve_bytes: Vec<u8>,
    has_insertable_literals: bool,
}

/// Incremental builder for [`SpilledExtractionPayloads`] that spills Stage 1
/// [`Extraction`]s to temporary sidecars during extraction so full extractions
/// never accumulate in RAM.
#[derive(Debug)]
pub struct SpilledExtractionPayloadsBuilder {
    path: Option<PathBuf>,
    writer: std::io::BufWriter<std::fs::File>,
    cursor: u64,
    offsets: std::collections::HashMap<String, (u64, u32)>,
    resolve_path: Option<PathBuf>,
    resolve_writer: std::io::BufWriter<std::fs::File>,
    resolve_cursor: u64,
    resolve_offsets: std::collections::HashMap<String, (u64, u32)>,
    resolve_by_index: Vec<(u64, u32)>,
    has_insertable_literals: bool,
}

impl SpilledExtractionPayloadsBuilder {
    pub fn new(capacity: usize) -> Result<Self, String> {
        let path = crate::db::unique_temp_path("devmap-stage1-payloads", "bin.zst.tmp");
        let file = std::fs::File::create(&path)
            .map_err(|e| format!("create Stage 1 payload sidecar {}: {e}", path.display()))?;
        let resolve_path = crate::db::unique_temp_path("devmap-stage1-resolve", "bin.tmp");
        let resolve_file = match std::fs::File::create(&resolve_path) {
            Ok(f) => f,
            Err(e) => {
                let _ = std::fs::remove_file(&path);
                return Err(format!(
                    "create Stage 1 resolve sidecar {}: {e}",
                    resolve_path.display()
                ));
            }
        };
        Ok(Self {
            path: Some(path),
            writer: std::io::BufWriter::with_capacity(128 * 1024, file),
            cursor: 0,
            offsets: std::collections::HashMap::with_capacity(capacity),
            resolve_path: Some(resolve_path),
            resolve_writer: std::io::BufWriter::with_capacity(256 * 1024, resolve_file),
            resolve_cursor: 0,
            resolve_offsets: std::collections::HashMap::with_capacity(capacity),
            resolve_by_index: Vec::with_capacity(capacity),
            has_insertable_literals: false,
        })
    }

    /// Encode one owned [`Extraction`] into its Stage 4 payload frame and fast
    /// binary Stage 2/3 frame, moving `clone_blocks` and non-Go `source_code`
    /// directly into the Stage 4 payload without cloning and omitting them from
    /// the Stage 2/3 binary frame so Stage 2 indexing/resolution decodes far
    /// fewer bytes.
    fn encode_one_owned(mut ext: Extraction) -> Result<(Extraction, EncodedStage1File), String> {
        let docs = crate::db::serialize_payload(&ext)
            .map_err(|e| format!("serialize payload for {}: {e}", ext.file_path))?;
        let has_lit = ext
            .literals
            .iter()
            .any(|lit| !lit.value.is_empty() && !lit.value.as_bytes().contains(&0));
        let keep_go_source = ext.language == "go" && ext.go_package.is_none();
        let source_code_for_payload = if keep_go_source {
            ext.source_code.clone()
        } else {
            ext.source_code.take()
        };
        let clone_blocks_for_payload = std::mem::take(&mut ext.clone_blocks);
        let spilled = SpilledFilePayload {
            file_path: ext.file_path.clone(),
            parse_outcome: docs.parse_outcome,
            engine: docs.engine,
            extraction_frame: docs.extraction,
            extraction_json_bytes: docs.extraction_json_bytes,
            entry_wiring: docs.entry_wiring,
            digest: docs.digest,
            route_sites: docs.route_sites,
            literals: ext.literals.clone(),
            clone_blocks: clone_blocks_for_payload,
            source_code: source_code_for_payload,
            dropped_ref_sites: Vec::new(),
        };
        let mut payload_bytes = Vec::new();
        devmap_resolve::resolver::bincodec::to_writer(&mut payload_bytes, &spilled)
            .map_err(|e| format!("bincode encode Stage 1 payload for {}: {e}", ext.file_path))?;
        drop(spilled);
        let mut resolve_bytes = Vec::new();
        devmap_resolve::resolver::bincodec::to_writer(&mut resolve_bytes, &ext).map_err(|e| {
            format!(
                "bincode encode Stage 2 extraction for {}: {e}",
                ext.file_path
            )
        })?;
        let file_path = ext.file_path.clone();
        Ok((
            ext,
            EncodedStage1File {
                file_path,
                payload_bytes,
                resolve_bytes,
                has_insertable_literals: has_lit,
            },
        ))
    }

    /// Encode one [`Extraction`] into its Stage 4 payload frame and fast binary
    /// Stage 2/3 frame. Safe to run in parallel across Rayon worker threads.
    pub fn encode_one(ext: &Extraction) -> Result<EncodedStage1File, String> {
        let docs = crate::db::serialize_payload(ext)
            .map_err(|e| format!("serialize payload for {}: {e}", ext.file_path))?;
        let has_lit = ext
            .literals
            .iter()
            .any(|lit| !lit.value.is_empty() && !lit.value.as_bytes().contains(&0));
        let spilled = SpilledFilePayload {
            file_path: ext.file_path.clone(),
            parse_outcome: docs.parse_outcome,
            engine: docs.engine,
            extraction_frame: docs.extraction,
            extraction_json_bytes: docs.extraction_json_bytes,
            entry_wiring: docs.entry_wiring,
            digest: docs.digest,
            route_sites: docs.route_sites,
            literals: ext.literals.clone(),
            clone_blocks: ext.clone_blocks.clone(),
            source_code: ext.source_code.clone(),
            dropped_ref_sites: Vec::new(),
        };
        let mut payload_bytes = Vec::new();
        devmap_resolve::resolver::bincodec::to_writer(&mut payload_bytes, &spilled)
            .map_err(|e| format!("bincode encode Stage 1 payload for {}: {e}", ext.file_path))?;
        let mut resolve_bytes = Vec::new();
        devmap_resolve::resolver::bincodec::to_writer(&mut resolve_bytes, ext).map_err(|e| {
            format!(
                "bincode encode Stage 2 extraction for {}: {e}",
                ext.file_path
            )
        })?;
        Ok(EncodedStage1File {
            file_path: ext.file_path.clone(),
            payload_bytes,
            resolve_bytes,
            has_insertable_literals: has_lit,
        })
    }

    /// Write a pre-encoded file into both temporary sidecars and record its
    /// offsets at `index` (growing `by_index` as needed for out-of-order
    /// parallel workers).
    pub fn write_encoded_at(
        &mut self,
        index: usize,
        encoded: EncodedStage1File,
    ) -> Result<(), String> {
        use std::io::Write;
        self.has_insertable_literals |= encoded.has_insertable_literals;
        let len = u32::try_from(encoded.payload_bytes.len()).map_err(|_| {
            format!(
                "spilled Stage 1 payload for {} exceeds u32 ({} bytes)",
                encoded.file_path,
                encoded.payload_bytes.len()
            )
        })?;
        self.writer
            .write_all(&encoded.payload_bytes)
            .map_err(|e| format!("write Stage 1 payload sidecar: {e}"))?;
        let loc = (self.cursor, len);
        self.cursor = self.cursor.saturating_add(u64::from(len));

        let rlen = u32::try_from(encoded.resolve_bytes.len()).map_err(|_| {
            format!(
                "spilled Stage 2 extraction for {} exceeds u32 ({} bytes)",
                encoded.file_path,
                encoded.resolve_bytes.len()
            )
        })?;
        self.resolve_writer
            .write_all(&encoded.resolve_bytes)
            .map_err(|e| format!("write Stage 1 resolve sidecar: {e}"))?;
        let rloc = (self.resolve_cursor, rlen);
        self.resolve_cursor = self.resolve_cursor.saturating_add(u64::from(rlen));

        self.offsets.insert(encoded.file_path.clone(), loc);
        self.resolve_offsets.insert(encoded.file_path, rloc);
        if self.resolve_by_index.len() <= index {
            self.resolve_by_index.resize(index + 1, (0, 0));
        }
        self.resolve_by_index[index] = rloc;
        Ok(())
    }

    /// Extract, spill, and immediately shed heavy fields across all `sources`
    /// in a single flat Rayon parallel pass without chunk barriers, so at most
    /// one full [`Extraction`] per worker thread is live in RAM at once.
    pub fn extract_and_spill_first_pass(
        &mut self,
        sources: &[(String, String)],
        progress: Option<&devmap_extract::progress::FileProgress>,
        first_pass_budget: std::time::Duration,
    ) -> Result<(Vec<Extraction>, Vec<usize>), String> {
        let builder_mutex = std::sync::Mutex::new(self);
        let refused_indices = std::sync::Mutex::new(Vec::<usize>::new());
        let slim_extractions: Vec<Extraction> = sources
            .par_iter()
            .enumerate()
            .map(|(idx, (file, source))| {
                let ext = devmap_extract::extract_file_with_budget(
                    file.as_str(),
                    source.as_str(),
                    first_pass_budget,
                );
                if ext.is_budget_refusal() {
                    refused_indices.lock().unwrap().push(idx);
                } else if let Some(progress) = progress {
                    progress.finish_file(false, ext.is_parse_failure());
                }
                let (mut ext, encoded) = Self::encode_one_owned(ext)?;
                builder_mutex
                    .lock()
                    .unwrap()
                    .write_encoded_at(idx, encoded)?;
                ext.shed_stage1_streamed_fields();
                Ok::<_, String>(ext)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut refused = refused_indices.into_inner().unwrap();
        refused.sort_unstable();
        Ok((slim_extractions, refused))
    }

    /// Parallel-serialize and append a bounded chunk of extractions to the
    /// Stage 1 temporary sidecars.
    pub fn push_chunk(&mut self, chunk: &[Extraction]) -> Result<(), String> {
        const SPILL_SUBCHUNK_SIZE: usize = 64;
        for sub in chunk.chunks(SPILL_SUBCHUNK_SIZE) {
            let encoded_chunk: Result<Vec<EncodedStage1File>, String> =
                sub.par_iter().map(Self::encode_one).collect();
            for encoded in encoded_chunk? {
                let next_idx = self.resolve_by_index.len();
                self.write_encoded_at(next_idx, encoded)?;
            }
        }
        Ok(())
    }

    /// Append a replacement payload (for a budget-refused file retried
    /// serially) and point both `offsets[file_path]` and `by_index[index]` at
    /// the new frame.
    pub fn replace_entry(&mut self, index: usize, ext: &Extraction) -> Result<(), String> {
        let encoded = Self::encode_one(ext)?;
        self.write_encoded_at(index, encoded)
    }

    /// Flush the sidecars and transfer ownership of the temp files to
    /// [`SpilledExtractionPayloads`].
    pub fn finish(mut self) -> Result<SpilledExtractionPayloads, String> {
        use std::io::Write;
        self.writer
            .flush()
            .map_err(|e| format!("flush Stage 1 payload sidecar: {e}"))?;
        self.resolve_writer
            .flush()
            .map_err(|e| format!("flush Stage 1 resolve sidecar: {e}"))?;
        let path = self
            .path
            .take()
            .expect("SpilledExtractionPayloadsBuilder path present until finish");
        let resolve_path = self
            .resolve_path
            .take()
            .expect("SpilledExtractionPayloadsBuilder resolve_path present until finish");
        Ok(SpilledExtractionPayloads {
            path,
            offsets: std::mem::take(&mut self.offsets),
            resolve_path,
            resolve_offsets: std::mem::take(&mut self.resolve_offsets),
            resolve_by_index: std::mem::take(&mut self.resolve_by_index),
            has_insertable_literals: self.has_insertable_literals,
        })
    }
}

impl Drop for SpilledExtractionPayloadsBuilder {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(&path);
        }
        if let Some(path) = self.resolve_path.take() {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Temporary Stage 1 extraction payload sidecars in `std::env::temp_dir()`.
///
/// Supports:
/// - Bounded chunk streaming of full [`Extraction`]s for Stage 2 indexing and
///   resolution (`load_extractions_chunk`) via a fast binary sidecar,
/// - Batched parallel lookup of Stage 3 dead-symbol `site_byte` evidence
///   (`lookup_call_site_bytes_batch`),
/// - O(1) random-access lookup by `file_path` for Stage 4 `file_payloads`
///   persistence, and
/// - RAII cleanup on [`Drop`] so no orphan temp files remain on panic/abort.
#[derive(Debug)]
pub struct SpilledExtractionPayloads {
    path: PathBuf,
    offsets: std::collections::HashMap<String, (u64, u32)>,
    resolve_path: PathBuf,
    resolve_offsets: std::collections::HashMap<String, (u64, u32)>,
    resolve_by_index: Vec<(u64, u32)>,
    has_insertable_literals: bool,
}

impl SpilledExtractionPayloads {
    /// Parallel-serialize and spill all `extractions` in bounded chunks to
    /// temporary files in `std::env::temp_dir()`.
    pub fn spill_from_extractions(extractions: &[Extraction]) -> Result<Self, String> {
        let mut builder = SpilledExtractionPayloadsBuilder::new(extractions.len())?;
        builder.push_chunk(extractions)?;
        builder.finish()
    }

    /// Materialize a bounded range of full [`Extraction`]s in parallel from the
    /// fast binary Stage 1 sidecar so Stage 2 indexing and resolution never
    /// hold all full extractions in RAM simultaneously and avoid JSON parsing.
    pub fn load_extractions_chunk(
        &self,
        range: std::ops::Range<usize>,
    ) -> Result<Vec<Extraction>, String> {
        use std::io::{Read, Seek, SeekFrom};
        let locs = self.resolve_by_index.get(range.clone()).ok_or_else(|| {
            format!(
                "Stage 1 resolve chunk range {range:?} out of bounds ({})",
                self.resolve_by_index.len()
            )
        })?;
        let mut file = std::fs::File::open(&self.resolve_path).map_err(|e| {
            format!(
                "open Stage 1 resolve sidecar {}: {e}",
                self.resolve_path.display()
            )
        })?;
        let mut raw_frames: Vec<Vec<u8>> = Vec::with_capacity(locs.len());
        let mut cur_pos: Option<u64> = None;
        for &(offset, len) in locs {
            if cur_pos != Some(offset) {
                file.seek(SeekFrom::Start(offset))
                    .map_err(|e| format!("seek Stage 1 resolve sidecar: {e}"))?;
            }
            let mut buf = vec![0u8; len as usize];
            file.read_exact(&mut buf)
                .map_err(|e| format!("read Stage 1 resolve chunk: {e}"))?;
            cur_pos = Some(offset.saturating_add(u64::from(len)));
            raw_frames.push(buf);
        }
        drop(file);

        raw_frames
            .into_par_iter()
            .map(|buf| {
                devmap_resolve::resolver::bincodec::from_bytes::<Extraction>(&buf)
                    .map_err(|e| format!("bincode decode Stage 1 resolve chunk: {e}"))
            })
            .collect()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn resolve_path(&self) -> &Path {
        &self.resolve_path
    }

    pub fn has_insertable_literals(&self) -> bool {
        self.has_insertable_literals
    }

    pub fn contains_file(&self, file_path: &str) -> bool {
        self.offsets.contains_key(file_path)
    }

    pub(crate) fn read_payload_for(
        &self,
        file: &mut std::fs::File,
        file_path: &str,
    ) -> Result<Option<SpilledFilePayload>, String> {
        use std::io::{Read, Seek, SeekFrom};
        let Some(&(offset, len)) = self.offsets.get(file_path) else {
            return Ok(None);
        };
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| format!("seek Stage 1 payload for {file_path}: {e}"))?;
        let mut buf = vec![0u8; len as usize];
        file.read_exact(&mut buf)
            .map_err(|e| format!("read Stage 1 payload for {file_path}: {e}"))?;
        let spilled: SpilledFilePayload =
            devmap_resolve::resolver::bincodec::from_reader(buf.as_slice())
                .map_err(|e| format!("bincode decode Stage 1 payload for {file_path}: {e}"))?;
        Ok(Some(spilled))
    }

    /// Look up the minimum byte offset for a batch of `(file_path,
    /// source_symbol, callee_name)` queries (matching
    /// `devmap_analyze::liveness::site_byte`), reading and decoding each
    /// referenced file at most once in parallel from the fast binary sidecar.
    pub fn lookup_call_site_bytes_batch(&self, queries: &[(&str, &str, &str)]) -> Vec<Option<u32>> {
        use std::io::{Read, Seek, SeekFrom};
        let mut out = vec![None; queries.len()];
        if queries.is_empty() {
            return out;
        }
        type SiteQuery<'a> = (usize, &'a str, &'a str);
        let mut by_file: std::collections::HashMap<&str, Vec<SiteQuery<'_>>> =
            std::collections::HashMap::new();
        for (idx, &(file_path, source_symbol, callee_name)) in queries.iter().enumerate() {
            by_file
                .entry(file_path)
                .or_default()
                .push((idx, source_symbol, callee_name));
        }
        let Ok(mut file) = std::fs::File::open(&self.resolve_path) else {
            return out;
        };
        let mut file_entries: Vec<((u64, u32), Vec<SiteQuery<'_>>)> = by_file
            .into_iter()
            .filter_map(|(path, qs)| self.resolve_offsets.get(path).copied().map(|loc| (loc, qs)))
            .collect();
        // Sort by file offset for sequential disk reads and process in bounded
        // chunks so raw binary frames never accumulate in RAM.
        file_entries.sort_unstable_by_key(|((off, _), _)| *off);
        let mut cur_pos: Option<u64> = None;
        const SITE_LOOKUP_CHUNK_FILES: usize = 64;
        for chunk in file_entries.chunks(SITE_LOOKUP_CHUNK_FILES) {
            let mut jobs: Vec<(Vec<u8>, &[SiteQuery<'_>])> = Vec::with_capacity(chunk.len());
            for ((offset, len), qs) in chunk {
                if cur_pos != Some(*offset) && file.seek(SeekFrom::Start(*offset)).is_err() {
                    continue;
                }
                let mut buf = vec![0u8; *len as usize];
                if file.read_exact(&mut buf).is_err() {
                    continue;
                }
                cur_pos = Some(offset.saturating_add(u64::from(*len)));
                jobs.push((buf, qs.as_slice()));
            }
            let solved: Vec<Vec<(usize, Option<u32>)>> = jobs
                .into_par_iter()
                .map(|(buf, qs)| {
                    let Ok(ext) =
                        devmap_resolve::resolver::bincodec::from_bytes::<Extraction>(&buf)
                    else {
                        return Vec::new();
                    };
                    qs.iter()
                        .map(|&(idx, source_symbol, callee_name)| {
                            let call = ext
                                .calls
                                .iter()
                                .filter(|c| {
                                    c.callee_name == callee_name
                                        && c.caller_symbol.as_deref() == Some(source_symbol)
                                })
                                .map(|c| c.span.start_byte)
                                .min();
                            let reference = || {
                                ext.references
                                    .iter()
                                    .filter(|r| {
                                        r.name == callee_name
                                            && r.enclosing_symbol.as_deref() == Some(source_symbol)
                                    })
                                    .map(|r| r.span.start_byte)
                                    .min()
                            };
                            let declaration = || {
                                ext.symbols
                                    .iter()
                                    .filter(|s| s.qualified_name == source_symbol)
                                    .map(|s| s.span.start_byte)
                                    .min()
                            };
                            let byte = call
                                .or_else(reference)
                                .or_else(declaration)
                                .and_then(|b| u32::try_from(b).ok());
                            (idx, byte)
                        })
                        .collect()
                })
                .collect();
            for batch in solved {
                for (idx, byte) in batch {
                    out[idx] = byte;
                }
            }
        }
        drop(file);
        out
    }

    /// Look up the minimum byte offset of a single `(file_path, source_symbol,
    /// callee_name)` site. Prefer [`Self::lookup_call_site_bytes_batch`] when
    /// resolving multiple sites.
    pub fn lookup_call_site_byte(
        &self,
        file_path: &str,
        source_symbol: &str,
        callee_name: &str,
    ) -> Option<u32> {
        self.lookup_call_site_bytes_batch(&[(file_path, source_symbol, callee_name)])
            .into_iter()
            .next()
            .flatten()
    }
}

impl Drop for SpilledExtractionPayloads {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_file(&self.resolve_path);
    }
}

/// RAII temporary zstd sidecar holding Stage 2 unresolved references in
/// canonical sorted order alongside the precomputed
/// [`devmap_resolve::UnresolvedAnalysisSummary`].
///
/// Unlinks the backing file automatically on [`Drop`].
#[derive(Debug)]
pub struct StreamedUnresolvedSidecar {
    path: Option<PathBuf>,
    total_unresolved: usize,
    analysis_summary: devmap_resolve::UnresolvedAnalysisSummary,
}

impl StreamedUnresolvedSidecar {
    pub fn total_unresolved(&self) -> usize {
        self.total_unresolved
    }

    pub fn analysis_summary(&self) -> &devmap_resolve::UnresolvedAnalysisSummary {
        &self.analysis_summary
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Stream chunks of [`UnresolvedReference`] from the temporary zstd sidecar
    /// without materializing the full corpus vector in memory.
    pub fn for_each_chunk<F>(&self, mut on_chunk: F) -> Result<(), String>
    where
        F: FnMut(Vec<UnresolvedReference>) -> Result<(), String>,
    {
        let Some(path) = self.path.as_deref() else {
            return Ok(());
        };
        read_framed_zst_chunks_fallible(path, &mut on_chunk)
    }
}

impl Drop for StreamedUnresolvedSidecar {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Metadata captured during chunked streaming resolution so `build.rs` can
/// finalize the per-file reuse cache after `save_generation` without keeping
/// `produced: BTreeMap<String, ReusedFileResolution>` in memory.
#[derive(Debug, Default)]
pub struct StreamedReuseMetadata {
    pub written_digests: BTreeMap<String, String>,
    pub produced_paths: Vec<String>,
    pub lsp_index_deps: BTreeMap<String, Vec<(u64, u64)>>,
    pub reuse_blob_error: Option<String>,
    pub reset_count: usize,
}

/// Completed temporary zstd sidecar files produced by
/// [`DiskResolutionChunkSink::finish`].
///
/// Implements [`Drop`] to delete all temporary files even on early return or
/// panic, so no partial sidecar files are ever left behind on disk.
pub struct StreamedSidecarFiles {
    edges_path: Option<PathBuf>,
    unresolved_path: Option<PathBuf>,
    deps_path: Option<PathBuf>,
    delta_state_path: Option<PathBuf>,
    unresolved_sites: Vec<Option<(usize, usize)>>,
    total_unresolved: usize,
    unresolved_summary: devmap_resolve::UnresolvedAnalysisSummary,
    pub reuse_meta: StreamedReuseMetadata,
}

impl StreamedSidecarFiles {
    /// Read `file_index_deps` from its temporary zstd sidecar and immediately
    /// unlink the temporary file.
    pub fn read_file_index_deps(&mut self) -> Result<BTreeMap<String, Vec<u64>>, String> {
        let Some(path) = self.deps_path.take() else {
            return Ok(BTreeMap::new());
        };
        let mut deps = BTreeMap::new();
        let res = read_framed_zst_chunks::<Vec<(String, Vec<u64>)>, _>(&path, |chunk| {
            for (file_path, buckets) in chunk {
                deps.insert(file_path, buckets);
            }
        });
        let _ = std::fs::remove_file(&path);
        res?;
        Ok(deps)
    }

    /// Read ONLY `edges` into memory, immediately unlink `edges_path` and
    /// `deps_path`, and transfer ownership of the temporary `unresolved` and
    /// `delta_file_state` zstd sidecars to [`StreamedUnresolvedSidecar`] and
    /// [`crate::db::StreamedDeltaFileState`] so Stage 3/4 never materialize
    /// `Vec<UnresolvedReference>` or `file_index_deps` on the heap.
    pub fn read_edges_only_and_split_sidecars(
        mut self,
        total_edges: usize,
    ) -> Result<
        (
            Vec<ResolvedEdge>,
            StreamedUnresolvedSidecar,
            Option<crate::db::StreamedDeltaFileState>,
            StreamedReuseMetadata,
        ),
        String,
    > {
        let mut edges = Vec::with_capacity(total_edges);
        if let Some(path) = self.edges_path.take() {
            let res = read_framed_zst_chunks::<Vec<ResolvedEdge>, _>(&path, |chunk| {
                edges.extend(chunk);
            });
            let _ = std::fs::remove_file(&path);
            res?;
        }
        if let Some(path) = self.deps_path.take() {
            let _ = std::fs::remove_file(&path);
        }
        let unresolved_sidecar = StreamedUnresolvedSidecar {
            path: self.unresolved_path.take(),
            total_unresolved: self.total_unresolved,
            analysis_summary: std::mem::take(&mut self.unresolved_summary),
        };
        let delta_state = self
            .delta_state_path
            .take()
            .map(crate::db::StreamedDeltaFileState::from_path);
        let meta = std::mem::take(&mut self.reuse_meta);
        Ok((edges, unresolved_sidecar, delta_state, meta))
    }

    /// Read streamed per-file `edges` and `unresolved` from their temporary
    /// zstd sidecars (pre-allocating exact capacities) and unlink all remaining
    /// temporary files.
    pub fn read_edges_and_unresolved(
        mut self,
        total_edges: usize,
        total_unresolved: usize,
    ) -> Result<
        (
            Vec<ResolvedEdge>,
            Vec<UnresolvedReference>,
            StreamedReuseMetadata,
        ),
        String,
    > {
        let mut edges = Vec::with_capacity(total_edges);
        if let Some(path) = self.edges_path.take() {
            let res = read_framed_zst_chunks::<Vec<ResolvedEdge>, _>(&path, |chunk| {
                edges.extend(chunk);
            });
            let _ = std::fs::remove_file(&path);
            res?;
        }
        let mut unresolved = Vec::with_capacity(total_unresolved);
        if let Some(path) = self.unresolved_path.take() {
            let res = read_framed_zst_chunks::<Vec<UnresolvedReference>, _>(&path, |chunk| {
                unresolved.extend(chunk);
            });
            let _ = std::fs::remove_file(&path);
            res?;
        }
        if !self.unresolved_sites.is_empty() {
            for (row, site) in unresolved.iter_mut().zip(self.unresolved_sites.iter()) {
                if let Some((start, end)) = *site {
                    row.site = Some(devmap_resolve::SiteBytes { start, end });
                }
            }
        }
        if let Some(path) = self.deps_path.take() {
            let _ = std::fs::remove_file(&path);
        }
        if let Some(path) = self.delta_state_path.take() {
            let _ = std::fs::remove_file(&path);
        }
        let meta = std::mem::take(&mut self.reuse_meta);
        Ok((edges, unresolved, meta))
    }
}

impl Drop for StreamedSidecarFiles {
    fn drop(&mut self) {
        for slot in [
            &mut self.edges_path,
            &mut self.unresolved_path,
            &mut self.deps_path,
            &mut self.delta_state_path,
        ] {
            if let Some(path) = slot.take() {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

/// Disk-backed [`ResolutionChunkSink`] that streams each Stage 2 chunk's
/// `edges`, `unresolved`, and `file_index_deps` into temporary checksummed
/// zstd sidecars and (when enabled) writes per-file `.json.zst` reuse blobs
/// incrementally per chunk without accumulating `produced` in memory.
pub struct DiskResolutionChunkSink {
    reuse_dir: PathBuf,
    write_reuse_blobs: bool,
    retain_lsp_index_deps: bool,
    write_delta_file_state: bool,
    edges_path: Option<PathBuf>,
    unresolved_path: Option<PathBuf>,
    deps_path: Option<PathBuf>,
    delta_state_path: Option<PathBuf>,
    edges_enc: Option<ZstdFileEncoder>,
    unresolved_enc: Option<ZstdFileEncoder>,
    deps_enc: Option<ZstdFileEncoder>,
    delta_state_enc: Option<ZstdFileEncoder>,
    scratch: Vec<u8>,
    unresolved_sites: Vec<Option<(usize, usize)>>,
    total_unresolved: usize,
    unresolved_summary: devmap_resolve::UnresolvedAnalysisAccumulator,
    reuse_meta: StreamedReuseMetadata,
}

impl DiskResolutionChunkSink {
    pub fn new(
        repo: &Path,
        write_reuse_blobs: bool,
        retain_lsp_index_deps: bool,
    ) -> Result<Self, String> {
        Self::new_streaming(repo, write_reuse_blobs, retain_lsp_index_deps, false)
    }

    pub fn new_streaming(
        repo: &Path,
        write_reuse_blobs: bool,
        retain_lsp_index_deps: bool,
        write_delta_file_state: bool,
    ) -> Result<Self, String> {
        let tmp_dir = std::env::temp_dir();
        let rdir = reuse_dir(repo);
        if write_reuse_blobs {
            std::fs::create_dir_all(&rdir)
                .map_err(|e| format!("could not create {}: {e}", rdir.display()))?;
        }
        let pid = std::process::id();
        let seq = STREAM_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let edges_path = tmp_dir.join(format!(".devmap-stage2-edges.{pid}.{seq}.bin.zst.tmp"));
        let unresolved_path =
            tmp_dir.join(format!(".devmap-stage2-unresolved.{pid}.{seq}.bin.zst.tmp"));
        let deps_path = if write_delta_file_state && !retain_lsp_index_deps {
            None
        } else {
            Some(tmp_dir.join(format!(".devmap-stage2-deps.{pid}.{seq}.bin.zst.tmp")))
        };
        let delta_state_path = if write_delta_file_state {
            Some(tmp_dir.join(format!(
                ".devmap-stage2-delta-state.{pid}.{seq}.bin.zst.tmp"
            )))
        } else {
            None
        };

        let mut sink = Self {
            reuse_dir: rdir,
            write_reuse_blobs,
            retain_lsp_index_deps,
            write_delta_file_state,
            edges_path: Some(edges_path),
            unresolved_path: Some(unresolved_path),
            deps_path,
            delta_state_path,
            edges_enc: None,
            unresolved_enc: None,
            deps_enc: None,
            delta_state_enc: None,
            scratch: Vec::with_capacity(256 * 1024),
            unresolved_sites: Vec::new(),
            total_unresolved: 0,
            unresolved_summary: devmap_resolve::UnresolvedAnalysisAccumulator::default(),
            reuse_meta: StreamedReuseMetadata::default(),
        };
        sink.open_encoders()?;
        Ok(sink)
    }

    fn open_encoders(&mut self) -> Result<(), String> {
        // Drop any previous encoders first so file handles are closed before
        // truncating/recreating on retry.
        self.edges_enc = None;
        self.unresolved_enc = None;
        self.deps_enc = None;
        self.delta_state_enc = None;
        let edges_path = self
            .edges_path
            .as_ref()
            .ok_or_else(|| "temp edges path missing".to_string())?;
        let unresolved_path = self
            .unresolved_path
            .as_ref()
            .ok_or_else(|| "temp unresolved path missing".to_string())?;
        self.edges_enc = Some(create_temp_zst_encoder(edges_path)?);
        self.unresolved_enc = Some(create_temp_zst_encoder(unresolved_path)?);
        if let Some(deps_path) = self.deps_path.as_ref() {
            self.deps_enc = Some(create_temp_zst_encoder(deps_path)?);
        }
        if let Some(delta_state_path) = self.delta_state_path.as_ref() {
            self.delta_state_enc = Some(create_temp_zst_encoder(delta_state_path)?);
        }
        Ok(())
    }

    /// Flush and close all temporary zstd streams, returning a
    /// [`StreamedSidecarFiles`] handle for post-drop reads.
    pub fn finish(mut self) -> Result<StreamedSidecarFiles, String> {
        if let (Some(enc), Some(path)) = (self.edges_enc.take(), self.edges_path.as_ref()) {
            finish_framed_zst_encoder(enc, path)?;
        }
        if let (Some(enc), Some(path)) = (self.unresolved_enc.take(), self.unresolved_path.as_ref())
        {
            finish_framed_zst_encoder(enc, path)?;
        }
        if let (Some(enc), Some(path)) = (self.deps_enc.take(), self.deps_path.as_ref()) {
            finish_framed_zst_encoder(enc, path)?;
        }
        if let (Some(enc), Some(path)) =
            (self.delta_state_enc.take(), self.delta_state_path.as_ref())
        {
            finish_framed_zst_encoder(enc, path)?;
        }
        let summary = std::mem::take(&mut self.unresolved_summary).finish();
        Ok(StreamedSidecarFiles {
            edges_path: self.edges_path.take(),
            unresolved_path: self.unresolved_path.take(),
            deps_path: self.deps_path.take(),
            delta_state_path: self.delta_state_path.take(),
            unresolved_sites: std::mem::take(&mut self.unresolved_sites),
            total_unresolved: self.total_unresolved,
            unresolved_summary: summary,
            reuse_meta: std::mem::take(&mut self.reuse_meta),
        })
    }
}

impl ResolutionChunkSink for DiskResolutionChunkSink {
    fn reset_for_retry(&mut self) -> Result<(), String> {
        self.reuse_meta.reset_count += 1;
        self.reuse_meta.written_digests.clear();
        self.reuse_meta.produced_paths.clear();
        self.reuse_meta.lsp_index_deps.clear();
        self.reuse_meta.reuse_blob_error = None;
        self.unresolved_sites.clear();
        self.total_unresolved = 0;
        self.unresolved_summary.clear();
        self.open_encoders()
    }

    fn accept_chunk(&mut self, mut chunk: Vec<ChunkFileOutput<'_>>) -> Result<(), String> {
        // Stably sort each file's unresolved references in canonical ledger
        // order so streamed unresolved chunks match `sort_unresolved` without
        // ever loading the full corpus into RAM.
        for file in &mut chunk {
            devmap_resolve::resolver::sort_file_unresolved(&mut file.unresolved);
        }

        if self.write_reuse_blobs && self.reuse_meta.reuse_blob_error.is_none() {
            let rdir = &self.reuse_dir;
            let write_outcomes: Vec<(&str, Result<String, String>)> = chunk
                .par_iter()
                .filter(|file| !file.reused)
                .map(|file| {
                    (
                        file.file_path,
                        write_reuse_blob_borrowed(
                            rdir,
                            file.file_path,
                            file.content_hash,
                            &file.edges,
                            &file.unresolved,
                            &file.package_groups,
                            &file.index_deps,
                        ),
                    )
                })
                .collect();
            let mut failures = Vec::new();
            for (file_path, outcome) in write_outcomes {
                match outcome {
                    Ok(hex) => {
                        self.reuse_meta
                            .written_digests
                            .insert(file_path.to_string(), hex);
                    }
                    Err(err) => failures.push(err),
                }
            }
            if !failures.is_empty() {
                self.reuse_meta.reuse_blob_error = Some(failures.join("; "));
            }
        }

        // Stream-encode per-file `delta_file_state` `(deps_blob, unresolved_blob)`
        // in parallel per chunk while `file.index_deps` and `file.unresolved` are
        // still in cache, avoiding a full-corpus `Vec<EncodedFileRow>` in Stage 4.
        if self.write_delta_file_state {
            type DeltaStateChunkRow = (String, Vec<u8>, Vec<u8>);
            let delta_rows: Result<Vec<DeltaStateChunkRow>, String> = chunk
                .par_iter()
                .map(|file| {
                    let bucket_ids: Vec<u64> = file.index_deps.iter().map(|(b, _)| *b).collect();
                    let deps_blob = crate::db::encode_raw_deps_blob(&bucket_ids);
                    let unresolved_blob = crate::db::encode_zst_bincode(&file.unresolved)?;
                    Ok((file.file_path.to_string(), deps_blob, unresolved_blob))
                })
                .collect();
            let delta_rows = delta_rows?;
            if !delta_rows.is_empty() {
                let enc = self
                    .delta_state_enc
                    .as_mut()
                    .ok_or_else(|| "temp delta_state encoder not open".to_string())?;
                write_framed_chunk(enc, &mut self.scratch, &delta_rows)?;
            }
        }

        let mut chunk_edges: Vec<ResolvedEdge> = Vec::new();
        let mut chunk_unresolved: Vec<UnresolvedReference> = Vec::new();
        let mut chunk_deps: Vec<(String, Vec<u64>)> = if self.deps_enc.is_some() {
            Vec::with_capacity(chunk.len())
        } else {
            Vec::new()
        };

        for file in chunk {
            if self.deps_enc.is_some() {
                let bucket_ids: Vec<u64> = file.index_deps.iter().map(|(b, _)| *b).collect();
                chunk_deps.push((file.file_path.to_string(), bucket_ids));
            }
            if !file.reused {
                self.reuse_meta
                    .produced_paths
                    .push(file.file_path.to_string());
                if self.retain_lsp_index_deps {
                    self.reuse_meta
                        .lsp_index_deps
                        .insert(file.file_path.to_string(), file.index_deps);
                }
            }
            chunk_edges.extend(file.edges);
            if self.retain_lsp_index_deps {
                self.unresolved_sites.extend(
                    file.unresolved
                        .iter()
                        .map(|u| u.site.map(|s| (s.start, s.end))),
                );
            }
            self.total_unresolved = self.total_unresolved.saturating_add(file.unresolved.len());
            for row in &file.unresolved {
                self.unresolved_summary.record(row);
            }
            chunk_unresolved.extend(file.unresolved);
        }

        if !chunk_edges.is_empty() {
            let enc = self
                .edges_enc
                .as_mut()
                .ok_or_else(|| "temp edges encoder not open".to_string())?;
            write_framed_chunk(enc, &mut self.scratch, &chunk_edges)?;
        }
        if !chunk_unresolved.is_empty() {
            let enc = self
                .unresolved_enc
                .as_mut()
                .ok_or_else(|| "temp unresolved encoder not open".to_string())?;
            write_framed_chunk(enc, &mut self.scratch, &chunk_unresolved)?;
        }
        if !chunk_deps.is_empty() {
            let enc = self
                .deps_enc
                .as_mut()
                .ok_or_else(|| "temp deps encoder not open".to_string())?;
            write_framed_chunk(enc, &mut self.scratch, &chunk_deps)?;
        }
        Ok(())
    }
}

impl Drop for DiskResolutionChunkSink {
    fn drop(&mut self) {
        self.edges_enc = None;
        self.unresolved_enc = None;
        self.deps_enc = None;
        self.delta_state_enc = None;
        for slot in [
            &mut self.edges_path,
            &mut self.unresolved_path,
            &mut self.deps_path,
            &mut self.delta_state_path,
        ] {
            if let Some(path) = slot.take() {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

/// Check whether SQLite delta reuse state in `store` is eligible for an
/// incremental delta build under `limits`.
pub fn check_delta_state_eligible(store: &Store, limits: &ResolutionLimits) -> Result<(), String> {
    store.check_delta_state_eligible(limits)
}

/// Load and verify the persisted [`Resolver`] snapshot from SQLite `store`.
pub fn load_resolver_snapshot_from_store(
    store: &Store,
    manifests: &devmap_extract::ProjectManifests,
) -> Result<Resolver, String> {
    store.load_delta_resolver(manifests)
}

/// Load the lightweight [`ResolutionMetaSnapshot`] and invalidated file paths
/// for `mutated_buckets` from SQLite `store` using `delta_bucket_deps`.
pub fn load_resolution_meta_from_store(
    store: &Store,
    mutated_buckets: &BTreeSet<u64>,
    changed_or_deleted: &BTreeSet<String>,
) -> Result<(ResolutionMetaSnapshot, Vec<String>), String> {
    store.load_delta_resolution_meta(mutated_buckets, changed_or_deleted)
}

/// Load [`ResolutionEdgesSnapshot`] and `WiredTo` edges from SQLite `store`.
pub fn load_resolution_edges_from_store(
    store: &Store,
) -> Result<(ResolutionEdgesSnapshot, Vec<ResolvedEdge>), String> {
    store.load_delta_resolution_edges()
}

/// Load [`ResolutionEdgesSnapshot`] only for `paths` plus all `WiredTo` edges
/// from SQLite `store`, avoiding decoding unaffected rows in `delta_file_state`.
pub fn load_resolution_edges_for_paths_from_store(
    store: &Store,
    paths: &BTreeSet<String>,
) -> Result<(ResolutionEdgesSnapshot, Vec<ResolvedEdge>), String> {
    store.load_delta_resolution_edges_for_paths(paths)
}

/// Load the latest generation's extractions from SQLite `store` for analysis.
pub fn load_analysis_extractions_from_store(store: &Store) -> Result<Vec<Extraction>, String> {
    store.load_delta_analysis_extractions()
}

/// Check whether the persisted delta sidecars (`resolver-index.bin.zst`,
/// `resolution-meta.bin.zst`, `resolution-state.bin.zst`,
/// `analysis-extractions.bin.zst`) are present, bound to `store`'s latest
/// generation, and compatible with `limits`.
pub fn check_delta_sidecars_eligible(
    repo: &Path,
    store: &Store,
    limits: &ResolutionLimits,
) -> Result<(), String> {
    if !store
        .latest_generation_payload_is_current()
        .map_err(|e| e.to_string())?
    {
        return Err(
            "stored generation extraction schema or grammar identity is not current".to_string(),
        );
    }
    if store
        .latest_analysis_status()
        .map_err(|e| e.to_string())?
        .is_some_and(|status| {
            previous_resolution_was_capped(&status) || previous_resolution_disabled_rung(&status)
        })
    {
        return Err("previous generation was capped or degraded".to_string());
    }
    let dir = reuse_dir(repo);
    let delta_dir = delta_reuse_dir(repo);
    check_reuse_binding(&dir, store)?;
    check_reuse_binding(&delta_dir, store)?;
    let expected_stamp = current_delta_sidecar_stamp()?;
    let stamp_bytes = std::fs::read(delta_dir.join(SIDECAR_STAMP_FILE))
        .map_err(|e| format!("{SIDECAR_STAMP_FILE} unreadable: {e}"))?;
    let saved_stamp: DeltaSidecarStamp = serde_json::from_slice(&stamp_bytes)
        .map_err(|e| format!("{SIDECAR_STAMP_FILE} malformed: {e}"))?;
    if saved_stamp != expected_stamp {
        return Err(format!(
            "delta sidecar stamp mismatch (schema/epoch/analyzer/codec/binary changed): saved={saved_stamp:?}, expected={expected_stamp:?}"
        ));
    }
    let receipt_bytes = std::fs::read(dir.join("budget.json"))
        .map_err(|e| format!("budget.json unreadable: {e}"))?;
    let receipt: ReuseBudgetReceipt = serde_json::from_slice(&receipt_bytes)
        .map_err(|e| format!("budget.json malformed: {e}"))?;
    if !limits_match(&receipt, limits) {
        return Err("resolution limits changed since last full resolve".to_string());
    }
    for name in [
        RESOLVER_INDEX_SIDECAR,
        RESOLUTION_META_SIDECAR,
        RESOLUTION_STATE_SIDECAR,
        ANALYSIS_EXTRACTIONS_SIDECAR,
    ] {
        if !delta_dir.join(name).is_file() {
            return Err(format!("missing sidecar {name}"));
        }
    }
    let (latest_gen_id, latest_created_at) = store
        .latest_generation_identity()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "store has no latest generation".to_string())?;
    let fp_bytes = std::fs::read(delta_dir.join(BLOBS_FINGERPRINT_FILE))
        .map_err(|e| format!("{BLOBS_FINGERPRINT_FILE} unreadable: {e}"))?;
    let saved_dir_stamp: ReuseDirStamp = serde_json::from_slice(&fp_bytes)
        .map_err(|e| format!("{BLOBS_FINGERPRINT_FILE} malformed: {e}"))?;
    if saved_dir_stamp.generation_id != latest_gen_id
        || saved_dir_stamp.created_at_bits != latest_created_at.to_bits()
    {
        return Err("reuse directory stamp generation mismatch".to_string());
    }
    let (dir_mtime_ns, dir_ino, dir_ctime_ns) = dir_metadata_tuple(&dir)?;
    let dir_metadata_changed = dir_mtime_ns != saved_dir_stamp.dir_mtime_ns
        || dir_ino != saved_dir_stamp.dir_ino
        || dir_ctime_ns != saved_dir_stamp.dir_ctime_ns;
    if dir_metadata_changed || saved_dir_stamp.blob_count <= SMALL_REUSE_DIR_FULL_CHECK_LIMIT {
        // Directory metadata changed externally or the repo is small enough
        // that full per-blob validation costs < 1 ms (catching in-place
        // overwrites that do not bump the parent directory's mtime).
        let (current_fp, _) = reuse_blobs_fingerprint(&dir)?;
        if saved_dir_stamp.blobs_fingerprint != current_fp {
            return Err("reuse cache blobs changed externally".to_string());
        }
    }
    Ok(())
}

/// Stream-load and verify the persisted [`Resolver`] snapshot from `delta_reuse_dir(repo)`.
pub fn load_resolver_snapshot(
    repo: &Path,
    manifests: &devmap_extract::ProjectManifests,
) -> Result<Resolver, String> {
    let path = delta_reuse_dir(repo).join(RESOLVER_INDEX_SIDECAR);
    let decoder = open_sidecar_zst_reader(&path)?;
    Resolver::read_snapshot(decoder, manifests)
}

/// Stream-persist the [`Resolver`] snapshot atomically into `delta_reuse_dir(repo)`.
pub fn persist_resolver_snapshot(repo: &Path, resolver: &Resolver) -> Result<(), String> {
    let target = delta_reuse_dir(repo).join(RESOLVER_INDEX_SIDECAR);
    write_sidecar_zst_atomic(&target, |enc| resolver.write_snapshot(enc))
}

/// Stream-load the lightweight [`ResolutionMetaSnapshot`] from `delta_reuse_dir(repo)`.
pub fn load_resolution_meta_snapshot(repo: &Path) -> Result<ResolutionMetaSnapshot, String> {
    let path = delta_reuse_dir(repo).join(RESOLUTION_META_SIDECAR);
    let decoder = open_sidecar_zst_reader(&path)?;
    ResolutionMetaSnapshot::read_from(decoder)
}

/// Stream-persist [`ResolutionMetaSnapshot`] from borrowed slices into `delta_reuse_dir(repo)`.
pub fn persist_resolution_meta_snapshot_borrowed(
    repo: &Path,
    extractions: &[Extraction],
    file_index_deps: &BTreeMap<String, Vec<u64>>,
    usage: ResolutionBudgetUsage,
) -> Result<(), String> {
    let target = delta_reuse_dir(repo).join(RESOLUTION_META_SIDECAR);
    write_sidecar_zst_atomic(&target, |enc| {
        ResolutionMetaSnapshot::write_borrowed(enc, extractions, file_index_deps, usage)
    })
}

/// Stream-persist [`ResolutionMetaSnapshot`] into `delta_reuse_dir(repo)`.
pub fn persist_resolution_meta_snapshot(
    repo: &Path,
    meta: &ResolutionMetaSnapshot,
) -> Result<(), String> {
    let target = delta_reuse_dir(repo).join(RESOLUTION_META_SIDECAR);
    write_sidecar_zst_atomic(&target, |enc| meta.write_to(enc))
}

/// Stream-load [`ResolutionEdgesSnapshot`] from `delta_reuse_dir(repo)`.
pub fn load_resolution_edges_snapshot(repo: &Path) -> Result<ResolutionEdgesSnapshot, String> {
    let path = delta_reuse_dir(repo).join(RESOLUTION_STATE_SIDECAR);
    let decoder = open_sidecar_zst_reader(&path)?;
    ResolutionEdgesSnapshot::read_from(decoder)
}

/// Stream-persist [`ResolutionEdgesSnapshot`] from borrowed slices (zero edge cloning).
pub fn persist_resolution_edges_snapshot_borrowed(
    repo: &Path,
    edges: &[ResolvedEdge],
    unresolved: &[devmap_resolve::UnresolvedReference],
) -> Result<(), String> {
    let target = delta_reuse_dir(repo).join(RESOLUTION_STATE_SIDECAR);
    write_sidecar_zst_atomic(&target, |enc| {
        ResolutionEdgesSnapshot::write_borrowed(enc, edges, unresolved)
    })
}

/// Stream-persist [`ResolutionEdgesSnapshot`] into `delta_reuse_dir(repo)`.
pub fn persist_resolution_edges_snapshot(
    repo: &Path,
    edges: &ResolutionEdgesSnapshot,
) -> Result<(), String> {
    let target = delta_reuse_dir(repo).join(RESOLUTION_STATE_SIDECAR);
    write_sidecar_zst_atomic(&target, |enc| edges.write_to(enc))
}

/// Load the persisted [`ResolutionStateSnapshot`] from `delta_reuse_dir(repo)`.
pub fn load_resolution_state_snapshot(repo: &Path) -> Result<ResolutionStateSnapshot, String> {
    let path = delta_reuse_dir(repo).join(RESOLUTION_STATE_SIDECAR);
    let mut decoder = open_sidecar_zst_reader(&path)?;
    let mut raw = Vec::new();
    std::io::Read::read_to_end(&mut decoder, &mut raw)
        .map_err(|e| format!("decompress {}: {e}", path.display()))?;
    ResolutionStateSnapshot::from_bytes(&raw)
}

/// Atomically persist [`ResolutionStateSnapshot`] into `delta_reuse_dir(repo)`.
pub fn persist_resolution_state_snapshot(
    repo: &Path,
    state: &ResolutionStateSnapshot,
) -> Result<(), String> {
    let target = delta_reuse_dir(repo).join(RESOLUTION_STATE_SIDECAR);
    let raw = state.to_bytes()?;
    write_sidecar_zst_atomic(&target, |enc| {
        std::io::Write::write_all(enc, &raw)
            .map_err(|e| format!("write {RESOLUTION_STATE_SIDECAR}: {e}"))
    })
}

/// Stream-load the persisted slim analysis `Vec<Extraction>` from `delta_reuse_dir(repo)`.
pub fn load_analysis_extractions_snapshot(repo: &Path) -> Result<Vec<Extraction>, String> {
    let path = delta_reuse_dir(repo).join(ANALYSIS_EXTRACTIONS_SIDECAR);
    let mut decoder = open_sidecar_zst_reader(&path)?;
    devmap_resolve::resolver::bincodec::verify_sidecar_header(
        &mut decoder,
        ANALYSIS_EXTRACTIONS_MAGIC,
    )?;
    devmap_resolve::resolver::bincodec::from_reader(decoder)
        .map_err(|e| format!("analysis extractions sidecar decode failed: {e}"))
}

/// Stream-persist slim analysis projections of `extractions` into `delta_reuse_dir(repo)`
/// without allocating a cloned `Vec<Extraction>` or full intermediate byte buffer.
///
/// When `already_slim_except` is `Some(changed)`, unchanged entries are serialized
/// directly in-place and only entries in `changed` are projected via
/// `Extraction::for_analysis_cache()`.
pub fn persist_analysis_extractions_snapshot_streaming(
    repo: &Path,
    extractions: &[Extraction],
    already_slim_except: Option<&BTreeSet<String>>,
) -> Result<(), String> {
    use serde::ser::SerializeSeq;
    struct SlimSlice<'a> {
        extractions: &'a [Extraction],
        already_slim_except: Option<&'a BTreeSet<String>>,
    }
    impl<'a> Serialize for SlimSlice<'a> {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let mut seq = serializer.serialize_seq(Some(self.extractions.len()))?;
            for ext in self.extractions {
                let needs_slim = match self.already_slim_except {
                    Some(changed) => changed.contains(&ext.file_path),
                    None => true,
                };
                if needs_slim {
                    let slim = ext.for_analysis_cache();
                    seq.serialize_element(&slim)?;
                } else {
                    seq.serialize_element(ext)?;
                }
            }
            seq.end()
        }
    }
    let target = delta_reuse_dir(repo).join(ANALYSIS_EXTRACTIONS_SIDECAR);
    let slice = SlimSlice {
        extractions,
        already_slim_except,
    };
    write_sidecar_zst_atomic(&target, |enc| {
        devmap_resolve::resolver::bincodec::write_sidecar_header(enc, ANALYSIS_EXTRACTIONS_MAGIC)?;
        devmap_resolve::resolver::bincodec::to_writer(enc, &slice).map_err(|e| e.to_string())
    })
}

/// Atomically persist slim analysis projections of `extractions` into `delta_reuse_dir(repo)`.
pub fn persist_analysis_extractions_snapshot(
    repo: &Path,
    extractions: &[Extraction],
) -> Result<(), String> {
    persist_analysis_extractions_snapshot_streaming(repo, extractions, None)
}

/// Bind `reuse_dir(repo)` and `delta_reuse_dir(repo)` to `generation_id`,
/// record the generation-bound reuse directory stamp and full per-blob
/// fingerprint, and remove old reuse epochs after all base delta sidecars have
/// been atomically persisted.
pub fn finalize_delta_sidecars(
    repo: &Path,
    store: &Store,
    generation_id: u32,
) -> Result<(), String> {
    finalize_delta_sidecars_inner(repo, store, generation_id, true)
}

/// Bind `reuse_dir(repo)` and `delta_reuse_dir(repo)` to `generation_id` after
/// an incremental delta build without re-statting all per-file `.json.zst`
/// blobs in `reuse_dir(repo)`. Preserves the previously validated
/// `blobs_fingerprint` and refreshes the generation-bound directory metadata
/// stamp in O(1).
pub fn finalize_delta_sidecars_incremental(
    repo: &Path,
    store: &Store,
    generation_id: u32,
) -> Result<(), String> {
    finalize_delta_sidecars_inner(repo, store, generation_id, false)
}

fn finalize_delta_sidecars_inner(
    repo: &Path,
    store: &Store,
    generation_id: u32,
    recompute_blobs_fingerprint: bool,
) -> Result<(), String> {
    let dir = reuse_dir(repo);
    let delta_dir = delta_reuse_dir(repo);
    std::fs::create_dir_all(&delta_dir)
        .map_err(|e| format!("could not create {}: {e}", delta_dir.display()))?;
    let (blobs_fingerprint, blob_count) = if recompute_blobs_fingerprint {
        reuse_blobs_fingerprint(&dir)?
    } else {
        let prior = std::fs::read(delta_dir.join(BLOBS_FINGERPRINT_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<ReuseDirStamp>(&bytes).ok())
            .map(|stamp| (stamp.blobs_fingerprint, stamp.blob_count));
        match prior {
            Some(pair) => pair,
            None => reuse_blobs_fingerprint(&dir)?,
        }
    };
    let stamp = current_delta_sidecar_stamp()?;
    let stamp_bytes =
        serde_json::to_vec(&stamp).map_err(|e| format!("encode {SIDECAR_STAMP_FILE}: {e}"))?;
    write_atomic(&delta_dir.join(SIDECAR_STAMP_FILE), &stamp_bytes)
        .map_err(|e| format!("write {SIDECAR_STAMP_FILE}: {e}"))?;
    bind_reuse_cache(&dir, store, generation_id)?;
    let (latest_id, latest_created_at) = store
        .latest_generation_identity()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "store has no latest generation".to_string())?;
    if latest_id != generation_id {
        return Err(format!(
            "the store is at generation {latest_id}, not this build's generation {generation_id}"
        ));
    }
    // Capture `reuse_dir` metadata AFTER `bind_reuse_cache(&dir, ...)` so the
    // directory mtime/ctime reflects the newly written `generation.json`.
    let (dir_mtime_ns, dir_ino, dir_ctime_ns) = dir_metadata_tuple(&dir)?;
    let dir_stamp = ReuseDirStamp {
        generation_id: latest_id,
        created_at_bits: latest_created_at.to_bits(),
        dir_mtime_ns,
        dir_ino,
        dir_ctime_ns,
        blob_count,
        blobs_fingerprint,
    };
    let dir_stamp_bytes = serde_json::to_vec(&dir_stamp)
        .map_err(|e| format!("encode {BLOBS_FINGERPRINT_FILE}: {e}"))?;
    write_atomic(&delta_dir.join(BLOBS_FINGERPRINT_FILE), &dir_stamp_bytes)
        .map_err(|e| format!("write {BLOBS_FINGERPRINT_FILE}: {e}"))?;
    bind_reuse_cache(&delta_dir, store, generation_id)?;
    remove_old_reuse_epochs(repo).map_err(|error| {
        format!(
            "the current reuse cache was written, but an older epoch could not be removed: {error}"
        )
    })
}

/// File-scoped cached LSP enrichment for one unchanged source file.
///
/// Keyed by `(file_path, content_hash, server_binary, server_version,
/// binary_sha256, index_deps, target_file_hashes)` so any edit to the file,
/// any cross-file resolver index bucket the file queried, any target file named
/// by its cached LSP edges, or any change to the installed language server
/// binary invalidates the blob and forces a fresh syntax + LSP pass for that
/// file.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LspFileReuseBlob {
    pub file_path: String,
    pub content_hash: u64,
    pub server_binary: String,
    pub server_version: String,
    pub binary_sha256: String,
    pub index_deps: Vec<(u64, u64)>,
    pub target_file_hashes: BTreeMap<String, u64>,
    pub edges: Vec<ResolvedEdge>,
    pub resolved_site_keys: Vec<LspSiteKey>,
}

/// Counts of cached LSP edges and sites re-applied during an incremental
/// `--lsp` build or daemon drain.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LspReuseApplied {
    pub files_reused: usize,
    pub edges_reused: usize,
    pub sites_reused: usize,
}

pub struct LoadedReuse {
    pub files: BTreeMap<String, ReusedFileResolution>,
    pub lsp_files: BTreeMap<String, LspFileReuseBlob>,
    pub usage: Option<ResolutionBudgetUsage>,
    pub diagnostics: Vec<String>,
    /// True when `generation.json` carries a `blob_sha256` manifest and every
    /// reused syntax blob's compressed `.json.zst` bytes match its recorded
    /// SHA-256 digest in `generation.json` (no reliance on filesystem mtime).
    pub all_blobs_match_binding: bool,
}

pub fn reuse_dir(repo: &Path) -> PathBuf {
    devmap_extract::paths::state_dir(repo).join(resolution_reuse_dir_name())
}

pub fn lsp_reuse_dir(repo: &Path) -> PathBuf {
    devmap_extract::paths::state_dir(repo).join(lsp_reuse_dir_name())
}

fn lsp_reuse_dir_name() -> String {
    format!("lsp-reuse-{RESOLUTION_REUSE_EPOCH}-zst1")
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn sha256_file(path: &Path) -> Result<String, String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)
        .map_err(|error| format!("could not open {}: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buf)
            .map_err(|error| format!("could not read {}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn reuse_blob_stem(file_path: &str) -> String {
    sha256_hex(file_path.as_bytes())
}

fn reuse_blob_path(dir: &Path, file_path: &str) -> PathBuf {
    dir.join(format!("{}{REUSE_BLOB_SUFFIX}", reuse_blob_stem(file_path)))
}

/// Which generation row the blobs in a reuse directory were resolved for, as
/// `(generation_id, created_at)`. The blobs are keyed by content hash alone, so
/// nothing else says that the resolutions they hold still describe the store's
/// latest generation: another writer may have committed a generation since, and
/// a blob for a file that did not change then is stale whenever that generation
/// added or removed a definition the file mentions.
///
/// The pair names a row, not a path. A store seeded from a donor carries the
/// donor's row, so a donor's binding stays valid in the copy (and in a copy of
/// the reuse directory), while a replaced store (another `created_at` under a
/// recycled id) is refused.
pub fn reuse_binding_path(dir: &Path) -> PathBuf {
    dir.join(crate::seed::REUSE_BINDING_FILE)
}

/// Remove the reuse cache binding so the next build resolves every file cleanly.
pub fn unbind_reuse_cache(repo: &Path) -> std::io::Result<()> {
    for dir in [reuse_dir(repo), delta_reuse_dir(repo)] {
        let binding = reuse_binding_path(&dir);
        match std::fs::remove_file(&binding) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn limits_match(receipt: &ReuseBudgetReceipt, limits: &ResolutionLimits) -> bool {
    receipt.candidate_visits == limits.candidate_visits
        && receipt.retained_candidate_bytes == limits.retained_candidate_bytes
        && receipt.ambiguity_evidence_bytes == limits.ambiguity_evidence_bytes
        && receipt.degraded_candidates == limits.degraded_candidates
        && receipt.refuse == matches!(limits.on_exceed, LimitPolicy::Refuse)
}

fn previous_resolution_was_capped(status: &AnalysisStatus) -> bool {
    match status {
        AnalysisStatus::Partial { reason } => reason.contains("resolution was capped by a budget"),
        _ => false,
    }
}

pub fn previous_resolution_disabled_rung(status: &AnalysisStatus) -> bool {
    match status {
        AnalysisStatus::Partial { reason } => reason.contains("DEVMAP_DISABLE_RUNG"),
        _ => false,
    }
}

/// Load, zstd-inflate, and deserialize cached per-file resolutions for
/// unchanged files in parallel using Rayon while preserving deterministic
/// diagnostic ordering (matching the input `extractions` slice order). A blob
/// is kept only when its recorded `(bucket_id, fingerprint)` index
/// dependencies match `resolver`'s current indexes.
#[allow(clippy::too_many_arguments)]
pub fn load_resolution_reuse(
    repo: &Path,
    store: &Store,
    resolver: &Resolver,
    extractions: &[Extraction],
    change_state: Option<&ChangedFileState>,
    full: bool,
    lsp: bool,
    disabled_rung: bool,
    limits: &ResolutionLimits,
) -> anyhow::Result<LoadedReuse> {
    load_resolution_reuse_with_path(
        repo,
        store,
        resolver,
        extractions,
        change_state,
        full,
        lsp,
        None,
        disabled_rung,
        limits,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn load_resolution_reuse_with_path(
    repo: &Path,
    store: &Store,
    resolver: &Resolver,
    extractions: &[Extraction],
    change_state: Option<&ChangedFileState>,
    full: bool,
    lsp: bool,
    lsp_path_override: Option<&std::ffi::OsStr>,
    disabled_rung: bool,
    limits: &ResolutionLimits,
) -> anyhow::Result<LoadedReuse> {
    let mut loaded = LoadedReuse {
        files: BTreeMap::new(),
        lsp_files: BTreeMap::new(),
        usage: None,
        diagnostics: Vec::new(),
        all_blobs_match_binding: true,
    };
    // `--full`, a cold build, and an extractor-upgrade build resolve every
    // file. `--lsp` reuses unchanged files whose syntax blob is valid and
    // either has no LSP-eligible covered sites or also carries a valid
    // file-scoped LSP sidecar blob.
    let Some(state) = change_state.filter(|state| state.can_reuse && !full) else {
        return Ok(loaded);
    };
    if disabled_rung {
        loaded.diagnostics.push(
            "resolution reuse: build runs with DEVMAP_DISABLE_RUNG, so every file is resolved"
                .to_string(),
        );
        return Ok(loaded);
    }
    if store.latest_analysis_status()?.is_some_and(|status| {
        previous_resolution_was_capped(&status) || previous_resolution_disabled_rung(&status)
    }) {
        loaded.diagnostics.push(
            "resolution reuse: previous generation was capped or degraded, so every file is resolved"
                .to_string(),
        );
        return Ok(loaded);
    }
    let dir = reuse_dir(repo);
    let expected_blob_sha256 = match check_reuse_binding_and_digests(&dir, store) {
        Ok(digests) => digests,
        Err(why) => {
            loaded.diagnostics.push(format!(
                "resolution reuse: the cache is not bound to the store's latest generation ({why}), so every file is resolved"
            ));
            return Ok(loaded);
        }
    };
    let receipt_path = dir.join("budget.json");
    let receipt_bytes = match std::fs::read(&receipt_path) {
        Ok(bytes) => bytes,
        Err(error) => {
            loaded.diagnostics.push(format!(
                "resolution reuse: could not read {}: {error}",
                receipt_path.display()
            ));
            return Ok(loaded);
        }
    };
    if receipt_bytes.len() as u64 > REUSE_BLOB_MAX_BYTES {
        loaded.diagnostics.push(format!(
            "resolution reuse: {} is {} bytes, over the {} byte cap, so every file is resolved",
            receipt_path.display(),
            receipt_bytes.len(),
            REUSE_BLOB_MAX_BYTES
        ));
        return Ok(loaded);
    }
    let receipt: ReuseBudgetReceipt = match serde_json::from_slice(&receipt_bytes) {
        Ok(receipt) => receipt,
        Err(error) => {
            loaded.diagnostics.push(format!(
                "resolution reuse: {} is not a budget receipt: {error}",
                receipt_path.display()
            ));
            return Ok(loaded);
        }
    };
    if !limits_match(&receipt, limits) {
        loaded.diagnostics.push(format!(
            "resolution reuse: budget receipt at {} was written under different limits, so every file is resolved",
            receipt_path.display()
        ));
        return Ok(loaded);
    }
    loaded.usage = Some(receipt.usage);

    if expected_blob_sha256.is_none() {
        loaded.all_blobs_match_binding = false;
    }

    // Parallel read + zstd inflate + JSON parse across all unchanged files.
    // `par_iter().map().collect::<Vec<_>>()` on a slice is an
    // `IndexedParallelIterator`, so `outcomes` preserves the exact input order
    // of `extractions` and yields deterministic diagnostic ordering.
    type BlobReadOutcome<'a> = (&'a str, Result<(ReusedFileResolution, String), String>);
    let outcomes: Vec<Option<BlobReadOutcome<'_>>> = extractions
        .par_iter()
        .map(|extraction| {
            if state.changed.contains(&extraction.file_path) {
                return None;
            }
            Some((
                extraction.file_path.as_str(),
                read_reuse_blob(&dir, &extraction.file_path, extraction.content_hash),
            ))
        })
        .collect();

    let extraction_hashes: BTreeMap<&str, u64> = extractions
        .iter()
        .map(|ext| (ext.file_path.as_str(), ext.content_hash))
        .collect();
    let lsp_dir = lsp.then(|| lsp_reuse_dir(repo));
    let env_path = (lsp && lsp_path_override.is_none())
        .then(|| std::env::var_os("PATH"))
        .flatten();
    let path_var = lsp_path_override.or(env_path.as_deref());
    // Cache `(effective_binary_name, binary_sha256)` per primary server binary
    // so each installed language server binary is hashed at most once per build.
    let mut server_identity_cache: BTreeMap<&'static str, Option<(String, String)>> =
        BTreeMap::new();

    for (file_path, result) in outcomes.into_iter().flatten() {
        match result {
            Ok((file, blob_sha256)) => {
                if !resolver.dependencies_match(&file.index_deps) {
                    continue;
                }
                if expected_blob_sha256
                    .as_ref()
                    .and_then(|digests| digests.get(file_path))
                    != Some(&blob_sha256)
                {
                    loaded.all_blobs_match_binding = false;
                }
                if !lsp {
                    loaded.files.insert(file_path.to_string(), file);
                    continue;
                }
                let covering_spec = LSP_SERVERS
                    .iter()
                    .copied()
                    .find(|spec| spec.covers_path(file_path));
                let has_eligible_site =
                    covering_spec.is_some() && file.unresolved.iter().any(site_is_lsp_eligible);
                if !has_eligible_site {
                    // No unresolved site in this file will be queried against a
                    // language server, so syntax reuse alone is exact.
                    loaded.files.insert(file_path.to_string(), file);
                    continue;
                }
                let spec = covering_spec.expect("checked above");
                let server_identity = server_identity_cache
                    .entry(spec.binary)
                    .or_insert_with(|| {
                        let (effective, resolved) =
                            resolve_server_binary(spec, path_var, repo).ok()?;
                        let hash = sha256_file(resolved.path()).ok()?;
                        Some((effective.binary.to_string(), hash))
                    })
                    .as_ref();
                let Some((effective_binary, binary_sha256)) = server_identity else {
                    // Server is missing or refused: do not reuse syntax blob so
                    // the live LSP pass sees this file and reports its status.
                    continue;
                };
                let Some(lsp_dir) = lsp_dir.as_ref() else {
                    continue;
                };
                match read_lsp_reuse_blob(lsp_dir, file_path, file.content_hash) {
                    Ok(blob)
                        if blob.file_path == file_path
                            && blob.server_binary == *effective_binary
                            && blob.binary_sha256 == *binary_sha256
                            && resolver.dependencies_match(&blob.index_deps)
                            && blob.target_file_hashes.iter().all(|(target, hash)| {
                                extraction_hashes.get(target.as_str()) == Some(hash)
                            }) =>
                    {
                        loaded.files.insert(file_path.to_string(), file);
                        loaded.lsp_files.insert(file_path.to_string(), blob);
                    }
                    Ok(_) | Err(_) => {
                        // Missing, stale, or invalid LSP sidecar: omit from
                        // `loaded.files` so syntax resolution re-runs with
                        // `UnresolvedReference::site: Some(...)` and the live
                        // LSP pass queries this file.
                    }
                }
            }
            Err(error) => loaded
                .diagnostics
                .push(format!("resolution reuse: {file_path} is a miss: {error}")),
        }
    }
    Ok(loaded)
}

/// `Ok` only when the binding is present, readable, and names the store's
/// latest generation row. Every other state is an `Err` carrying the reason:
/// the cache is then not read at all.
pub fn check_reuse_binding(dir: &Path, store: &Store) -> Result<(), String> {
    check_reuse_binding_and_digests(dir, store).map(|_| ())
}

fn check_reuse_binding_and_digests(
    dir: &Path,
    store: &Store,
) -> Result<Option<BTreeMap<String, String>>, String> {
    let path = reuse_binding_path(dir);
    let bytes = std::fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    if bytes.len() as u64 > REUSE_BLOB_MAX_BYTES {
        return Err(format!(
            "{} is over the {REUSE_BLOB_MAX_BYTES} byte cap",
            path.display()
        ));
    }
    let value: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("{} is not a binding: {error}", path.display()))?;
    let bound_generation = value["generation_id"]
        .as_u64()
        .ok_or_else(|| format!("{} names no generation", path.display()))?;
    // Compared as bits: a decimal float read back through serde_json can land
    // one ULP away from the value written, which would refuse a valid binding.
    let bound_bits = value["created_at_bits"]
        .as_u64()
        .ok_or_else(|| format!("{} names no creation time", path.display()))?;
    let latest = store
        .latest_generation_identity()
        .map_err(|error| format!("could not read the latest generation: {error}"))?;
    match latest {
        Some((id, created))
            if u64::from(id) == bound_generation && created.to_bits() == bound_bits =>
        {
            Ok(parse_binding_blob_digests(&value))
        }
        Some((id, created)) => Err(format!(
            "written for generation {bound_generation} created at {} (bits {bound_bits:#x}), the store is at generation {id} created at {created} (bits {:#x})",
            f64::from_bits(bound_bits),
            created.to_bits()
        )),
        None => Err(format!(
            "written for generation {bound_generation}, the store has none"
        )),
    }
}

fn parse_binding_blob_digests(value: &serde_json::Value) -> Option<BTreeMap<String, String>> {
    let map = value.get("blob_sha256")?.as_object()?;
    let mut out = BTreeMap::new();
    for (k, v) in map {
        let hex = v.as_str()?;
        out.insert(k.clone(), hex.to_string());
    }
    Some(out)
}

fn read_binding_blob_digests(dir: &Path) -> BTreeMap<String, String> {
    let path = reuse_binding_path(dir);
    let Ok(bytes) = std::fs::read(&path) else {
        return BTreeMap::new();
    };
    if bytes.len() as u64 > REUSE_BLOB_MAX_BYTES {
        return BTreeMap::new();
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return BTreeMap::new();
    };
    parse_binding_blob_digests(&value).unwrap_or_default()
}

/// Bind the directory to `generation_id`, but only while that is still the
/// store's latest generation. A writer that committed after this build's own
/// commit leaves the blobs describing a generation that is no longer latest, so
/// the binding is removed rather than written and the reason is returned: a
/// missing binding is a refusal to reuse, never a pass.
pub fn bind_reuse_cache(dir: &Path, store: &Store, generation_id: u32) -> Result<(), String> {
    bind_reuse_cache_with_digests(dir, store, generation_id, None)
}

fn bind_reuse_cache_with_digests(
    dir: &Path,
    store: &Store,
    generation_id: u32,
    blob_sha256: Option<&BTreeMap<String, String>>,
) -> Result<(), String> {
    let path = reuse_binding_path(dir);
    let latest = store
        .latest_generation_identity()
        .map_err(|error| format!("could not read the latest generation: {error}"));
    let withdrawn = match latest {
        Ok(Some((id, created_at))) if id == generation_id => {
            let mut obj = serde_json::json!({
                "generation_id": id,
                "created_at_bits": created_at.to_bits(),
                // Human-readable only; never compared.
                "created_at": created_at,
            });
            if let Some(digests) = blob_sha256 {
                obj["blob_sha256"] = serde_json::json!(digests);
            }
            let bytes = serde_json::to_vec(&obj)
                .map_err(|error| format!("could not encode the binding: {error}"))?;
            return write_atomic(&path, &bytes)
                .map_err(|error| format!("could not write the binding: {error}"));
        }
        Ok(Some((id, _))) => format!(
            "the store is at generation {id}, not this build's generation {generation_id}, so the reuse cache is left unbound"
        ),
        Ok(None) => "the store has no generation, so the reuse cache is left unbound".to_string(),
        Err(error) => format!("{error}, so the reuse cache is left unbound"),
    };
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "{withdrawn}; the stale binding could not be removed: {error}"
            ))
        }
    }
    Err(withdrawn)
}

fn read_reuse_blob(
    dir: &Path,
    file_path: &str,
    content_hash: u64,
) -> Result<(ReusedFileResolution, String), String> {
    let path = reuse_blob_path(dir, file_path);
    let meta = std::fs::metadata(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a file", path.display()));
    }
    if meta.len() > REUSE_BLOB_MAX_BYTES {
        return Err(format!(
            "{} is {} bytes, over the {} byte cap",
            path.display(),
            meta.len(),
            REUSE_BLOB_MAX_BYTES
        ));
    }
    let bytes = std::fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    if bytes.len() as u64 > REUSE_BLOB_MAX_BYTES {
        return Err(format!(
            "{} is {} bytes, over the {} byte cap",
            path.display(),
            bytes.len(),
            REUSE_BLOB_MAX_BYTES
        ));
    }
    let blob_sha256 = sha256_hex(&bytes);
    // The frame declares its size and the codec refuses one over its own cap
    // before allocating; the reuse cap is the tighter bound, checked on what
    // the frame actually held.
    let json = crate::inflate_json_frame(&bytes, &path.display().to_string())?;
    if json.len() as u64 > REUSE_BLOB_MAX_BYTES {
        return Err(format!(
            "{} decompresses to {} bytes, over the {} byte cap",
            path.display(),
            json.len(),
            REUSE_BLOB_MAX_BYTES
        ));
    }
    let parsed: ReusedFileResolution =
        serde_json::from_str(&json).map_err(|error| format!("{}: {error}", path.display()))?;
    if parsed.content_hash != content_hash {
        return Err(format!(
            "{} content hash {:x} does not match the file {:x}",
            path.display(),
            parsed.content_hash,
            content_hash
        ));
    }
    Ok((parsed, blob_sha256))
}

fn read_lsp_reuse_blob(
    dir: &Path,
    file_path: &str,
    content_hash: u64,
) -> Result<LspFileReuseBlob, String> {
    let path = reuse_blob_path(dir, file_path);
    let meta = std::fs::metadata(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a file", path.display()));
    }
    if meta.len() > REUSE_BLOB_MAX_BYTES {
        return Err(format!(
            "{} is {} bytes, over the {} byte cap",
            path.display(),
            meta.len(),
            REUSE_BLOB_MAX_BYTES
        ));
    }
    let bytes = std::fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    if bytes.len() as u64 > REUSE_BLOB_MAX_BYTES {
        return Err(format!(
            "{} is {} bytes, over the {} byte cap",
            path.display(),
            bytes.len(),
            REUSE_BLOB_MAX_BYTES
        ));
    }
    let json = crate::inflate_json_frame(&bytes, &path.display().to_string())?;
    if json.len() as u64 > REUSE_BLOB_MAX_BYTES {
        return Err(format!(
            "{} decompresses to {} bytes, over the {} byte cap",
            path.display(),
            json.len(),
            REUSE_BLOB_MAX_BYTES
        ));
    }
    let parsed: LspFileReuseBlob =
        serde_json::from_str(&json).map_err(|error| format!("{}: {error}", path.display()))?;
    if parsed.content_hash != content_hash {
        return Err(format!(
            "{} content hash {:x} does not match the file {:x}",
            path.display(),
            parsed.content_hash,
            content_hash
        ));
    }
    Ok(parsed)
}

/// Apply cached file-scoped LSP edges to `resolution` and remove the
/// corresponding resolved sites from `resolution.unresolved`.
pub fn apply_reused_lsp_blobs(
    resolution: &mut ResolutionResult,
    reused_lsp: &BTreeMap<String, LspFileReuseBlob>,
) -> LspReuseApplied {
    if reused_lsp.is_empty() {
        return LspReuseApplied::default();
    }
    let mut resolved_keys: BTreeMap<&str, BTreeSet<&LspSiteKey>> = BTreeMap::new();
    let mut edges_reused = 0usize;
    for (file_path, blob) in reused_lsp {
        if !blob.resolved_site_keys.is_empty() {
            resolved_keys.insert(file_path.as_str(), blob.resolved_site_keys.iter().collect());
        }
        edges_reused += blob.edges.len();
        resolution.edges.extend(blob.edges.iter().cloned());
    }
    let mut sites_reused = 0usize;
    if !resolved_keys.is_empty() {
        let site_keys = compute_file_site_keys(&resolution.unresolved);
        let mut keep = Vec::with_capacity(resolution.unresolved.len());
        for (site, key) in resolution.unresolved.drain(..).zip(site_keys) {
            let matched = resolved_keys
                .get(site.source_file.as_str())
                .is_some_and(|keys| keys.contains(&key));
            if matched {
                sites_reused += 1;
            } else {
                keep.push(site);
            }
        }
        resolution.unresolved = keep;
    }
    LspReuseApplied {
        files_reused: reused_lsp.len(),
        edges_reused,
        sites_reused,
    }
}

/// Persist freshly computed per-file LSP enrichment blobs using pre-extracted
/// `index_deps` (without retaining `produced: BTreeMap<String, ReusedFileResolution>`).
pub fn persist_lsp_reuse_with_deps(
    repo: &Path,
    extractions: &[Extraction],
    produced_index_deps: &BTreeMap<String, Vec<(u64, u64)>>,
    file_enrichments: &BTreeMap<String, LspFileEnrichment>,
) -> Result<(), String> {
    let dir = lsp_reuse_dir(repo);
    if file_enrichments.is_empty() && !dir.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("could not create {}: {error}", dir.display()))?;
    let extraction_hashes: BTreeMap<&str, u64> = extractions
        .iter()
        .map(|ext| (ext.file_path.as_str(), ext.content_hash))
        .collect();
    let mut binary_hashes: BTreeMap<&Path, String> = BTreeMap::new();
    let mut blobs: Vec<(&str, LspFileReuseBlob)> = Vec::with_capacity(file_enrichments.len());
    for (file_path, enrichment) in file_enrichments {
        let Some(&content_hash) = extraction_hashes.get(file_path.as_str()) else {
            continue;
        };
        let Some(index_deps) = produced_index_deps.get(file_path) else {
            continue;
        };
        let binary_sha256 = match binary_hashes.get(enrichment.binary_path.as_path()) {
            Some(hash) => hash.clone(),
            None => {
                let hash = sha256_file(&enrichment.binary_path)?;
                binary_hashes.insert(enrichment.binary_path.as_path(), hash.clone());
                hash
            }
        };
        let mut target_file_hashes = BTreeMap::new();
        for edge in &enrichment.edges {
            if let Some(&target_hash) = extraction_hashes.get(edge.target_file.as_str()) {
                target_file_hashes.insert(edge.target_file.clone(), target_hash);
            }
        }
        blobs.push((
            file_path.as_str(),
            LspFileReuseBlob {
                file_path: file_path.clone(),
                content_hash,
                server_binary: enrichment.server_binary.clone(),
                server_version: enrichment.server_version.clone(),
                binary_sha256,
                index_deps: index_deps.clone(),
                target_file_hashes,
                edges: enrichment.edges.clone(),
                resolved_site_keys: enrichment.resolved_site_keys.clone(),
            },
        ));
    }
    let failures: Vec<String> = blobs
        .par_iter()
        .filter_map(|(file_path, blob)| write_lsp_reuse_blob(&dir, file_path, blob).err())
        .collect();
    if !failures.is_empty() {
        return Err(failures.join("; "));
    }
    prune_reuse_blobs(&dir, extractions)
        .map_err(|error| format!("could not prune stale LSP reuse blobs: {error}"))?;
    remove_old_lsp_reuse_epochs(repo).map_err(|error| {
        format!(
            "the current LSP reuse cache was written, but an older epoch could not be removed: {error}"
        )
    })?;
    Ok(())
}

/// Persist freshly computed per-file LSP enrichment blobs and prune blobs for
/// removed files.
pub fn persist_lsp_reuse(
    repo: &Path,
    extractions: &[Extraction],
    produced: &BTreeMap<String, ReusedFileResolution>,
    file_enrichments: &BTreeMap<String, LspFileEnrichment>,
) -> Result<(), String> {
    let deps: BTreeMap<String, Vec<(u64, u64)>> = produced
        .iter()
        .map(|(k, v)| (k.clone(), v.index_deps.clone()))
        .collect();
    persist_lsp_reuse_with_deps(repo, extractions, &deps, file_enrichments)
}

fn write_lsp_reuse_blob(
    dir: &Path,
    file_path: &str,
    blob: &LspFileReuseBlob,
) -> Result<(), String> {
    let json = serde_json::to_string(blob)
        .map_err(|error| format!("{file_path}: could not encode LSP reuse blob: {error}"))?;
    if json.len() as u64 > REUSE_BLOB_MAX_BYTES {
        return Err(format!(
            "{file_path}: encoded LSP reuse blob is {} bytes, over the {} byte cap",
            json.len(),
            REUSE_BLOB_MAX_BYTES
        ));
    }
    let frame = crate::compress_json_frame(&json)
        .map_err(|error| format!("{file_path}: could not compress LSP reuse blob: {error}"))?;
    write_atomic(&reuse_blob_path(dir, file_path), &frame)
        .map_err(|error| format!("{file_path}: {error}"))
}

fn remove_old_lsp_reuse_epochs(repo: &Path) -> std::io::Result<()> {
    let state = devmap_extract::paths::state_dir(repo);
    let current = lsp_reuse_dir_name();
    let entries = match std::fs::read_dir(&state) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with("lsp-reuse-") && name != current && entry.path().is_dir() {
            std::fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

pub fn reuse_must_fall_back_streamed(
    reused_any: bool,
    saved: Option<&ResolutionBudgetUsage>,
    has_budget_gaps: bool,
    budget: ResolutionBudgetUsage,
    limits: &ResolutionLimits,
) -> bool {
    if !reused_any {
        return false;
    }
    // A gap on the subset, or no record of what the last full resolve charged,
    // is not comparable to a cold resolve. The same is true when the sum of
    // the two can exceed a budget: reused files were not charged this pass.
    let Some(saved) = saved else {
        return true;
    };
    if has_budget_gaps {
        return true;
    }
    saved.visits.saturating_add(budget.visits) > limits.candidate_visits
        || saved.retained_bytes.saturating_add(budget.retained_bytes)
            > limits.retained_candidate_bytes
        || saved.evidence_bytes.saturating_add(budget.evidence_bytes)
            > limits.ambiguity_evidence_bytes
}

pub fn reuse_must_fall_back(
    reused_any: bool,
    saved: Option<&ResolutionBudgetUsage>,
    outcome: &ResolveReuse,
    limits: &ResolutionLimits,
) -> bool {
    reuse_must_fall_back_streamed(
        reused_any,
        saved,
        !outcome.result.budget_gaps().is_empty(),
        outcome.budget,
        limits,
    )
}

/// Snapshot the prior `blob_sha256` manifest from `reuse_dir(repo)` before
/// unbinding so unchanged files can carry forward their digests when freshly
/// resolved blobs are streamed chunk-by-chunk during Stage 2.
pub fn read_prior_reuse_digests(repo: &Path) -> BTreeMap<String, String> {
    read_binding_blob_digests(&reuse_dir(repo))
}

/// Finalize the reuse cache after `save_generation` when per-file `.json.zst`
/// blobs were already written chunk-by-chunk during Stage 2 by
/// [`DiskResolutionChunkSink`].
#[allow(clippy::too_many_arguments)]
pub fn persist_resolution_reuse_prewritten(
    repo: &Path,
    store: &Store,
    generation_id: u32,
    extractions: &[Extraction],
    prior_digests: &BTreeMap<String, String>,
    written_digests: &BTreeMap<String, String>,
    reuse_blob_error: Option<&str>,
    full_resolve: bool,
    limits: &ResolutionLimits,
    usage: ResolutionBudgetUsage,
) -> Result<(), String> {
    if let Some(err) = reuse_blob_error {
        return Err(err.to_string());
    }
    let dir = reuse_dir(repo);
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("could not create {}: {error}", dir.display()))?;
    match std::fs::remove_file(reuse_binding_path(&dir)) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("could not unbind the reuse cache: {error}")),
    }
    if full_resolve {
        let receipt = ReuseBudgetReceipt {
            candidate_visits: limits.candidate_visits,
            retained_candidate_bytes: limits.retained_candidate_bytes,
            ambiguity_evidence_bytes: limits.ambiguity_evidence_bytes,
            degraded_candidates: limits.degraded_candidates,
            refuse: matches!(limits.on_exceed, LimitPolicy::Refuse),
            usage,
        };
        let bytes = serde_json::to_vec(&receipt)
            .map_err(|error| format!("could not encode the budget receipt: {error}"))?;
        write_atomic(&dir.join("budget.json"), &bytes)
            .map_err(|error| format!("could not write the budget receipt: {error}"))?;
    }
    prune_reuse_blobs(&dir, extractions)
        .map_err(|error| format!("could not prune stale reuse blobs: {error}"))?;
    let mut blob_sha256: BTreeMap<String, String> = BTreeMap::new();
    for ext in extractions {
        if let Some(hex) = written_digests.get(&ext.file_path) {
            blob_sha256.insert(ext.file_path.clone(), hex.clone());
        } else if let Some(hex) = prior_digests.get(&ext.file_path) {
            blob_sha256.insert(ext.file_path.clone(), hex.clone());
        }
    }
    bind_reuse_cache_with_digests(&dir, store, generation_id, Some(&blob_sha256))?;
    remove_old_reuse_epochs(repo).map_err(|error| {
        format!(
            "the current reuse cache was written, but an older epoch could not be removed: {error}"
        )
    })?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn persist_resolution_reuse(
    repo: &Path,
    store: &Store,
    generation_id: u32,
    extractions: &[Extraction],
    produced: &BTreeMap<String, ReusedFileResolution>,
    full_resolve: bool,
    limits: &ResolutionLimits,
    usage: ResolutionBudgetUsage,
) -> Result<(), String> {
    let dir = reuse_dir(repo);
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("could not create {}: {error}", dir.display()))?;
    // Read any prior blob digests before unbinding so unchanged files carry
    // forward their authenticated SHA-256 without re-reading disk.
    let prior_digests = read_binding_blob_digests(&dir);
    // The blobs below are about to describe `generation_id`; until the binding
    // says so again they describe nothing the next build may trust.
    match std::fs::remove_file(reuse_binding_path(&dir)) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("could not unbind the reuse cache: {error}")),
    }
    // Compress and write freshly resolved blobs in parallel. Collecting from a
    // Vec of references preserves `BTreeMap` key order for deterministic error
    // reporting.
    let entries: Vec<(&String, &ReusedFileResolution)> = produced.iter().collect();
    let write_outcomes: Vec<(&str, Result<String, String>)> = entries
        .par_iter()
        .map(|(file_path, file)| (file_path.as_str(), write_reuse_blob(&dir, file_path, file)))
        .collect();
    let mut failures: Vec<String> = Vec::new();
    let mut written_digests: BTreeMap<String, String> = BTreeMap::new();
    for (file_path, outcome) in write_outcomes {
        match outcome {
            Ok(hex) => {
                written_digests.insert(file_path.to_string(), hex);
            }
            Err(err) => failures.push(err),
        }
    }
    if !failures.is_empty() {
        return Err(failures.join("; "));
    }
    if full_resolve {
        let receipt = ReuseBudgetReceipt {
            candidate_visits: limits.candidate_visits,
            retained_candidate_bytes: limits.retained_candidate_bytes,
            ambiguity_evidence_bytes: limits.ambiguity_evidence_bytes,
            degraded_candidates: limits.degraded_candidates,
            refuse: matches!(limits.on_exceed, LimitPolicy::Refuse),
            usage,
        };
        let bytes = serde_json::to_vec(&receipt)
            .map_err(|error| format!("could not encode the budget receipt: {error}"))?;
        write_atomic(&dir.join("budget.json"), &bytes)
            .map_err(|error| format!("could not write the budget receipt: {error}"))?;
    }
    prune_reuse_blobs(&dir, extractions)
        .map_err(|error| format!("could not prune stale reuse blobs: {error}"))?;
    // Assemble the authenticated blob_sha256 manifest for the surviving files:
    // freshly written blobs use their in-memory SHA-256; unchanged files carry
    // forward their prior binding digest (avoiding disk reads on steady-state
    // incremental builds).
    let mut blob_sha256: BTreeMap<String, String> = BTreeMap::new();
    for ext in extractions {
        if let Some(hex) = written_digests.get(&ext.file_path) {
            blob_sha256.insert(ext.file_path.clone(), hex.clone());
        } else if let Some(hex) = prior_digests.get(&ext.file_path) {
            blob_sha256.insert(ext.file_path.clone(), hex.clone());
        }
    }
    bind_reuse_cache_with_digests(&dir, store, generation_id, Some(&blob_sha256))?;
    remove_old_reuse_epochs(repo).map_err(|error| {
        format!(
            "the current reuse cache was written, but an older epoch could not be removed: {error}"
        )
    })?;
    Ok(())
}

fn write_reuse_blob_borrowed(
    dir: &Path,
    file_path: &str,
    content_hash: u64,
    edges: &[ResolvedEdge],
    unresolved: &[UnresolvedReference],
    package_groups: &BTreeMap<String, BTreeSet<String>>,
    index_deps: &[(u64, u64)],
) -> Result<String, String> {
    #[derive(Serialize)]
    struct Borrowed<'a> {
        content_hash: u64,
        edges: &'a [ResolvedEdge],
        unresolved: &'a [UnresolvedReference],
        package_groups: &'a BTreeMap<String, BTreeSet<String>>,
        index_deps: &'a [(u64, u64)],
    }
    let borrowed = Borrowed {
        content_hash,
        edges,
        unresolved,
        package_groups,
        index_deps,
    };
    let json = serde_json::to_string(&borrowed)
        .map_err(|error| format!("{file_path}: could not encode the resolution: {error}"))?;
    // The cap is on the JSON, the size a reader will allocate, not the frame.
    if json.len() as u64 > REUSE_BLOB_MAX_BYTES {
        return Err(format!(
            "{file_path}: encoded resolution is {} bytes, over the {} byte cap",
            json.len(),
            REUSE_BLOB_MAX_BYTES
        ));
    }
    let frame = crate::compress_json_frame(&json)
        .map_err(|error| format!("{file_path}: could not compress the resolution: {error}"))?;
    let hex = sha256_hex(&frame);
    write_atomic(&reuse_blob_path(dir, file_path), &frame)
        .map_err(|error| format!("{file_path}: {error}"))?;
    Ok(hex)
}

fn write_reuse_blob(
    dir: &Path,
    file_path: &str,
    file: &ReusedFileResolution,
) -> Result<String, String> {
    write_reuse_blob_borrowed(
        dir,
        file_path,
        file.content_hash,
        &file.edges,
        &file.unresolved,
        &file.package_groups,
        &file.index_deps,
    )
}

/// Write `bytes` to `dest` by renaming a sibling temp file over it.
///
/// The destination is removed first. Windows `rename` cannot replace a file
/// that already exists; the remove-then-rename is the portability measure.
fn write_atomic(dest: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp_name = dest.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(".tmp");
    let tmp = dest.with_file_name(tmp_name);
    std::fs::write(&tmp, bytes)?;
    match std::fs::remove_file(dest) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            let remove_tmp = std::fs::remove_file(&tmp).err();
            return Err(match remove_tmp {
                Some(tmp_error) => std::io::Error::new(
                    error.kind(),
                    format!("{error}; and the temp file could not be removed: {tmp_error}"),
                ),
                None => error,
            });
        }
    }
    if let Err(error) = std::fs::rename(&tmp, dest) {
        let remove_tmp = std::fs::remove_file(&tmp).err();
        return Err(match remove_tmp {
            Some(tmp_error) => std::io::Error::new(
                error.kind(),
                format!("{error}; and the temp file could not be removed: {tmp_error}"),
            ),
            None => error,
        });
    }
    Ok(())
}

fn prune_reuse_blobs(dir: &Path, extractions: &[Extraction]) -> std::io::Result<()> {
    let keep: BTreeSet<String> = extractions
        .iter()
        .map(|extraction| reuse_blob_stem(&extraction.file_path))
        .collect();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(stem) = name.strip_suffix(REUSE_BLOB_SUFFIX) else {
            continue;
        };
        if stem.len() == 64
            && stem.bytes().all(|byte| byte.is_ascii_hexdigit())
            && !keep.contains(stem)
        {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

pub fn remove_old_reuse_epochs(repo: &Path) -> std::io::Result<()> {
    let state = devmap_extract::paths::state_dir(repo);
    // Every other `resolution-reuse-*` directory goes: another epoch's, and
    // another encoding's (the plain-JSON `resolution-reuse-<epoch>` included).
    let current = resolution_reuse_dir_name();
    let current_delta = delta_reuse_dir_name();
    let entries = match std::fs::read_dir(&state) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let is_old_reuse = name.starts_with("resolution-reuse-") && name != current;
        let is_old_delta = name.starts_with("resolution-delta-") && name != current_delta;
        if (is_old_reuse || is_old_delta) && entry.path().is_dir() {
            std::fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

/// Comparison of the current extraction set against the store's latest
/// generation: which files changed content hash (or were previously refused
/// for the parse budget), whether per-file reuse blobs may be consulted, and
/// whether differential SQLite writes are eligible.
pub struct ChangedFileState {
    pub changed: BTreeSet<String>,
    pub can_reuse: bool,
    pub can_narrow_write: bool,
}

pub fn changed_file_state(
    store: &Store,
    extractions: &[Extraction],
) -> anyhow::Result<ChangedFileState> {
    let previous_hashes = store.latest_file_hashes()?;
    if previous_hashes.is_empty() {
        return Ok(ChangedFileState {
            changed: BTreeSet::new(),
            can_reuse: false,
            can_narrow_write: false,
        });
    }
    // Nothing stored may be reused when the kernel that stored it is not the
    // kernel running now. Content hashes are unchanged across an extractor
    // upgrade — that is exactly the case this catches — so asking them first
    // would report "nothing changed" over payloads that are entirely stale.
    if !store.latest_generation_payload_is_current()? {
        return Ok(ChangedFileState {
            changed: BTreeSet::new(),
            can_reuse: false,
            can_narrow_write: false,
        });
    }

    let mut same_file_set = previous_hashes.len() == extractions.len();
    let mut changed: BTreeSet<String> = BTreeSet::new();
    for extraction in extractions {
        match previous_hashes.get(&extraction.file_path) {
            Some(hash) if *hash == extraction.content_hash => {}
            Some(_) => {
                changed.insert(extraction.file_path.clone());
            }
            // A path present now but not before is an addition.
            None => {
                same_file_set = false;
                changed.insert(extraction.file_path.clone());
            }
        }
    }
    // A file the previous generation refused for the parse budget has an
    // unchanged hash and a payload describing nothing. Left out of `changed`,
    // the writer would carry that refused row forward and discard the
    // extraction this build just made of it, so the refusal could never heal.
    for path in store.latest_budget_refused_paths()? {
        if previous_hashes.contains_key(&path) {
            changed.insert(path);
        }
    }

    Ok(ChangedFileState {
        changed,
        can_reuse: true,
        can_narrow_write: same_file_set,
    })
}

/// Compute [`ChangedFileState`] directly from a [`devmap_extract::ScannedTree`]
/// without deserializing cached extractions from SQLite.
///
/// Also returns `(current_hashes, previous_changed_hashes, deleted_paths)` so
/// the delta path can look up both invalidated files (by current content hash)
/// and changed files' prior cached extractions (by previous content hash) even
/// after `scanned.sources` is dropped.
#[allow(clippy::type_complexity)]
pub fn changed_file_state_from_scanned(
    store: &Store,
    scanned: &devmap_extract::ScannedTree,
) -> anyhow::Result<(
    ChangedFileState,
    BTreeMap<String, u64>,
    BTreeMap<String, u64>,
    Vec<String>,
)> {
    let hashed: Vec<(String, u64)> = scanned
        .sources
        .par_iter()
        .map(|(path, src)| (path.clone(), devmap_extract::source_identity(src)))
        .collect();
    let current_hashes: BTreeMap<String, u64> = hashed.into_iter().collect();
    changed_file_state_from_hash_map(store, current_hashes)
}

/// Return tuple for [`changed_file_state_from_hashes`] and its helpers.
pub type ChangedFileStateResult = (
    ChangedFileState,
    BTreeMap<String, u64>,
    BTreeMap<String, u64>,
    Vec<String>,
);

/// Hash-only counterpart of [`changed_file_state_from_scanned`] that operates
/// directly on [`devmap_extract::ScannedTreeHashes`] without buffering source
/// bytes in memory.
#[allow(clippy::type_complexity)]
pub fn changed_file_state_from_hashes(
    store: &Store,
    scanned: &devmap_extract::ScannedTreeHashes,
) -> anyhow::Result<ChangedFileStateResult> {
    let current_hashes: BTreeMap<String, u64> = scanned
        .hashes
        .iter()
        .map(|(path, hash)| (path.clone(), *hash))
        .collect();
    changed_file_state_from_hash_map(store, current_hashes)
}

#[allow(clippy::type_complexity)]
fn changed_file_state_from_hash_map(
    store: &Store,
    current_hashes: BTreeMap<String, u64>,
) -> anyhow::Result<ChangedFileStateResult> {
    let previous_hashes = store.latest_file_hashes()?;

    if previous_hashes.is_empty() || !store.latest_generation_payload_is_current()? {
        return Ok((
            ChangedFileState {
                changed: BTreeSet::new(),
                can_reuse: false,
                can_narrow_write: false,
            },
            current_hashes,
            BTreeMap::new(),
            Vec::new(),
        ));
    }

    let mut same_file_set = previous_hashes.len() == current_hashes.len();
    let mut changed: BTreeSet<String> = BTreeSet::new();
    for (path, hash) in &current_hashes {
        match previous_hashes.get(path) {
            Some(prev) if prev == hash => {}
            Some(_) => {
                changed.insert(path.clone());
            }
            None => {
                same_file_set = false;
                changed.insert(path.clone());
            }
        }
    }
    let deleted_paths: Vec<String> = previous_hashes
        .keys()
        .filter(|path| !current_hashes.contains_key(*path))
        .cloned()
        .collect();
    if !deleted_paths.is_empty() {
        same_file_set = false;
    }
    for path in store.latest_budget_refused_paths()? {
        if previous_hashes.contains_key(&path) && current_hashes.contains_key(&path) {
            changed.insert(path);
        }
    }

    let previous_changed_hashes: BTreeMap<String, u64> = changed
        .iter()
        .filter_map(|path| previous_hashes.get(path).map(|&h| (path.clone(), h)))
        .collect();

    Ok((
        ChangedFileState {
            changed,
            can_reuse: true,
            can_narrow_write: same_file_set,
        },
        current_hashes,
        previous_changed_hashes,
        deleted_paths,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use devmap_resolve::{
        LangFamily, Resolution, ResolutionResult, Resolver, UnresolvedClass, UnresolvedKind,
        UnresolvedReference,
    };

    fn scratch_dir(label: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "devmap-reuse-cache-{label}-{}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn reuse_falls_back_when_the_subset_cannot_stand_in_for_a_cold_resolve() {
        let limits = ResolutionLimits::default();
        let outcome = |visits| ResolveReuse {
            result: ResolutionResult {
                edges: Vec::new(),
                receiver_types: BTreeMap::new(),
                reexport_chains: BTreeMap::new(),
                unresolved: Vec::new(),
            },
            produced: BTreeMap::new(),
            file_index_deps: BTreeMap::new(),
            budget: ResolutionBudgetUsage {
                visits,
                retained_bytes: 0,
                evidence_bytes: 0,
            },
        };
        assert!(
            !reuse_must_fall_back(false, None, &outcome(1), &limits),
            "an empty reuse map is a full resolve"
        );
        assert!(
            reuse_must_fall_back(true, None, &outcome(0), &limits),
            "reuse without the last full resolve's charges is not comparable"
        );
        let saved = ResolutionBudgetUsage {
            visits: limits.candidate_visits - 10,
            retained_bytes: 0,
            evidence_bytes: 0,
        };
        assert!(
            reuse_must_fall_back(true, Some(&saved), &outcome(11), &limits),
            "the sum of the last full resolve and this edit exceeding the budget falls back"
        );
        assert!(
            !reuse_must_fall_back(true, Some(&saved), &outcome(10), &limits),
            "a sum that stays inside the budget keeps the reused files"
        );
        let mut gapped = outcome(0);
        gapped.result.unresolved.push(UnresolvedReference {
            source_file: "fresh.py".into(),
            source_symbol: "fresh.py".into(),
            callee_name: "name".into(),
            kind: UnresolvedKind::Call,
            resolution: Arc::new(Resolution::CappedGlobal {
                candidates: Arc::<[(String, String)]>::from(vec![]),
                total: Some(4),
                limit: Arc::<str>::from("candidate visits"),
                family: LangFamily::Python,
            }),
            class: UnresolvedClass::Unresolved,
            receiver: None,
            site: None,
        });
        assert!(
            reuse_must_fall_back(true, Some(&saved), &gapped, &limits),
            "a budget gap while files were reused resolves every file again"
        );
    }

    #[test]
    fn reuse_deps_invalidate_rust_mod_and_path_targets_without_symbol_changes() {
        let ext_sub = devmap_extract::extract_file(
            "src/sub.rs",
            "pub(super) fn f() {}\npub fn call_root() { crate::root_helper(); }\n",
        );
        let ext_alt = devmap_extract::extract_file(
            "src/alt.rs",
            "pub(super) fn f() {}\npub fn call_root() { crate::root_helper(); }\n",
        );
        let ext_lib_v1 =
            devmap_extract::extract_file("src/lib.rs", "mod sub;\npub fn root_helper() {}\n");
        let mut exts_v1 = vec![ext_lib_v1, ext_sub.clone(), ext_alt.clone()];
        let mut exts_v2_rest = vec![ext_sub, ext_alt];
        for i in 0..6 {
            let filler = devmap_extract::extract_file(
                &format!("src/u{i}.rs"),
                &format!("pub fn unused_{i}() {{}}\n"),
            );
            exts_v1.push(filler.clone());
            exts_v2_rest.push(filler);
        }
        let mut resolver_v1 = Resolver::new();
        resolver_v1.index_extractions(&exts_v1);
        let outcome_v1 = resolver_v1
            .resolve_all_with_limits_reusing(&exts_v1, ResolutionLimits::default(), BTreeMap::new())
            .unwrap();

        let ext_lib_v2 = devmap_extract::extract_file(
            "src/lib.rs",
            "#[path = \"alt.rs\"] mod sub;\npub fn root_helper() {}\n",
        );
        let mut exts_v2 = vec![ext_lib_v2];
        exts_v2.extend(exts_v2_rest);
        let mut resolver_v2 = Resolver::new();
        resolver_v2.index_extractions(&exts_v2);
        let outcome_v2 = resolver_v2
            .resolve_all_with_limits_reusing(
                &exts_v2,
                ResolutionLimits::default(),
                outcome_v1.produced,
            )
            .unwrap();
        let full_v2 = resolver_v2.resolve_all(&exts_v2).unwrap();

        assert!(
            outcome_v2.produced.contains_key("src/lib.rs"),
            "changed file must be re-resolved"
        );
        assert!(
            outcome_v2.produced.contains_key("src/sub.rs"),
            "previous mod target must be invalidated: {:?}",
            outcome_v2.produced.keys().collect::<Vec<_>>()
        );
        assert!(
            outcome_v2.produced.contains_key("src/alt.rs"),
            "new #[path] mod target must be invalidated: {:?}",
            outcome_v2.produced.keys().collect::<Vec<_>>()
        );
        assert_eq!(
            serde_json::to_value(&outcome_v2.result.edges).unwrap(),
            serde_json::to_value(&full_v2.edges).unwrap(),
            "incremental resolution must match full resolution after #[path] retarget"
        );
    }

    #[test]
    fn parallel_load_resolution_reuse_preserves_deterministic_diagnostic_ordering() {
        let repo = scratch_dir("parallel-diag");
        let db = repo.join("devmap.sqlite");
        let store = Store::open(&db).unwrap();

        let mut exts = Vec::new();
        for i in 0..20 {
            exts.push(devmap_extract::extract_file(
                &format!("src/m_{i:02}.py"),
                &format!("def f_{i}():\n    return {i}\n"),
            ));
        }
        let limits = ResolutionLimits::default();
        let mut resolver = Resolver::new();
        resolver.index_extractions(&exts);
        let outcome = resolver
            .resolve_all_with_limits_reusing(&exts, limits, BTreeMap::new())
            .unwrap();
        let analysis =
            devmap_analyze::analyze_with_discovery(&exts, &outcome.result, Default::default());
        let gen_id = store
            .save_generation(&exts, &outcome.result, &analysis)
            .unwrap();
        persist_resolution_reuse(
            &repo,
            &store,
            gen_id,
            &exts,
            &outcome.produced,
            true,
            &limits,
            outcome.budget,
        )
        .unwrap();

        // Corrupt several blobs out of order so parallel loading produces
        // multiple miss diagnostics.
        let dir = reuse_dir(&repo);
        let corrupted = ["src/m_03.py", "src/m_07.py", "src/m_12.py", "src/m_18.py"];
        for path in corrupted {
            std::fs::write(reuse_blob_path(&dir, path), b"not-a-zstd-frame").unwrap();
        }
        let mut changed = BTreeSet::new();
        changed.insert("src/m_00.py".to_string());
        let state = ChangedFileState {
            changed,
            can_reuse: true,
            can_narrow_write: true,
        };

        let loaded = load_resolution_reuse(
            &repo,
            &store,
            &resolver,
            &exts,
            Some(&state),
            false,
            false,
            false,
            &limits,
        )
        .unwrap();
        let _ = std::fs::remove_dir_all(&repo);

        assert_eq!(loaded.files.len(), 15, "20 - 1 affected - 4 corrupted");
        assert_eq!(loaded.diagnostics.len(), corrupted.len());
        for (diag, expected_path) in loaded.diagnostics.iter().zip(corrupted.iter()) {
            assert!(
                diag.starts_with(&format!("resolution reuse: {expected_path} is a miss:")),
                "expected deterministic ordering for {expected_path}, got: {diag}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn lsp_reuse_blob_reuses_valid_edges_and_invalidates_on_binary_or_target_change() {
        use std::os::unix::fs::PermissionsExt;

        let root = scratch_dir("lsp-reuse-unit");
        let repo = root.join("repo");
        let bin_dir = root.join("bin");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();
        let fake_pyright = bin_dir.join("pyright");
        std::fs::write(&fake_pyright, "#!/bin/sh\n# v1\nexit 0\n").unwrap();
        std::fs::set_permissions(&fake_pyright, std::fs::Permissions::from_mode(0o755)).unwrap();

        let db = root.join("devmap.sqlite");
        let store = Store::open(&db).unwrap();

        let target_src = "class Engine:\n    def run(self):\n        return 1\n";
        let caller_src = "def invoke(e):\n    return e.run()\n";
        let exts = vec![
            devmap_extract::extract_file("src/engine.py", target_src),
            devmap_extract::extract_file("src/caller.py", caller_src),
        ];
        let limits = ResolutionLimits::default();
        let mut resolver = Resolver::new();
        resolver.index_extractions(&exts);
        let outcome = resolver
            .resolve_all_with_limits_reusing(&exts, limits, BTreeMap::new())
            .unwrap();
        let analysis =
            devmap_analyze::analyze_with_discovery(&exts, &outcome.result, Default::default());
        let gen_id = store
            .save_generation(&exts, &outcome.result, &analysis)
            .unwrap();
        persist_resolution_reuse(
            &repo,
            &store,
            gen_id,
            &exts,
            &outcome.produced,
            true,
            &limits,
            outcome.budget,
        )
        .unwrap();

        let site_keys = compute_file_site_keys(&outcome.result.unresolved);
        let caller_key = outcome
            .result
            .unresolved
            .iter()
            .zip(site_keys)
            .find(|(s, _)| s.source_file == "src/caller.py" && s.callee_name == "run")
            .map(|(_, k)| k)
            .expect("expected unresolved e.run() site");
        let lsp_edge = ResolvedEdge::resolved(
            "src/caller.py".into(),
            "src/engine.py".into(),
            "src/caller.py::invoke".into(),
            "src/engine.py::Engine.run".into(),
            devmap_extract::model::EdgeKind::Calls,
            Arc::new(Resolution::LanguageServer {
                target_symbol: "src/engine.py::Engine.run".into(),
                target_file: "src/engine.py".into(),
                server: "pyright".into(),
                server_version: "pyright 1.0".into(),
            }),
            Some("lsp:pyright@pyright 1.0".into()),
        );
        let mut enrichments = BTreeMap::new();
        enrichments.insert(
            "src/caller.py".to_string(),
            LspFileEnrichment {
                server_binary: "pyright".into(),
                server_version: "pyright 1.0".into(),
                binary_path: fake_pyright.clone(),
                edges: vec![lsp_edge],
                resolved_site_keys: vec![caller_key],
            },
        );
        persist_lsp_reuse(&repo, &exts, &outcome.produced, &enrichments).unwrap();

        let state = ChangedFileState {
            changed: BTreeSet::new(),
            can_reuse: true,
            can_narrow_write: true,
        };
        let loaded = load_resolution_reuse_with_path(
            &repo,
            &store,
            &resolver,
            &exts,
            Some(&state),
            false,
            true,
            Some(bin_dir.as_os_str()),
            false,
            &limits,
        )
        .unwrap();
        assert!(loaded.files.contains_key("src/caller.py"));
        assert!(loaded.lsp_files.contains_key("src/caller.py"));

        // Apply cached LSP blob and verify the edge is added and site removed.
        let mut reused_res = outcome.result.clone();
        let applied = apply_reused_lsp_blobs(&mut reused_res, &loaded.lsp_files);
        assert_eq!(applied.files_reused, 1);
        assert_eq!(applied.edges_reused, 1);
        assert_eq!(applied.sites_reused, 1);
        assert!(reused_res.edges.iter().any(|e| matches!(
            e.resolution.as_deref(),
            Some(Resolution::LanguageServer { .. })
        )));

        // Modifying the server binary invalidates the cached LSP blob and
        // forces syntax + LSP re-resolution for src/caller.py.
        std::fs::write(&fake_pyright, "#!/bin/sh\n# v2 upgraded\nexit 0\n").unwrap();
        let after_upgrade = load_resolution_reuse_with_path(
            &repo,
            &store,
            &resolver,
            &exts,
            Some(&state),
            false,
            true,
            Some(bin_dir.as_os_str()),
            false,
            &limits,
        )
        .unwrap();
        assert!(
            !after_upgrade.lsp_files.contains_key("src/caller.py"),
            "upgraded server binary must invalidate LSP reuse blob"
        );
        assert!(
            !after_upgrade.files.contains_key("src/caller.py"),
            "file with invalidated LSP blob must re-run syntax resolution to populate site spans"
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
