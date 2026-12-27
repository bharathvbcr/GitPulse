//! Typed honesty and caveat contract shared across query responses and CLI/MCP surfaces.
//!
//! Previously, coverage gaps, traversal caps, call-blind start checks, and
//! search-scope notes were concatenated into a single semicolon-delimited
//! `walk_incomplete: Option<String>`. Downstream renderers had to split on `;`
//! and guess whether a response was a depth-only stop (`note:`) or a real
//! coverage gap (`warning:`).
//!
//! [`HonestySummary`] carries structured [`HonestyCaveat`] items with explicit
//! [`HonestySeverity`] (`Note` vs `Warning`), [`HonestyCategory`], optional
//! count, and human-readable message. The legacy `walk_incomplete` string on
//! [`crate::Response`] and [`crate::EvidencePack`] is derived from it so
//! existing JSON callers continue working unchanged.

use devmap_analyze::traversal::TraversalStop;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Severity of an honesty caveat.
///
/// `Note` is reserved strictly for a caller-requested bound stop (such as
/// `--depth` alone) with no accompanying coverage gap or cap. Every coverage
/// gap, budget/node cap, call-blind start, or unchecked-file warning is
/// `Warning`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HonestySeverity {
    Note,
    Warning,
}

/// Machine-readable category of an honesty caveat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HonestyCategory {
    DepthLimit,
    NodeLimit,
    EdgeCap,
    StartsDropped,
    CallBlind,
    CoverageGap,
    UnresolvedAttribution,
    ParseFailure,
    SearchScope,
    Overlay,
    StaleStore,
    UnexaminedRepo,
    ManifestGap,
    CrossRepoSkipped,
    Other,
}

/// One structured honesty caveat attached to a query response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HonestyCaveat {
    /// Traversal stopped solely at the caller's requested depth limit (`--depth`).
    DepthStop { depth: usize, message: String },
    /// Traversal stopped because of a node cap, dropped starts, or unrecorded edges.
    WalkCap {
        category: HonestyCategory,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        count: Option<usize>,
        message: String,
    },
    /// One or more start files were in a call-blind language or exceeded the
    /// start-file check cap (`MAX_CALL_BLIND_FILES_CHECKED`).
    CallBlind {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        count: Option<usize>,
        #[serde(default, skip_serializing_if = "is_zero")]
        unchecked: usize,
        message: String,
    },
    /// Corpus, analysis, attribution, parse, or search-scope coverage caveat.
    CoverageGap {
        category: HonestyCategory,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        count: Option<usize>,
        message: String,
    },
    /// Non-warning operational note (for example, an optional auxiliary index
    /// such as `lexical.bin` was not built so standalone ranking was used).
    Note {
        category: HonestyCategory,
        message: String,
    },
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

impl HonestyCaveat {
    pub fn severity(&self) -> HonestySeverity {
        match self {
            Self::DepthStop { .. } | Self::Note { .. } => HonestySeverity::Note,
            Self::WalkCap { .. } | Self::CallBlind { .. } | Self::CoverageGap { .. } => {
                HonestySeverity::Warning
            }
        }
    }

    pub fn category(&self) -> HonestyCategory {
        match self {
            Self::DepthStop { .. } => HonestyCategory::DepthLimit,
            Self::WalkCap { category, .. }
            | Self::CoverageGap { category, .. }
            | Self::Note { category, .. } => *category,
            Self::CallBlind { .. } => HonestyCategory::CallBlind,
        }
    }

    pub fn count(&self) -> Option<usize> {
        match self {
            Self::DepthStop { depth, .. } => Some(*depth),
            Self::WalkCap { count, .. } | Self::CoverageGap { count, .. } => *count,
            Self::CallBlind {
                count, unchecked, ..
            } => count.or_else(|| (*unchecked > 0).then_some(*unchecked)),
            Self::Note { .. } => None,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::DepthStop { message, .. }
            | Self::WalkCap { message, .. }
            | Self::CallBlind { message, .. }
            | Self::CoverageGap { message, .. }
            | Self::Note { message, .. } => message,
        }
    }

