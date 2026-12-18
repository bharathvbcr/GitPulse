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
}
