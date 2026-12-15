//! On-demand query-time hydration of symbol access modes (`read`, `write`,
//! `read_write`, `unrecorded`) from `file_payloads.extraction_json` and
//! `delta_files.extraction_json`.
//!
//! Edge tables (`edge_rows`, `generation_edges`, `delta_edges`) and the CSR
//! sidecar (`base.sqlite.csr`) remain completely unchanged. Only queries that
//! explicitly ask for access semantics load and decompress the distinct source
//! files' `extraction_json` payloads, subject to a bounded file-hydration
//! budget.

mod filter;

// Edge-level access-mode filtering (`access_modes` on dependencies, impact
// and neighbors) lives in `filter`; it classifies resolved edges with
// `devmap_resolve::model::AccessMode`, while the hydration below reads the
// extractor's `devmap_extract::model::AccessMode` from stored payloads.
pub use filter::{classify_edge, narrow, parse_access_modes, unrecorded_reason, AccessAccounting};

use std::collections::{BTreeSet, HashMap, HashSet};

use devmap_extract::model::{AccessMode, ExtractedReference, Extraction, ReferenceKind};
use devmap_store::StoredEdge;
use serde::{Deserialize, Serialize};

use crate::engine::traversal::node_id_of;

/// Default maximum number of distinct source files whose `extraction_json`
/// payload will be decompressed during a single access hydration query.
pub const DEFAULT_HYDRATION_FILE_BUDGET: usize = 64;

/// String label used when an edge's access mode is `None` (`unrecorded`).
pub const UNRECORDED_ACCESS_LABEL: &str = "unrecorded";

/// Human-readable label for an optional [`AccessMode`].
pub const fn access_mode_label(mode: Option<AccessMode>) -> &'static str {
    match mode {
        Some(m) => m.as_str(),
        None => UNRECORDED_ACCESS_LABEL,
    }
}

/// Direction of an access hydration query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessDirection {
    /// Outgoing `References` edges from a function/symbol to the symbols it accesses.
    Forward,
    /// Incoming `References` edges from referencing functions/symbols to a target field/symbol.
    Reverse,
}

/// Configuration for an access hydration query.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccessQueryOptions {
    /// Minimum edge confidence in `[0.0, 1.0]`.
    pub min_confidence: f32,
    /// Maximum number of distinct source files whose `extraction_json` may be
    /// loaded during this query. Distinct source files beyond this budget are
    /// skipped, counted in `truncated_files`, and their edges are surfaced as
    /// `unrecorded` (`None`) and counted in `unrecorded_sites`.
    pub max_hydrated_files: usize,
    /// Optional filter to retain only edges matching a specific [`AccessMode`].
    /// `unrecorded_sites` and `truncated_files` are still computed across all
    /// matched edges so callers always see whether unhydrated sites exist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode_filter: Option<AccessMode>,
}

impl Default for AccessQueryOptions {
    fn default() -> Self {
        Self {
            min_confidence: 0.0,
            max_hydrated_files: DEFAULT_HYDRATION_FILE_BUDGET,
            mode_filter: None,
        }
    }
}

/// A resolved `References` edge hydrated with optional access semantics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HydratedAccessEdge {
    pub source_file: String,
    pub target_file: String,
    pub source_symbol: String,
    pub target_symbol: String,
    pub confidence: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<String>,
    /// Hydrated access mode, or `None` when unrecorded (missing `access_mode`,
    /// pre-feature payload, ambiguous receiver match, or file-budget truncation).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_mode: Option<AccessMode>,
    /// Explicit label: `"read"`, `"write"`, `"read_write"`, or `"unrecorded"`.
    pub access_label: String,
}

/// Result envelope for forward and reverse access hydration queries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccessHydrationReport {
    pub target: String,
    pub direction: AccessDirection,
    pub edges: Vec<HydratedAccessEdge>,
    /// Number of distinct source files whose `extraction_json` was loaded.
    pub hydrated_files: usize,
    /// Number of distinct source files skipped due to `max_hydrated_files`.
    pub truncated_files: usize,
    /// `true` whenever `truncated_files > 0`.
    pub truncated: bool,
    /// Number of matched `References` edges whose hydrated mode is `None`
    /// (`unrecorded`), including pre-feature payloads, ambiguous matches, and
    /// edges from budget-truncated files.
    pub unrecorded_sites: usize,
}

