//! Incremental graph analysis for warm daemon workspace state.
//!
//! Updates dead-code reachability, resolution-rate counters, clone coverage,
//! god-node degrees, and file coupling for affected files and their
//! caller/callee neighborhoods without re-running whole-workspace analysis on
//! every edit. Falls back transparently to full `analyze_with_packages` /
//! `compute_precomputed_intel` whenever `--full` is requested, a manifest
//! changes, coverage/status degrades, global exemptions change, or a
//! cross-subsystem cycle invalidates the component boundary.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use devmap_extract::languages::{is_test_path, report_language};
use devmap_extract::model::{EdgeKind, Extraction, ExtractionEngine};
use devmap_extract::wiring::is_vendored_path;
use devmap_extract::PackageManifestSet;
use devmap_resolve::interned::{EdgeRef, ResolutionView, UnresolvedClassRef};
use devmap_resolve::model::{Resolution, ResolutionResult, ResolvedEdge, UnresolvedReference};

use crate::arch::{infer_subsystem, is_excluded_cycle_path, DEFAULT_SUBSYSTEM_MIN_CONFIDENCE};
use crate::bloat::SymbolSizeRecord;
use crate::clones::{clone_coverage, CloneCoverage};
use crate::dead_clusters::strongly_connected_components;
use crate::graph_intel::{
    compute_precomputed_intel, god_node_path_and_name, FileCouplingRecord, GodNode,
    PrecomputedGraphIntel,
};
use crate::liveness::{analyze_liveness_with_coverage, DiscoveryCoverage};
use crate::model::{AnalysisStatus, AnalysisSummary};
use crate::resolution_rate::{Permille, ResolutionRate, UnresolvedTaxonomy};

/// Maximum fraction of workspace files that may be affected before incremental
/// analysis falls back to full recomputation.
const MAX_INCREMENTAL_AFFECTED_DIVISOR: usize = 4;
/// Minimum absolute affected-file cap before falling back on small repos.
const MIN_INCREMENTAL_AFFECTED_CAP: usize = 32;

/// Why incremental analysis declined to patch the cached summary and fell back
/// to full-workspace recomputation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IncrementalFallbackReason {
    /// Caller explicitly requested `--full`.
    FullRequested,
    /// Project or package manifests changed since the cached generation.
    ManifestChanged,
    /// Previous or current analysis status / discovery coverage is non-clean.
    CoverageOrStatusChanged,
    /// Resolution hit a candidate budget gap.
    BudgetGapPresent,
    /// Too many files changed relative to the corpus size.
    TooManyAffectedFiles,
    /// A file was added or deleted, changing the corpus file universe.
    FileUniverseChanged,
    /// Global exemption inputs (C headers, Go interfaces/mentions, wiring,
    /// parse outcomes, or corpus-wide unresolved namesakes) changed.
    GlobalExemptionChanged,
    /// Cross-file or cross-subsystem edges changed in a way that crosses a
    /// subsystem boundary or cycle.
    CrossSubsystemBoundaryChanged,
    /// Affected connected component is too large to analyze incrementally.
    ComponentTooLarge,
}

/// Inputs required to incrementally update an [`AnalysisSummary`].
pub struct IncrementalAnalysisInput<'a, R = ResolutionResult> {
    pub prev_extractions: &'a [Extraction],
    pub prev_resolution: &'a ResolutionResult,
    pub prev_analysis: &'a AnalysisSummary,
    pub new_extractions: &'a [Extraction],
    pub new_resolution: &'a R,
    pub discovery: DiscoveryCoverage,
    pub packages: Option<&'a PackageManifestSet>,
    pub affected_files: &'a BTreeSet<String>,
    pub deleted_files: &'a BTreeSet<String>,
    pub full: bool,
    pub manifest_changed: bool,
}

/// Inputs required to incrementally update an [`AnalysisSummary`] using only
/// affected-file extractions and affected-file resolution slices plus stored
/// corpus counts, avoiding full-corpus reloads on the fast path.
pub struct ScopedIncrementalAnalysisInput<'a> {
    pub prev_extractions: &'a [Extraction],
    pub prev_resolution: &'a ResolutionResult,
    pub prev_analysis: &'a AnalysisSummary,
    pub new_extractions: &'a [Extraction],
    pub new_resolution: &'a ResolutionResult,
    pub total_files: usize,
    pub discovery: DiscoveryCoverage,
    pub affected_files: &'a BTreeSet<String>,
    pub deleted_files: &'a BTreeSet<String>,
    pub full: bool,
    pub manifest_changed: bool,
}

/// Result of [`analyze_incremental`].
#[derive(Debug, Clone)]
pub struct IncrementalAnalysisOutcome {
    pub summary: AnalysisSummary,
    /// `true` when the cached summary was updated incrementally; `false` when
    /// it fell back to full `analyze_with_packages`.
    pub incremental: bool,
    /// Reason for falling back when `incremental` is `false`.
    pub fallback_reason: Option<IncrementalFallbackReason>,
    /// `true` when `summary.communities` may have changed relative to
    /// `prev_analysis.communities` (used by incremental architecture updates).
    pub communities_changed: bool,
}

fn fallback_full<R: ResolutionView>(
    input: &IncrementalAnalysisInput<'_, R>,
    precomputed_clone_coverage: Option<CloneCoverage>,
    reason: IncrementalFallbackReason,
) -> IncrementalAnalysisOutcome {
    let summary = crate::analyze_with_packages_view(
        input.new_extractions,
        input.new_resolution,
        input.discovery.clone(),
        input.packages,
        precomputed_clone_coverage,
    );
    IncrementalAnalysisOutcome {
        summary,
        incremental: false,
        fallback_reason: Some(reason),
        communities_changed: true,
    }
}

fn permille(numerator: usize, denominator: usize) -> Permille {
    if denominator == 0 {
        return None;
    }
    Some(((numerator as u128 * 1000) / denominator as u128) as u32)
}

fn is_attribution(kind: EdgeKind) -> bool {
    !matches!(
        kind,
        EdgeKind::Contains | EdgeKind::Defines | EdgeKind::MemberOf
    )
}

fn is_grammar_read(ext: &Extraction) -> bool {
    matches!(
        ext.engine,
        ExtractionEngine::TreeSitter { .. } | ExtractionEngine::Notebook { .. }
    )
}

fn reported(ext: &Extraction) -> &str {
    report_language(&ext.file_path, &ext.language)
}

fn meets_metric_floor(edge: &ResolvedEdge) -> bool {
    devmap_extract::model::confidence_millis(edge.confidence.0) >= 400
}

fn is_metric_edge(edge: &ResolvedEdge) -> bool {
    matches!(edge.edge_kind, EdgeKind::Imports | EdgeKind::Calls) && meets_metric_floor(edge)
}

fn add_taxonomy(dst: &mut UnresolvedTaxonomy, src: &UnresolvedTaxonomy) {
    dst.builtin += src.builtin;
    dst.host_global += src.host_global;
    dst.local_binding += src.local_binding;
    dst.external += src.external;
    dst.uninferred_receiver += src.uninferred_receiver;
    dst.unresolved_member += src.unresolved_member;
    dst.no_namesake += src.no_namesake;
    dst.module_path += src.module_path;
    dst.unresolved += src.unresolved;
}

fn sub_taxonomy(dst: &mut UnresolvedTaxonomy, src: &UnresolvedTaxonomy) {
    dst.builtin = dst.builtin.saturating_sub(src.builtin);
    dst.host_global = dst.host_global.saturating_sub(src.host_global);
    dst.local_binding = dst.local_binding.saturating_sub(src.local_binding);
    dst.external = dst.external.saturating_sub(src.external);
    dst.uninferred_receiver = dst
        .uninferred_receiver
        .saturating_sub(src.uninferred_receiver);
    dst.unresolved_member = dst.unresolved_member.saturating_sub(src.unresolved_member);
    dst.no_namesake = dst.no_namesake.saturating_sub(src.no_namesake);
    dst.module_path = dst.module_path.saturating_sub(src.module_path);
    dst.unresolved = dst.unresolved.saturating_sub(src.unresolved);
}

#[derive(Default)]
struct FileRateContrib {
    resolved_sites: usize,
    unresolved_sites: usize,
    explained_sites: usize,
    vendored_resolved: usize,
    vendored_unresolved: usize,
    resolved_by_lang: BTreeMap<String, usize>,
    unresolved_by_lang: BTreeMap<String, (usize, usize)>,
    taxonomy_by_lang: BTreeMap<String, UnresolvedTaxonomy>,
}

