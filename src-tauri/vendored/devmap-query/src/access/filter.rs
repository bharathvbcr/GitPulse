//! Access-mode filtering and accounting for graph edge queries.
//!
//! Mirrors [`crate::rung`]: filtering edges by symbol access mode (`read`,
//! `write`, `read_write`, `unrecorded`) always pairs the filtered edge list
//! with a pre-filter [`AccessAccounting`] breakdown so a caller can distinguish
//! a target with no writers from one whose reference sites had unrecorded
//! access metadata.
//!
//! `unrecorded` is kept strictly distinct from `read`: an `EdgeKind::References`
//! edge with `access_mode: None` is counted under `unrecorded`, never under
//! `read`.

use devmap_extract::model::EdgeKind;
use devmap_resolve::model::{AccessMode, ResolvedEdge};
use serde::{Deserialize, Serialize};

/// Pre-filter access-mode counts for a graph query filtered by `access_modes`.
///
/// Counts every access site examined before filtering so the caller sees what
/// was excluded and whether any unrecorded sites or caps prevented complete
/// coverage.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessAccounting {
    pub read: usize,
    pub write: usize,
    pub read_write: usize,
    /// Reference sites whose access mode was not recorded (`AccessMode::Unrecorded`
    /// or `EdgeKind::References` with `access_mode: None`). Never folded into `read`.
    pub unrecorded: usize,
    /// Edges removed by the `access_modes` filter (non-matching access modes,
    /// unrecorded sites when not requested, and non-reference edges).
    pub filtered_out: usize,
    /// True when a traversal cap (depth/node limit), budget truncation, or
    /// truncated ledger read prevented complete access accounting.
    pub truncated: bool,
}

impl AccessAccounting {
    /// Total classified access sites across all four buckets (`read`, `write`,
    /// `read_write`, `unrecorded`).
    pub fn total_access_sites(&self) -> usize {
        self.read + self.write + self.read_write + self.unrecorded
    }
}

/// Classify an edge's access mode without folding unrecorded sites into reads.
///
/// - Explicit `edge.access_mode` is returned as-is.
/// - `EdgeKind::References` with `access_mode: None` classifies as
///   `Some(AccessMode::Unrecorded)`.
/// - Non-reference edges without `access_mode` return `None`.
pub fn classify_edge(edge: &ResolvedEdge) -> Option<AccessMode> {
    if let Some(mode) = edge.access_mode {
        return Some(mode);
    }
    if edge.edge_kind == EdgeKind::References {
        Some(AccessMode::Unrecorded)
    } else {
        None
    }
}

/// Parse and validate a caller-supplied list of access-mode names.
///
/// Refuses empty lists and unknown names so a typo never silently broadens or
/// empties a query. Deduplicates while preserving deterministic order.
pub fn parse_access_modes(raw: &[String]) -> Result<Vec<AccessMode>, String> {
    if raw.is_empty() {
        return Err(
            "access_modes must contain at least one of read, write, read_write, unrecorded"
                .to_string(),
        );
    }
    let mut parsed = Vec::with_capacity(raw.len());
    for name in raw {
        let Some(mode) = AccessMode::parse(name) else {
            return Err(format!(
                "access_modes must contain only read, write, read_write, unrecorded; got {name:?}"
            ));
        };
        if !parsed.contains(&mode) {
            parsed.push(mode);
        }
    }
    Ok(parsed)
}

/// Filter `edges` by `access_modes` and return pre-filter [`AccessAccounting`].
///
/// When `access_modes` is `None`, returns `(edges, None)` unchanged so callers
/// that omit `access_modes` get byte-compatible responses.
pub fn narrow(
    edges: Vec<ResolvedEdge>,
    access_modes: Option<&[AccessMode]>,
) -> (Vec<ResolvedEdge>, Option<AccessAccounting>) {
    let Some(modes) = access_modes else {
        return (edges, None);
    };
    let mut accounting = AccessAccounting::default();
    let mut kept = Vec::with_capacity(edges.len());
    for mut edge in edges {
        let classified = classify_edge(&edge);
        match classified {
            Some(AccessMode::Read) => accounting.read += 1,
            Some(AccessMode::Write) => accounting.write += 1,
            Some(AccessMode::ReadWrite) => accounting.read_write += 1,
            Some(AccessMode::Unrecorded) => accounting.unrecorded += 1,
            None => {}
        }
        if let Some(mode) = classified.filter(|mode| modes.contains(mode)) {
            if edge.access_mode.is_none() {
                edge.access_mode = Some(mode);
            }
            kept.push(edge);
        } else {
            accounting.filtered_out += 1;
        }
    }
    (kept, Some(accounting))
}

