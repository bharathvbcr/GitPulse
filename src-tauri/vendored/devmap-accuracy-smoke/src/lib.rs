//! Compact multi-language DevMap accuracy smoke suite.
//!
//! Designed to be vendored into downstream embedders (such as GitPulse) with
//! minimal dependency closure — only `devmap-extract`, `devmap-resolve`, and
//! `devmap-analyze` — and executed directly via `cargo test -p devmap-accuracy-smoke`.

pub mod fixtures;

use devmap_analyze::analyze;
use devmap_analyze::dead_tier::in_confident_branch;
use devmap_extract::extract_file;
use devmap_extract::model::{EdgeKind, Extraction};
use devmap_resolve::Resolver;

use crate::fixtures::{SmokeFixture, SMOKE_FIXTURES};

const HIGH_CONFIDENCE: f32 = 0.9;

/// Summary of running one [`SmokeFixture`] through extract -> resolve -> analyze.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixtureOutcome {
    pub language: &'static str,
    pub missing_edges: Vec<String>,
    pub false_edges: Vec<String>,
    pub missed_dead: Vec<String>,
    pub false_dead: Vec<String>,
}

impl FixtureOutcome {
    pub fn is_clean(&self) -> bool {
        self.missing_edges.is_empty()
            && self.false_edges.is_empty()
            && self.missed_dead.is_empty()
            && self.false_dead.is_empty()
    }
}

/// Evaluate a single [`SmokeFixture`] through the full DevMap pipeline.
pub fn evaluate_fixture(fixture: &SmokeFixture) -> FixtureOutcome {
    let extractions: Vec<Extraction> = fixture
        .files
        .iter()
        .map(|(path, src)| extract_file(path, src))
        .collect();
    let mut resolver = Resolver::new();
    resolver.index_extractions(&extractions);
    let resolved = resolver
        .resolve_all(&extractions)
        .expect("smoke fixture resolution must succeed");
    let analysis = analyze(&extractions, &resolved);
    let dead_reports = &analysis.dead_symbols;

    let is_use_edge = |kind: EdgeKind| {
        !matches!(
            kind,
            EdgeKind::Contains | EdgeKind::MemberOf | EdgeKind::Imports | EdgeKind::Defines
        )
    };

    let mut missing_edges = Vec::new();
    for (caller, callee) in fixture.expected_edges {
        let found = resolved.edges.iter().any(|e| {
            is_use_edge(e.edge_kind) && e.source_symbol == *caller && e.target_symbol == *callee
        });
        if !found {
            missing_edges.push(format!("{caller} -> {callee}"));
        }
    }

    let mut false_edges = Vec::new();
    for (caller, callee) in fixture.forbidden_edges {
        let found = resolved.edges.iter().any(|e| {
            is_use_edge(e.edge_kind)
                && e.confidence.0 >= HIGH_CONFIDENCE
                && e.source_symbol == *caller
                && e.target_symbol == *callee
        });
        if found {
            false_edges.push(format!("{caller} -> {callee}"));
        }
    }

    let dead_symbols: Vec<String> = dead_reports
        .iter()
        .filter(|row| !row.is_exempt)
        .map(|row| format!("{}::{}", row.file_path, row.symbol_name))
        .collect();

    let confident_dead: Vec<String> = dead_reports
        .iter()
        .filter(|row| {
            !row.is_exempt
                && in_confident_branch(f64::from(row.confidence), row.exemption_reason.as_deref())
        })
        .map(|row| format!("{}::{}", row.file_path, row.symbol_name))
        .collect();

    let mut missed_dead = Vec::new();
    for expected in fixture.expected_dead {
        if !dead_symbols.iter().any(|id| id == expected) {
            missed_dead.push((*expected).to_string());
        }
    }

    let mut false_dead = Vec::new();
    for live in fixture.expected_live {
        if confident_dead.iter().any(|id| id == live) {
            false_dead.push((*live).to_string());
        }
    }

    FixtureOutcome {
        language: fixture.language,
        missing_edges,
        false_edges,
        missed_dead,
        false_dead,
    }
}

/// Evaluate every fixture in [`SMOKE_FIXTURES`].
pub fn run_smoke_suite() -> Vec<FixtureOutcome> {
    SMOKE_FIXTURES.iter().map(evaluate_fixture).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_compact_smoke_fixtures_pass_extraction_resolution_and_liveness() {
        let outcomes = run_smoke_suite();
        assert!(
            outcomes.len() >= 6,
            "expected at least 6 smoke fixtures, got {}",
            outcomes.len()
        );
        let failures: Vec<_> = outcomes.into_iter().filter(|o| !o.is_clean()).collect();
        assert!(
            failures.is_empty(),
            "devmap-accuracy-smoke detected regressions:\n{failures:#?}"
        );
    }

    #[test]
    fn smoke_harness_catches_induced_missing_edge_and_false_dead_regressions() {
        let broken = SmokeFixture {
            language: "go",
            files: &[(
                "main.go",
                "package main\nfunc helper() int { return 1 }\nfunc main() {}\n",
            )],
            expected_edges: &[("main.go::main", "main.go::helper")],
            forbidden_edges: &[],
            expected_dead: &[],
            expected_live: &["main.go::helper"],
        };
        let outcome = evaluate_fixture(&broken);
        assert!(
            !outcome.missing_edges.is_empty(),
            "expected induced missing edge to be caught"
        );
        assert!(
            !outcome.false_dead.is_empty(),
            "expected induced false-dead regression to be caught"
        );
    }
}