fn file_rate_contrib<R: ResolutionView>(
    target_files: &BTreeSet<String>,
    extractions: &[Extraction],
    resolution: &R,
) -> FileRateContrib {
    let language_of: HashMap<&str, &str> = extractions
        .iter()
        .filter(|ext| target_files.contains(&ext.file_path))
        .map(|ext| (ext.file_path.as_str(), reported(ext)))
        .collect();

    let mut out = FileRateContrib::default();
    let mut seen_fanouts: HashSet<*const Resolution> = HashSet::new();

    for edge in resolution.edges_iter() {
        if !target_files.contains(edge.source_file) || !is_attribution(edge.edge_kind) {
            continue;
        }
        if let Some(res) = edge.resolution {
            if matches!(*res, Resolution::Unresolved { .. }) {
                continue;
            }
            if matches!(
                *res,
                Resolution::AmbiguousGlobal { .. }
                    | Resolution::LanguageServerDispatch { .. }
                    | Resolution::Dispatch { .. }
            ) && !seen_fanouts.insert(res as *const Resolution)
            {
                continue;
            }
        }
        out.resolved_sites += 1;
        if is_vendored_path(edge.source_file) {
            out.vendored_resolved += 1;
            continue;
        }
        let lang = language_of
            .get(edge.source_file)
            .copied()
            .unwrap_or("unknown");
        *out.resolved_by_lang.entry(lang.to_string()).or_default() += 1;
    }

    for row in resolution.unresolved_iter() {
        if !target_files.contains(row.source_file) {
            continue;
        }
        out.unresolved_sites += 1;
        let explained = row.class.is_explained();
        if explained {
            out.explained_sites += 1;
        }
        if is_vendored_path(row.source_file) {
            out.vendored_unresolved += 1;
            continue;
        }
        let lang = language_of
            .get(row.source_file)
            .copied()
            .unwrap_or("unknown");
        let entry = out.unresolved_by_lang.entry(lang.to_string()).or_default();
        entry.0 += 1;
        if explained {
            entry.1 += 1;
        }
        out.taxonomy_by_lang
            .entry(lang.to_string())
            .or_default()
            .record_ref(row.class);
    }

    out
}

fn try_update_resolution_rate_incremental<R: ResolutionView>(
    prev_rate: &ResolutionRate,
    prev_extractions: &[Extraction],
    prev_resolution: &ResolutionResult,
    new_extractions: &[Extraction],
    new_resolution: &R,
    affected_files: &BTreeSet<String>,
    deleted_files: &BTreeSet<String>,
) -> Option<ResolutionRate> {
    let mut old_targets = affected_files.clone();
    old_targets.extend(deleted_files.iter().cloned());

    // Verify no language key was introduced or removed on affected files.
    let mut old_langs: BTreeSet<&str> = BTreeSet::new();
    let mut old_vendored_files = 0usize;
    for ext in prev_extractions {
        if old_targets.contains(&ext.file_path) && is_grammar_read(ext) {
            if is_vendored_path(&ext.file_path) {
                old_vendored_files += 1;
            } else {
                old_langs.insert(reported(ext));
            }
        }
    }
    let mut new_langs: BTreeSet<&str> = BTreeSet::new();
    let mut new_vendored_files = 0usize;
    for ext in new_extractions {
        if affected_files.contains(&ext.file_path) && is_grammar_read(ext) {
            if is_vendored_path(&ext.file_path) {
                new_vendored_files += 1;
            } else {
                new_langs.insert(reported(ext));
            }
        }
    }
    if old_langs != new_langs {
        return None;
    }

    let old_c = file_rate_contrib(&old_targets, prev_extractions, prev_resolution);
    let new_c = file_rate_contrib(affected_files, new_extractions, new_resolution);

    let mut by_language = prev_rate.by_language.clone();

    // Ensure every language touched by edges/unresolved exists in `by_language`.
    for lang in old_c
        .resolved_by_lang
        .keys()
        .chain(old_c.unresolved_by_lang.keys())
        .chain(new_c.resolved_by_lang.keys())
        .chain(new_c.unresolved_by_lang.keys())
    {
        if !by_language.contains_key(lang) {
            return None;
        }
    }

    for (lang, count) in &old_c.resolved_by_lang {
        if let Some(row) = by_language.get_mut(lang) {
            row.resolved_sites = row.resolved_sites.saturating_sub(*count);
        }
    }
    for (lang, (unres, expl)) in &old_c.unresolved_by_lang {
        if let Some(row) = by_language.get_mut(lang) {
            row.unresolved_sites = row.unresolved_sites.saturating_sub(*unres);
            row.explained_sites = row.explained_sites.saturating_sub(*expl);
        }
    }
    for (lang, tax) in &old_c.taxonomy_by_lang {
        if let Some(row) = by_language.get_mut(lang) {
            sub_taxonomy(&mut row.taxonomy, tax);
        }
    }

    for (lang, count) in &new_c.resolved_by_lang {
        if let Some(row) = by_language.get_mut(lang) {
            row.resolved_sites += *count;
        }
    }
    for (lang, (unres, expl)) in &new_c.unresolved_by_lang {
        if let Some(row) = by_language.get_mut(lang) {
            row.unresolved_sites += *unres;
            row.explained_sites += *expl;
        }
    }
    for (lang, tax) in &new_c.taxonomy_by_lang {
        if let Some(row) = by_language.get_mut(lang) {
            add_taxonomy(&mut row.taxonomy, tax);
        }
    }

    // Recompute per-language permille and corpus headline counters.
    let (mut measured_resolved, mut measured_unresolved, mut measured_explained) = (0, 0, 0);
    let mut call_blind_sites = 0usize;
    let mut corpus_taxonomy = UnresolvedTaxonomy::default();
    for row in by_language.values_mut() {
        row.gross_permille = row
            .extracts_calls
            .then(|| {
                permille(
                    row.resolved_sites,
                    row.resolved_sites + row.unresolved_sites,
                )
            })
            .flatten();
        row.net_permille = row
            .extracts_calls
            .then(|| {
                permille(
                    row.resolved_sites,
                    row.resolved_sites + row.unresolved_sites.saturating_sub(row.explained_sites),
                )
            })
            .flatten();
        if row.extracts_calls {
            measured_resolved += row.resolved_sites;
            measured_unresolved += row.unresolved_sites;
            measured_explained += row.explained_sites;
            add_taxonomy(&mut corpus_taxonomy, &row.taxonomy);
        } else {
            call_blind_sites += row.resolved_sites + row.unresolved_sites;
        }
    }

    let resolved_sites = prev_rate
        .resolved_sites
        .saturating_sub(old_c.resolved_sites)
        + new_c.resolved_sites;
    let unresolved_sites = prev_rate
        .unresolved_sites
        .saturating_sub(old_c.unresolved_sites)
        + new_c.unresolved_sites;
    let explained_sites = prev_rate
        .explained_sites
        .saturating_sub(old_c.explained_sites)
        + new_c.explained_sites;
    let vendored_sites = prev_rate
        .vendored_sites
        .saturating_sub(old_c.vendored_resolved + old_c.vendored_unresolved)
        + new_c.vendored_resolved
        + new_c.vendored_unresolved;
    let vendored_files =
        prev_rate.vendored_files.saturating_sub(old_vendored_files) + new_vendored_files;

    Some(ResolutionRate {
        resolved_sites,
        unresolved_sites,
        explained_sites,
        gross_permille: permille(measured_resolved, measured_resolved + measured_unresolved),
        net_permille: permille(
            measured_resolved,
            measured_resolved + measured_unresolved.saturating_sub(measured_explained),
        ),
        by_language,
        vendored_sites,
        vendored_files,
        call_blind_sites,
        measured_resolved_sites: measured_resolved,
        measured_unresolved_sites: measured_unresolved,
        measured_explained_sites: measured_explained,
        taxonomy: corpus_taxonomy,
    })
}

/// Incrementally update [`ResolutionRate`] by subtracting the old contributions
/// of `affected_files ∪ deleted_files` and adding the new contributions of
/// `affected_files`.
///
/// Produces results identical to [`crate::resolution_rate::resolution_rate`]
/// whenever the set of present grammar-read languages and their unioned
/// capabilities did not change (e.g. no language was newly introduced or
/// completely removed). When a language is added or removed, falls back to
/// [`crate::resolution_rate::resolution_rate`] directly.
pub fn update_resolution_rate_incremental<R: ResolutionView>(
    prev_rate: &ResolutionRate,
    prev_extractions: &[Extraction],
    prev_resolution: &ResolutionResult,
    new_extractions: &[Extraction],
    new_resolution: &R,
    affected_files: &BTreeSet<String>,
    deleted_files: &BTreeSet<String>,
) -> ResolutionRate {
    try_update_resolution_rate_incremental(
        prev_rate,
        prev_extractions,
        prev_resolution,
        new_extractions,
        new_resolution,
        affected_files,
        deleted_files,
    )
    .unwrap_or_else(|| crate::resolution_rate::resolution_rate_view(new_extractions, new_resolution))
}

fn update_clone_coverage_incremental(
    prev_cov: &CloneCoverage,
    prev_extractions: &[Extraction],
    new_extractions: &[Extraction],
    affected_files: &BTreeSet<String>,
    deleted_files: &BTreeSet<String>,
) -> CloneCoverage {
    let mut old_slice = Vec::new();
    for ext in prev_extractions {
        if affected_files.contains(&ext.file_path) || deleted_files.contains(&ext.file_path) {
            old_slice.push(ext.clone());
        }
    }
    let mut new_slice = Vec::new();
    for ext in new_extractions {
        if affected_files.contains(&ext.file_path) {
            new_slice.push(ext.clone());
        }
    }
    let old_c = clone_coverage(&old_slice);
    let new_c = clone_coverage(&new_slice);
    CloneCoverage {
        signed_symbols: prev_cov.signed_symbols.saturating_sub(old_c.signed_symbols)
            + new_c.signed_symbols,
        unsigned_symbols: prev_cov
            .unsigned_symbols
            .saturating_sub(old_c.unsigned_symbols)
            + new_c.unsigned_symbols,
    }
}