    pub fn coverage_gap(
        category: HonestyCategory,
        count: Option<usize>,
        message: impl Into<String>,
    ) -> Self {
        Self::CoverageGap {
            category,
            count,
            message: message.into(),
        }
    }

    pub fn note(category: HonestyCategory, message: impl Into<String>) -> Self {
        Self::Note {
            category,
            message: message.into(),
        }
    }
}

/// Ordered list of structured caveats for a query response.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HonestySummary {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub caveats: Vec<HonestyCaveat>,
    /// Exact count of traversed edges dropped by the token budget at each hop
    /// depth (1-based). Empty, and omitted from JSON, when no edges were
    /// dropped.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub omitted_by_depth: BTreeMap<usize, usize>,
}

impl HonestySummary {
    pub fn is_empty(&self) -> bool {
        self.caveats.is_empty() && self.omitted_by_depth.is_empty()
    }

    pub fn push(&mut self, caveat: HonestyCaveat) {
        if !caveat.message().trim().is_empty() {
            self.caveats.push(caveat);
        }
    }

    pub fn push_coverage_gap(
        &mut self,
        category: HonestyCategory,
        count: Option<usize>,
        message: impl Into<String>,
    ) {
        self.push(HonestyCaveat::coverage_gap(category, count, message));
    }

    pub fn record_omitted_by_depth(&mut self, omitted: BTreeMap<usize, usize>) {
        for (depth, count) in omitted {
            if count > 0 {
                *self.omitted_by_depth.entry(depth).or_insert(0) += count;
            }
        }
    }

    pub fn extend(&mut self, other: HonestySummary) {
        for caveat in other.caveats {
            self.push(caveat);
        }
        self.record_omitted_by_depth(other.omitted_by_depth);
    }

    pub fn has_warnings(&self) -> bool {
        self.caveats
            .iter()
            .any(|caveat| caveat.severity() == HonestySeverity::Warning)
    }

    pub fn severity(&self) -> Option<HonestySeverity> {
        if self.is_empty() {
            None
        } else if self.has_warnings() {
            Some(HonestySeverity::Warning)
        } else {
            Some(HonestySeverity::Note)
        }
    }

    /// Returns `Some(depth)` if and only if the summary consists strictly of a
    /// single caller-requested depth stop with no warnings or other caveats.
    pub fn depth_only(&self) -> Option<usize> {
        match self.caveats.as_slice() {
            [HonestyCaveat::DepthStop { depth, .. }] => Some(*depth),
            _ => None,
        }
    }

    /// Legacy semicolon-joined `walk_incomplete` string derived from this
    /// summary, or `None` when empty.
    pub fn legacy_walk_incomplete(&self) -> Option<String> {
        let mut combined: Option<String> = None;
        for caveat in &self.caveats {
            combined =
                devmap_analyze::combine_reasons(combined, Some(caveat.message().to_string()));
        }
        combined
    }

    /// Build a summary from a [`TraversalStop`].
    ///
    /// A stop caused solely by `depth_capped` emits [`HonestyCaveat::DepthStop`]
    /// (`Note`); any node cap, dropped start, or unrecorded edge emits
    /// [`HonestyCaveat::WalkCap`] (`Warning`).
    pub fn from_traversal_stop(stop: &TraversalStop, max_depth: usize, max_nodes: usize) -> Self {
        let Some(message) = stop.reason(max_depth, max_nodes) else {
            return Self::default();
        };
        let mut summary = Self::default();
        if stop.depth_capped
            && !stop.node_capped
            && stop.starts_dropped == 0
            && stop.edges_unrecorded == 0
        {
            summary.push(HonestyCaveat::DepthStop {
                depth: max_depth,
                message,
            });
        } else {
            let (category, count) = if stop.node_capped {
                (HonestyCategory::NodeLimit, Some(max_nodes))
            } else if stop.starts_dropped > 0 {
                (HonestyCategory::StartsDropped, Some(stop.starts_dropped))
            } else if stop.edges_unrecorded > 0 {
                (HonestyCategory::EdgeCap, Some(stop.edges_unrecorded))
            } else {
                (HonestyCategory::Other, None)
            };
            summary.push(HonestyCaveat::WalkCap {
                category,
                count,
                message,
            });
        }
        summary
    }

