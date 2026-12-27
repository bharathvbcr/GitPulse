//! Whole-repository token-budgeted PageRank symbol map.
//!
//! Ranks every indexed symbol with [`crate::ask::personalized_pagerank`] over
//! the stored cross-file edges and packs the highest-ranked ones, as
//! [`SkeletonSymbol`] rows, into a hard token budget. The row shape, the
//! withheld-secret rule, the line numbers and the budget packer are the ones
//! `devmap skeleton` uses; this module adds only the ranking and the order.
//!
//! Order is total and input-independent: rank (descending, `total_cmp`), then
//! file path, start byte and qualified name. Two runs over one generation
//! return the same bytes.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use devmap_extract::model::{EdgeKind, LineIndex, ParseOutcome, Span, SymbolKind};
use devmap_store::GenerationEdges;
use serde::{Deserialize, Serialize};

use crate::ask::personalized_pagerank;
use crate::cancel::Cancel;
use crate::engine::{
    budget_take, declarations_incomplete, is_test_path, skeleton_symbol, skeleton_symbol_tokens,
    SkeletonSource, MAX_TOKEN_BUDGET,
};
use crate::model::{
    IndexState, RecoveryAction, ResolutionAvailability, SkeletonSymbol, SourceFreshness,
};
use crate::scope::ResolvedScope;

/// Default token budget for repository maps.
pub const DEFAULT_REPO_MAP_BUDGET: u32 = 2000;

/// Teleport weight of a symbol inside a focus path.
const FOCUS_PATH_WEIGHT: f32 = 10.0;

/// Teleport weight of every other symbol when focus paths are given.
const NON_FOCUS_WEIGHT: f32 = 0.25;

/// Input options for [`crate::StoreQueryEngine::repo_map`].
#[derive(Debug, Clone, PartialEq)]
pub struct RepoMapQuery {
    /// Repository-relative paths or directory prefixes boosted in the teleport
    /// vector. A prefix that matches no indexed file is refused.
    pub focus_paths: Vec<String>,
    /// Restrict the map to files in these languages. A language no indexed
    /// file has is refused.
    pub languages: Vec<String>,
    /// Include test files (excluded by default).
    pub include_tests: bool,
    /// Minimum edge confidence in `[0.0, 1.0]` for ranking edges.
    pub min_confidence: f32,
    /// Hard token budget for the returned rows.
    pub budget: u32,
}

impl Default for RepoMapQuery {
    fn default() -> Self {
        Self {
            focus_paths: Vec::new(),
            languages: Vec::new(),
            include_tests: false,
            min_confidence: 0.0,
            budget: DEFAULT_REPO_MAP_BUDGET,
        }
    }
}

/// One ranked symbol row: a [`SkeletonSymbol`] plus its PageRank score.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RepoMapSymbol {
    #[serde(flatten)]
    pub symbol: SkeletonSymbol,
    /// Personalized PageRank score for this symbol.
    pub rank: f32,
}

/// Ranked repository symbol rows fitted to a hard token budget.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoMapReport {
    #[serde(default)]
    pub index_state: IndexState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_action: Option<RecoveryAction>,
    /// Focus prefixes as resolved against the index (repository-relative).
    pub focus_paths: Vec<String>,
    pub budget: u32,
    /// Estimated tokens of the rows shown; never above `budget`.
    pub estimated_tokens: u32,
    pub items: Vec<RepoMapSymbol>,
    pub shown: u32,
    pub hidden: u32,
    /// Ranked symbols a complete map would hold (after scope filters).
    pub total: u32,
    pub truncated: bool,
    /// Set when some ranked file parsed partially or lost declarations, so the
    /// map may omit symbols the budget did not hide. `null` on a complete walk.
    #[serde(default)]
    pub walk_incomplete: Option<String>,
    pub source_freshness: SourceFreshness,
    pub resolution: ResolutionAvailability,
}

impl RepoMapReport {
    /// The answer for a store that holds no generation: no rows, an explicit
    /// `unbuilt` state and the recovery command, never an empty ready map.
    pub fn unbuilt(
        budget: u32,
        freshness: SourceFreshness,
        recovery_action: RecoveryAction,
    ) -> Self {
        Self {
            index_state: IndexState::Unbuilt,
            recovery_action: Some(recovery_action),
            focus_paths: Vec::new(),
            budget,
            estimated_tokens: 0,
            items: Vec::new(),
            shown: 0,
            hidden: 0,
            total: 0,
            truncated: false,
            walk_incomplete: None,
            source_freshness: freshness,
            resolution: ResolutionAvailability::Unavailable {
                reason: "no persisted generation is available".to_string(),
            },
        }
    }
}