/// Canonical comparable tuple for a cross-file edge used to detect whether
/// cross-file topology changed on affected files.
type EdgeSignature<'a> = (&'a str, &'a str, &'a str, &'a str, &'static str, i64);

fn edge_kind_key(kind: EdgeKind) -> &'static str {
    match kind {
        EdgeKind::Imports => "Imports",
        EdgeKind::Calls => "Calls",
        EdgeKind::Contains => "Contains",
        EdgeKind::Defines => "Defines",
        EdgeKind::Instantiates => "Instantiates",
        EdgeKind::Extends => "Extends",
        EdgeKind::Implements => "Implements",
        EdgeKind::SubscribesTo => "SubscribesTo",
        EdgeKind::HandlesRoute => "HandlesRoute",
        EdgeKind::Registers => "Registers",
        EdgeKind::WiredTo => "WiredTo",
        EdgeKind::MemberOf => "MemberOf",
        EdgeKind::DependsOn => "DependsOn",
        EdgeKind::TaintFlow => "TaintFlow",
        EdgeKind::References => "References",
    }
}

fn edge_sig<'a>(edge: EdgeRef<'a>) -> EdgeSignature<'a> {
    (
        edge.source_file,
        edge.source_symbol,
        edge.target_file,
        edge.target_symbol,
        edge_kind_key(edge.edge_kind),
        devmap_extract::model::confidence_millis(edge.confidence.0),
    )
}

fn cross_file_edges_for<'a, R: ResolutionView>(
    resolution: &'a R,
    files: &BTreeSet<String>,
) -> Vec<EdgeSignature<'a>> {
    let mut out: Vec<EdgeSignature<'a>> = resolution
        .edges_iter()
        .filter(|e| {
            e.source_file != e.target_file
                && (files.contains(e.source_file) || files.contains(e.target_file))
        })
        .map(edge_sig)
        .collect();
    out.sort_unstable();
    out
}

fn all_edges_for<'a, R: ResolutionView>(
    resolution: &'a R,
    files: &BTreeSet<String>,
) -> Vec<EdgeSignature<'a>> {
    let mut out: Vec<EdgeSignature<'a>> = resolution
        .edges_iter()
        .filter(|e| files.contains(e.source_file) || files.contains(e.target_file))
        .map(edge_sig)
        .collect();
    out.sort_unstable();
    out
}

fn unresolved_sig_for<'a, R: ResolutionView>(
    resolution: &'a R,
    files: &BTreeSet<String>,
) -> Vec<(&'a str, &'a str, &'a str, UnresolvedClassRef<'a>)> {
    let mut out: Vec<_> = resolution
        .unresolved_iter()
        .filter(|u| files.contains(u.source_file))
        .map(|u| (u.source_file, u.source_symbol, u.callee_name, u.class))
        .collect();
    out.sort_unstable_by(|a, b| a.0.cmp(b.0).then(a.1.cmp(b.1)).then(a.2.cmp(b.2)));
    out
}

fn json_eq<T: serde::Serialize>(a: &T, b: &T) -> bool {
    serde_json::to_vec(a).ok() == serde_json::to_vec(b).ok()
}

fn exports_semantically_equal(
    a: &[devmap_extract::ExtractedExport],
    b: &[devmap_extract::ExtractedExport],
) -> bool {
    a.len() == b.len()
        && a.iter().zip(b.iter()).all(|(x, y)| {
            x.exported_name == y.exported_name
                && x.local_name == y.local_name
                && x.module_specifier == y.module_specifier
        })
}

fn imports_semantically_equal(
    a: &[devmap_extract::ExtractedImport],
    b: &[devmap_extract::ExtractedImport],
) -> bool {
    a.len() == b.len()
        && a.iter().zip(b.iter()).all(|(x, y)| {
            x.raw_import == y.raw_import
                && x.module_specifier == y.module_specifier
                && x.imported_names == y.imported_names
                && x.local_names == y.local_names
                && x.alias == y.alias
        })
}

/// Check whether an affected file's global-exemption or coverage properties
/// changed compared to its previous extraction.
fn global_exemption_inputs_changed(
    prev_map: &HashMap<&str, &Extraction>,
    new_map: &HashMap<&str, &Extraction>,
    affected_files: &BTreeSet<String>,
) -> bool {
    for path in affected_files {
        let (Some(old), Some(new)) = (prev_map.get(path.as_str()), new_map.get(path.as_str()))
        else {
            return true;
        };
        if old.language != new.language
            || old.engine != new.engine
            || old.parse_outcome != new.parse_outcome
            || old.capabilities() != new.capabilities()
            || !json_eq(&old.wiring, &new.wiring)
            || old.go_package != new.go_package
            || !json_eq(&old.go_interface_methods, &new.go_interface_methods)
            || !imports_semantically_equal(&old.imports, &new.imports)
        {
            return true;
        }
        // C-family header exports and barrel re-exports can exempt symbols in
        // other files outside the local component.
        let export_is_global = matches!(old.language.as_str(), "c" | "cpp" | "objc" | "cuda")
            || old.exports.iter().any(|e| e.module_specifier.is_some())
            || new.exports.iter().any(|e| e.module_specifier.is_some());
        if export_is_global && !exports_semantically_equal(&old.exports, &new.exports) {
            return true;
        }
        // Go bare-name / type mentions can exempt other symbols in the same package.
        if old.language == "go" && !json_eq(&old.references, &new.references) {
            return true;
        }
    }
    false
}

/// Check whether two extractions have identical symbol/liveness-relevant
/// declarations.
fn liveness_inputs_unchanged<R: ResolutionView>(
    prev_map: &HashMap<&str, &Extraction>,
    new_map: &HashMap<&str, &Extraction>,
    prev_resolution: &ResolutionResult,
    new_resolution: &R,
    affected_files: &BTreeSet<String>,
) -> bool {
    for path in affected_files {
        let (Some(old), Some(new)) = (prev_map.get(path.as_str()), new_map.get(path.as_str()))
        else {
            return false;
        };
        if !exports_semantically_equal(&old.exports, &new.exports) {
            return false;
        }
        if old.symbols.len() != new.symbols.len() {
            return false;
        }
        for (a, b) in old.symbols.iter().zip(new.symbols.iter()) {
            let span_changed = a.kind != devmap_extract::model::SymbolKind::File
                && (a.span.start_byte != b.span.start_byte || a.span.end_byte != b.span.end_byte);
            if a.name != b.name
                || a.qualified_name != b.qualified_name
                || a.kind != b.kind
                || a.is_exported != b.is_exported
                || a.is_test_scoped != b.is_test_scoped
                || span_changed
            {
                return false;
            }
        }
    }
    all_edges_for(prev_resolution, affected_files) == all_edges_for(new_resolution, affected_files)
        && unresolved_sig_for(prev_resolution, affected_files)
            == unresolved_sig_for(new_resolution, affected_files)
}

/// Check whether a set of changed cross-file edges touches a cross-subsystem
/// cycle in the new resolution graph.
fn touches_cross_subsystem_cycle<R: ResolutionView>(
    resolution: &R,
    affected_files: &BTreeSet<String>,
) -> bool {
    let mut sub_index: BTreeMap<String, u32> = BTreeMap::new();
    let mut sub_names: Vec<String> = Vec::new();
    let mut pairs: BTreeSet<(u32, u32)> = BTreeSet::new();

    for edge in resolution.edges_iter() {
        if !matches!(edge.edge_kind, EdgeKind::Imports | EdgeKind::Calls)
            || edge.confidence.0 < DEFAULT_SUBSYSTEM_MIN_CONFIDENCE
            || is_test_path(edge.source_file)
            || is_test_path(edge.target_file)
            || is_excluded_cycle_path(edge.source_file)
            || is_excluded_cycle_path(edge.target_file)
        {
            continue;
        }
        let src_sub = infer_subsystem(edge.source_file);
        let dst_sub = infer_subsystem(edge.target_file);
        if src_sub == dst_sub {
            continue;
        }
        let s_idx = *sub_index.entry(src_sub.clone()).or_insert_with(|| {
            let id = sub_names.len() as u32;
            sub_names.push(src_sub);
            id
        });
        let d_idx = *sub_index.entry(dst_sub.clone()).or_insert_with(|| {
            let id = sub_names.len() as u32;
            sub_names.push(dst_sub);
            id
        });
        pairs.insert((s_idx, d_idx));
    }

    let mut adj: Vec<Vec<u32>> = vec![Vec::new(); sub_names.len()];
    for (s, d) in pairs {
        adj[s as usize].push(d);
    }
    let affected_subs: BTreeSet<String> =
        affected_files.iter().map(|p| infer_subsystem(p)).collect();
    for scc in strongly_connected_components(&adj) {
        if scc.len() >= 2
            && scc
                .iter()
                .any(|&idx| affected_subs.contains(&sub_names[idx as usize]))
        {
            return true;
        }
    }
    false
}