    /// Wrap a legacy `walk_incomplete` reason string into a [`HonestySummary`]
    /// when a surface only has the string form.
    ///
    /// Recognises a standalone depth-only stop sentence so older/non-`Response`
    /// envelopes preserve `Note` severity for depth-only stops without ever
    /// downgrading multi-clause warnings.
    pub fn from_legacy_reason(reason: &str) -> Self {
        let trimmed = reason.trim();
        if trimmed.is_empty() {
            return Self::default();
        }
        let mut summary = Self::default();
        if let Some(depth) = parse_standalone_depth_stop(trimmed) {
            summary.push(HonestyCaveat::DepthStop {
                depth,
                message: trimmed.to_string(),
            });
            return summary;
        }
        summary.push(HonestyCaveat::CoverageGap {
            category: HonestyCategory::Other,
            count: None,
            message: trimmed.to_string(),
        });
        summary
    }
}

/// Shared honesty and completeness envelope builder used across every query
/// surface (`Response<T>` structs and `serde_json::Value` envelopes alike).
///
/// Centralizes assembly of `source_freshness`, `walk_incomplete`, and
/// structured `honesty` from store state and command-specific incompleteness
/// signals so every command emits the same contract when scans are capped,
/// skipped, degraded, or call-blind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HonestyEnvelope {
    pub source_freshness: crate::model::SourceFreshness,
    pub honesty: HonestySummary,
}

impl HonestyEnvelope {
    /// Start an envelope using the store's current source-freshness verdict.
    pub fn from_store(store: &devmap_store::Store) -> Self {
        Self {
            source_freshness: crate::model::SourceFreshness::from_store(
                store.query_source_freshness(),
            ),
            honesty: HonestySummary::default(),
        }
    }

    /// Start an envelope using a stacked worktree's source-freshness verdict.
    pub fn from_stacked(stacked: &crate::StackedStore) -> Self {
        Self {
            source_freshness: stacked.delta_source_freshness(),
            honesty: HonestySummary::default(),
        }
    }

    /// Start an envelope with an explicit [`crate::model::SourceFreshness`].
    pub fn with_freshness(source_freshness: crate::model::SourceFreshness) -> Self {
        Self {
            source_freshness,
            honesty: HonestySummary::default(),
        }
    }

    /// Start an envelope for a graph-only / in-memory query path that has no
    /// store handle to verify working-tree freshness.
    pub fn unverified(reason: impl Into<String>) -> Self {
        Self::with_freshness(crate::model::SourceFreshness::unverified(reason))
    }

    /// Push a single structured caveat onto this envelope.
    pub fn push_caveat(&mut self, caveat: HonestyCaveat) -> &mut Self {
        self.honesty.push(caveat);
        self
    }

    /// Builder-style variant of [`Self::push_caveat`].
    pub fn with_caveat(mut self, caveat: HonestyCaveat) -> Self {
        self.push_caveat(caveat);
        self
    }

    /// Push a coverage-gap caveat onto this envelope.
    pub fn push_coverage_gap(
        &mut self,
        category: HonestyCategory,
        count: Option<usize>,
        message: impl Into<String>,
    ) -> &mut Self {
        self.honesty.push_coverage_gap(category, count, message);
        self
    }

    /// Builder-style variant of [`Self::push_coverage_gap`].
    pub fn with_coverage_gap(
        mut self,
        category: HonestyCategory,
        count: Option<usize>,
        message: impl Into<String>,
    ) -> Self {
        self.push_coverage_gap(category, count, message);
        self
    }