/// Qualification for `Response::walk_incomplete` when an access-mode filter
/// encounters unrecorded reference sites.
pub fn unrecorded_reason(accounting: &AccessAccounting) -> Option<String> {
    (accounting.unrecorded > 0).then(|| {
        format!(
            "{} reference site(s) have unrecorded access_mode and were not classified as reads \
             or writes (see access_accounting.unrecorded)",
            accounting.unrecorded
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use devmap_extract::model::Confidence;

    fn make_edge(kind: EdgeKind, access_mode: Option<AccessMode>) -> ResolvedEdge {
        ResolvedEdge {
            source_file: "src/a.rs".to_string(),
            target_file: "src/b.rs".to_string(),
            source_symbol: "src/a.rs::caller".to_string(),
            target_symbol: "src/b.rs::field".to_string(),
            edge_kind: kind,
            confidence: Confidence::DETERMINISTIC,
            resolution: None,
            evidence: None,
            details: None,
            access_mode,
        }
    }

    #[test]
    fn omitted_filter_is_noop_with_no_accounting() {
        let edges = vec![
            make_edge(EdgeKind::Calls, None),
            make_edge(EdgeKind::References, None),
        ];
        let (kept, accounting) = narrow(edges.clone(), None);
        assert_eq!(kept.len(), edges.len());
        assert!(accounting.is_none());
    }

    #[test]
    fn unrecorded_references_are_never_folded_into_reads() {
        let edges = vec![
            make_edge(EdgeKind::References, Some(AccessMode::Read)),
            make_edge(EdgeKind::References, Some(AccessMode::Write)),
            make_edge(EdgeKind::References, Some(AccessMode::ReadWrite)),
            make_edge(EdgeKind::References, Some(AccessMode::Unrecorded)),
            make_edge(EdgeKind::References, None),
            make_edge(EdgeKind::Calls, None),
        ];
        let (kept, accounting) = narrow(edges, Some(&[AccessMode::Read]));
        let accounting = accounting.expect("accounting present when filter is set");
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].access_mode, Some(AccessMode::Read));
        assert_eq!(accounting.read, 1);
        assert_eq!(accounting.write, 1);
        assert_eq!(accounting.read_write, 1);
        assert_eq!(accounting.unrecorded, 2);
        assert_eq!(accounting.filtered_out, 5);
        assert_eq!(accounting.total_access_sites(), 5);
        assert!(unrecorded_reason(&accounting).is_some());
    }

    #[test]
    fn write_and_read_write_filter_keeps_both_and_accounts_all() {
        let edges = vec![
            make_edge(EdgeKind::References, Some(AccessMode::Read)),
            make_edge(EdgeKind::References, Some(AccessMode::Write)),
            make_edge(EdgeKind::References, Some(AccessMode::ReadWrite)),
        ];
        let (kept, accounting) = narrow(edges, Some(&[AccessMode::Write, AccessMode::ReadWrite]));
        let accounting = accounting.expect("accounting");
        assert_eq!(kept.len(), 2);
        assert_eq!(accounting.read, 1);
        assert_eq!(accounting.write, 1);
        assert_eq!(accounting.read_write, 1);
        assert_eq!(accounting.unrecorded, 0);
        assert_eq!(accounting.filtered_out, 1);
        assert!(unrecorded_reason(&accounting).is_none());
    }

    #[test]
    fn parse_access_modes_rejects_empty_and_unknown() {
        assert!(parse_access_modes(&[]).is_err());
        assert!(parse_access_modes(&["mutate".to_string()]).is_err());
        assert!(parse_access_modes(&["Read".to_string()]).is_err());
        let parsed = parse_access_modes(&[
            "write".to_string(),
            "read_write".to_string(),
            "write".to_string(),
        ])
        .expect("valid");
        assert_eq!(parsed, vec![AccessMode::Write, AccessMode::ReadWrite]);
    }
}