/// Collect the undirected connected component of `seed_files` across the union
/// of `prev_resolution` and `new_resolution` edges. Returns `None` if the
/// component exceeds `max_files`.
fn affected_file_component<R: ResolutionView>(
    seed_files: &BTreeSet<String>,
    prev_resolution: &ResolutionResult,
    new_resolution: &R,
    max_files: usize,
) -> Option<BTreeSet<String>> {
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for edge in prev_resolution
        .edges_iter()
        .chain(new_resolution.edges_iter())
    {
        if edge.source_file == edge.target_file {
            continue;
        }
        adj.entry(edge.source_file)
            .or_default()
            .push(edge.target_file);
        adj.entry(edge.target_file)
            .or_default()
            .push(edge.source_file);
    }
    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    for f in seed_files {
        if visited.insert(f.clone()) {
            queue.push_back(f.clone());
        }
    }
    while let Some(curr) = queue.pop_front() {
        if visited.len() > max_files {
            return None;
        }
        if let Some(neighbors) = adj.get(curr.as_str()) {
            for &next in neighbors {
                if !visited.contains(next) {
                    visited.insert(next.to_string());
                    queue.push_back(next.to_string());
                    if visited.len() > max_files {
                        return None;
                    }
                }
            }
        }
    }
    Some(visited)
}

/// Attempt to incrementally update [`AnalysisSummary`] using ONLY affected-file
/// extractions and affected-file resolution slices (`prev_resolution` and
/// `new_resolution` contain non-`WiredTo` edges for `affected_files` plus all
/// `WiredTo` edges, and unresolved references for `affected_files`), together
/// with the stored corpus counts on `prev_analysis`.
///
/// Returns `Ok(IncrementalAnalysisOutcome)` when the edit qualifies for the
/// scoped fast path (body-local / formatting / comment edits with unchanged
/// cross-file topology and liveness inputs). Returns `Err(reason)` whenever
/// full-corpus data is required (e.g. symbol declarations changed, cross-file
/// edges changed, global exemptions changed, or a fallback flag is set) so the
/// caller can lazily load the full corpus from SQLite only for that run.
pub fn try_analyze_incremental_scoped(
    input: ScopedIncrementalAnalysisInput<'_>,
) -> Result<IncrementalAnalysisOutcome, IncrementalFallbackReason> {
    if input.full {
        return Err(IncrementalFallbackReason::FullRequested);
    }
    if input.manifest_changed {
        return Err(IncrementalFallbackReason::ManifestChanged);
    }
    if !matches!(input.prev_analysis.status, AnalysisStatus::Ok)
        || input.discovery.charged() > 0
        || input.discovery.charged_over_limit().next().is_some()
        || input.discovery.refused_files() != input.prev_analysis.discovery_refused_files
        || input.discovery.over_limit_files() != input.prev_analysis.over_limit_files
    {
        return Err(IncrementalFallbackReason::CoverageOrStatusChanged);
    }
    if !input.new_resolution.budget_gaps().is_empty() {
        return Err(IncrementalFallbackReason::BudgetGapPresent);
    }
    if !input.deleted_files.is_empty() || input.prev_analysis.total_files != input.total_files {
        return Err(IncrementalFallbackReason::FileUniverseChanged);
    }
    let max_affected =
        (input.total_files / MAX_INCREMENTAL_AFFECTED_DIVISOR).max(MIN_INCREMENTAL_AFFECTED_CAP);
    if input.affected_files.len() > max_affected {
        return Err(IncrementalFallbackReason::TooManyAffectedFiles);
    }
    if input.affected_files.is_empty() {
        return Ok(IncrementalAnalysisOutcome {
            summary: input.prev_analysis.clone(),
            incremental: true,
            fallback_reason: None,
            communities_changed: false,
        });
    }

    let prev_map: HashMap<&str, &Extraction> = input
        .prev_extractions
        .iter()
        .map(|e| (e.file_path.as_str(), e))
        .collect();
    let new_map: HashMap<&str, &Extraction> = input
        .new_extractions
        .iter()
        .map(|e| (e.file_path.as_str(), e))
        .collect();

    if input
        .affected_files
        .iter()
        .any(|p| !prev_map.contains_key(p.as_str()) || !new_map.contains_key(p.as_str()))
    {
        return Err(IncrementalFallbackReason::FileUniverseChanged);
    }

    if global_exemption_inputs_changed(&prev_map, &new_map, input.affected_files) {
        return Err(IncrementalFallbackReason::GlobalExemptionChanged);
    }

    let prev_unresolved_names: BTreeSet<&str> = input
        .prev_resolution
        .unresolved
        .iter()
        .filter(|u| input.affected_files.contains(&u.source_file))
        .map(|u| u.callee_name.as_str())
        .collect();
    let new_unresolved_names: BTreeSet<&str> = input
        .new_resolution
        .unresolved
        .iter()
        .filter(|u| input.affected_files.contains(&u.source_file))
        .map(|u| u.callee_name.as_str())
        .collect();
    if prev_unresolved_names != new_unresolved_names {
        return Err(IncrementalFallbackReason::GlobalExemptionChanged);
    }

    // If any WiredTo edge outside `affected_files` changed, fall back to a lazy
    // full-corpus load so unaffected files' edges and digests stay exact.
    let mut prev_external_wired: Vec<EdgeSignature<'_>> = input
        .prev_resolution
        .edges_iter()
        .filter(|e| {
            e.edge_kind == EdgeKind::WiredTo && !input.affected_files.contains(e.source_file)
        })
        .map(edge_sig)
        .collect();
    prev_external_wired.sort_unstable();
    let mut new_external_wired: Vec<EdgeSignature<'_>> = input
        .new_resolution
        .edges_iter()
        .filter(|e| {
            e.edge_kind == EdgeKind::WiredTo && !input.affected_files.contains(e.source_file)
        })
        .map(edge_sig)
        .collect();
    new_external_wired.sort_unstable();
    if prev_external_wired != new_external_wired {
        return Err(IncrementalFallbackReason::CrossSubsystemBoundaryChanged);
    }

    let prev_cross = cross_file_edges_for(input.prev_resolution, input.affected_files);
    let new_cross = cross_file_edges_for(input.new_resolution, input.affected_files);
    if prev_cross != new_cross {
        return Err(IncrementalFallbackReason::CrossSubsystemBoundaryChanged);
    }

    if !liveness_inputs_unchanged(
        &prev_map,
        &new_map,
        input.prev_resolution,
        input.new_resolution,
        input.affected_files,
    ) {
        return Err(IncrementalFallbackReason::ComponentTooLarge);
    }

    let Some(resolution_rate) = try_update_resolution_rate_incremental(
        &input.prev_analysis.resolution_rate,
        input.prev_extractions,
        input.prev_resolution,
        input.new_extractions,
        input.new_resolution,
        input.affected_files,
        input.deleted_files,
    ) else {
        return Err(IncrementalFallbackReason::GlobalExemptionChanged);
    };

    let prev_affected_symbols: usize = input
        .affected_files
        .iter()
        .filter_map(|p| prev_map.get(p.as_str()))
        .map(|e| e.symbols.len())
        .sum();
    let new_affected_symbols: usize = input
        .affected_files
        .iter()
        .filter_map(|p| new_map.get(p.as_str()))
        .map(|e| e.symbols.len())
        .sum();

    let mut summary = input.prev_analysis.clone();
    summary.total_files = input.total_files;
    summary.total_symbols = input
        .prev_analysis
        .total_symbols
        .saturating_sub(prev_affected_symbols)
        .saturating_add(new_affected_symbols);
    summary.total_edges = input
        .prev_analysis
        .total_edges
        .saturating_sub(input.prev_resolution.edges.len())
        .saturating_add(input.new_resolution.edges.len());
    summary.unresolved_calls = input
        .prev_analysis
        .unresolved_calls
        .saturating_sub(input.prev_resolution.unresolved.len())
        .saturating_add(input.new_resolution.unresolved.len());
    summary.clone_coverage = update_clone_coverage_incremental(
        &input.prev_analysis.clone_coverage,
        input.prev_extractions,
        input.new_extractions,
        input.affected_files,
        input.deleted_files,
    );
    summary.resolution_rate = resolution_rate;

    Ok(IncrementalAnalysisOutcome {
        summary,
        incremental: true,
        fallback_reason: None,
        communities_changed: false,
    })
}

/// Incrementally update an [`AnalysisSummary`] from the previous generation's
/// cached state when safe, or fall back transparently to
/// [`crate::analyze_with_packages`].
pub fn analyze_incremental(input: IncrementalAnalysisInput<'_>) -> IncrementalAnalysisOutcome {
    analyze_incremental_view(input, None)
}

