//! Compact binary snapshot serialization and delta-index metadata for [`Resolver`].
//!
//! Persists the populated symbol, type, scope, and bucket-fingerprint state of
//! a [`Resolver`] so subsequent incremental builds can load it in milliseconds,
//! apply file-scoped delta updates via [`Resolver::update_extractions_delta`],
//! and avoid re-extracting or re-indexing unchanged files.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::deps::{self, BucketSet, TableId, TrackedMap, TrackedVec};
use super::{LangFamily, Resolver};

/// Format magic and version header for serialized [`Resolver`] snapshots.
/// Bump this whenever any serialized field or semantic invariant changes.
const RESOLVER_SNAPSHOT_MAGIC: &[u8; 8] = b"DMRSLV02";

/// Per-file index metadata recorded during [`Resolver::index_extractions`] and
/// maintained by [`Resolver::update_extractions_delta`].
///
/// Tracks:
/// 1. `language` / `family` and `global_surface_hash` — if a changed file
///    mutates any cross-file global table (reexports, heritage/supertypes,
///    Rust globs/macros/mod-graph/deref/blanket/slice_impls/aliased, Python
///    dynamic `__all__`/star-imports, Go model, Svelte store types, structural
///    types, seam targets, parse-loss state, etc.), `update_extractions_delta`
///    returns `DeltaIndexOutcome::FallbackRequired` cleanly.
/// 2. The exact keys this file contributed to shared (non-file-keyed) tables so
///    those contributions can be removed in O(symbols_in_file) time without
///    scanning the whole corpus.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct FileIndexMeta {
    pub(super) language: String,
    pub(super) global_surface_hash: u64,
    /// Hash of this file's exported symbol names (for glob-reexport target check).
    pub(super) exported_names_hash: u64,
    /// Keys inserted into `symbol_index` by this file (both bare and qualified names).
    pub(super) symbol_index_keys: Vec<String>,
    /// Keys inserted into `selector_symbols` by this file.
    pub(super) selector_keys: Vec<String>,
    /// Keys inserted into `entry_names` by this file.
    pub(super) entry_name_keys: Vec<String>,
    /// Keys inserted into `type_methods` by this file.
    pub(super) type_method_keys: Vec<(LangFamily, String, String)>,
    /// Keys inserted into `type_fields` by this file.
    pub(super) type_field_keys: Vec<(LangFamily, String, String)>,
    /// Keys inserted into `go_package_symbols` by this file.
    pub(super) go_package_symbol_keys: Vec<(String, String, String)>,
    /// Keys inserted into `go_package_methods` by this file.
    pub(super) go_package_method_keys: Vec<(String, String, String)>,
    /// Keys inserted into `inert_values` by this file.
    pub(super) inert_value_keys: Vec<String>,
}

/// Outcome of [`Resolver::update_extractions_delta`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeltaIndexOutcome {
    /// Delta update succeeded in place; only the returned bucket IDs changed
    /// their fingerprints relative to the previous snapshot.
    Applied {
        /// Bucket IDs whose fingerprint changed (including whole-table buckets
        /// for tables that mutated). Any cached file whose recorded dependency
        /// list intersects this set must be re-resolved.
        mutated_buckets: BTreeSet<u64>,
        /// Whether `inert_values` changed (signals incremental post-pass).
        inert_values_changed: bool,
    },
    /// A cross-file global table, unsupported language, or structural path
    /// invariant mutated; caller must fall back cleanly to full
    /// `index_extractions`.
    FallbackRequired(String),
}

// Serde `default` helpers for skipped manifest/ephemeral fields so their
// `TableId`s remain exact after deserialization.
pub(super) fn default_rust_manifest_crates() -> TrackedVec<devmap_extract::RustCrateManifest> {
    TrackedVec::new(TableId::RustManifestCrates)
}
pub(super) fn default_python_manifest_roots(
) -> TrackedVec<devmap_extract::pyproject::PythonSourceRoots> {
    TrackedVec::new(TableId::PythonManifestRoots)
}
pub(super) fn default_swift_targets() -> TrackedVec<devmap_extract::SwiftTarget> {
    TrackedVec::new(TableId::SwiftTargets)
}
pub(super) fn default_go_modules() -> TrackedVec<devmap_extract::GoModule> {
    TrackedVec::new(TableId::GoModules)
}
pub(super) fn default_ts_projects() -> TrackedVec<devmap_extract::tsconfig::TsProject> {
    TrackedVec::new(TableId::TsProjects)
}
pub(super) fn default_ts_workspaces() -> TrackedVec<devmap_extract::workspaces::WorkspacePackage> {
    TrackedVec::new(TableId::TsWorkspaces)
}
pub(super) fn default_csharp_projects() -> TrackedVec<devmap_extract::CSharpProjectManifest> {
    TrackedVec::new(TableId::CSharpProjects)
}
pub(super) fn default_gradle_module_dirs() -> TrackedVec<String> {
    TrackedVec::new(TableId::GradleModuleDirs)
}
pub(super) fn default_composer_manifests() -> TrackedVec<devmap_extract::composer::ComposerManifest>
{
    TrackedVec::new(TableId::ComposerManifests)
}
pub(super) fn default_contracts() -> TrackedVec<devmap_extract::ContractArtifact> {
    TrackedVec::new(TableId::Contracts)
}
pub(super) fn default_rust_interim_files() -> TrackedMap<String, &'static str> {
    TrackedMap::new(TableId::RustInterimFiles)
}
pub(super) fn default_disabled_rungs() -> BTreeSet<String> {
    Resolver::rungs_disabled_by_env()
}

