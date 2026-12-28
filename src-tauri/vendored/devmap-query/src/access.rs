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

use devmap_extract::model::{AccessMode, EdgeKind, ExtractedReference, Extraction, ReferenceKind};
use devmap_resolve::model::{AccessMode as ResolvedAccessMode, ResolvedEdge};
use devmap_store::StoredEdge;
use serde::{Deserialize, Serialize};

use crate::cancel::Cancel;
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
    source_file: &str,
    source_symbol: &str,
) -> bool {
    let ref_enclosing = reference
        .enclosing_symbol
        .as_deref()
        .unwrap_or(&extraction.file_path);
    if ref_enclosing == source_symbol {
        return true;
    }
    if !source_file.is_empty() && node_id_of(source_file, ref_enclosing) == source_symbol {
        return true;
    }
    if !extraction.file_path.is_empty()
        && node_id_of(&extraction.file_path, ref_enclosing) == source_symbol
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
///   or multi-receiver matches in which any receiver cannot be attributed to
///   the target's owner or to a different known type return `None` (`unrecorded`), never
///   [`AccessMode::Read`].
pub fn hydrate_reference_edge(edge: &StoredEdge, extraction: &Extraction) -> Option<AccessMode> {
    if edge.edge_kind != "References" {
        return None;
    }
    hydrate_reference_fields(
        &edge.source_file,
        &edge.source_symbol,
        &edge.target_file,
        &edge.target_symbol,
        extraction,
    )
}

/// The join behind [`hydrate_reference_edge`], over the four identity fields a
/// [`StoredEdge`] and a [`ResolvedEdge`] share. The caller has already checked
/// that the edge is a `References` edge.
fn hydrate_reference_fields(
    source_file: &str,
    source_symbol: &str,
    target_file: &str,
    target_symbol: &str,
    extraction: &Extraction,
) -> Option<AccessMode> {
    let (target_name, target_owner) = parse_target_symbol(target_file, target_symbol);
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
                && enclosing_matches(r, extraction, source_file, source_symbol)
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

    // Multiple distinct receivers in the same enclosing symbol: attribute each
    // one, either by name (`Counter.count`) or by its scoped type annotation
    // (`c.count` with `c: Counter`). Both spellings count together: a class
    // write beside an instance read is a read and a write of one field. A
    // receiver that is neither the owner nor a value of a different known type
    // fails the whole edge closed to `None` (`unrecorded`), because reporting
    // only the attributed half would hide the other access.
    let owner = target_owner?;

    // Local variable names to their declared type names in this symbol.
    let mut local_types: HashMap<&str, HashSet<&str>> = HashMap::new();
    for r in &extraction.references {
        if r.kind == ReferenceKind::Type
            && enclosing_matches(r, extraction, source_file, source_symbol)
        {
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
        if receiver_matches_owner(recv, owner) {
            owner_matched.push(r);
        } else if let Some(types) = local_types.get(recv) {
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

/// Stored extractions for one hydration pass: each distinct file is loaded at
/// most once, and at most `max_files` files are loaded at all.
struct ExtractionCache<F> {
    load: F,
    max_files: usize,
    loaded: HashMap<String, Option<Extraction>>,
    skipped: BTreeSet<String>,
}

impl<F> ExtractionCache<F>
where
    F: FnMut(&str) -> anyhow::Result<Option<Extraction>>,
{
    fn new(max_files: usize, load: F) -> Self {
        Self {
            load,
            max_files,
            loaded: HashMap::new(),
            skipped: BTreeSet::new(),
        }
    }

    /// The extraction stored for `path`, or `None` when none is stored or the
    /// file budget is spent. The second case is recorded in `skipped`.
    fn get(&mut self, path: &str) -> anyhow::Result<Option<&Extraction>> {
        if !self.loaded.contains_key(path) {
            if self.loaded.len() >= self.max_files {
                if !self.skipped.contains(path) {
                    self.skipped.insert(path.to_string());
                }
                return Ok(None);
            }
            let extraction = (self.load)(path)?;
            self.loaded.insert(path.to_string(), extraction);
        }
        Ok(self.loaded.get(path).and_then(Option::as_ref))
    }
}

/// The resolver's spelling of an extracted access mode.
const fn resolved_access_mode(mode: AccessMode) -> ResolvedAccessMode {
    match mode {
        AccessMode::Read => ResolvedAccessMode::Read,
        AccessMode::Write => ResolvedAccessMode::Write,
        AccessMode::ReadWrite => ResolvedAccessMode::ReadWrite,
    }
}

/// [`narrow`], after filling in the access mode of each `References` edge from
/// its source file's stored [`Extraction`].
///
/// Edge tables store no access mode, so a stored edge arrives here with none
/// and `narrow` alone would count every one of them as unrecorded.
///
/// With `access_modes` absent nothing is loaded and the edges come back as they
/// were. Otherwise files are loaded in the order `edges` first names them, so a
/// caller that may exceed `max_hydrated_files` puts the edges that matter most
/// first. An edge whose file was over budget, has no stored extraction, or does
/// not say how it accesses the target stays unrecorded.
///
/// The last value is the disclosure for a spent budget; the accounting is
/// marked truncated whenever it is present.
pub(crate) fn hydrate_and_narrow<F>(
    mut edges: Vec<ResolvedEdge>,
    access_modes: Option<&[ResolvedAccessMode]>,
    max_hydrated_files: usize,
    cancel: &Cancel,
    load_extraction: F,
) -> anyhow::Result<(Vec<ResolvedEdge>, Option<AccessAccounting>, Option<String>)>
where
    F: FnMut(&str) -> anyhow::Result<Option<Extraction>>,
{
    if access_modes.is_none() {
        return Ok((edges, None, None));
    }
    let mut extractions = ExtractionCache::new(max_hydrated_files, load_extraction);
    for edge in &mut edges {
        // Every edge, not every `CHECK_INTERVAL`th: one edge scans all of its
        // file's references, cached or not.
        cancel.check()?;
        if edge.edge_kind != EdgeKind::References || edge.access_mode.is_some() {
            continue;
        }
        let Some(extraction) = extractions.get(&edge.source_file)? else {
            continue;
        };
        edge.access_mode = hydrate_reference_fields(
            &edge.source_file,
            &edge.source_symbol,
            &edge.target_file,
            &edge.target_symbol,
            extraction,
        )
        .map(resolved_access_mode);
    }
    cancel.check()?;

    let skipped = extractions.skipped.len();
    let (kept, mut accounting) = narrow(edges, access_modes);
    if let Some(accounting) = accounting.as_mut() {
        accounting.truncated = skipped > 0;
    }
    let truncation_note = (skipped > 0).then(|| {
        format!(
            "access modes were not read for {skipped} source file(s) past the \
             {max_hydrated_files}-file hydration budget; their reference sites count as unrecorded"
        )
    });
    Ok((kept, accounting, truncation_note))
}

/// Hydrate a collection of resolved `References` edges by loading each distinct
/// source file's `extraction_json` at most once up to `options.max_hydrated_files`.
pub fn hydrate_access_edges<F>(
    target: &str,
    direction: AccessDirection,
    mut edges: Vec<StoredEdge>,
    options: &AccessQueryOptions,
    load_extraction: F,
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

    let mut extractions = ExtractionCache::new(options.max_hydrated_files, load_extraction);
    let mut unrecorded_sites = 0usize;
    let mut hydrated_edges = Vec::with_capacity(deduped.len());

    for edge in deduped {
        let access_mode = extractions
            .get(&edge.source_file)?
            .and_then(|ext| hydrate_reference_edge(&edge, ext));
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

    let truncated_files = extractions.skipped.len();
    Ok(AccessHydrationReport {
        target: target.to_string(),
        direction,
        edges: hydrated_edges,
        hydrated_files: extractions.loaded.len(),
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use devmap_resolve::model::Resolution;

    use super::*;
    use crate::cancel::QueryCancelled;

    fn reference_edge(source_file: &str, name: &str) -> ResolvedEdge {
        ResolvedEdge::resolved(
            source_file.to_string(),
            "src/state.rs".to_string(),
            format!("{source_file}::{name}"),
            "src/state.rs::State.count".to_string(),
            EdgeKind::References,
            Arc::new(Resolution::SameFile {
                target_symbol: "src/state.rs::State.count".to_string(),
                target_file: "src/state.rs".to_string(),
            }),
            None,
        )
    }

    /// An extraction with nothing in it, built without the parser so these
    /// tests also run with the `parse` feature off.
    fn empty_extraction(file_path: &str) -> Extraction {
        serde_json::from_value(serde_json::json!({
            "file_path": file_path,
            "language": "rust",
            "content_hash": 0,
            "engine": "ConfigScanner",
            "parse_outcome": "Clean",
            "symbols": [],
            "imports": [],
            "calls": [],
            "references": [],
            "routes": [],
            "literals": [],
            "diagnostics": [],
            "exports": []
        }))
        .unwrap()
    }

    /// A cancellation that lands after the last file load has no loader call
    /// left to notice it.
    #[test]
    fn cancellation_is_observed_on_cached_and_budget_skipped_edges() {
        for rest in ["src/a.rs", "src/b.rs"] {
            let edges = vec![
                reference_edge("src/a.rs", "first"),
                reference_edge(rest, "second"),
            ];
            let cancel = Cancel::new();
            let mut loads = 0;
            let error = hydrate_and_narrow(
                edges,
                Some(&[ResolvedAccessMode::Write]),
                1,
                &cancel,
                |path| {
                    loads += 1;
                    cancel.cancel();
                    Ok(Some(empty_extraction(path)))
                },
            )
            .expect_err("a cancelled hydration must not answer");
            assert!(error.downcast_ref::<QueryCancelled>().is_some());
            assert_eq!(loads, 1);
        }
    }

    #[test]
    fn an_absent_filter_loads_nothing() {
        let (edges, accounting, note) = hydrate_and_narrow(
            vec![reference_edge("src/a.rs", "first")],
            None,
            DEFAULT_HYDRATION_FILE_BUDGET,
            &Cancel::new(),
            |_| panic!("an unfiltered query must not decode an extraction"),
        )
        .unwrap();
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].access_mode, None);
        assert!(accounting.is_none() && note.is_none());
    }
}