/// Generalized [`analyze_incremental`] over any [`ResolutionView`] with an
/// optional precomputed [`CloneCoverage`] for projected extraction slices.
pub fn analyze_incremental_view<R: ResolutionView>(
    input: IncrementalAnalysisInput<'_, R>,
    precomputed_clone_coverage: Option<CloneCoverage>,
) -> IncrementalAnalysisOutcome {
    if input.full {
        return fallback_full(
            &input,
            precomputed_clone_coverage,
            IncrementalFallbackReason::FullRequested,
        );
    }
    if input.manifest_changed {
        return fallback_full(
            &input,
            precomputed_clone_coverage,
            IncrementalFallbackReason::ManifestChanged,
        );
    }
    if !matches!(input.prev_analysis.status, AnalysisStatus::Ok)
        || input.discovery.charged() > 0
        || input.discovery.charged_over_limit().next().is_some()
        || input.discovery.refused_files() != input.prev_analysis.discovery_refused_files
        || input.discovery.over_limit_files() != input.prev_analysis.over_limit_files
    {
        return fallback_full(
            &input,
            precomputed_clone_coverage,
            IncrementalFallbackReason::CoverageOrStatusChanged,
        );
    }
    if !input.new_resolution.budget_gaps_view().is_empty() {
        return fallback_full(
            &input,
            precomputed_clone_coverage,
            IncrementalFallbackReason::BudgetGapPresent,
        );
    }
    if !input.deleted_files.is_empty()
        || input.prev_analysis.total_files != input.new_extractions.len()
    {
        return fallback_full(
            &input,
            precomputed_clone_coverage,
            IncrementalFallbackReason::FileUniverseChanged,
        );
    }
    let max_affected = (input.new_extractions.len() / MAX_INCREMENTAL_AFFECTED_DIVISOR)
        .max(MIN_INCREMENTAL_AFFECTED_CAP);
    if input.affected_files.len() > max_affected {
        return fallback_full(
            &input,
            precomputed_clone_coverage,
            IncrementalFallbackReason::TooManyAffectedFiles,
        );
    }
    if input.affected_files.is_empty() {
        return IncrementalAnalysisOutcome {
            summary: input.prev_analysis.clone(),
            incremental: true,
            fallback_reason: None,
            communities_changed: false,
        };
    }

    let prev_map: HashMap<&str, &Extraction> = input
        .prev_extractions
        .iter()
        .map(|e| (e.file_path.as_str(), e))
        .collect();
    let new_map: HashMap<&str, &Extraction> = input
        .new_extractions
        .iter()
        .map(|e| (e.file_path.as_str(), e))
        .collect();

    // Verify all affected files existed previously (no newly added files).
    if input
        .affected_files
        .iter()
        .any(|p| !prev_map.contains_key(p.as_str()) || !new_map.contains_key(p.as_str()))
    {
        return fallback_full(
            &input,
            precomputed_clone_coverage,
            IncrementalFallbackReason::FileUniverseChanged,
        );
    }

    if global_exemption_inputs_changed(&prev_map, &new_map, input.affected_files) {
        return fallback_full(
            &input,
            precomputed_clone_coverage,
            IncrementalFallbackReason::GlobalExemptionChanged,
        );
    }

    // Check whether unresolved target names changed on affected files (a new or
    // removed unresolved name can affect namesake-based confidence across the
    // entire corpus).
    let prev_unresolved_names: BTreeSet<&str> = input
        .prev_resolution
        .unresolved
        .iter()
        .filter(|u| input.affected_files.contains(&u.source_file))
        .map(|u| u.callee_name.as_str())
        .collect();
    let new_unresolved_names: BTreeSet<&str> = input
        .new_resolution
        .unresolved_iter()
        .filter(|u| input.affected_files.contains(u.source_file))
        .map(|u| u.callee_name)
        .collect();
    if prev_unresolved_names != new_unresolved_names {
        return fallback_full(
            &input,
            precomputed_clone_coverage,
            IncrementalFallbackReason::GlobalExemptionChanged,
        );
    }

    let prev_cross = cross_file_edges_for(input.prev_resolution, input.affected_files);
    let new_cross = cross_file_edges_for(input.new_resolution, input.affected_files);
    let cross_file_changed = prev_cross != new_cross;

    if cross_file_changed
        && touches_cross_subsystem_cycle(input.new_resolution, input.affected_files)
    {
        return fallback_full(
            &input,
            precomputed_clone_coverage,
            IncrementalFallbackReason::CrossSubsystemBoundaryChanged,
        );
    }

    // Fast path 1: No cross-file edges changed AND liveness-relevant symbols/edges
    // on affected files are unchanged (e.g., comment/formatting/body-local edits).
    if !cross_file_changed
        && liveness_inputs_unchanged(
            &prev_map,
            &new_map,
            input.prev_resolution,
            input.new_resolution,
            input.affected_files,
        )
    {
        let mut summary = input.prev_analysis.clone();
        summary.total_files = input.new_extractions.len();
        summary.total_symbols = input.new_extractions.iter().map(|e| e.symbols.len()).sum();
        summary.total_edges = input.new_resolution.edges_len();
        summary.unresolved_calls = input.new_resolution.unresolved_len();
        summary.clone_coverage = precomputed_clone_coverage.unwrap_or_else(|| {
            update_clone_coverage_incremental(
                &input.prev_analysis.clone_coverage,
                input.prev_extractions,
                input.new_extractions,
                input.affected_files,
                input.deleted_files,
            )
        });
        summary.resolution_rate = update_resolution_rate_incremental(
            &input.prev_analysis.resolution_rate,
            input.prev_extractions,
            input.prev_resolution,
            input.new_extractions,
            input.new_resolution,
            input.affected_files,
            input.deleted_files,
        );
        return IncrementalAnalysisOutcome {
            summary,
            incremental: true,
            fallback_reason: None,
            communities_changed: false,
        };
    }

    // Fast path 2: Isolated connected component — recompute liveness only for
    // the closed connected component containing `affected_files` when no
    // cross-subsystem edges changed and no cross-corpus unresolved namesakes
    // touch the component.
    if cross_file_changed {
        // Check if any cross-subsystem edge changed; if so, communities and
        // architecture may have shifted across subsystem boundaries.
        let prev_sub_edges: BTreeSet<(String, String)> = prev_cross
            .iter()
            .filter_map(|(sf, _, tf, _, _, _)| {
                let ss = infer_subsystem(sf);
                let ts = infer_subsystem(tf);
                (ss != ts).then_some((ss, ts))
            })
            .collect();
        let new_sub_edges: BTreeSet<(String, String)> = new_cross
            .iter()
            .filter_map(|(sf, _, tf, _, _, _)| {
                let ss = infer_subsystem(sf);
                let ts = infer_subsystem(tf);
                (ss != ts).then_some((ss, ts))
            })
            .collect();
        if prev_sub_edges != new_sub_edges {
            return fallback_full(
                &input,
                precomputed_clone_coverage,
                IncrementalFallbackReason::CrossSubsystemBoundaryChanged,
            );
        }
    }

    let Some(component_files) = affected_file_component(
        input.affected_files,
        input.prev_resolution,
        input.new_resolution,
        max_affected,
    ) else {
        return fallback_full(
            &input,
            precomputed_clone_coverage,
            IncrementalFallbackReason::ComponentTooLarge,
        );
    };

    // Only splice liveness on an isolated component when no corpus-wide
    // unresolved reference outside `component_files` names any symbol defined
    // inside `component_files` (otherwise the sub-analysis wouldn't see those
    // external namesake sites).
    let component_extractions: Vec<Extraction> = input
        .new_extractions
        .iter()
        .filter(|e| component_files.contains(&e.file_path))
        .cloned()
        .collect();
    let component_sym_names: HashSet<&str> = component_extractions
        .iter()
        .flat_map(|e| e.symbols.iter().map(|s| s.name.as_str()))
        .collect();
    let external_unresolved_hits_component = input.new_resolution.unresolved_iter().any(|u| {
        !component_files.contains(u.source_file) && component_sym_names.contains(u.callee_name)
    });
    if external_unresolved_hits_component {
        return fallback_full(
            &input,
            precomputed_clone_coverage,
            IncrementalFallbackReason::GlobalExemptionChanged,
        );
    }
    // Also ensure no C-family header outside the component exports a symbol name
    // present in the component, and no Go file outside the component shares a
    // Go package with a file inside the component.
    let component_go_dirs: HashSet<&str> = component_extractions
        .iter()
        .filter(|e| e.language == "go")
        .map(|e| e.file_path.rsplit_once('/').map_or("", |(d, _)| d))
        .collect();
    let external_exemption_hits_component = input.new_extractions.iter().any(|e| {
        if component_files.contains(&e.file_path) {
            return false;
        }
        if matches!(e.language.as_str(), "c" | "cpp" | "objc" | "cuda")
            && e.exports
                .iter()
                .any(|ex| component_sym_names.contains(ex.exported_name.as_str()))
        {
            return true;
        }
        if e.language == "go" && !component_go_dirs.is_empty() {
            let dir = e.file_path.rsplit_once('/').map_or("", |(d, _)| d);
            if component_go_dirs.contains(dir) {
                return true;
            }
        }
        false
    });
    if external_exemption_hits_component {
        return fallback_full(
            &input,
            precomputed_clone_coverage,
            IncrementalFallbackReason::GlobalExemptionChanged,
        );
    }

    let component_resolution = ResolutionResult {
        edges: input
            .new_resolution
            .edges_iter()
            .filter(|e| {
                component_files.contains(e.source_file) && component_files.contains(e.target_file)
            })
            .map(|e| ResolvedEdge {
                source_file: e.source_file.to_string(),
                target_file: e.target_file.to_string(),
                source_symbol: e.source_symbol.to_string(),
                target_symbol: e.target_symbol.to_string(),
                edge_kind: e.edge_kind,
                confidence: e.confidence,
                resolution: e.resolution.map(|r| std::sync::Arc::new(r.clone())),
                evidence: e.evidence,
                details: e.details.map(str::to_string),
                access_mode: e.access_mode,
            })
            .collect(),
        receiver_types: BTreeMap::new(),
        reexport_chains: BTreeMap::new(),
        unresolved: input
            .new_resolution
            .unresolved_iter()
            .filter(|u| component_files.contains(u.source_file))
            .map(|u| UnresolvedReference {
                source_file: u.source_file.to_string(),
                source_symbol: u.source_symbol.to_string(),
                callee_name: u.callee_name.to_string(),
                kind: u.kind,
                resolution: std::sync::Arc::new(u.resolution.clone()),
                class: u.class.to_owned(),
                receiver: u.receiver.map(str::to_string),
                site: u.site,
            })
            .collect(),
    };

    let component_liveness = analyze_liveness_with_coverage(
        &component_extractions,
        &component_resolution,
        DiscoveryCoverage::none(),
    );

    // If the component has any dead clusters or changed cross-file edges that
    // could change dead_clusters / communities / unwired, fall back cleanly so
    // we never diverge on global clustering or cluster caps.
    if cross_file_changed {
        return fallback_full(
            &input,
            precomputed_clone_coverage,
            IncrementalFallbackReason::CrossSubsystemBoundaryChanged,
        );
    }
    let component_clusters = crate::dead_clusters::dead_clusters_with_peeled(
        &component_extractions,
        &component_resolution,
        &component_liveness.exempt_names,
        &component_liveness.unresolved_names,
        &component_liveness.peeled_dead_names,
    );
    let prev_component_had_cluster = input.prev_analysis.dead_clusters.clusters.iter().any(|c| {
        c.members.iter().any(|m| {
            m.split("::")
                .next()
                .is_some_and(|f| component_files.contains(f))
        })
    });
    if !component_clusters.clusters.is_empty() || prev_component_had_cluster {
        return fallback_full(
            &input,
            precomputed_clone_coverage,
            IncrementalFallbackReason::CrossSubsystemBoundaryChanged,
        );
    }

    // Splice updated dead_symbols for `component_files` into `prev_analysis.dead_symbols`.
    // `analyze_liveness_with_coverage` emits direct dead symbols first (in extraction
    // order), followed by peeled `only_dead_callers` symbols grouped by peel round.
    // When external files also have peeled symbols, splice in-place only if the
    // component's peeled `(file_path, symbol_name)` sequence is unchanged; if the
    // component's peeled set or order changed alongside external peeled symbols,
    // fall back to full analysis so cross-file peel-round interleaving stays exact.
    let is_peeled = |r: &crate::model::DeadSymbolReport| {
        r.exemption_reason.as_deref() == Some("only_dead_callers")
    };
    let mut new_direct: BTreeMap<String, Vec<crate::model::DeadSymbolReport>> = BTreeMap::new();
    let mut new_peeled_rows: Vec<crate::model::DeadSymbolReport> = Vec::new();
    for report in component_liveness.reports {
        if is_peeled(&report) {
            new_peeled_rows.push(report);
        } else {
            new_direct
                .entry(report.file_path.clone())
                .or_default()
                .push(report);
        }
    }
    let mut prev_direct: BTreeMap<String, Vec<crate::model::DeadSymbolReport>> = BTreeMap::new();
    let mut prev_component_peeled_keys: Vec<(&str, &str)> = Vec::new();
    let mut has_external_peeled = false;
    for report in &input.prev_analysis.dead_symbols {
        if !component_files.contains(&report.file_path) {
            if is_peeled(report) {
                has_external_peeled = true;
            } else {
                prev_direct
                    .entry(report.file_path.clone())
                    .or_default()
                    .push(report.clone());
            }
        } else if is_peeled(report) {
            prev_component_peeled_keys
                .push((report.file_path.as_str(), report.symbol_name.as_str()));
        }
    }
    let new_component_peeled_keys: Vec<(&str, &str)> = new_peeled_rows
        .iter()
        .map(|r| (r.file_path.as_str(), r.symbol_name.as_str()))
        .collect();
    if has_external_peeled && prev_component_peeled_keys != new_component_peeled_keys {
        return fallback_full(
            &input,
            precomputed_clone_coverage,
            IncrementalFallbackReason::CrossSubsystemBoundaryChanged,
        );
    }
    let mut merged_peeled: Vec<crate::model::DeadSymbolReport> = Vec::new();
    if has_external_peeled {
        let mut new_peeled_iter = new_peeled_rows.into_iter();
        for report in &input.prev_analysis.dead_symbols {
            if !is_peeled(report) {
                continue;
            }
            if !component_files.contains(&report.file_path) {
                merged_peeled.push(report.clone());
            } else if let Some(updated) = new_peeled_iter.next() {
                merged_peeled.push(updated);
            }
        }
    } else {
        merged_peeled = new_peeled_rows;
    }
    let mut merged_dead = Vec::with_capacity(input.prev_analysis.dead_symbols.len());
    for ext in input.new_extractions {
        if let Some(rows) = new_direct.remove(&ext.file_path) {
            merged_dead.extend(rows);
        } else if let Some(rows) = prev_direct.remove(&ext.file_path) {
            merged_dead.extend(rows);
        }
    }
    merged_dead.extend(merged_peeled);

    let mut summary = input.prev_analysis.clone();
    summary.total_files = input.new_extractions.len();
    summary.total_symbols = input.new_extractions.iter().map(|e| e.symbols.len()).sum();
    summary.total_edges = input.new_resolution.edges_len();
    summary.unresolved_calls = input.new_resolution.unresolved_len();
    summary.dead_symbols = merged_dead;
    summary.clone_coverage = precomputed_clone_coverage.unwrap_or_else(|| {
        update_clone_coverage_incremental(
            &input.prev_analysis.clone_coverage,
            input.prev_extractions,
            input.new_extractions,
            input.affected_files,
            input.deleted_files,
        )
    });
    summary.resolution_rate = update_resolution_rate_incremental(
        &input.prev_analysis.resolution_rate,
        input.prev_extractions,
        input.prev_resolution,
        input.new_extractions,
        input.new_resolution,
        input.affected_files,
        input.deleted_files,
    );

    IncrementalAnalysisOutcome {
        summary,
        incremental: true,
        fallback_reason: None,
        communities_changed: false,
    }
}

