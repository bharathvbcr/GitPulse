//! Canonical parameter defaults, bounds, and enum labels shared by every
//! DevMap surface (`devmap-serve`, `devmap-cli`, and `waylode-mcp`).
//!
//! Keeping these values in `devmap-query` gives every MCP server and CLI one
//! source of truth without requiring embedders such as Waylode to pull in
//! `devmap-serve` and its HTTP transport dependencies.

use crate::ask::ASK_DEFAULT_MIN_CONFIDENCE as ENGINE_ASK_DEFAULT_MIN_CONFIDENCE;
use crate::engine::{
    MAX_NEIGHBOR_TARGETS, MAX_TOKEN_BUDGET as ENGINE_MAX_TOKEN_BUDGET,
    MAX_TRAVERSAL_DEPTH as ENGINE_MAX_TRAVERSAL_DEPTH,
};
use crate::rung::Rung;

/// Default token budget when a caller omits `budget`.
pub const DEFAULT_TOKEN_BUDGET: u32 = 2_000;

/// Largest token budget any request may ask for.
pub const MAX_TOKEN_BUDGET: u32 = ENGINE_MAX_TOKEN_BUDGET;

/// Default traversal walk depth when a caller omits `depth`.
pub const DEFAULT_WALK_DEPTH: usize = 3;

/// Deepest walk any traversal will perform.
pub const MAX_TRAVERSAL_DEPTH: usize = ENGINE_MAX_TRAVERSAL_DEPTH;

/// Default minimum edge confidence for general graph queries.
pub const DEFAULT_MIN_CONFIDENCE: f32 = 0.0;

/// Default minimum edge confidence for `ask` / `ask_evidence` (`1.0`,
/// corresponding to [`Rung::Deterministic`]).
pub const ASK_DEFAULT_MIN_CONFIDENCE: f32 = ENGINE_ASK_DEFAULT_MIN_CONFIDENCE;

/// Default maximum definitions returned by `explore`.
pub const DEFAULT_EXPLORE_LIMIT: u32 = 20;

/// Maximum definitions `explore` may return.
pub const MAX_EXPLORE_LIMIT: u32 = 100;

/// Maximum number of alternatives/candidates listed in refusal errors (such as
/// `refuse_ambiguous` and scope refusals) before truncating with a remaining count.
pub const MAX_LISTED_ALTERNATIVES: usize = 20;

/// Worst-case budget fan-out multiplier for `neighbors` (2 directions per target).
pub const NEIGHBOR_FAN_OUT_MULTIPLIER: usize = MAX_NEIGHBOR_TARGETS * 2;

/// Canonical wire labels for [`Rung::ALL`], in strongest-first order.
pub const RUNG_LABELS: &[&str] = &[
    Rung::Deterministic.label(),
    Rung::High.label(),
    Rung::Speculative.label(),
];

/// Canonical lowercase wire labels for [`devmap_extract::SymbolKind::ALL`].
///
/// Runtime filtering on `kind` / `kinds` remains ASCII case-insensitive, while
/// JSON Schemas publish these canonical lowercase labels.
pub const SYMBOL_KIND_LABELS: &[&str] = &[
    "file",
    "module",
    "class",
    "struct",
    "enum",
    "interface",
    "trait",
    "function",
    "method",
    "field",
    "variable",
    "route",
    "endpoint",
    "eventsubscriber",
    "markupanchor",
    "stylerule",
    "macro",
    "dependency",
    "subsystem",
    "community",
];

#[cfg(test)]
mod tests {
    use devmap_extract::SymbolKind;

    use super::*;
    use crate::scope::NameQueryFilter;

    #[test]
    fn rung_labels_match_rung_all_exactly() {
        let expected: Vec<&str> = Rung::ALL.iter().map(|r| r.label()).collect();
        assert_eq!(RUNG_LABELS, expected.as_slice());
        for label in RUNG_LABELS {
            assert!(
                Rung::parse(label).is_some(),
                "RUNG_LABELS entry {label:?} must be accepted by Rung::parse"
            );
        }
    }

    #[test]
    fn symbol_kind_labels_match_symbol_kind_all_lowercase() {
        let expected: Vec<String> = SymbolKind::ALL
            .iter()
            .map(|k| k.as_str().to_ascii_lowercase())
            .collect();
        let actual: Vec<String> = SYMBOL_KIND_LABELS
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(actual, expected);
        for label in SYMBOL_KIND_LABELS {
            let filter = NameQueryFilter::new(&[], &[], &[(*label).to_string()])
                .unwrap_or_else(|e| panic!("SYMBOL_KIND_LABELS entry {label:?} rejected: {e}"));
            assert!(filter.is_some());
        }
    }

    #[test]
    fn canonical_bounds_and_defaults_are_consistent() {
        assert_eq!(DEFAULT_TOKEN_BUDGET, 2_000);
        assert_eq!(MAX_TOKEN_BUDGET, 100_000);
        assert_eq!(DEFAULT_WALK_DEPTH, 3);
        assert_eq!(MAX_TRAVERSAL_DEPTH, 64);
        assert_eq!(DEFAULT_MIN_CONFIDENCE, 0.0);
        assert_eq!(ASK_DEFAULT_MIN_CONFIDENCE, 1.0);
        assert_eq!(MAX_LISTED_ALTERNATIVES, 20);
        assert_eq!(NEIGHBOR_FAN_OUT_MULTIPLIER, 32);
    }
}