    /// Merge another [`HonestySummary`] into this envelope.
    pub fn extend_summary(&mut self, summary: HonestySummary) -> &mut Self {
        self.honesty.extend(summary);
        self
    }

    /// Builder-style variant of [`Self::extend_summary`].
    pub fn with_summary(mut self, summary: HonestySummary) -> Self {
        self.extend_summary(summary);
        self
    }

    /// Record a [`TraversalStop`] (depth cap, node cap, dropped starts, or
    /// unrecorded edges) onto this envelope.
    pub fn with_traversal_stop(
        mut self,
        stop: &TraversalStop,
        max_depth: usize,
        max_nodes: usize,
    ) -> Self {
        let summary = HonestySummary::from_traversal_stop(stop, max_depth, max_nodes);
        self.honesty.extend(summary);
        self
    }

    /// Record corpus-level analysis degradation (partial/timeout analysis,
    /// pattern-recovered files, parse failures, or missing analysis summary).
    pub fn with_analysis_status(
        mut self,
        analysis: Option<&devmap_analyze::model::AnalysisDisclosure>,
    ) -> Self {
        if let Some(caveat) = analysis_status_caveat(analysis) {
            self.honesty.push(caveat);
        }
        self
    }

    /// Record both corpus-level analysis degradation and unresolved-call
    /// attribution gaps from [`devmap_analyze::model::AnalysisDisclosure`].
    pub fn with_analysis_coverage(
        mut self,
        analysis: Option<&devmap_analyze::model::AnalysisDisclosure>,
    ) -> Self {
        if let Some(caveat) = analysis_status_caveat(analysis) {
            self.honesty.push(caveat);
        }
        if let Some(caveat) = analysis.and_then(attribution_coverage_caveat) {
            self.honesty.push(caveat);
        }
        self
    }

    /// Read the store's latest [`devmap_analyze::model::AnalysisDisclosure`]
    /// and attach any corpus degradation caveat.
    pub fn with_store_analysis_status(self, store: &devmap_store::Store) -> Self {
        let analysis = store.latest_analysis_disclosure().ok().flatten();
        self.with_analysis_status(analysis.as_ref())
    }

    /// Read the store's latest [`devmap_analyze::model::AnalysisDisclosure`]
    /// and attach both corpus degradation and unresolved-attribution caveats.
    pub fn with_store_analysis_coverage(self, store: &devmap_store::Store) -> Self {
        let analysis = store.latest_analysis_disclosure().ok().flatten();
        self.with_analysis_coverage(analysis.as_ref())
    }

    /// Record any pattern-recovered (`ParseOutcome::Fallback`) or parse-failed
    /// (`ParseOutcome::Failed`) files in the latest generation that were not
    /// already disclosed by `AnalysisStatus`.
    ///
    /// Call-graph `AnalysisStatus::Partial` is language-scoped (a COBOL
    /// pattern-recovered or parse-failed file beside Python does not demote
    /// Python call-graph liveness), whereas AST-based scans like `clones` skip
    /// non-AST files of every language.
    pub fn with_store_pattern_recovered(mut self, store: &devmap_store::Store) -> Self {
        let already_reported = self
            .honesty
            .caveats
            .iter()
            .any(|c| c.category() == HonestyCategory::ParseFailure);
        if !already_reported {
            if let Ok((pattern_recovered, parse_failed)) = store.latest_ast_gap_counts() {
                if pattern_recovered > 0 {
                    self.honesty.push_coverage_gap(
                        HonestyCategory::ParseFailure,
                        Some(pattern_recovered),
                        format!(
                            "{pattern_recovered} file(s) were pattern-recovered without a full \
                             AST, so their symbols are absent from structural clone detection"
                        ),
                    );
                }
                if parse_failed > 0 {
                    self.honesty.push_coverage_gap(
                        HonestyCategory::ParseFailure,
                        Some(parse_failed),
                        format!(
                            "{parse_failed} file(s) failed to parse without an AST, so their \
                             symbols are absent from structural clone detection"
                        ),
                    );
                }
            }
        }
        self
    }

