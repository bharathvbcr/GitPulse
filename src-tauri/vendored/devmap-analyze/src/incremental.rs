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
use devmap_extract::model::{EdgeKind, Extraction, ExtractionEngine, ReferenceKind, WiringKind};
use devmap_extract::wiring::is_vendored_path;
use devmap_extract::PackageManifestSet;
use devmap_resolve::interned::{EdgeRef, ResolutionView};
use devmap_resolve::model::{
    Resolution, ResolutionResult, ResolvedEdge, UnresolvedKind, UnresolvedReference,
};

use crate::arch::{infer_subsystem, is_excluded_cycle_path, DEFAULT_SUBSYSTEM_MIN_CONFIDENCE};
use crate::bloat::SymbolSizeRecord;
use crate::clones::{clone_coverage, CloneCoverage};
use crate::dead_clusters::strongly_connected_components;
use crate::edit_shape::{same_shape, same_source, ByteShift};
use crate::graph_intel::{
    compute_precomputed_intel, god_node_path_and_name, FileCouplingRecord, GodNode,
    PrecomputedGraphIntel,
};
use crate::liveness::{
    ambiguous_ledger_rows, analyze_liveness_with_coverage, is_namesake_veto_row,
    rust_cfg_test_mod_files, DiscoveryCoverage,
};
use crate::model::{AnalysisStatus, AnalysisSummary};
use crate::resolution_rate::{
    fanout_site, FanoutSite, Permille, ResolutionRate, UnresolvedTaxonomy,
};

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
    /// An affected file gives the analysis passes different facts, or the
    /// graph around it changed.
    FactsChanged,
    /// The site a dead-code row cites could not be followed to its new byte.
    EvidenceLost,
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
    /// The edited files and every other file whose resolution moved with them
    /// ([`files_with_moved_resolution`]).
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

/// The files whose resolution differs between two generations: whose uses reach
/// another target, or leave another set of unresolved rows.
///
/// Wider than the set of edited files. An edit can move an edge that has
/// neither end in an edited file: point `p/__init__.py` at another module and
/// every caller that imported the name through it calls a different file. The
/// `affected_files` of every incremental pass has to name those callers as well.
pub fn files_with_moved_resolution(
    prev: &ResolutionResult,
    new: &ResolutionResult,
) -> BTreeSet<String> {
    type EdgeRow<'a> = (
        (&'a str, &'a str, &'a str),
        (&'static str, u32),
        (Option<&'a Resolution>, Option<&'a str>),
    );
    #[derive(Default, PartialEq)]
    struct Rows<'a> {
        edges: Vec<EdgeRow<'a>>,
        unresolved: Vec<&'a UnresolvedReference>,
    }
    fn by_source(resolution: &ResolutionResult) -> HashMap<&str, Rows<'_>> {
        let mut out: HashMap<&str, Rows<'_>> = HashMap::new();
        for edge in &resolution.edges {
            out.entry(&edge.source_file).or_default().edges.push((
                (&edge.source_symbol, &edge.target_file, &edge.target_symbol),
                (edge_kind_key(edge.edge_kind), edge.confidence.0.to_bits()),
                (edge.resolution.as_deref(), edge.details.as_deref()),
            ));
        }
        for row in &resolution.unresolved {
            out.entry(&row.source_file)
                .or_default()
                .unresolved
                .push(row);
        }
        out
    }
    let (prev, new) = (by_source(prev), by_source(new));
    let moved = new
        .iter()
        .filter(|(file, rows)| prev.get(*file) != Some(*rows));
    let gone = prev.iter().filter(|(file, _)| !new.contains_key(*file));
    moved
        .chain(gone)
        .map(|(file, _)| file.to_string())
        .collect()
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

/// Whether the previous coverage verdict still describes this corpus, so that an
/// edit which moves no file's own coverage can carry it.
///
/// `Partial` is the ordinary status of a real repository: one pattern-recovered
/// file is enough. Its counted causes are files, and an unchanged shape keeps
/// each file's charge. A corpus-wide cause is not a file's to keep.
fn coverage_carries(prev: &AnalysisSummary, discovery: &DiscoveryCoverage) -> bool {
    let status_is_per_file = match prev.status {
        AnalysisStatus::Ok => true,
        AnalysisStatus::Partial { .. } => prev
            .partial_causes
            .as_ref()
            .is_some_and(|causes| !causes.corpus_wide),
        AnalysisStatus::Timeout { .. } => false,
    };
    status_is_per_file
        && discovery.refused_files() == prev.discovery_refused_files
        && discovery.over_limit_files() == prev.over_limit_files
}

