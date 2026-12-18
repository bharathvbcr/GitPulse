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
use devmap_resolve::resolver::{
    resolution_reuse_dir_name, ResolutionBudgetUsage, ResolveReuse, ReuseBudgetReceipt,
    ReusedFileResolution,
};
use devmap_resolve::{LimitPolicy, ResolutionLimits, Resolver};
use rayon::prelude::*;
use sha2::{Digest, Sha256};

use crate::Store;

const REUSE_BLOB_MAX_BYTES: u64 = 32 * 1024 * 1024;

/// A reuse blob's file name: its JSON in a checksummed zstd frame.
const REUSE_BLOB_SUFFIX: &str = ".json.zst";

pub struct LoadedReuse {
    pub files: BTreeMap<String, ReusedFileResolution>,
    pub usage: Option<ResolutionBudgetUsage>,
    pub diagnostics: Vec<String>,
}

pub fn reuse_dir(repo: &Path) -> PathBuf {
    devmap_extract::paths::state_dir(repo).join(resolution_reuse_dir_name())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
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
    let binding = reuse_binding_path(&reuse_dir(repo));
    match std::fs::remove_file(&binding) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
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
    let mut loaded = LoadedReuse {
        files: BTreeMap::new(),
        usage: None,
        diagnostics: Vec::new(),
    };
    // `--full`, `--lsp`, a cold build, and an extractor-upgrade build all
    // resolve every file.
    let Some(state) = change_state.filter(|state| state.can_reuse && !full && !lsp) else {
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
    if let Err(why) = check_reuse_binding(&dir, store) {
        loaded.diagnostics.push(format!(
            "resolution reuse: the cache is not bound to the store's latest generation ({why}), so every file is resolved"
        ));
        return Ok(loaded);
    }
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

    // Parallel read + zstd inflate + JSON parse across all unchanged files.
    // `par_iter().map().collect::<Vec<_>>()` on a slice is an
    // `IndexedParallelIterator`, so `outcomes` preserves the exact input order
    // of `extractions` and yields deterministic diagnostic ordering.
    let outcomes: Vec<Option<(&str, Result<ReusedFileResolution, String>)>> = extractions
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

    for (file_path, result) in outcomes.into_iter().flatten() {
        match result {
            Ok(file) => {
                if resolver.dependencies_match(&file.index_deps) {
                    loaded.files.insert(file_path.to_string(), file);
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
            Ok(())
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

/// Bind the directory to `generation_id`, but only while that is still the
/// store's latest generation. A writer that committed after this build's own
/// commit leaves the blobs describing a generation that is no longer latest, so
/// the binding is removed rather than written and the reason is returned: a
/// missing binding is a refusal to reuse, never a pass.
pub fn bind_reuse_cache(dir: &Path, store: &Store, generation_id: u32) -> Result<(), String> {
    let path = reuse_binding_path(dir);
    let latest = store
        .latest_generation_identity()
        .map_err(|error| format!("could not read the latest generation: {error}"));
    let withdrawn = match latest {
        Ok(Some((id, created_at))) if id == generation_id => {
            let bytes = serde_json::to_vec(&serde_json::json!({
                "generation_id": id,
                "created_at_bits": created_at.to_bits(),
                // Human-readable only; never compared.
                "created_at": created_at,
            }))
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
) -> Result<ReusedFileResolution, String> {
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
    Ok(parsed)
}

pub fn reuse_must_fall_back(
    reused_any: bool,
    saved: Option<&ResolutionBudgetUsage>,
    outcome: &ResolveReuse,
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
    if !outcome.result.budget_gaps().is_empty() {
        return true;
    }
    saved.visits.saturating_add(outcome.budget.visits) > limits.candidate_visits
        || saved
            .retained_bytes
            .saturating_add(outcome.budget.retained_bytes)
            > limits.retained_candidate_bytes
        || saved
            .evidence_bytes
            .saturating_add(outcome.budget.evidence_bytes)
            > limits.ambiguity_evidence_bytes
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
    let failures: Vec<String> = entries
        .par_iter()
        .filter_map(|(file_path, file)| write_reuse_blob(&dir, file_path, file).err())
        .collect();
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
    bind_reuse_cache(&dir, store, generation_id)?;
    remove_old_reuse_epochs(repo).map_err(|error| {
        format!(
            "the current reuse cache was written, but an older epoch could not be removed: {error}"
        )
    })?;
    Ok(())
}

fn write_reuse_blob(
    dir: &Path,
    file_path: &str,
    file: &ReusedFileResolution,
) -> Result<(), String> {
    let json = serde_json::to_string(file)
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
    write_atomic(&reuse_blob_path(dir, file_path), &frame)
        .map_err(|error| format!("{file_path}: {error}"))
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

fn remove_old_reuse_epochs(repo: &Path) -> std::io::Result<()> {
    let state = devmap_extract::paths::state_dir(repo);
    // Every other `resolution-reuse-*` directory goes: another epoch's, and
    // another encoding's (the plain-JSON `resolution-reuse-<epoch>` included).
    let current = resolution_reuse_dir_name();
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
        if name.starts_with("resolution-reuse-") && name != current && entry.path().is_dir() {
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
}