    /// Derived legacy `walk_incomplete` string, or `None` when clean.
    pub fn walk_incomplete(&self) -> Option<String> {
        self.honesty.legacy_walk_incomplete()
    }

    /// Apply only `honesty` (and derived `walk_incomplete`) to a
    /// [`crate::model::Response`], leaving `source_freshness` to
    /// `StoreQueryEngine::exit`.
    pub fn apply_honesty_to_response<T>(&self, response: &mut crate::model::Response<T>) {
        if !self.honesty.is_empty() {
            response.merge_honesty(self.honesty.clone());
        }
    }

    /// Apply `source_freshness`, `honesty`, and `walk_incomplete` to a
    /// [`crate::model::Response`].
    pub fn apply_to_response<T>(&self, response: &mut crate::model::Response<T>) {
        response.source_freshness = self.source_freshness.clone();
        self.apply_honesty_to_response(response);
    }

    /// Stamp `source_freshness`, and (when non-empty) `walk_incomplete` and
    /// `honesty` onto a JSON object payload (`cypher`, `routes`, `api-impact`,
    /// `shape-check`).
    pub fn apply_to_json(&self, map: &mut serde_json::Map<String, serde_json::Value>) {
        if let Ok(freshness) = serde_json::to_value(&self.source_freshness) {
            map.insert("source_freshness".to_string(), freshness);
        }
        if let Some(reason) = self.honesty.legacy_walk_incomplete() {
            map.insert(
                "walk_incomplete".to_string(),
                serde_json::Value::String(reason),
            );
        }
        if !self.honesty.is_empty() {
            if let Ok(honesty_val) = serde_json::to_value(&self.honesty) {
                map.insert("honesty".to_string(), honesty_val);
            }
        }
    }
}

/// Convert an [`devmap_analyze::model::AnalysisDisclosure`]'s status into a
/// structured caveat, or `None` when `AnalysisStatus::Ok`.
pub fn analysis_status_caveat(
    analysis: Option<&devmap_analyze::model::AnalysisDisclosure>,
) -> Option<HonestyCaveat> {
    use devmap_analyze::model::AnalysisStatus;
    let Some(analysis) = analysis else {
        return Some(HonestyCaveat::coverage_gap(
            HonestyCategory::CoverageGap,
            None,
            "the analysis summary for this generation could not be read, so the coverage \
             behind this answer is unknown",
        ));
    };
    match &analysis.status {
        AnalysisStatus::Ok => None,
        AnalysisStatus::Partial { reason } => Some(HonestyCaveat::coverage_gap(
            HonestyCategory::ParseFailure,
            None,
            format!("the analysis is partial: {reason}"),
        )),
        AnalysisStatus::Timeout { reason } => Some(HonestyCaveat::coverage_gap(
            HonestyCategory::CoverageGap,
            None,
            format!("the analysis timed out: {reason}"),
        )),
    }
}

