//! Precomputed per-generation scoped attribution buckets stored in
//! `generation_scoped_attribution_buckets` (schema v43).
//!
//! Each unattributed call site (classes in [`devmap_resolve::UNATTRIBUTED_LABELS`],
//! excluding explained classes and receiver calls whose method name no live
//! symbol carries) is bucketed deterministically by `(scope_kind, scope_id, callee_name)`:
//! - `scope_kind = 'file'`: `source_file` (for non-exported same-file callers and
//!   importing-file probes)
//! - `scope_kind = 'package'`: owning `package_id` from `PackageManifestSet`
//! - `scope_kind = 'lang'`: `LangFamily::scope_id()` fallback for files outside
//!   any indexed package manifest
//!
//! Each bucket stores at most [`crate::SUMMARY_UNATTRIBUTED_SITES_PER_KEY`]
//! deterministically ordered sample sites plus an exact `overflow_count`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use devmap_resolve::{LangFamily, UnresolvedReference};
use serde::{Deserialize, Serialize};

use crate::summary_snapshot::SUMMARY_UNATTRIBUTED_SITES_PER_KEY;

/// Scope granularity for a precomputed attribution bucket row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AttributionScopeKind {
    File,
    Package,
    Lang,
}

impl AttributionScopeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Package => "package",
            Self::Lang => "lang",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "file" => Some(Self::File),
            "package" => Some(Self::Package),
            "lang" => Some(Self::Lang),
            _ => None,
        }
    }
}

/// Lookup key for one row in `generation_scoped_attribution_buckets`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScopedBucketKey {
    pub scope_kind: AttributionScopeKind,
    pub scope_id: String,
    pub callee_name: String,
}

impl ScopedBucketKey {
    pub fn new(
        scope_kind: AttributionScopeKind,
        scope_id: impl Into<String>,
        callee_name: impl Into<String>,
    ) -> Self {
        Self {
            scope_kind,
            scope_id: scope_id.into(),
            callee_name: callee_name.into(),
        }
    }
}

/// One bounded sample site persisted inside `sites_json`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ScopedAttributionSite {
    pub source_file: String,
    pub source_symbol: String,
    pub callee_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receiver: Option<String>,
    pub classification: String,
}

/// One precomputed attribution bucket: bounded sample sites plus exact overflow.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ScopedAttributionBucket {
    pub sites: Vec<ScopedAttributionSite>,
    pub overflow_count: u32,
}

impl ScopedAttributionBucket {
    pub fn is_truncated(&self) -> bool {
        self.overflow_count > 0
    }
}

/// In-memory per-generation index loaded once from
/// `generation_scoped_attribution_buckets`.
#[derive(Debug, Clone)]
pub struct ScopedAttributionIndex {
    generation_id: u32,
    buckets: HashMap<ScopedBucketKey, ScopedAttributionBucket>,
    /// Outer (`Package` / `Lang`) bucket keys grouped by `callee_name` so
    /// `unresolved_namesakes_many` can count `other_language_sites` in O(1)
    /// memory without touching SQLite.
    outer_by_callee: HashMap<String, Vec<ScopedBucketKey>>,
}

impl ScopedAttributionIndex {
    pub fn new(
        generation_id: u32,
        buckets: HashMap<ScopedBucketKey, ScopedAttributionBucket>,
    ) -> Self {
        let mut outer_by_callee: HashMap<String, Vec<ScopedBucketKey>> = HashMap::new();
        for key in buckets.keys() {
            if key.scope_kind != AttributionScopeKind::File {
                outer_by_callee
                    .entry(key.callee_name.clone())
                    .or_default()
                    .push(key.clone());
            }
        }
        Self {
            generation_id,
            buckets,
            outer_by_callee,
        }
    }

    pub fn generation_id(&self) -> u32 {
        self.generation_id
    }

    pub fn len(&self) -> usize {
        self.buckets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buckets.is_empty()
    }

    pub fn get(
        &self,
        scope_kind: AttributionScopeKind,
        scope_id: &str,
        callee_name: &str,
    ) -> Option<&ScopedAttributionBucket> {
        let key = ScopedBucketKey {
            scope_kind,
            scope_id: scope_id.to_string(),
            callee_name: callee_name.to_string(),
        };
        self.buckets.get(&key)
    }

    /// Iterate all non-file (`Package` and `Lang`) buckets for `callee_name`.
    pub fn outer_buckets_for_callee(
        &self,
        callee_name: &str,
    ) -> impl Iterator<Item = (&ScopedBucketKey, &ScopedAttributionBucket)> {
        self.outer_by_callee
            .get(callee_name)
            .into_iter()
            .flat_map(move |keys| {
                keys.iter()
                    .filter_map(move |k| self.buckets.get(k).map(|b| (k, b)))
            })
    }