/// Whether `affected_files` give the analysis passes the same facts and the
/// same edges and ledger rows as before, byte positions aside.
fn only_positions_moved<R: ResolutionView>(
    prev_map: &HashMap<&str, &Extraction>,
    new_map: &HashMap<&str, &Extraction>,
    prev_resolution: &ResolutionResult,
    new_resolution: &R,
    affected_files: &BTreeSet<String>,
) -> bool {
    affected_files.iter().all(|path| {
        prev_map
            .get(path.as_str())
            .zip(new_map.get(path.as_str()))
            .is_some_and(|(old, new)| same_shape(old, new))
    }) && all_edges_for(prev_resolution, affected_files)
        == all_edges_for(new_resolution, affected_files)
        && ledger_rows_for(prev_resolution, affected_files)
            == ledger_rows_for(new_resolution, affected_files)
        // Which declarations an ambiguous call may reach is in neither: the
        // ledger row and its class read the same with another candidate set.
        && open_names(prev_resolution, affected_files) == open_names(new_resolution, affected_files)
}

/// Move the site byte of every dead-code row whose evidence lies in an affected
/// file, wherever the row itself is. `false` when a byte cannot be followed;
/// `reports` is then unusable.
fn move_evidence(
    reports: &mut [crate::model::DeadSymbolReport],
    prev_map: &HashMap<&str, &Extraction>,
    new_map: &HashMap<&str, &Extraction>,
    affected_files: &BTreeSet<String>,
) -> bool {
    let mut shifts: HashMap<&str, Option<ByteShift>> = HashMap::new();
    for evidence in reports.iter_mut().filter_map(|row| row.evidence.as_mut()) {
        let (Some(path), Some(byte)) = (evidence.first_path.as_deref(), evidence.first_byte) else {
            continue;
        };
        let Some(path) = affected_files.get(path) else {
            continue;
        };
        let (old, new) = (prev_map.get(path.as_str()), new_map.get(path.as_str()));
        if old.zip(new).is_some_and(|(old, new)| same_source(old, new)) {
            continue;
        }
        let shift = shifts
            .entry(path)
            .or_insert_with(|| ByteShift::between(old?, new?));
        let Some(now) = shift.as_ref().and_then(|shift| shift.moved(byte)) else {
            return false;
        };
        evidence.first_byte = Some(now);
    }
    true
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
    let mut seen_fanouts: HashSet<FanoutSite<'_>> = HashSet::new();

    for edge in resolution.edges_iter() {
        if !target_files.contains(edge.source_file) || !is_attribution(edge.edge_kind) {
            continue;
        }
        if let Some(res) = edge.resolution {
            if matches!(*res, Resolution::Unresolved { .. }) {
                continue;
            }
        }
        if fanout_site(&edge).is_some_and(|site| !seen_fanouts.insert(site)) {
            continue;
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
    .unwrap_or_else(|| {
        crate::resolution_rate::resolution_rate_view(new_extractions, new_resolution)
    })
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

/// [`EdgeSignature`] with what liveness reads of the edge's resolution: whether
/// it is one of several candidates, and whether those come from dispatch.
type LivenessEdge<'a> = (EdgeSignature<'a>, bool, bool);

/// What liveness and the resolution rate read of one ledger row. The class is
/// rendered because its borrowed form has no order to sort by.
type LedgerRow<'a> = (&'a str, &'a str, &'a str, UnresolvedKind, String, bool);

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
) -> Vec<LivenessEdge<'a>> {
    let mut out: Vec<LivenessEdge<'a>> = resolution
        .edges_iter()
        .filter(|e| files.contains(e.source_file) || files.contains(e.target_file))
        .map(|e| {
            (
                edge_sig(e),
                e.resolution
                    .is_some_and(Resolution::is_unproven_candidate_set),
                matches!(e.resolution, Some(Resolution::Dispatch { .. })),
            )
        })
        .collect();
    out.sort_unstable();
    out
}

fn ledger_rows_for<'a, R: ResolutionView>(
    resolution: &'a R,
    files: &BTreeSet<String>,
) -> Vec<LedgerRow<'a>> {
    let mut out: Vec<LedgerRow<'a>> = resolution
        .unresolved_iter()
        .filter(|u| files.contains(u.source_file))
        .map(|u| {
            (
                u.source_file,
                u.source_symbol,
                u.callee_name,
                u.kind,
                format!("{:?}", u.class),
                is_namesake_veto_row(&u),
            )
        })
        .collect();
    out.sort_unstable();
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