/// Incrementally update [`PrecomputedGraphIntel`] (god-node degrees, import
/// cycles, and file coupling) for `affected_files ∪ deleted_files` and their
/// caller/callee neighborhoods.
///
/// Produces results byte-for-byte identical to [`compute_precomputed_intel`].
#[allow(clippy::too_many_arguments)]
pub fn update_precomputed_intel_incremental(
    prev_intel: &PrecomputedGraphIntel,
    prev_edges: &[ResolvedEdge],
    new_edges: &[ResolvedEdge],
    prev_symbol_sizes: &[SymbolSizeRecord],
    new_symbol_sizes: &[SymbolSizeRecord],
    known_files: &BTreeSet<&str>,
    affected_files: &BTreeSet<String>,
    deleted_files: &BTreeSet<String>,
) -> PrecomputedGraphIntel {
    if affected_files.is_empty() && deleted_files.is_empty() {
        return prev_intel.clone();
    }

    let mut touched_files = affected_files.clone();
    touched_files.extend(deleted_files.iter().cloned());

    // Fast path: if metric edges incident to touched files and symbol sizes on
    // touched files did not change, and no non-test files were added/deleted,
    // the entire PrecomputedGraphIntel is unchanged.
    let prev_metric: BTreeSet<(&str, &str, &str, &str, &'static str)> = prev_edges
        .iter()
        .filter(|e| {
            is_metric_edge(e)
                && (touched_files.contains(&e.source_file)
                    || touched_files.contains(&e.target_file))
        })
        .map(|e| {
            (
                e.source_file.as_str(),
                e.source_symbol.as_str(),
                e.target_file.as_str(),
                e.target_symbol.as_str(),
                edge_kind_key(e.edge_kind),
            )
        })
        .collect();
    let new_metric: BTreeSet<(&str, &str, &str, &str, &'static str)> = new_edges
        .iter()
        .filter(|e| {
            is_metric_edge(e)
                && (touched_files.contains(&e.source_file)
                    || touched_files.contains(&e.target_file))
        })
        .map(|e| {
            (
                e.source_file.as_str(),
                e.source_symbol.as_str(),
                e.target_file.as_str(),
                e.target_symbol.as_str(),
                edge_kind_key(e.edge_kind),
            )
        })
        .collect();

    let prev_sizes_touched: Vec<&SymbolSizeRecord> = prev_symbol_sizes
        .iter()
        .filter(|s| touched_files.contains(&s.file_path))
        .collect();
    let new_sizes_touched: Vec<&SymbolSizeRecord> = new_symbol_sizes
        .iter()
        .filter(|s| touched_files.contains(&s.file_path))
        .collect();

    let sizes_unchanged = prev_sizes_touched == new_sizes_touched;
    let edges_unchanged = prev_metric == new_metric;
    let prev_known_count = prev_intel.file_coupling.len();
    let new_non_test_known_count = known_files.iter().filter(|p| !is_test_path(p)).count();

    if edges_unchanged
        && sizes_unchanged
        && deleted_files.is_empty()
        && prev_known_count == new_non_test_known_count
    {
        return prev_intel.clone();
    }

    // Check if cross-file metric Imports edges changed; if not, reuse circular_imports.
    let prev_imports: BTreeSet<(&str, &str)> = prev_metric
        .iter()
        .filter(|(sf, _, tf, _, kind)| *kind == "Imports" && sf != tf)
        .map(|(sf, _, tf, _, _)| (*sf, *tf))
        .collect();
    let new_imports: BTreeSet<(&str, &str)> = new_metric
        .iter()
        .filter(|(sf, _, tf, _, kind)| *kind == "Imports" && sf != tf)
        .map(|(sf, _, tf, _, _)| (*sf, *tf))
        .collect();
    let imports_unchanged = prev_imports == new_imports;

    // Update god_nodes incrementally when only edges/sizes on touched files changed.
    let god_nodes = if edges_unchanged && sizes_unchanged {
        prev_intel.god_nodes.clone()
    } else if edges_unchanged && deleted_files.is_empty() {
        // Only symbol_sizes on touched files changed — patch body_nodes & byte_span in place.
        let mut size_by_id: BTreeMap<&str, (Option<u32>, usize)> = BTreeMap::new();
        for rec in &new_sizes_touched {
            let byte_span = rec.byte_span();
            size_by_id
                .entry(rec.qualified_name.as_str())
                .and_modify(|(nodes, bytes)| {
                    *nodes = match (*nodes, rec.body_nodes) {
                        (Some(a), Some(b)) => Some(a.max(b)),
                        (Some(a), None) => Some(a),
                        (None, Some(b)) => Some(b),
                        (None, None) => None,
                    };
                    *bytes = (*bytes).max(byte_span);
                })
                .or_insert((rec.body_nodes, byte_span));
        }
        let mut nodes = prev_intel.god_nodes.clone();
        for node in &mut nodes {
            if touched_files.contains(&node.path) {
                match size_by_id.get(node.id.as_str()) {
                    Some((bn, bs)) => {
                        node.body_nodes = *bn;
                        node.byte_span = Some(*bs);
                    }
                    None => {
                        node.body_nodes = None;
                        node.byte_span = None;
                    }
                }
            }
        }
        nodes
    } else {
        // Apply degree delta for changed symbol pairs incident to touched files.
        let prev_pairs: BTreeSet<(&str, &str)> = prev_metric
            .iter()
            .filter(|(_, s, _, t, _)| s != t)
            .map(|(_, s, _, t, _)| (*s, *t))
            .collect();
        let new_pairs: BTreeSet<(&str, &str)> = new_metric
            .iter()
            .filter(|(_, s, _, t, _)| s != t)
            .map(|(_, s, _, t, _)| (*s, *t))
            .collect();

        let mut node_map: BTreeMap<String, GodNode> = prev_intel
            .god_nodes
            .iter()
            .cloned()
            .map(|n| (n.id.clone(), n))
            .collect();

        let mut touched_ids: BTreeSet<String> = BTreeSet::new();
        for &(s, t) in prev_pairs.difference(&new_pairs) {
            if let Some(n) = node_map.get_mut(s) {
                n.degree = n.degree.saturating_sub(1);
                n.fan_out = n.fan_out.saturating_sub(1);
                touched_ids.insert(s.to_string());
            }
            if let Some(n) = node_map.get_mut(t) {
                n.degree = n.degree.saturating_sub(1);
                n.fan_in = n.fan_in.saturating_sub(1);
                touched_ids.insert(t.to_string());
            }
        }
        for &(s, t) in new_pairs.difference(&prev_pairs) {
            let (sp, sn) = god_node_path_and_name(s);
            if !is_test_path(sp) {
                let entry = node_map.entry(s.to_string()).or_insert_with(|| GodNode {
                    id: s.to_string(),
                    path: sp.to_string(),
                    name: sn.to_string(),
                    degree: 0,
                    fan_in: 0,
                    fan_out: 0,
                    body_nodes: None,
                    byte_span: None,
                });
                entry.degree += 1;
                entry.fan_out += 1;
                touched_ids.insert(s.to_string());
            }
            let (tp, tn) = god_node_path_and_name(t);
            if !is_test_path(tp) {
                let entry = node_map.entry(t.to_string()).or_insert_with(|| GodNode {
                    id: t.to_string(),
                    path: tp.to_string(),
                    name: tn.to_string(),
                    degree: 0,
                    fan_in: 0,
                    fan_out: 0,
                    body_nodes: None,
                    byte_span: None,
                });
                entry.degree += 1;
                entry.fan_in += 1;
                touched_ids.insert(t.to_string());
            }
        }

        // Remove nodes whose degree dropped to 0.
        node_map.retain(|_, n| n.degree > 0);

        // Refresh size metadata for newly added or size-changed nodes.
        let mut size_by_id: BTreeMap<&str, (Option<u32>, usize)> = BTreeMap::new();
        for rec in new_symbol_sizes {
            if touched_files.contains(&rec.file_path) || touched_ids.contains(&rec.qualified_name) {
                let byte_span = rec.byte_span();
                size_by_id
                    .entry(rec.qualified_name.as_str())
                    .and_modify(|(nodes, bytes)| {
                        *nodes = match (*nodes, rec.body_nodes) {
                            (Some(a), Some(b)) => Some(a.max(b)),
                            (Some(a), None) => Some(a),
                            (None, Some(b)) => Some(b),
                            (None, None) => None,
                        };
                        *bytes = (*bytes).max(byte_span);
                    })
                    .or_insert((rec.body_nodes, byte_span));
            }
        }
        for (id, node) in &mut node_map {
            if touched_files.contains(&node.path) || touched_ids.contains(id) {
                match size_by_id.get(id.as_str()) {
                    Some((bn, bs)) => {
                        node.body_nodes = *bn;
                        node.byte_span = Some(*bs);
                    }
                    None => {
                        node.body_nodes = None;
                        node.byte_span = None;
                    }
                }
            }
        }

        let mut ranked: Vec<GodNode> = node_map.into_values().collect();
        ranked.sort_by(|l, r| r.degree.cmp(&l.degree).then_with(|| l.id.cmp(&r.id)));
        ranked
    };

    // Update file_coupling incrementally.
    let file_coupling = if edges_unchanged
        && sizes_unchanged
        && deleted_files.is_empty()
        && prev_known_count == new_non_test_known_count
    {
        prev_intel.file_coupling.clone()
    } else {
        let prev_coupling_pairs: BTreeSet<(&str, &str)> = prev_metric
            .iter()
            .filter(|(sf, _, tf, _, _)| sf != tf && !is_test_path(sf) && !is_test_path(tf))
            .map(|(sf, _, tf, _, _)| (*sf, *tf))
            .collect();
        let new_coupling_pairs: BTreeSet<(&str, &str)> = new_metric
            .iter()
            .filter(|(sf, _, tf, _, _)| sf != tf && !is_test_path(sf) && !is_test_path(tf))
            .map(|(sf, _, tf, _, _)| (*sf, *tf))
            .collect();

        let prev_call_pairs: BTreeSet<(&str, &str)> = prev_metric
            .iter()
            .filter(|(sf, _, tf, _, k)| {
                *k == "Calls" && sf != tf && !is_test_path(sf) && !is_test_path(tf)
            })
            .map(|(sf, _, tf, _, _)| (*sf, *tf))
            .collect();
        let new_call_pairs: BTreeSet<(&str, &str)> = new_metric
            .iter()
            .filter(|(sf, _, tf, _, k)| {
                *k == "Calls" && sf != tf && !is_test_path(sf) && !is_test_path(tf)
            })
            .map(|(sf, _, tf, _, _)| (*sf, *tf))
            .collect();

        let mut coupling_map: BTreeMap<String, FileCouplingRecord> = prev_intel
            .file_coupling
            .iter()
            .filter(|r| known_files.contains(r.path.as_str()) && !is_test_path(&r.path))
            .cloned()
            .map(|r| (r.path.clone(), r))
            .collect();

        for &path in known_files {
            if !is_test_path(path) {
                coupling_map
                    .entry(path.to_string())
                    .or_insert_with(|| FileCouplingRecord {
                        path: path.to_string(),
                        fan_in: 0,
                        call_fan_in: 0,
                        symbol_count: None,
                        total_body_nodes: None,
                        total_symbol_bytes: None,
                    });
            }
        }

        for &(_, target) in prev_coupling_pairs.difference(&new_coupling_pairs) {
            if let Some(rec) = coupling_map.get_mut(target) {
                rec.fan_in = rec.fan_in.saturating_sub(1);
            }
        }
        for &(_, target) in new_coupling_pairs.difference(&prev_coupling_pairs) {
            if let Some(rec) = coupling_map.get_mut(target) {
                rec.fan_in += 1;
            }
        }
        for &(_, target) in prev_call_pairs.difference(&new_call_pairs) {
            if let Some(rec) = coupling_map.get_mut(target) {
                rec.call_fan_in = rec.call_fan_in.saturating_sub(1);
            }
        }
        for &(_, target) in new_call_pairs.difference(&prev_call_pairs) {
            if let Some(rec) = coupling_map.get_mut(target) {
                rec.call_fan_in += 1;
            }
        }

        // Refresh file size stats for touched files.
        let mut size_acc: BTreeMap<&str, (usize, u64, usize)> = BTreeMap::new();
        for rec in &new_sizes_touched {
            let entry = size_acc.entry(rec.file_path.as_str()).or_default();
            entry.0 += 1;
            entry.1 = entry
                .1
                .saturating_add(u64::from(rec.body_nodes.unwrap_or(0)));
            entry.2 = entry.2.saturating_add(rec.byte_span());
        }
        for path in affected_files {
            if let Some(rec) = coupling_map.get_mut(path) {
                match size_acc.get(path.as_str()) {
                    Some(&(cnt, nodes, bytes)) => {
                        rec.symbol_count = Some(cnt);
                        rec.total_body_nodes = Some(nodes);
                        rec.total_symbol_bytes = Some(bytes);
                    }
                    None => {
                        rec.symbol_count = None;
                        rec.total_body_nodes = None;
                        rec.total_symbol_bytes = None;
                    }
                }
            }
        }

        coupling_map.into_values().collect()
    };

    let circular_imports = if imports_unchanged {
        prev_intel.circular_imports.clone()
    } else {
        compute_precomputed_intel(new_edges, known_files, new_symbol_sizes).circular_imports
    };

    PrecomputedGraphIntel {
        god_nodes,
        circular_imports,
        file_coupling,
    }
}

#[cfg(all(test, feature = "parse"))]
mod tests {
    use super::*;
    use crate::bloat::symbol_sizes_from_extractions;
    use devmap_extract::extract_file;
    use devmap_resolve::Resolver;

    fn resolve(extractions: &[Extraction]) -> ResolutionResult {
        let mut r = Resolver::new();
        r.index_extractions(extractions);
        r.resolve_all(extractions).expect("resolve")
    }

    #[test]
    fn incremental_analysis_matches_full_on_local_edit() {
        let e1 = vec![
            extract_file(
                "src/a.py",
                "def helper():\n    return 1\n\ndef used():\n    return helper()\n",
            ),
            extract_file(
                "src/b.py",
                "from a import used\n\ndef main():\n    return used()\n",
            ),
            extract_file("src/c.py", "def standalone():\n    return 42\n"),
        ];
        let r1 = resolve(&e1);
        let a1 = crate::analyze_with_packages(&e1, &r1, DiscoveryCoverage::none(), None);

        // Local comment / body edit in c.py
        let e2 = vec![
            e1[0].clone(),
            e1[1].clone(),
            extract_file("src/c.py", "def standalone():\n    return 43\n# edited\n"),
        ];
        let r2 = resolve(&e2);
        let full = crate::analyze_with_packages(&e2, &r2, DiscoveryCoverage::none(), None);

        let affected = BTreeSet::from(["src/c.py".to_string()]);
        let deleted = BTreeSet::new();
        let outcome = analyze_incremental(IncrementalAnalysisInput {
            prev_extractions: &e1,
            prev_resolution: &r1,
            prev_analysis: &a1,
            new_extractions: &e2,
            new_resolution: &r2,
            discovery: DiscoveryCoverage::none(),
            packages: None,
            affected_files: &affected,
            deleted_files: &deleted,
            full: false,
            manifest_changed: false,
        });

        assert!(
            outcome.incremental,
            "local edit should use incremental path, got fallback={:?}",
            outcome.fallback_reason
        );
        assert!(!outcome.communities_changed);
        assert_eq!(
            serde_json::to_string(&outcome.summary).unwrap(),
            serde_json::to_string(&full).unwrap(),
            "incremental summary must equal full summary"
        );
    }

    #[test]
    fn incremental_analysis_updates_dead_symbol_in_isolated_component() {
        let e1 = vec![
            extract_file("src/a.py", "def helper():\n    return 1\n"),
            extract_file(
                "src/b.py",
                "def alive():\n    return 2\n\ndef caller():\n    return alive()\n",
            ),
        ];
        let r1 = resolve(&e1);
        let a1 = crate::analyze_with_packages(&e1, &r1, DiscoveryCoverage::none(), None);

        // Add a new dead function in src/a.py
        let e2 = vec![
            extract_file(
                "src/a.py",
                "def helper():\n    return 1\n\ndef newly_dead():\n    return 99\n",
            ),
            e1[1].clone(),
        ];
        let r2 = resolve(&e2);
        let full = crate::analyze_with_packages(&e2, &r2, DiscoveryCoverage::none(), None);

        let affected = BTreeSet::from(["src/a.py".to_string()]);
        let deleted = BTreeSet::new();
        let outcome = analyze_incremental(IncrementalAnalysisInput {
            prev_extractions: &e1,
            prev_resolution: &r1,
            prev_analysis: &a1,
            new_extractions: &e2,
            new_resolution: &r2,
            discovery: DiscoveryCoverage::none(),
            packages: None,
            affected_files: &affected,
            deleted_files: &deleted,
            full: false,
            manifest_changed: false,
        });

        assert!(
            outcome.incremental,
            "isolated component edit should be incremental, got fallback={:?}",
            outcome.fallback_reason
        );
        assert_eq!(
            serde_json::to_string(&outcome.summary).unwrap(),
            serde_json::to_string(&full).unwrap(),
        );
    }

    #[test]
    fn incremental_analysis_falls_back_on_full_and_manifest_change() {
        let e1 = vec![extract_file("src/a.py", "def f():\n    return 1\n")];
        let r1 = resolve(&e1);
        let a1 = crate::analyze_with_packages(&e1, &r1, DiscoveryCoverage::none(), None);
        let affected = BTreeSet::from(["src/a.py".to_string()]);
        let deleted = BTreeSet::new();

        let full_out = analyze_incremental(IncrementalAnalysisInput {
            prev_extractions: &e1,
            prev_resolution: &r1,
            prev_analysis: &a1,
            new_extractions: &e1,
            new_resolution: &r1,
            discovery: DiscoveryCoverage::none(),
            packages: None,
            affected_files: &affected,
            deleted_files: &deleted,
            full: true,
            manifest_changed: false,
        });
        assert!(!full_out.incremental);
        assert_eq!(
            full_out.fallback_reason,
            Some(IncrementalFallbackReason::FullRequested)
        );

        let man_out = analyze_incremental(IncrementalAnalysisInput {
            prev_extractions: &e1,
            prev_resolution: &r1,
            prev_analysis: &a1,
            new_extractions: &e1,
            new_resolution: &r1,
            discovery: DiscoveryCoverage::none(),
            packages: None,
            affected_files: &affected,
            deleted_files: &deleted,
            full: false,
            manifest_changed: true,
        });
        assert!(!man_out.incremental);
        assert_eq!(
            man_out.fallback_reason,
            Some(IncrementalFallbackReason::ManifestChanged)
        );
    }

    #[test]
    fn incremental_precomputed_intel_matches_full() {
        let e1 = vec![
            extract_file("api/handler.ts", "import { query } from '../store/db';\nexport function handle() { return query(); }\n"),
            extract_file("store/db.ts", "export function query() { return 1; }\nexport function extra() { return 2; }\n"),
        ];
        let r1 = resolve(&e1);
        let s1 = symbol_sizes_from_extractions(&e1);
        let k1: BTreeSet<&str> = e1.iter().map(|e| e.file_path.as_str()).collect();
        let intel1 = compute_precomputed_intel(&r1.edges, &k1, &s1);

        let e2 = vec![
            extract_file("api/handler.ts", "import { query, extra } from '../store/db';\nexport function handle() { return query() + extra(); }\n"),
            e1[1].clone(),
        ];
        let r2 = resolve(&e2);
        let s2 = symbol_sizes_from_extractions(&e2);
        let k2: BTreeSet<&str> = e2.iter().map(|e| e.file_path.as_str()).collect();
        let expected = compute_precomputed_intel(&r2.edges, &k2, &s2);

        let affected = BTreeSet::from(["api/handler.ts".to_string()]);
        let deleted = BTreeSet::new();
        let actual = update_precomputed_intel_incremental(
            &intel1, &r1.edges, &r2.edges, &s1, &s2, &k2, &affected, &deleted,
        );
        assert_eq!(actual, expected);
    }
}