fn is_ranking_edge_kind(kind: EdgeKind) -> bool {
    matches!(
        kind,
        EdgeKind::Calls
            | EdgeKind::References
            | EdgeKind::Imports
            | EdgeKind::Extends
            | EdgeKind::Implements
            | EdgeKind::Instantiates
    )
}

fn under_focus(file_path: &str, focus: &[String]) -> bool {
    focus.iter().any(|fp| {
        file_path == fp
            || file_path
                .strip_prefix(fp.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// The part of a stored extraction the map is built from.
///
/// Every indexed file is read to rank the repository, and a whole `Extraction`
/// is mostly references, calls, literals and clone blocks: decoding those held
/// 1 GiB here to answer with a few dozen rows.
#[derive(Debug, Clone, Deserialize)]
pub struct RepoMapFile {
    pub file_path: String,
    pub parse_outcome: ParseOutcome,
    pub symbols: Vec<RepoMapDeclaration>,
    /// Counted, not read.
    #[serde(default)]
    decl_gaps: Vec<serde::de::IgnoredAny>,
}

/// One declaration of a [`RepoMapFile`]: what a skeleton row is made from.
#[derive(Debug, Clone, Deserialize)]
pub struct RepoMapDeclaration {
    pub qualified_name: String,
    pub kind: SymbolKind,
    pub span: Span,
    #[serde(default)]
    pub signature: Option<String>,
}

impl RepoMapDeclaration {
    fn source(&self) -> SkeletonSource<'_> {
        SkeletonSource {
            qualified_name: &self.qualified_name,
            kind: self.kind,
            span: &self.span,
            signature: self.signature.as_deref(),
        }
    }
}

struct Candidate<'a> {
    file_path: &'a str,
    symbol: &'a RepoMapDeclaration,
}

/// Build the ranked, budgeted [`RepoMapReport`].
///
/// `focus` is already resolved against the index (see
/// [`crate::scope::SymbolScope::resolve`]); `language_scope` likewise.
#[allow(clippy::too_many_arguments)]
pub fn build_repo_map(
    files: &[RepoMapFile],
    edges: Option<&GenerationEdges>,
    source_root: Option<&str>,
    query: &RepoMapQuery,
    focus: Vec<String>,
    language_scope: Option<&ResolvedScope>,
    freshness: SourceFreshness,
    cancel: &Cancel,
) -> anyhow::Result<RepoMapReport> {
    cancel.check()?;
    if !query.min_confidence.is_finite() {
        anyhow::bail!("min_confidence must be a finite number in 0.0..=1.0");
    }
    let budget = query.budget.min(MAX_TOKEN_BUDGET);
    let min_confidence = query.min_confidence.clamp(0.0, 1.0);

    let mut candidates: Vec<Candidate<'_>> = Vec::new();
    let mut incomplete: BTreeMap<&str, String> = BTreeMap::new();
    let mut files_considered = 0usize;
    for (idx, file) in files.iter().enumerate() {
        cancel.check_every(idx)?;
        if !query.include_tests && is_test_path(&file.file_path) {
            continue;
        }
        if language_scope.is_some_and(|scope| !scope.contains(&file.file_path)) {
            continue;
        }
        files_considered += 1;
        if let Some(reason) = declarations_incomplete(&file.parse_outcome, file.decl_gaps.len()) {
            incomplete.insert(file.file_path.as_str(), reason);
        }
        for symbol in &file.symbols {
            if matches!(
                symbol.kind,
                SymbolKind::File
                    | SymbolKind::Dependency
                    | SymbolKind::Subsystem
                    | SymbolKind::Community
            ) {
                continue;
            }
            candidates.push(Candidate {
                file_path: &file.file_path,
                symbol,
            });
        }
    }
    candidates.sort_by(|a, b| {
        a.file_path
            .cmp(b.file_path)
            .then(a.symbol.span.start_byte.cmp(&b.symbol.span.start_byte))
            .then(a.symbol.qualified_name.cmp(&b.symbol.qualified_name))
    });

    let walk_incomplete = incomplete.iter().next().map(|(path, reason)| {
        format!(
            "{} of {files_considered} ranked file(s) did not extract completely, so the map may \
             omit symbols the budget did not hide; first: {path}: {reason}",
            incomplete.len()
        )
    });

    let finish = |items: Vec<RepoMapSymbol>, tokens: u32, total: u32, truncated: bool| {
        let shown = u32::try_from(items.len()).unwrap_or(u32::MAX);
        RepoMapReport {
            index_state: IndexState::Ready,
            recovery_action: None,
            focus_paths: focus.clone(),
            budget,
            estimated_tokens: tokens,
            items,
            shown,
            hidden: total.saturating_sub(shown),
            total,
            truncated,
            walk_incomplete: walk_incomplete.clone(),
            source_freshness: freshness.clone(),
            resolution: ResolutionAvailability::Available,
        }
    };
    if candidates.is_empty() {
        return Ok(finish(Vec::new(), 0, 0, false));
    }

    let mut qname_to_idx: HashMap<&str, usize> = HashMap::with_capacity(candidates.len());
    for (i, cand) in candidates.iter().enumerate() {
        qname_to_idx
            .entry(cand.symbol.qualified_name.as_str())
            .or_insert(i);
    }
    let mut outbound: Vec<Vec<usize>> = vec![Vec::new(); candidates.len()];
    if let Some(edge_index) = edges {
        for id in 0..edge_index.len() as u32 {
            cancel.check_every(id as usize)?;
            if !is_ranking_edge_kind(edge_index.kind(id)) || !edge_index.admits(id, min_confidence)
            {
                continue;
            }
            let (Some(&from), Some(&to)) = (
                qname_to_idx.get(edge_index.source_symbol(id)),
                qname_to_idx.get(edge_index.target_symbol(id)),
            ) else {
                continue;
            };
            if from != to {
                outbound[from].push(to);
            }
        }
        for neighbours in &mut outbound {
            neighbours.sort_unstable();
            neighbours.dedup();
        }
    }

    let personalization: Vec<f32> = if focus.is_empty() {
        vec![1.0; candidates.len()]
    } else {
        candidates
            .iter()
            .map(|cand| {
                if under_focus(cand.file_path, &focus) {
                    FOCUS_PATH_WEIGHT
                } else {
                    NON_FOCUS_WEIGHT
                }
            })
            .collect()
    };
    let ranks = personalized_pagerank(&outbound, &personalization, cancel)?;

    let mut order: Vec<usize> = (0..candidates.len()).collect();
    order.sort_by(|&a, &b| {
        ranks[b]
            .total_cmp(&ranks[a])
            .then_with(|| candidates[a].file_path.cmp(candidates[b].file_path))
            .then_with(|| {
                candidates[a]
                    .symbol
                    .span
                    .start_byte
                    .cmp(&candidates[b].symbol.span.start_byte)
            })
            .then_with(|| {
                candidates[a]
                    .symbol
                    .qualified_name
                    .cmp(&candidates[b].symbol.qualified_name)
            })
    });

    let secret = |path: &str| {
        devmap_extract::secret::is_secret_path(path)
            .then_some(devmap_extract::secret::WITHHELD_SECRET_PATH)
    };
    // Cost depends on the signature and names, not on line numbers, so pack on
    // the cheap byte-derived row and read files only for the rows that fit.
    let total = u32::try_from(candidates.len()).unwrap_or(u32::MAX);
    let packed = budget_take(order, budget, |&idx| {
        let cand = &candidates[idx];
        skeleton_symbol_tokens(&skeleton_symbol(
            cand.file_path,
            cand.symbol.source(),
            secret(cand.file_path),
            None,
        ))
    });
    let mut line_indices: HashMap<&str, Option<LineIndex>> = HashMap::new();
    let mut items = Vec::with_capacity(packed.items.len());
    for (step, &idx) in packed.items.iter().enumerate() {
        cancel.check_every(step)?;
        let cand = &candidates[idx];
        let line_index = line_indices.entry(cand.file_path).or_insert_with(|| {
            devmap_extract::safe_fs::read_repo_source(
                source_root.map(Path::new),
                cand.file_path,
                devmap_extract::MAX_SOURCE_BYTES,
            )
            .ok()
            .as_deref()
            .map(LineIndex::new)
        });
        items.push(RepoMapSymbol {
            symbol: skeleton_symbol(
                cand.file_path,
                cand.symbol.source(),
                secret(cand.file_path),
                line_index.as_ref(),
            ),
            rank: ranks[idx],
        });
    }
    Ok(finish(items, packed.tokens_used, total, packed.truncated))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::scope::SymbolScope;
    use devmap_extract::model::{ExtractedSymbol, Extraction};
    use devmap_store::StoredEdge;
    use std::sync::Arc;

    fn make_symbol(file: &str, name: &str, start: usize, end: usize, sig: &str) -> ExtractedSymbol {
        ExtractedSymbol {
            name: name.to_string(),
            qualified_name: format!("{file}::{name}"),
            kind: SymbolKind::Function,
            span: Span {
                start_byte: start,
                end_byte: end,
            },
            is_exported: true,
            docstring: None,
            signature: Some(sig.to_string()),
            parent_symbol: None,
            body_signature: None,
            declaration_hash: None,
            return_type: None,
            php_namespace: None,
            is_test_scoped: false,
        }
    }

    fn make_extraction(file: &str, lang: &str, symbols: Vec<ExtractedSymbol>) -> Extraction {
        let mut ext: Extraction = serde_json::from_value(serde_json::json!({
            "file_path": file,
            "language": lang,
            "content_hash": 0,
            "parse_outcome": ParseOutcome::Clean,
            "symbols": [],
            "imports": [],
            "calls": []
        }))
        .expect("deserialize minimal Extraction");
        ext.symbols = symbols;
        ext
    }

    fn make_edge(src_file: &str, src_sym: &str, dst_file: &str, dst_sym: &str) -> StoredEdge {
        StoredEdge {
            source_file: src_file.to_string(),
            target_file: dst_file.to_string(),
            source_symbol: src_sym.to_string(),
            target_symbol: dst_sym.to_string(),
            edge_kind: "Calls".to_string(),
            confidence: 1.0,
            resolution: None,
        }
    }

    fn hub_corpus() -> (Vec<Extraction>, GenerationEdges) {
        let exts = vec![
            make_extraction(
                "src/core.rs",
                "rust",
                vec![
                    make_symbol("src/core.rs", "hub", 0, 20, "pub fn hub() -> i32"),
                    make_symbol("src/core.rs", "leaf", 25, 45, "pub fn leaf() -> i32"),
                ],
            ),
            make_extraction(
                "src/a.rs",
                "rust",
                vec![make_symbol(
                    "src/a.rs",
                    "caller_a",
                    0,
                    20,
                    "pub fn caller_a()",
                )],
            ),
            make_extraction(
                "src/b.rs",
                "rust",
                vec![make_symbol(
                    "src/b.rs",
                    "caller_b",
                    0,
                    20,
                    "pub fn caller_b()",
                )],
            ),
        ];
        let stored = vec![
            make_edge(
                "src/a.rs",
                "src/a.rs::caller_a",
                "src/core.rs",
                "src/core.rs::hub",
            ),
            make_edge(
                "src/b.rs",
                "src/b.rs::caller_b",
                "src/core.rs",
                "src/core.rs::hub",
            ),
        ];
        let edges = GenerationEdges::build(Arc::new(stored), None).expect("build edges");
        (exts, edges)
    }

    /// Through JSON, as the store hands them over.
    fn stored(exts: &[Extraction]) -> Vec<RepoMapFile> {
        exts.iter()
            .map(|ext| {
                let json = serde_json::to_string(ext).expect("serialize extraction");
                serde_json::from_str(&json).expect("deserialize repo-map file")
            })
            .collect()
    }

    fn run(
        exts: &[Extraction],
        edges: Option<&GenerationEdges>,
        query: &RepoMapQuery,
        focus: Vec<String>,
        scope: Option<&ResolvedScope>,
    ) -> RepoMapReport {
        build_repo_map(
            &stored(exts),
            edges,
            None,
            query,
            focus,
            scope,
            SourceFreshness::verified(true, 1),
            &Cancel::new(),
        )
        .expect("repo_map")
    }

    #[test]
    fn the_most_referenced_symbol_ranks_first_and_the_budget_is_hard() {
        let (exts, edges) = hub_corpus();
        let full = run(&exts, Some(&edges), &RepoMapQuery::default(), vec![], None);
        assert_eq!((full.total, full.shown, full.hidden), (4, 4, 0));
        assert!(!full.truncated);
        assert_eq!(full.items[0].symbol.qualified_name, "src/core.rs::hub");
        assert!(full.estimated_tokens <= full.budget);

        let one = skeleton_symbol_tokens(&full.items[0].symbol);
        let exact = run(
            &exts,
            Some(&edges),
            &RepoMapQuery {
                budget: one,
                ..Default::default()
            },
            vec![],
            None,
        );
        assert_eq!((exact.shown, exact.hidden), (1, 3));
        assert!(exact.truncated);
        assert_eq!(exact.estimated_tokens, one);
        assert_eq!(exact.items[0].symbol.qualified_name, "src/core.rs::hub");

        // One token short of the best row: nothing is emitted over budget, and
        // the answer says it hid everything rather than looking complete.
        let short = run(
            &exts,
            Some(&edges),
            &RepoMapQuery {
                budget: one - 1,
                ..Default::default()
            },
            vec![],
            None,
        );
        assert_eq!((short.shown, short.hidden, short.total), (0, 4, 4));
        assert!(short.truncated);
        assert_eq!(short.estimated_tokens, 0);
    }

    #[test]
    fn two_runs_serialize_to_the_same_bytes_and_ties_break_by_path() {
        let exts = vec![
            make_extraction(
                "z.rs",
                "rust",
                vec![make_symbol("z.rs", "z", 0, 10, "fn z()")],
            ),
            make_extraction(
                "a.rs",
                "rust",
                vec![make_symbol("a.rs", "a", 0, 10, "fn a()")],
            ),
            make_extraction(
                "m.rs",
                "rust",
                vec![make_symbol("m.rs", "m", 0, 10, "fn m()")],
            ),
        ];
        let first = run(&exts, None, &RepoMapQuery::default(), vec![], None);
        let second = run(&exts, None, &RepoMapQuery::default(), vec![], None);
        assert_eq!(
            serde_json::to_string(&first).unwrap(),
            serde_json::to_string(&second).unwrap()
        );
        let order: Vec<&str> = first
            .items
            .iter()
            .map(|i| i.symbol.file_path.as_str())
            .collect();
        assert_eq!(order, ["a.rs", "m.rs", "z.rs"], "equal ranks order by path");
    }

    #[test]
    fn focus_paths_boost_matching_files() {
        let exts = vec![
            make_extraction(
                "src/alpha.rs",
                "rust",
                vec![make_symbol(
                    "src/alpha.rs",
                    "alpha_fn",
                    0,
                    20,
                    "fn alpha_fn()",
                )],
            ),
            make_extraction(
                "src/beta.rs",
                "rust",
                vec![make_symbol("src/beta.rs", "beta_fn", 0, 20, "fn beta_fn()")],
            ),
        ];
        let report = run(
            &exts,
            None,
            &RepoMapQuery::default(),
            vec!["src/beta.rs".to_string()],
            None,
        );
        assert_eq!(report.focus_paths, ["src/beta.rs"]);
        assert_eq!(
            report.items[0].symbol.qualified_name,
            "src/beta.rs::beta_fn"
        );
        assert!(report.items[0].rank > report.items[1].rank);
    }

    #[test]
    fn secret_paths_withhold_signatures() {
        let exts = vec![make_extraction(
            ".env.local",
            "dotenv",
            vec![make_symbol(
                ".env.local",
                "API_KEY",
                0,
                20,
                "API_KEY=supersecret",
            )],
        )];
        let report = run(&exts, None, &RepoMapQuery::default(), vec![], None);
        let item = &report.items[0].symbol;
        assert!(item.signature.is_none());
        assert!(item.withheld.is_some());
        assert!(!serde_json::to_string(&report)
            .unwrap()
            .contains("supersecret"));
    }

    #[test]
    fn tests_and_other_languages_are_filtered_and_counted_out_of_total() {
        let exts = vec![
            make_extraction(
                "src/lib.rs",
                "rust",
                vec![make_symbol("src/lib.rs", "lib_fn", 0, 20, "fn lib_fn()")],
            ),
            make_extraction(
                "tests/it.rs",
                "rust",
                vec![make_symbol("tests/it.rs", "it_fn", 0, 20, "fn it_fn()")],
            ),
            make_extraction(
                "web/app.ts",
                "typescript",
                vec![make_symbol("web/app.ts", "app", 0, 20, "function app()")],
            ),
        ];
        let default = run(&exts, None, &RepoMapQuery::default(), vec![], None);
        assert_eq!(default.total, 2, "test files are excluded unless asked for");
        let with_tests = run(
            &exts,
            None,
            &RepoMapQuery {
                include_tests: true,
                ..Default::default()
            },
            vec![],
            None,
        );
        assert_eq!(with_tests.total, 3);

        let files: Vec<(String, String)> = exts
            .iter()
            .map(|e| (e.file_path.clone(), e.language.clone()))
            .collect();
        let langs = vec!["typescript".to_string()];
        let scope = SymbolScope::new(&[], &langs)
            .unwrap()
            .unwrap()
            .resolve(&files, None)
            .unwrap();
        let ts = run(&exts, None, &RepoMapQuery::default(), vec![], Some(&scope));
        assert_eq!(ts.total, 1);
        assert_eq!(ts.items[0].symbol.file_path, "web/app.ts");
    }

    #[test]
    fn a_language_the_index_lacks_is_refused_by_the_scope_owner() {
        let files = vec![("a.rs".to_string(), "rust".to_string())];
        let langs = vec!["cobol".to_string()];
        let err = SymbolScope::new(&[], &langs)
            .unwrap()
            .unwrap()
            .resolve(&files, None)
            .unwrap_err();
        assert!(err.to_string().contains("labels no indexed file"), "{err}");
    }

    #[test]
    fn a_file_that_did_not_extract_completely_marks_the_walk_incomplete() {
        let mut broken = make_extraction(
            "src/broken.rs",
            "rust",
            vec![make_symbol("src/broken.rs", "b", 0, 10, "fn b()")],
        );
        broken.parse_outcome = ParseOutcome::Failed {
            reason: "syntax".to_string(),
        };
        let exts = vec![
            make_extraction(
                "src/ok.rs",
                "rust",
                vec![make_symbol("src/ok.rs", "ok", 0, 10, "fn ok()")],
            ),
            broken,
        ];
        let report = run(&exts, None, &RepoMapQuery::default(), vec![], None);
        let reason = report.walk_incomplete.expect("incomplete walk is named");
        assert!(
            reason.contains("1 of 2") && reason.contains("src/broken.rs"),
            "{reason}"
        );
        let clean = run(&exts[..1], None, &RepoMapQuery::default(), vec![], None);
        assert!(clean.walk_incomplete.is_none());
    }

    #[test]
    fn a_non_finite_confidence_is_refused_and_unbuilt_is_explicit() {
        let (exts, _) = hub_corpus();
        let err = build_repo_map(
            &stored(&exts),
            None,
            None,
            &RepoMapQuery {
                min_confidence: f32::NAN,
                ..Default::default()
            },
            vec![],
            None,
            SourceFreshness::verified(true, 1),
            &Cancel::new(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("min_confidence"), "{err}");

        let unbuilt = RepoMapReport::unbuilt(
            10,
            SourceFreshness::verified(true, 1),
            RecoveryAction::build_index(),
        );
        assert_eq!(unbuilt.index_state, IndexState::Unbuilt);
        assert!(unbuilt.items.is_empty() && unbuilt.recovery_action.is_some());
        assert!(matches!(
            unbuilt.resolution,
            ResolutionAvailability::Unavailable { .. }
        ));
    }

    #[test]
    fn a_store_with_no_generation_answers_unbuilt_with_no_rows() {
        let store = devmap_store::Store::open_in_memory().expect("in-memory store");
        let report = crate::StoreQueryEngine::new(&store)
            .repo_map(&RepoMapQuery::default())
            .expect("repo_map on an unbuilt store answers, not errors");
        assert_eq!(report.index_state, IndexState::Unbuilt);
        assert!(report.items.is_empty());
        assert!(
            report.recovery_action.is_some(),
            "the answer names how to build"
        );
        assert!(matches!(
            report.resolution,
            ResolutionAvailability::Unavailable { .. }
        ));
    }
}