/// Split a qualified `target_symbol` into `(bare_name, optional_owner)`.
///
/// Examples:
/// - `("src/state.rs", "src/state.rs::Counter.count")` -> `("count", Some("Counter"))`
/// - `("src/state.rs", "src/state.rs::Counter::count")` -> `("count", Some("Counter"))`
/// - `("src/state.rs", "src/state.rs::GLOBAL_FLAG")` -> `("GLOBAL_FLAG", None)`
/// - `("", "Counter.count")` -> `("count", Some("Counter"))`
fn parse_target_symbol<'a>(
    target_file: &str,
    target_symbol: &'a str,
) -> (&'a str, Option<&'a str>) {
    let tail = if !target_file.is_empty() {
        target_symbol
            .strip_prefix(target_file)
            .and_then(|rest| rest.strip_prefix("::"))
            .unwrap_or(target_symbol)
    } else {
        target_symbol
    };

    let dot_pos = tail.rfind('.');
    let colon_pos = tail.rfind("::");
    match (dot_pos, colon_pos) {
        (Some(d), Some(c)) if d > c => {
            let owner = &tail[..d];
            let name = &tail[d + 1..];
            (name, (!owner.is_empty()).then_some(owner))
        }
        (_, Some(c)) => {
            let owner = &tail[..c];
            let name = &tail[c + 2..];
            (name, (!owner.is_empty()).then_some(owner))
        }
        (Some(d), None) => {
            let owner = &tail[..d];
            let name = &tail[d + 1..];
            (name, (!owner.is_empty()).then_some(owner))
        }
        (None, None) => (tail, None),
    }
}

fn enclosing_matches(
    reference: &ExtractedReference,
    extraction: &Extraction,
    edge: &StoredEdge,
) -> bool {
    let ref_enclosing = reference
        .enclosing_symbol
        .as_deref()
        .unwrap_or(&extraction.file_path);
    if ref_enclosing == edge.source_symbol {
        return true;
    }
    if !edge.source_file.is_empty()
        && node_id_of(&edge.source_file, ref_enclosing) == edge.source_symbol
    {
        return true;
    }
    if !extraction.file_path.is_empty()
        && node_id_of(&extraction.file_path, ref_enclosing) == edge.source_symbol
    {
        return true;
    }
    false
}

fn receiver_matches_owner(receiver: &str, owner: &str) -> bool {
    let owner_tail = owner
        .rsplit("::")
        .next()
        .unwrap_or(owner)
        .rsplit('.')
        .next()
        .unwrap_or(owner);
    receiver == owner
        || receiver == owner_tail
        || receiver
            .strip_suffix(owner_tail)
            .is_some_and(|prefix| prefix.ends_with("::") || prefix.ends_with('.'))
}

fn aggregate_modes<'a>(
    refs: impl IntoIterator<Item = &'a ExtractedReference>,
) -> Option<AccessMode> {
    let mut combined: Option<AccessMode> = None;
    for r in refs {
        if let Some(mode) = r.access_mode {
            combined = Some(match combined {
                Some(existing) => existing.merge(mode),
                None => mode,
            });
        }
    }
    combined
}

/// Hydrate a single resolved `References` [`StoredEdge`] against its source
/// file's [`Extraction`] by joining on `(enclosing_symbol, reference_name, receiver)`.
///
/// - Multiple accesses to the same target through the same unambiguous receiver
///   (e.g., a read and a write to `self.count` inside one function) aggregate
///   via [`AccessMode::merge`] to [`AccessMode::ReadWrite`].
/// - Missing `access_mode`, pre-feature cached payloads, non-`References` edges,
///   or ambiguous multi-receiver matches return `None` (`unrecorded`), never
///   [`AccessMode::Read`].
pub fn hydrate_reference_edge(edge: &StoredEdge, extraction: &Extraction) -> Option<AccessMode> {
    if edge.edge_kind != "References" {
        return None;
    }
    let (target_name, target_owner) = parse_target_symbol(&edge.target_file, &edge.target_symbol);
    if target_name.is_empty() {
        return None;
    }

    let mut candidates: Vec<&ExtractedReference> = extraction
        .references
        .iter()
        .filter(|r| {
            !matches!(
                r.kind,
                ReferenceKind::Type
                    | ReferenceKind::TypeQualifier
                    | ReferenceKind::Heritage
                    | ReferenceKind::HeritageInterface
            ) && r.name == target_name
                && enclosing_matches(r, extraction, edge)
        })
        .collect();

    if candidates.is_empty() {
        return None;
    }

    // Narrow between member references (`receiver_expr.is_some()`) and bare
    // references (`receiver_expr.is_none()`) based on whether the target symbol
    // has an owner/container qualifier.
    if target_owner.is_some() {
        if candidates.iter().any(|r| r.receiver_expr.is_some()) {
            candidates.retain(|r| r.receiver_expr.is_some());
        }
    } else if candidates.iter().any(|r| r.receiver_expr.is_none()) {
        candidates.retain(|r| r.receiver_expr.is_none());
    }

    let distinct_receivers: HashSet<Option<&str>> = candidates
        .iter()
        .map(|r| r.receiver_expr.as_deref())
        .collect();

    if distinct_receivers.len() == 1 {
        return aggregate_modes(candidates);
    }

    // Multiple distinct receivers in the same enclosing symbol: attempt
    // deterministic owner-based disambiguation; if any ambiguity remains,
    // fail closed to `None` (`unrecorded`).
    let owner = target_owner?;

    // 1. Direct static/qualifier receiver match (e.g., `Counter.count` vs `Other.count`).
    let direct_matches: Vec<&ExtractedReference> = candidates
        .iter()
        .copied()
        .filter(|r| {
            r.receiver_expr
                .as_deref()
                .is_some_and(|recv| receiver_matches_owner(recv, owner))
        })
        .collect();
    if !direct_matches.is_empty() {
        return aggregate_modes(direct_matches);
    }

    // 2. Scoped type-annotation disambiguation: map local variable names to
    //    their declared type names in this enclosing symbol.
    let mut local_types: HashMap<&str, HashSet<&str>> = HashMap::new();
    for r in &extraction.references {
        if r.kind == ReferenceKind::Type && enclosing_matches(r, extraction, edge) {
            if let Some(binding) = r.assigned_to.as_deref() {
                local_types.entry(binding).or_default().insert(&r.name);
            }
        }
    }

    let owner_tail = owner
        .rsplit("::")
        .next()
        .unwrap_or(owner)
        .rsplit('.')
        .next()
        .unwrap_or(owner);

    let mut owner_matched: Vec<&ExtractedReference> = Vec::new();
    let mut has_unknown_other = false;
    for r in &candidates {
        let Some(recv) = r.receiver_expr.as_deref() else {
            has_unknown_other = true;
            continue;
        };
        if let Some(types) = local_types.get(recv) {
            if types.contains(owner_tail) || types.contains(owner) {
                owner_matched.push(r);
            }
        } else {
            has_unknown_other = true;
        }
    }

    if !owner_matched.is_empty() && !has_unknown_other {
        return aggregate_modes(owner_matched);
    }

    // Ambiguous reference match across multiple receivers -> unrecorded (`None`).
    None
}