    pub fn iter(&self) -> impl Iterator<Item = (&ScopedBucketKey, &ScopedAttributionBucket)> {
        self.buckets.iter()
    }
}

/// Maintains at most `SUMMARY_UNATTRIBUTED_SITES_PER_KEY` site indices sorted by
/// `(source_file, source_symbol, ord)` plus an exact `overflow_count`.
#[derive(Default)]
struct BoundedBucketBuilder {
    indices: Vec<usize>,
    overflow_count: u32,
}

impl BoundedBucketBuilder {
    fn push(&mut self, ord: usize, unresolved: &[UnresolvedReference]) {
        let key_of = |idx: usize| {
            let item = &unresolved[idx];
            (item.source_file.as_str(), item.source_symbol.as_str(), idx)
        };
        let new_key = key_of(ord);
        if self.indices.len() == SUMMARY_UNATTRIBUTED_SITES_PER_KEY {
            self.overflow_count = self.overflow_count.saturating_add(1);
            if let Some(&last) = self.indices.last() {
                if new_key >= key_of(last) {
                    return;
                }
            }
            let pos = self
                .indices
                .binary_search_by(|&existing| key_of(existing).cmp(&new_key))
                .unwrap_or_else(|p| p);
            if pos < SUMMARY_UNATTRIBUTED_SITES_PER_KEY {
                self.indices.insert(pos, ord);
                self.indices.truncate(SUMMARY_UNATTRIBUTED_SITES_PER_KEY);
            }
        } else {
            let pos = self
                .indices
                .binary_search_by(|&existing| key_of(existing).cmp(&new_key))
                .unwrap_or_else(|p| p);
            self.indices.insert(pos, ord);
        }
    }

    fn finish(self, unresolved: &[UnresolvedReference]) -> ScopedAttributionBucket {
        let sites = self
            .indices
            .into_iter()
            .map(|ord| {
                let u = &unresolved[ord];
                ScopedAttributionSite {
                    source_file: u.source_file.clone(),
                    source_symbol: u.source_symbol.clone(),
                    callee_name: u.callee_name.clone(),
                    receiver: u.receiver.clone(),
                    classification: u.class.label().to_string(),
                }
            })
            .collect();
        ScopedAttributionBucket {
            sites,
            overflow_count: self.overflow_count,
        }
    }
}

/// Build deterministic scoped attribution buckets for a generation's unresolved
/// sites.
///
/// Only sites whose classification is in [`devmap_resolve::UNATTRIBUTED_LABELS`]
/// (i.e. `!u.class.is_explained()`) and that match a live symbol name when
/// receiver-qualified are included.
pub fn build_scoped_attribution_buckets(
    unresolved: &[UnresolvedReference],
    live_symbol_names: &HashSet<&str>,
    package_manifests: Option<&devmap_extract::PackageManifestSet>,
) -> BTreeMap<ScopedBucketKey, ScopedAttributionBucket> {
    let mut builders: BTreeMap<ScopedBucketKey, BoundedBucketBuilder> = BTreeMap::new();
    let mut file_scope_cache: HashMap<&str, (AttributionScopeKind, String)> = HashMap::new();

    for (ord, site) in unresolved.iter().enumerate() {
        if site.class.is_explained()
            || !devmap_resolve::UNATTRIBUTED_LABELS.contains(&site.class.label())
        {
            continue;
        }
        if site.receiver.is_some() && !live_symbol_names.contains(site.callee_name.as_str()) {
            continue;
        }

        // 1. File bucket for non-exported same-file callers and importing-file probes.
        builders
            .entry(ScopedBucketKey::new(
                AttributionScopeKind::File,
                site.source_file.as_str(),
                site.callee_name.as_str(),
            ))
            .or_default()
            .push(ord, unresolved);

        // 2. Package bucket if owned by a manifest package, otherwise language-family fallback.
        let (outer_kind, outer_id) = file_scope_cache
            .entry(site.source_file.as_str())
            .or_insert_with(|| {
                if let Some(pkg) = package_manifests.and_then(|m| m.owner_of(&site.source_file)) {
                    (AttributionScopeKind::Package, pkg.package_id.clone())
                } else {
                    let family = LangFamily::from_lang(devmap_extract::languages::detect_language(
                        Path::new(&site.source_file),
                    ));
                    (AttributionScopeKind::Lang, family.scope_id().to_string())
                }
            });

        builders
            .entry(ScopedBucketKey::new(
                *outer_kind,
                outer_id.as_str(),
                site.callee_name.as_str(),
            ))
            .or_default()
            .push(ord, unresolved);
    }

    builders
        .into_iter()
        .map(|(k, b)| (k, b.finish(unresolved)))
        .collect()
}