/// What the unresolved rows of `files` say about declarations anywhere: the names
/// that may be a call, and each ambiguous call with a declaration it may reach.
///
/// The names alone do not tell. `ext.go()` on an import and `thing.go()` on an
/// unknown receiver both leave `go` unresolved, and only the second keeps a `go`
/// of another file out of the confident tier.
fn open_names<'a, R: ResolutionView>(
    resolution: &'a R,
    files: &BTreeSet<String>,
) -> (BTreeSet<&'a str>, BTreeSet<[&'a str; 4]>) {
    let names = resolution
        .unresolved_iter()
        .filter(|row| files.contains(row.source_file) && is_namesake_veto_row(row))
        .map(|row| row.callee_name)
        .collect();
    let reached = ambiguous_ledger_rows(resolution)
        .filter(|(row, _)| files.contains(row.source_file))
        .flat_map(|(row, candidates)| {
            candidates.iter().map(move |(file, symbol)| {
                [
                    row.source_file,
                    row.source_symbol,
                    file.as_str(),
                    symbol.as_str(),
                ]
            })
        })
        .collect();
    (names, reached)
}

/// The enclosing symbol of every unresolved row of `files` that counts as a site
/// of each name it may be a call of.
fn open_sites<'a, R: ResolutionView>(
    resolution: &'a R,
    files: &BTreeSet<String>,
) -> BTreeMap<&'a str, Vec<[&'a str; 2]>> {
    let mut sites: BTreeMap<&str, Vec<[&str; 2]>> = BTreeMap::new();
    for row in resolution
        .unresolved_iter()
        .filter(|row| files.contains(row.source_file) && is_namesake_veto_row(row))
    {
        sites
            .entry(row.callee_name)
            .or_default()
            .push([row.source_file, row.source_symbol]);
    }
    for named in sites.values_mut() {
        named.sort_unstable();
    }
    sites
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

/// What `ext` says about files it has no edge to, with everything else about it
/// taken out: a package manifest decides whether an exported symbol below it can
/// be reached from outside, a configuration file names entry points, and whether
/// a Cargo package has a `src/lib.rs` decides what its manifest proves. Liveness
/// read over part of the corpus needs these files too. `None` for the rest.
fn configuration_for_others(ext: &Extraction) -> Option<Extraction> {
    let speaks = devmap_extract::wiring::module_manifest_family(&ext.file_path).is_some()
        || ext.file_path == "src/lib.rs"
        || ext.file_path.ends_with("/src/lib.rs")
        || ext
            .wiring
            .iter()
            .any(|w| w.kind == WiringKind::ConfigEntryPoint);
    speaks.then(|| Extraction {
        symbols: Vec::new(),
        calls: Vec::new(),
        references: Vec::new(),
        imports: Vec::new(),
        exports: Vec::new(),
        ..ext.clone()
    })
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
    if !coverage_carries(input.prev_analysis, &input.discovery) {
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

    if !only_positions_moved(
        &prev_map,
        &new_map,
        input.prev_resolution,
        input.new_resolution,
        input.affected_files,
    ) {
        return Err(IncrementalFallbackReason::FactsChanged);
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
    if !move_evidence(
        &mut summary.dead_symbols,
        &prev_map,
        &new_map,
        input.affected_files,
    ) {
        return Err(IncrementalFallbackReason::EvidenceLost);
    }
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
    if !coverage_carries(input.prev_analysis, &input.discovery) {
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

    // Fast path 1: the affected files give every pass the same facts and only
    // moved bytes (comment, formatting, literal and expression edits).
    if only_positions_moved(
        &prev_map,
        &new_map,
        input.prev_resolution,
        input.new_resolution,
        input.affected_files,
    ) {
        let mut summary = input.prev_analysis.clone();
        if !move_evidence(
            &mut summary.dead_symbols,
            &prev_map,
            &new_map,
            input.affected_files,
        ) {
            return fallback_full(
                &input,
                precomputed_clone_coverage,
                IncrementalFallbackReason::EvidenceLost,
            );
        }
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

    // The component splice below re-derives liveness from part of the corpus, so
    // it cannot apply a coverage ceiling the whole corpus earned.
    if !matches!(input.prev_analysis.status, AnalysisStatus::Ok)
        || input.discovery.charged() > 0
        || input.discovery.charged_over_limit().next().is_some()
    {
        return fallback_full(
            &input,
            precomputed_clone_coverage,
            IncrementalFallbackReason::CoverageOrStatusChanged,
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
    if prev_unresolved_names != new_unresolved_names
        || open_names(input.prev_resolution, input.affected_files)
            != open_names(input.new_resolution, input.affected_files)
    {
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
        .filter_map(|e| {
            if component_files.contains(&e.file_path) {
                Some(e.clone())
            } else {
                configuration_for_others(e)
            }
        })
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
    let component_has_swift = component_extractions.iter().any(|e| e.language == "swift");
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
        // An exported Go interface is satisfied by a type of any package, and a
        // Swift `extension` in any file gives a type a conformance.
        if e.language == "go" && !component_go_dirs.is_empty() && !e.go_interface_methods.is_empty()
        {
            return true;
        }
        if e.language == "swift"
            && component_has_swift
            && e.references.iter().any(|r| {
                matches!(
                    r.kind,
                    ReferenceKind::Heritage | ReferenceKind::HeritageInterface
                )
            })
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
    // Whether a Rust file is test-only is decided by the files that mount it,
    // and theirs by the files above. The mount edges normally hold all of them in
    // one component; where they do not, the component alone would read the file
    // as production code, or keep the old verdict of a file outside it.
    let test_mods = rust_cfg_test_mod_files(input.new_extractions);
    let test_mods_differ = test_mods != rust_cfg_test_mod_files(input.prev_extractions)
        || (!test_mods.is_empty() && {
            let own = rust_cfg_test_mod_files(&component_extractions);
            component_files
                .iter()
                .any(|file| test_mods.contains(file) != own.contains(file))
        });
    if external_exemption_hits_component || test_mods_differ {
        return fallback_full(
            &input,
            precomputed_clone_coverage,
            IncrementalFallbackReason::GlobalExemptionChanged,
        );
    }

    // A row of a file outside the component keeps its evidence, and a call the
    // affected files leave unbound is counted there by name alone: the row says
    // how many sites name it, and where in which file the first one is.
    let was = open_sites(input.prev_resolution, input.affected_files);
    let is = open_sites(input.new_resolution, input.affected_files);
    let outside_evidence_moved = input.prev_analysis.dead_symbols.iter().any(|row| {
        let Some(evidence) = &row.evidence else {
            return false;
        };
        let name = row.symbol_name.rsplit("::").next().unwrap_or_default();
        let name = name.rsplit('.').next().unwrap_or(name);
        !component_files.contains(&row.file_path)
            && (was.get(name) != is.get(name)
                || evidence
                    .first_path
                    .as_ref()
                    .is_some_and(|path| input.affected_files.contains(path)))
    });
    if outside_evidence_moved {
        return fallback_full(
            &input,
            precomputed_clone_coverage,
            IncrementalFallbackReason::EvidenceLost,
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
    // A file can become or stop being wholly dead with no cluster on either side.
    let prev_component_unreachable = input
        .prev_analysis
        .dead_clusters
        .unreachable_files
        .iter()
        .filter(|path| component_files.contains(*path));
    let unreachable_changed = !component_clusters
        .unreachable_files
        .iter()
        .eq(prev_component_unreachable);
    if !component_clusters.clusters.is_empty() || prev_component_had_cluster || unreachable_changed
    {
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
/// caller/callee neighborhoods. `affected_files` has to name every file whose
/// metric edges moved, edited or not: [`files_with_moved_resolution`].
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

    /// Runs one edit of `before[0]` through the incremental and the full pass.
    fn edit(
        before: &[(&str, &str)],
        after: &str,
    ) -> (AnalysisSummary, IncrementalAnalysisOutcome, AnalysisSummary) {
        let mut e1: Vec<Extraction> = before.iter().map(|(p, s)| extract_file(p, s)).collect();
        for ext in e1.iter_mut().filter(|ext| ext.file_path == HOLE.0) {
            ext.parse_outcome = devmap_extract::ParseOutcome::Fallback {
                reason: "no linked tree-sitter grammar".to_string(),
            };
            ext.engine = ExtractionEngine::RegexFallback {
                requested_language: "python".to_string(),
            };
        }
        let r1 = resolve(&e1);
        let a1 = crate::analyze_with_packages(&e1, &r1, DiscoveryCoverage::none(), None);
        let mut e2 = e1.clone();
        e2[0] = extract_file(before[0].0, after);
        let r2 = resolve(&e2);
        let full = crate::analyze_with_packages(&e2, &r2, DiscoveryCoverage::none(), None);
        let affected = BTreeSet::from([before[0].0.to_string()]);
        let outcome = analyze_incremental(IncrementalAnalysisInput {
            prev_extractions: &e1,
            prev_resolution: &r1,
            prev_analysis: &a1,
            new_extractions: &e2,
            new_resolution: &r2,
            discovery: DiscoveryCoverage::none(),
            packages: None,
            affected_files: &affected,
            deleted_files: &BTreeSet::new(),
            full: false,
            manifest_changed: false,
        });
        assert_eq!(
            serde_json::to_string(&outcome.summary).unwrap(),
            serde_json::to_string(&full).unwrap(),
            "incremental summary must equal full summary (fallback={:?})",
            outcome.fallback_reason
        );
        (a1, outcome, full)
    }

    /// A pattern-recovered file: the hole that makes a real repository Partial.
    const HOLE: (&str, &str) = ("src/hole.py", "def shown():\n    return 1\n");

    fn evidence_bytes(summary: &AnalysisSummary, path: &str) -> Vec<Option<u32>> {
        summary
            .dead_symbols
            .iter()
            .filter_map(|row| row.evidence.as_ref())
            .filter(|evidence| evidence.first_path.as_deref() == Some(path))
            .map(|evidence| evidence.first_byte)
            .collect()
    }

    #[test]
    fn an_edit_that_only_moves_bytes_is_incremental_on_a_partial_corpus() {
        let caller = "def go(x):\n    return x.orphan()\n";
        let files = [
            ("src/caller.py", caller),
            ("src/lib.py", "class K:\n    def _pad(self):\n        return 1\n\n    def orphan(self):\n        return 1\n\n\nclass L:\n    def orphan(self):\n        return 2\n"),
            HOLE,
        ];
        let (before, outcome, full) = edit(&files, &format!("# a new header comment\n{caller}"));
        assert!(
            matches!(before.status, AnalysisStatus::Partial { .. }),
            "fixture precondition: the corpus is partial, got {:?}",
            before.status
        );
        assert!(outcome.incremental, "{:?}", outcome.fallback_reason);
        let (was, now) = (
            evidence_bytes(&before, "src/caller.py"),
            evidence_bytes(&full, "src/caller.py"),
        );
        assert!(
            !was.is_empty(),
            "fixture precondition: a row cites the edited file"
        );
        assert_ne!(was, now, "fixture precondition: the cited byte moved");
    }

    #[test]
    fn an_edit_that_changes_a_fact_liveness_reads_matches_a_full_pass() {
        let lib = ("src/lib.py", "def helper():\n    return 1\n");
        for (name, path, was, now) in [
            (
                "a call gone",
                "src/a.py",
                "from lib import helper\ndef go():\n    return helper()\n",
                "from lib import helper\ndef go():\n    return 1\n",
            ),
            (
                "a base class",
                "src/a.py",
                "class A:\n    def run(self):\n        return 1\n",
                "import torch\nclass A(torch.nn.Module):\n    def run(self):\n        return 1\n",
            ),
            (
                "same length, new base",
                "src/a.py",
                "class A(Bcd):\n    def run(self):\n        return 1\n",
                "class A(Xyz):\n    def run(self):\n        return 1\n",
            ),
            (
                "a decorator",
                "src/a.py",
                "def go():\n    return 1\n",
                "@app.route('/x')\ndef go():\n    return 1\n",
            ),
            (
                "visibility",
                "src/a.rs",
                "pub fn go() -> u32 { 1 }\n",
                "fn go() -> u32 { 1 }\n",
            ),
            (
                "test scope",
                "src/a.rs",
                "fn go() -> u32 { 1 }\n",
                "#[cfg(test)]\nfn go() -> u32 { 1 }\n",
            ),
            (
                "build constraint",
                "src/a.go",
                "package a\nfunc run() int { return 1 }\n",
                "//go:build linux\n\npackage a\nfunc run() int { return 1 }\n",
            ),
        ] {
            // `edit` asserts parity. Without the hole the component splice may
            // answer; with it the only incremental path is the carry.
            edit(&[(path, was), lib], now);
            let (_, outcome, _) = edit(&[(path, was), lib, HOLE], now);
            assert!(!outcome.incremental, "{name} was carried");
        }
    }

    /// A row of a file with no edge to the edited one counts the sites the edited
    /// file leaves unbound under its name. `edit` asserts parity.
    #[test]
    fn a_row_elsewhere_that_counts_an_unbound_call_here_matches_a_full_pass() {
        let one = "def d(x):\n    x.orphan()\nd(1)\n";
        let lib = (
            "src/lib.py",
            "class K:\n    def orphan(self):\n        return 1\n",
        );
        for now in [
            "def d(x):\n    x.orphan()\n    x.orphan()\nd(1)\n",
            "def d(x):\n    y = 1\n    y = d\n    x.orphan()\nd(1)\n",
        ] {
            let (before, _, full) = edit(&[("src/a.py", one), lib], now);
            let evidence = |summary: &AnalysisSummary| {
                summary
                    .dead_symbols
                    .iter()
                    .find(|row| row.file_path == lib.0 && row.symbol_name.ends_with("orphan"))
                    .and_then(|row| row.evidence.clone())
            };
            assert!(evidence(&before).is_some(), "fixture precondition");
            assert_ne!(evidence(&before), evidence(&full), "fixture precondition");
        }
    }

    /// Files with no edge to the edited one decide what its declarations are:
    /// the manifest above it, the file that says the package has a library, the
    /// one that names it as an entry point, an interface or a conformance
    /// declared elsewhere. `edit` asserts parity.
    #[test]
    fn a_declaration_judged_through_a_file_it_has_no_edge_to_matches_a_full_pass() {
        let cargo = (
            "Cargo.toml",
            "[package]\nname = \"d\"\nversion = \"0.1.0\"\n",
        );
        let bin = "fn main() { run(); }\nfn run() { help(); }\nfn help() {}\npub fn dead() {}\n";
        let bin_now =
            "fn main() { run(); help(); }\nfn run() { help(); }\nfn help() {}\npub fn dead() {}\n";
        let lib = ("src/lib.rs", "pub fn z() {}\n");
        let (_, outcome, full) = edit(&[("src/main.rs", bin), cargo], bin_now);
        assert!(outcome.incremental, "{:?}", outcome.fallback_reason);
        let proof = |summary: &AnalysisSummary| {
            summary
                .dead_symbols
                .iter()
                .any(|row| row.symbol_name == "dead" && !row.is_exempt)
        };
        assert!(proof(&full), "fixture precondition: the manifest judges it");
        let (_, _, full) = edit(&[("src/main.rs", bin), cargo, lib], bin_now);
        assert!(
            !proof(&full),
            "fixture precondition: a library publishes it"
        );

        let ts = "export function dead() { return 1; }\nfunction help() { return 1; }\nfunction run() { return help(); }\nrun();\n";
        edit(
            &[
                ("m.ts", ts),
                ("package.json", "{\"name\":\"x\",\"private\":true}\n"),
            ],
            &format!("{ts}help();\n"),
        );
        let py = "def dead():\n    return 1\ndef help():\n    return 1\nif __name__ == \"__main__\":\n    help()\n";
        edit(
            &[
                ("m.py", py),
                (
                    "pyproject.toml",
                    "[project]\nname = \"x\"\n[project.scripts]\ny = \"m:dead\"\n",
                ),
            ],
            &format!("{py}    help()\n"),
        );
        let go = "package main\n\ntype K struct{}\n\nfunc (k *K) Go() {}\nfunc help() {}\nfunc main() { var k K; _ = k; help() }\n";
        edit(
            &[
                ("cmd/main.go", go),
                ("p/p.go", "package p\n\ntype Doer interface { Go() }\n"),
            ],
            &go.replace("help() }", "help(); help() }"),
        );
        let swift =
            "struct K { private var x: Int = 1 }\nfunc help() {}\nfunc run() { help() }\nrun()\n";
        edit(
            &[("a.swift", swift), ("b.swift", "extension K: Codable {}\n")],
            &format!("{swift}help()\n"),
        );
        let module = "fn help() {}\nfn run() { help(); }\npub fn dead() { run(); }\n";
        edit(
            &[
                ("src/m/t.rs", module),
                ("src/m.rs", "#[cfg(test)]\nmod t;\n"),
                ("src/lib.rs", "mod m;\n"),
                cargo,
            ],
            &module.replace("run(); }", "run(); help(); }"),
        );
    }

    #[test]
    fn a_partially_parsed_file_is_never_carried() {
        let broken = "def ok():\n    return 1\n\ndef broken(:\n    pass )(\n";
        let (_, outcome, _) = edit(&[("src/a.py", broken), HOLE], &format!("# c\n{broken}"));
        assert!(!outcome.incremental);
    }

    /// What mounts a Rust file decides whether it is a test file. A component
    /// that holds the file and not what mounts it must not answer for it.
    #[test]
    fn a_component_without_the_mounting_file_does_not_answer_for_a_test_module() {
        let mounts = [
            extract_file("src/lib.rs", "#[cfg(test)]\nmod suite;\n"),
            extract_file("src/suite.rs", "mod helpers;\n"),
        ];
        let helpers = |body: &str| extract_file("src/suite/helpers.rs", body);
        let unlinked = |extractions: &[Extraction]| {
            let mut resolution = resolve(extractions);
            resolution
                .edges
                .retain(|edge| edge.edge_kind != EdgeKind::Imports);
            resolution
        };
        let mut e1 = mounts.to_vec();
        e1.push(helpers("fn one() -> u32 { 1 }\n"));
        let r1 = unlinked(&e1);
        let a1 = crate::analyze_with_packages(&e1, &r1, DiscoveryCoverage::none(), None);
        let mut e2 = mounts.to_vec();
        e2.push(helpers("fn one() -> u32 { 1 }\nfn two() -> u32 { 2 }\n"));
        let r2 = unlinked(&e2);
        let full = crate::analyze_with_packages(&e2, &r2, DiscoveryCoverage::none(), None);
        assert!(
            full.dead_symbols
                .iter()
                .any(|row| row.symbol_name.ends_with("two") && row.is_exempt),
            "{:?}",
            full.dead_symbols
        );
        let affected = BTreeSet::from(["src/suite/helpers.rs".to_string()]);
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
        assert_eq!(
            serde_json::to_string(&outcome.summary.dead_symbols).unwrap(),
            serde_json::to_string(&full.dead_symbols).unwrap(),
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

    /// A file made only of dead functions is listed with no cluster to show for
    /// it, so the list has to be compared, not only the clusters.
    #[test]
    fn an_edit_that_kills_or_revives_a_whole_file_updates_the_unreachable_files() {
        let live = "def go():\n    return 1\n\n\ngo()\n";
        let dead = "def go():\n    return 1\n\n\n1234\n";
        let other = extract_file(
            "src/b.py",
            "def alive():\n    return 2\n\ndef caller():\n    return alive()\n",
        );
        for (name, was, now) in [("killed", live, dead), ("revived", dead, live)] {
            let e1 = vec![extract_file("src/a.py", was), other.clone()];
            let r1 = resolve(&e1);
            let a1 = crate::analyze_with_packages(&e1, &r1, DiscoveryCoverage::none(), None);
            let e2 = vec![extract_file("src/a.py", now), other.clone()];
            let r2 = resolve(&e2);
            let full = crate::analyze_with_packages(&e2, &r2, DiscoveryCoverage::none(), None);
            assert!(
                a1.dead_clusters.clusters.is_empty() && full.dead_clusters.clusters.is_empty(),
                "{name}: the fixture must have no cluster on either side"
            );
            assert_ne!(
                a1.dead_clusters.unreachable_files, full.dead_clusters.unreachable_files,
                "{name}: the fixture must change which files are wholly dead"
            );
            let outcome = analyze_incremental(IncrementalAnalysisInput {
                prev_extractions: &e1,
                prev_resolution: &r1,
                prev_analysis: &a1,
                new_extractions: &e2,
                new_resolution: &r2,
                discovery: DiscoveryCoverage::none(),
                packages: None,
                affected_files: &BTreeSet::from(["src/a.py".to_string()]),
                deleted_files: &BTreeSet::new(),
                full: false,
                manifest_changed: false,
            });
            assert_eq!(
                serde_json::to_string(&outcome.summary).unwrap(),
                serde_json::to_string(&full).unwrap(),
                "{name}: incremental={} fallback={:?}",
                outcome.incremental,
                outcome.fallback_reason
            );
        }
    }

    /// No edge joins the caller to `gone`, so the caller's component does not hold
    /// the row that each of these changes. The unresolved names are the same on
    /// both sides, and so is every declaration.
    #[test]
    fn a_verdict_an_unbound_call_elsewhere_decides_is_recomputed() {
        use devmap_resolve::model::{LangFamily, UnresolvedClass, UnresolvedKind};
        let files = vec![
            extract_file(
                "web/app.ts",
                "export function run(thing) {\n  thing.gone();\n}\n",
            ),
            extract_file(
                "web/lib.ts",
                "export const kept = 1;\n\nfunction gone() {\n  return kept;\n}\n",
            ),
        ];
        let ledger = |class: UnresolvedClass, resolution: Resolution| {
            let mut rows = resolve(&files);
            rows.unresolved = vec![UnresolvedReference {
                source_file: "web/app.ts".to_string(),
                source_symbol: "web/app.ts::run".to_string(),
                callee_name: "gone".to_string(),
                kind: UnresolvedKind::Call,
                resolution: std::sync::Arc::new(resolution),
                class,
                receiver: None,
                site: None,
            }];
            rows
        };
        let unbound = || Resolution::Unresolved {
            reason: "test fixture".to_string(),
        };
        let imported = ledger(
            UnresolvedClass::External {
                module: "ext".to_string(),
            },
            unbound(),
        );
        let bare = ledger(UnresolvedClass::Unresolved, unbound());
        let candidate = |file: &str| (file.to_string(), format!("{file}::gone"));
        let ambiguous = ledger(
            UnresolvedClass::Unresolved,
            Resolution::AmbiguousGlobal {
                candidates: vec![candidate("web/lib.ts"), candidate("web/old.ts")].into(),
                family: LangFamily::JsTs,
            },
        );
        for (name, before, after) in [
            ("a first veto", &imported, &bare),
            ("the last veto", &bare, &imported),
            ("a first candidate", &bare, &ambiguous),
            ("the last candidate", &ambiguous, &bare),
        ] {
            let analyze = |rows: &ResolutionResult| {
                crate::analyze_with_packages(&files, rows, DiscoveryCoverage::none(), None)
            };
            let (prev, full) = (analyze(before), analyze(after));
            let dead =
                |summary: &AnalysisSummary| serde_json::to_string(&summary.dead_symbols).unwrap();
            assert_ne!(dead(&prev), dead(&full), "{name}: the fixture must move it");
            let outcome = analyze_incremental(IncrementalAnalysisInput {
                prev_extractions: &files,
                prev_resolution: before,
                prev_analysis: &prev,
                new_extractions: &files,
                new_resolution: after,
                discovery: DiscoveryCoverage::none(),
                packages: None,
                affected_files: &BTreeSet::from(["web/app.ts".to_string()]),
                deleted_files: &BTreeSet::new(),
                full: false,
                manifest_changed: false,
            });
            assert_eq!(dead(&outcome.summary), dead(&full), "{name}");
        }
    }

    /// The names an edit leaves unbound are the same, so no verdict moves. How
    /// many calls may reach `gone`, and which is the first, does, and the row
    /// that says so belongs to a file no edge joins to the edited one.
    #[test]
    fn an_edit_moves_the_sites_a_dead_row_of_another_file_counts() {
        use devmap_resolve::model::{UnresolvedClass, UnresolvedKind};
        let files = vec![
            extract_file(
                "web/app.ts",
                "export function ahead(thing) {\n  return thing;\n}\nexport function run(thing) {\n  thing.gone();\n}\n",
            ),
            extract_file(
                "web/lib.ts",
                "export const kept = 1;\n\nfunction gone() {\n  return kept;\n}\n",
            ),
        ];
        let ledger = |callers: &[&str]| {
            let mut rows = resolve(&files);
            rows.unresolved = callers
                .iter()
                .map(|caller| UnresolvedReference {
                    source_file: "web/app.ts".to_string(),
                    source_symbol: format!("web/app.ts::{caller}"),
                    callee_name: "gone".to_string(),
                    kind: UnresolvedKind::Call,
                    resolution: std::sync::Arc::new(Resolution::Unresolved {
                        reason: "test fixture".to_string(),
                    }),
                    class: UnresolvedClass::Unresolved,
                    receiver: None,
                    site: None,
                })
                .collect();
            rows
        };
        let (one, two, earlier) = (
            ledger(&["run"]),
            ledger(&["run", "run"]),
            ledger(&["ahead"]),
        );
        for (name, before, after) in [
            ("a second call", &one, &two),
            ("one call fewer", &two, &one),
            ("another first caller", &one, &earlier),
        ] {
            let analyze = |rows: &ResolutionResult| {
                crate::analyze_with_packages(&files, rows, DiscoveryCoverage::none(), None)
            };
            let (prev, full) = (analyze(before), analyze(after));
            let dead =
                |summary: &AnalysisSummary| serde_json::to_string(&summary.dead_symbols).unwrap();
            assert_ne!(dead(&prev), dead(&full), "{name}: the fixture must move it");
            let outcome = analyze_incremental(IncrementalAnalysisInput {
                prev_extractions: &files,
                prev_resolution: before,
                prev_analysis: &prev,
                new_extractions: &files,
                new_resolution: after,
                discovery: DiscoveryCoverage::none(),
                packages: None,
                affected_files: &BTreeSet::from(["web/app.ts".to_string()]),
                deleted_files: &BTreeSet::new(),
                full: false,
                manifest_changed: false,
            });
            assert_eq!(dead(&outcome.summary), dead(&full), "{name}");
        }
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
