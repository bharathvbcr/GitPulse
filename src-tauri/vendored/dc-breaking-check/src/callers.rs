//! Direct and transitive caller resolution with updated-in-diff classification.
//!
//! Resolves direct callers (`depth = 1`) and transitive callers (`depth = 2..=max_depth`)
//! of at-risk symbols using `devmap-store::Store::callers_page`, then separates
//! callers that were updated within the same pull request diff from un-updated
//! broken callers.

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};

use devmap_store::Store;

use crate::git::ChangedLineMap;
use crate::model::{CallerImpact, MAX_TRANSITIVE_DEPTH};

const MAX_TRANSITIVE_CALLERS: usize = 512;

/// Context describing which files and symbols were modified in the same PR diff.
#[derive(Debug, Default)]
pub struct DiffUpdateContext {
    /// Normalized paths of all files modified/added in this PR.
    pub changed_files: BTreeSet<String>,
    /// Post-image changed line ranges per modified file.
    pub changed_lines: ChangedLineMap,
    /// Qualified symbol names that were modified/added in each changed file.
    pub modified_symbols: BTreeSet<String>,
    /// Symbol line spans `(start_line, end_line)` in changed files (post-image).
    pub post_symbol_spans: BTreeMap<String, (u32, u32)>,
}

impl DiffUpdateContext {
    /// Returns true if `(caller_file, caller_symbol)` was updated in the same PR diff.
    pub fn is_caller_updated(&self, caller_file: &str, caller_symbol: &str) -> bool {
        if !self.changed_files.contains(caller_file) {
            return false;
        }
        // 1. If the caller symbol itself was modified or added in the diff.
        if self.modified_symbols.contains(caller_symbol) {
            return true;
        }
        // 2. If we have both the caller's post-image span and diff hunks for its
        //    file, check whether any diff hunk overlaps the caller symbol's span.
        if let (Some(&(sym_start, sym_end)), Some(hunks)) = (
            self.post_symbol_spans.get(caller_symbol),
            self.changed_lines.get(caller_file),
        ) {
            return hunks
                .iter()
                .any(|&(h_start, h_end)| h_start <= sym_end && h_end >= sym_start);
        }
        // 3. Fallback when caller_file was modified in the diff and no finer
        //    span info exists for the caller symbol: treat as updated if the
        //    file has changed lines (or is in buffer mode).
        self.changed_lines
            .get(caller_file)
            .map(|h| !h.is_empty())
            .unwrap_or(true)
    }
}

/// Output of direct + transitive caller resolution for one file's at-risk symbols.
#[derive(Debug, Default)]
pub struct ResolvedCallers {
    pub callers: Vec<CallerImpact>,
    pub ambiguous_callers: usize,
}

/// Walk direct and transitive callers of `at_risk_symbols` declared in `source_file`.
pub fn resolve_callers_transitive(
    store: &Store,
    at_risk_symbols: &[String],
    source_file: &str,
    min_confidence: f32,
    max_depth: usize,
    ctx: &DiffUpdateContext,
) -> anyhow::Result<ResolvedCallers> {
    if at_risk_symbols.is_empty() {
        return Ok(ResolvedCallers::default());
    }

    let capped_depth = max_depth.clamp(1, MAX_TRANSITIVE_DEPTH);
    let page = store.callers_page(at_risk_symbols, source_file, min_confidence)?;
    let Some(page) = page else {
        return Ok(ResolvedCallers::default());
    };

    let ambiguous_callers = page.total_unfiltered.saturating_sub(page.callers.len());
    let mut impacts: Vec<CallerImpact> = Vec::new();
    let mut seen_edges: HashSet<(String, String, String)> = HashSet::new();
    let mut visited_symbols: HashSet<String> = at_risk_symbols.iter().cloned().collect();

    // Queue entries: (root_target_symbol, current_symbol_to_expand, next_depth).
    let mut queue: VecDeque<(String, String, usize)> = VecDeque::new();

    for edge in page.callers {
        let updated_in_diff = ctx.is_caller_updated(&edge.source_file, &edge.source_symbol);
        let key = (
            edge.target_symbol.clone(),
            edge.source_file.clone(),
            edge.source_symbol.clone(),
        );
        if seen_edges.insert(key) {
            if capped_depth > 1 && visited_symbols.insert(edge.source_symbol.clone()) {
                queue.push_back((edge.target_symbol.clone(), edge.source_symbol.clone(), 2));
            }
            impacts.push(CallerImpact {
                target_symbol: edge.target_symbol.clone(),
                caller_file: edge.source_file,
                caller_symbol: edge.source_symbol,
                confidence: edge.confidence,
                depth: 1,
                via_symbol: edge.target_symbol,
                updated_in_diff,
            });
        }
    }

    // BFS for transitive callers (depth 2..=capped_depth).
    while !queue.is_empty() && impacts.len() < MAX_TRANSITIVE_CALLERS {
        let current_depth = queue.front().map(|e| e.2).unwrap_or(capped_depth + 1);
        if current_depth > capped_depth {
            break;
        }
        let mut batch: Vec<(String, String)> = Vec::new();
        while let Some(front) = queue.front() {
            if front.2 != current_depth {
                break;
            }
            let (root_target, sym, _) = queue.pop_front().unwrap();
            batch.push((root_target, sym));
        }

        let target_lookup: BTreeMap<String, String> = batch
            .iter()
            .map(|(root_target, sym)| (sym.clone(), root_target.clone()))
            .collect();
        let frontier: Vec<String> = batch.into_iter().map(|(_, sym)| sym).collect();

        let next_page = store.callers_page(&frontier, "", min_confidence)?;
        let Some(next_page) = next_page else {
            continue;
        };

        for edge in next_page.callers {
            if impacts.len() >= MAX_TRANSITIVE_CALLERS {
                break;
            }
            let root_target = target_lookup
                .get(&edge.target_symbol)
                .cloned()
                .unwrap_or_else(|| edge.target_symbol.clone());
            let key = (
                root_target.clone(),
                edge.source_file.clone(),
                edge.source_symbol.clone(),
            );
            if !seen_edges.insert(key) {
                continue;
            }
            let updated_in_diff = ctx.is_caller_updated(&edge.source_file, &edge.source_symbol);
            if current_depth < capped_depth && visited_symbols.insert(edge.source_symbol.clone()) {
                queue.push_back((
                    root_target.clone(),
                    edge.source_symbol.clone(),
                    current_depth + 1,
                ));
            }
            impacts.push(CallerImpact {
                target_symbol: root_target,
                caller_file: edge.source_file,
                caller_symbol: edge.source_symbol,
                confidence: edge.confidence,
                depth: current_depth,
                via_symbol: edge.target_symbol,
                updated_in_diff,
            });
        }
    }

    impacts.sort_by(|a, b| {
        (
            a.depth,
            a.updated_in_diff,
            &a.target_symbol,
            &a.caller_file,
            &a.caller_symbol,
        )
            .cmp(&(
                b.depth,
                b.updated_in_diff,
                &b.target_symbol,
                &b.caller_file,
                &b.caller_symbol,
            ))
    });

    Ok(ResolvedCallers {
        callers: impacts,
        ambiguous_callers,
    })
}