/// Convert an [`devmap_analyze::model::AnalysisDisclosure`]'s unresolved-call
/// count into a structured [`HonestyCategory::UnresolvedAttribution`] caveat,
/// or `None` when every call was attributed (or explained).
pub fn attribution_coverage_caveat(
    analysis: &devmap_analyze::model::AnalysisDisclosure,
) -> Option<HonestyCaveat> {
    let Some(total) = analysis.unresolved_calls else {
        return Some(HonestyCaveat::coverage_gap(
            HonestyCategory::UnresolvedAttribution,
            None,
            "the unresolved attribution count was not recorded for this generation; \
             call-graph coverage is unknown",
        ));
    };
    match analysis.resolution_rate.as_ref() {
        Some(coverage)
            if coverage.unresolved_sites == total && coverage.explained_sites <= total =>
        {
            let remaining = total - coverage.explained_sites;
            (remaining > 0).then(|| {
                HonestyCaveat::coverage_gap(
                    HonestyCategory::UnresolvedAttribution,
                    Some(remaining),
                    format!(
                        "{remaining} of {total} unresolved attribution site(s) have no indexed \
                         target after excluding {} site(s) classified as builtin, runtime-global, \
                         external-import, no-namesake, or module-path; classification does not \
                         prove complete source coverage",
                        coverage.explained_sites,
                    ),
                )
            })
        }
        None if total == 0 => None,
        _ => Some(HonestyCaveat::coverage_gap(
            HonestyCategory::UnresolvedAttribution,
            Some(total),
            format!(
                "this generation records {total} unresolved attribution site(s), but their \
                 classification breakdown is unavailable or inconsistent; call-graph coverage \
                 is unknown"
            ),
        )),
    }
}