impl Resolver {
    /// Compute a deterministic 64-bit fingerprint of the currently indexed
    /// project manifests.
    pub(super) fn compute_current_manifests_fingerprint(&self) -> u64 {
        let mut h = deps::DetHasher::new();
        deps::fingerprint_debug(&self.go_modules, &mut h);
        deps::fingerprint_debug(&self.rust_manifest_crates, &mut h);
        deps::fingerprint_debug(&self.python_manifest_roots, &mut h);
        deps::fingerprint_debug(&self.swift_targets, &mut h);
        deps::fingerprint_debug(&self.gradle_module_dirs, &mut h);
        deps::fingerprint_debug(&self.composer_manifests, &mut h);
        deps::fingerprint_debug(&self.contracts, &mut h);
        deps::fingerprint_debug(&self.ts_projects, &mut h);
        deps::fingerprint_debug(&self.ts_workspaces, &mut h);
        deps::fingerprint_debug(&self.csharp_projects, &mut h);
        deps::fingerprint_debug(&self.workspace_binaries, &mut h);
        deps::fingerprint_debug(&self.asset_bundles, &mut h);
        h.finish_non_zero()
    }

    /// Returns `true` when this resolver holds a complete, non-degraded index
    /// eligible for snapshotting.
    pub fn can_snapshot(&self) -> bool {
        self.fingerprints_built
            && self.disabled_rungs.is_empty()
            && self.rust_interim_files.as_untracked().is_empty()
    }

    /// Stream-serialize this resolver's indexed state and bucket fingerprints
    /// directly to `writer` without allocating an intermediate full buffer.
    pub fn write_snapshot<W: std::io::Write>(&self, mut writer: W) -> Result<(), String> {
        if !self.can_snapshot() {
            return Err("resolver is not eligible for snapshotting".to_string());
        }
        super::bincodec::write_sidecar_header(&mut writer, RESOLVER_SNAPSHOT_MAGIC)?;
        super::bincodec::to_writer(writer, self).map_err(|e| e.to_string())
    }

    /// Stream-deserialize a [`Resolver`] from `reader`, re-attach `manifests`,
    /// and verify the manifest fingerprint matches.
    pub fn read_snapshot<R: std::io::Read>(
        mut reader: R,
        manifests: &devmap_extract::ProjectManifests,
    ) -> Result<Self, String> {
        super::bincodec::verify_sidecar_header(&mut reader, RESOLVER_SNAPSHOT_MAGIC)?;
        let mut resolver: Self = super::bincodec::from_reader(reader)
            .map_err(|e| format!("resolver snapshot decode failed: {e}"))?;
        let expected_fp = resolver.manifests_fingerprint;
        let was_built = resolver.fingerprints_built;
        resolver.fingerprints_built = false;
        resolver.index_project_manifests(manifests);
        if resolver.manifests_fingerprint != expected_fp {
            return Err("project manifests changed since resolver snapshot".to_string());
        }
        if resolver.go_modules.is_empty() {
            if let Some(prefix) = resolver.synthetic_go_module_prefix.clone() {
                resolver.go_modules.replace(vec![devmap_extract::GoModule {
                    prefix,
                    dir: String::new(),
                    replaces: Vec::new(),
                }]);
            }
        }
        resolver.fingerprints_built = was_built;
        // Rehydrate skipped lazy caches.
        resolver.go_model.rehydrate_caches();
        resolver.disabled_rungs = Self::rungs_disabled_by_env();
        if !resolver.disabled_rungs.is_empty() {
            return Err("disabled rungs active; snapshot cannot be used".to_string());
        }
        Ok(resolver)
    }

    /// Serialize this resolver's indexed state and bucket fingerprints into a
    /// compact binary byte buffer (uncompressed; caller applies zstd).
    pub fn to_snapshot_bytes(&self) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        self.write_snapshot(&mut out)?;
        Ok(out)
    }

    /// Deserialize a [`Resolver`] from bytes produced by [`Self::to_snapshot_bytes`],
    /// re-attach the current `manifests`, and verify the manifest fingerprint matches.
    ///
    /// Returns `Err` on format mismatch, corruption, or manifest drift so the
    /// caller falls back cleanly to full `index_extractions`.
    pub fn from_snapshot_bytes(
        bytes: &[u8],
        manifests: &devmap_extract::ProjectManifests,
    ) -> Result<Self, String> {
        Self::read_snapshot(bytes, manifests)
    }

    /// Number of indexed files currently tracked by this resolver.
    pub fn indexed_file_count(&self) -> usize {
        self.file_symbols.as_untracked().len()
    }

    /// Returns `true` if `path` is currently present in the indexed file set.
    pub fn has_indexed_file(&self, path: &str) -> bool {
        self.file_symbols.as_untracked().contains_key(path)
    }

    /// Returns the current `inert_values` set (used by incremental post-passes).
    pub fn inert_values_snapshot(&self) -> &BTreeSet<String> {
        self.inert_values.as_untracked()
    }

    /// Helper for tests: return all current bucket fingerprints as a sorted map.
    #[cfg(all(test, feature = "parse"))]
    pub(super) fn bucket_fingerprints_sorted(&self) -> std::collections::BTreeMap<u64, u64> {
        self.bucket_fingerprints
            .iter()
            .map(|(&k, &v)| (k, v))
            .collect()
    }

    /// Helper: collect mutated bucket set into a sorted `BTreeSet<u64>`.
    pub(super) fn into_sorted_buckets(mutated: BucketSet) -> BTreeSet<u64> {
        mutated.into_iter().collect()
    }
}