/// Hydrate a collection of resolved `References` edges by loading each distinct
/// source file's `extraction_json` at most once up to `options.max_hydrated_files`.
pub fn hydrate_access_edges<F>(
    target: &str,
    direction: AccessDirection,
    mut edges: Vec<StoredEdge>,
    options: &AccessQueryOptions,
    mut load_extraction: F,
) -> anyhow::Result<AccessHydrationReport>
where
    F: FnMut(&str) -> anyhow::Result<Option<Extraction>>,
{
    edges.retain(|e| e.edge_kind == "References");
    edges.sort_by(|a, b| {
        a.source_file
            .cmp(&b.source_file)
            .then_with(|| a.source_symbol.cmp(&b.source_symbol))
            .then_with(|| a.target_file.cmp(&b.target_file))
            .then_with(|| a.target_symbol.cmp(&b.target_symbol))
            .then_with(|| b.confidence.total_cmp(&a.confidence))
    });

    // Deduplicate edges on `(source_file, target_file, source_symbol, target_symbol)`,
    // preserving the highest-confidence row.
    let mut deduped: Vec<StoredEdge> = Vec::with_capacity(edges.len());
    for edge in edges {
        let same_as_prev = deduped.last().is_some_and(|prev| {
            prev.source_file == edge.source_file
                && prev.target_file == edge.target_file
                && prev.source_symbol == edge.source_symbol
                && prev.target_symbol == edge.target_symbol
        });
        if !same_as_prev {
            deduped.push(edge);
        }
    }

    let mut cache: HashMap<String, Option<Extraction>> = HashMap::new();
    let mut skipped_files: BTreeSet<String> = BTreeSet::new();
    let mut hydrated_files = 0usize;
    let mut unrecorded_sites = 0usize;
    let mut hydrated_edges = Vec::with_capacity(deduped.len());

    for edge in deduped {
        let extraction_opt: Option<&Extraction> = if cache.contains_key(&edge.source_file) {
            cache.get(&edge.source_file).and_then(|v| v.as_ref())
        } else if hydrated_files < options.max_hydrated_files {
            let loaded = load_extraction(&edge.source_file)?;
            hydrated_files += 1;
            cache.insert(edge.source_file.clone(), loaded);
            cache.get(&edge.source_file).and_then(|v| v.as_ref())
        } else {
            skipped_files.insert(edge.source_file.clone());
            None
        };

        let access_mode = extraction_opt.and_then(|ext| hydrate_reference_edge(&edge, ext));
        if access_mode.is_none() {
            unrecorded_sites += 1;
        }

        if let Some(wanted) = options.mode_filter {
            if access_mode != Some(wanted) {
                continue;
            }
        }

        hydrated_edges.push(HydratedAccessEdge {
            source_file: edge.source_file,
            target_file: edge.target_file,
            source_symbol: edge.source_symbol,
            target_symbol: edge.target_symbol,
            confidence: edge.confidence,
            resolution: edge.resolution,
            access_mode,
            access_label: access_mode_label(access_mode).to_string(),
        });
    }

    let truncated_files = skipped_files.len();
    Ok(AccessHydrationReport {
        target: target.to_string(),
        direction,
        edges: hydrated_edges,
        hydrated_files,
        truncated_files,
        truncated: truncated_files > 0,
        unrecorded_sites,
    })
}

/// Whether `symbol` matches a query `target` (exact match or qualified suffix
/// after `::` or `.`).
pub(crate) fn symbol_matches_target(symbol: &str, target: &str) -> bool {
    if symbol == target {
        return true;
    }
    symbol
        .strip_suffix(target)
        .is_some_and(|prefix| prefix.ends_with("::") || prefix.ends_with('.'))
}