fn parse_standalone_depth_stop(reason: &str) -> Option<usize> {
    let flat = reason.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut clauses = flat.split(';').map(str::trim).filter(|c| !c.is_empty());
    let first = clauses.next()?;
    let depth_str = first.strip_prefix("the walk did not complete: stopped at depth ")?;
    if depth_str.is_empty() || !depth_str.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let has_other_clause =
        clauses.any(|clause| clause != "the result is a lower bound, not the full blast radius");
    if has_other_clause {
        return None;
    }
    depth_str.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn depth_only_stop_is_note_and_derives_legacy_string() {
        let stop = TraversalStop {
            depth_capped: true,
            ..TraversalStop::default()
        };
        let summary = HonestySummary::from_traversal_stop(&stop, 3, 5_000);
        assert_eq!(summary.severity(), Some(HonestySeverity::Note));
        assert_eq!(summary.depth_only(), Some(3));
        assert!(!summary.has_warnings());
        assert_eq!(
            summary.legacy_walk_incomplete().as_deref(),
            Some(
                "the walk did not complete: stopped at depth 3; the result is a lower bound, \
                 not the full blast radius"
            )
        );
    }

    #[test]
    fn depth_stop_plus_coverage_gap_is_warning_and_not_depth_only() {
        let stop = TraversalStop {
            depth_capped: true,
            ..TraversalStop::default()
        };
        let mut summary = HonestySummary::from_traversal_stop(&stop, 3, 5_000);
        summary.push_coverage_gap(
            HonestyCategory::ParseFailure,
            Some(1),
            "1 file(s) failed to parse",
        );
        assert_eq!(summary.severity(), Some(HonestySeverity::Warning));
        assert_eq!(summary.depth_only(), None);
        assert!(summary.has_warnings());
        assert_eq!(summary.caveats.len(), 2);
        let legacy = summary.legacy_walk_incomplete().expect("legacy string");
        assert!(legacy.contains("stopped at depth 3"), "{legacy}");
        assert!(legacy.contains("1 file(s) failed to parse"), "{legacy}");
    }

    #[test]
    fn node_capped_walk_is_warning() {
        let stop = TraversalStop {
            depth_capped: true,
            node_capped: true,
            ..TraversalStop::default()
        };
        let summary = HonestySummary::from_traversal_stop(&stop, 3, 500);
        assert_eq!(summary.severity(), Some(HonestySeverity::Warning));
        assert_eq!(summary.depth_only(), None);
        assert_eq!(summary.caveats[0].category(), HonestyCategory::NodeLimit);
        assert_eq!(summary.caveats[0].count(), Some(500));
    }

    #[test]
    fn clean_stop_produces_empty_summary() {
        let summary = HonestySummary::from_traversal_stop(&TraversalStop::default(), 3, 5_000);
        assert!(summary.is_empty());
        assert_eq!(summary.severity(), None);
        assert_eq!(summary.legacy_walk_incomplete(), None);
    }

    #[test]
    fn legacy_reason_only_classifies_standalone_depth_stop_as_note() {
        let single = HonestySummary::from_legacy_reason(
            "the walk did not complete: stopped at depth 2; the result is a lower bound, not the full blast radius",
        );
        assert_eq!(single.depth_only(), Some(2));
        assert_eq!(single.severity(), Some(HonestySeverity::Note));

        let multi = HonestySummary::from_legacy_reason(
            "the walk did not complete: stopped at depth 2; the result is a lower bound, not the full blast radius; 1 file(s) failed to parse",
        );
        assert_eq!(multi.depth_only(), None);
        assert_eq!(multi.severity(), Some(HonestySeverity::Warning));
    }

    #[test]
    fn federated_categories_serialize_in_snake_case() {
        for (cat, expected) in [
            (HonestyCategory::StaleStore, "\"stale_store\""),
            (HonestyCategory::UnexaminedRepo, "\"unexamined_repo\""),
            (HonestyCategory::ManifestGap, "\"manifest_gap\""),
            (HonestyCategory::CrossRepoSkipped, "\"cross_repo_skipped\""),
        ] {
            let encoded = serde_json::to_string(&cat).expect("serialize category");
            assert_eq!(encoded, expected);
        }
    }

    #[test]
    fn honesty_envelope_stamps_json_and_omits_empty_honesty() {
        let clean = HonestyEnvelope::unverified("in-memory graph");
        let mut clean_map = serde_json::Map::new();
        clean.apply_to_json(&mut clean_map);
        assert!(clean_map.contains_key("source_freshness"));
        assert!(!clean_map.contains_key("walk_incomplete"));
        assert!(!clean_map.contains_key("honesty"));

        let capped =
            HonestyEnvelope::unverified("in-memory graph").with_caveat(HonestyCaveat::WalkCap {
                category: HonestyCategory::NodeLimit,
                count: Some(50),
                message: "capped at 50 rows".to_string(),
            });
        let mut capped_map = serde_json::Map::new();
        capped.apply_to_json(&mut capped_map);
        assert!(capped_map.contains_key("source_freshness"));
        assert_eq!(
            capped_map.get("walk_incomplete").and_then(|v| v.as_str()),
            Some("capped at 50 rows")
        );
        let caveats = capped_map
            .get("honesty")
            .and_then(|v| v.get("caveats"))
            .and_then(|v| v.as_array())
            .expect("honesty.caveats array");
        assert_eq!(caveats.len(), 1);
        assert_eq!(
            caveats[0].get("kind").and_then(|v| v.as_str()),
            Some("walk_cap")
        );
    }

    #[test]
    fn honesty_envelope_applies_to_response_and_preserves_existing_caveats() {
        let mut response: crate::model::Response<String> =
            serde_json::from_value(serde_json::json!({
                "index_state": "ready",
                "items": [],
                "shown": 0,
                "hidden": 0,
                "total": 0,
                "truncated": false,
                "tokens_used": 0,
                "resolution": "Available",
                "source_freshness": crate::model::SourceFreshness::default()
            }))
            .expect("construct test response");
        let envelope = HonestyEnvelope::unverified("test")
            .with_traversal_stop(
                &TraversalStop {
                    depth_capped: true,
                    ..TraversalStop::default()
                },
                2,
                500,
            )
            .with_coverage_gap(
                HonestyCategory::ParseFailure,
                Some(3),
                "3 file(s) failed to parse",
            );
        envelope.apply_to_response(&mut response);
        assert_eq!(response.honesty.caveats.len(), 2);
        assert_eq!(response.honesty.severity(), Some(HonestySeverity::Warning));
        let legacy = response
            .walk_incomplete
            .as_deref()
            .expect("walk_incomplete");
        assert!(legacy.contains("stopped at depth 2"), "{legacy}");
        assert!(legacy.contains("3 file(s) failed to parse"), "{legacy}");
    }
}
