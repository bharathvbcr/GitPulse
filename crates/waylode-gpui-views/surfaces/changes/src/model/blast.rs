// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a change reaches, said only as surely as it was measured. Ported from
//! `blastCompose.ts` and `blastGlance.ts` in `src/lib/codeintel`.

use std::collections::{BTreeMap, BTreeSet};

use waylode_gpui_views::kit::format::{grouped, plural};

use crate::wire::{CodeintelBlastLayer, CodeintelLayeredImpact};

const MAX_LAYER_NODES: usize = 50;
const MAX_CLAUSE_CHARS: usize = 96;
/// Files one impact question is asked for.
pub const MAX_SEEDS: usize = 16;

/// The answers for several files as one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Blast {
    pub available: bool,
    pub reasons: Vec<String>,
    pub unmatched: BTreeSet<String>,
    pub total: u64,
    /// More than one file answered, so a symbol may be counted twice.
    pub overlap: bool,
    pub layers: Vec<CodeintelBlastLayer>,
    pub layers_truncated: bool,
    /// Why walks stopped early.
    pub incomplete: Vec<String>,
    pub unavailable: usize,
    pub cancelled: usize,
}

fn add_reason(list: &mut Vec<String>, reason: Option<&String>) {
    for clause in reason.into_iter().flat_map(|reason| reason.split("; ")) {
        let clause = clause.split_whitespace().collect::<Vec<_>>().join(" ");
        if clause.contains(char::is_alphanumeric) && !list.contains(&clause) {
            list.push(clause);
        }
    }
}

pub fn compose(results: &[CodeintelLayeredImpact]) -> Blast {
    let mut blast = Blast::default();
    let mut layers: BTreeMap<u32, CodeintelBlastLayer> = BTreeMap::new();
    let mut answered = 0;
    for result in results {
        let radius = &result.blast_radius;
        for why in [
            &radius.layers.walk_incomplete,
            &result.edges.walk_incomplete,
        ] {
            add_reason(&mut blast.incomplete, why.as_ref());
        }
        let cancelled = !result.available
            && result
                .reason
                .as_deref()
                .is_some_and(|why| why.trim().eq_ignore_ascii_case("query cancelled"));
        if !cancelled {
            blast
                .unmatched
                .extend(radius.unmatched_targets.iter().cloned());
        }
        if !result.available {
            blast.unavailable += 1;
            blast.cancelled += usize::from(cancelled);
            let missing = "layered impact unavailable".to_string();
            add_reason(
                &mut blast.reasons,
                Some(result.reason.as_ref().unwrap_or(&missing)),
            );
            continue;
        }
        answered += 1;
        blast.total += u64::from(radius.total_impacted);
        blast.layers_truncated |= radius.layers.truncated;
        for layer in &radius.layers.items {
            let Some(whole) = layers.get_mut(&layer.depth) else {
                layers.insert(layer.depth, layer.clone());
                continue;
            };
            for node in &layer.nodes {
                if whole.nodes.len() < MAX_LAYER_NODES && !whole.nodes.contains(node) {
                    whole.nodes.push(node.clone());
                }
            }
            whole.node_count = whole.node_count.saturating_add(layer.node_count);
            whole.nodes_omitted = whole.nodes_omitted.saturating_add(layer.nodes_omitted);
            let lowest = [whole.lowest_confidence, layer.lowest_confidence];
            whole.lowest_confidence = lowest.into_iter().flatten().reduce(f32::min);
        }
    }
    blast.available = answered > 0;
    blast.overlap = answered > 1;
    blast.layers = layers.into_values().collect();
    if results.is_empty() {
        blast.reasons.push("no targets".into());
    }
    blast
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Confidence {
    Unavailable,
    Partial,
    Floor,
    Ceiling,
    Approximate,
    Exact,
}

impl Confidence {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::Partial => "interrupted",
            Self::Floor => "at least",
            Self::Ceiling => "at most",
            Self::Approximate => "approximate",
            Self::Exact => "complete",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Glance {
    pub headline: String,
    pub confidence: Confidence,
    pub caveats: Vec<String>,
}

/// A reason short enough to read at a glance.
fn short_clause(clauses: &[String]) -> Option<String> {
    let clause = clauses.first()?.trim_end_matches(['.', ';']);
    (clause.chars().count() <= MAX_CLAUSE_CHARS).then(|| clause.to_string())
}

pub fn glance(blast: &Blast) -> Glance {
    if !blast.available {
        return Glance {
            headline: "Impact couldn't be measured — this is not the same as no impact.".into(),
            confidence: Confidence::Unavailable,
            caveats: short_clause(&blast.reasons).into_iter().collect(),
        };
    }
    let files = |count: usize, what: &str| {
        (count > 0).then(|| format!("{} {what}", plural(count, "file", "files")))
    };
    let incomplete = (!blast.incomplete.is_empty()).then(|| {
        short_clause(&blast.incomplete)
            .unwrap_or_else(|| "the graph walk reported it did not finish".into())
    });
    let mut caveats: Vec<String> = [
        files(blast.cancelled, "stopped before the walk finished"),
        files(blast.unavailable - blast.cancelled, "couldn't be walked"),
        files(blast.unmatched.len(), "not in the index"),
        incomplete,
        blast
            .layers_truncated
            .then(|| "the hop list was cut to fit".into()),
    ]
    .into_iter()
    .flatten()
    .collect();
    let under = !caveats.is_empty();
    if blast.overlap {
        caveats.push("symbols reached from several files are counted once per file".into());
    }
    let confidence = match (blast.cancelled > 0, under, blast.overlap) {
        (true, ..) => Confidence::Partial,
        (_, true, true) => Confidence::Approximate,
        (_, true, false) => Confidence::Floor,
        (_, false, true) => Confidence::Ceiling,
        (_, false, false) => Confidence::Exact,
    };
    let reach = match blast.layers.len() {
        0 => String::new(),
        hops => format!(" within {}", plural(hops, "hop", "hops")),
    };
    let what = if blast.total == 1 {
        "symbol"
    } else {
        "symbols"
    };
    let count = format!("{} {what}{reach}", grouped(blast.total));
    let headline = match (confidence, blast.total) {
        (Confidence::Exact, 0) => "Nothing else in the index references this change.".into(),
        (_, 0) => format!("No references found{reach}, but the search was incomplete."),
        (Confidence::Partial, _) => format!("Interrupted after reaching {count} — more remain."),
        (Confidence::Floor, _) => format!("Reaches at least {count}."),
        (Confidence::Ceiling, _) => format!("Reaches up to {count}."),
        (Confidence::Approximate, _) => format!("Reaches roughly {count}."),
        _ => format!("Reaches {count}."),
    };
    Glance {
        headline,
        confidence,
        caveats,
    }
}

/// `3 callers`, or `at least 3 callers` when the walk stopped early.
pub fn hedged_count(count: u64, qualified: bool, one: &str, many: &str) -> String {
    let what = if count == 1 { one } else { many };
    let least = if qualified { "at least " } else { "" };
    format!("{least}{} {what}", grouped(count))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::CodeintelBlastRadius;

    fn answer(total: u32) -> CodeintelLayeredImpact {
        let layer = CodeintelBlastLayer {
            depth: 1,
            nodes: vec!["a".into()],
            node_count: total,
            ..CodeintelBlastLayer::default()
        };
        let mut radius = CodeintelBlastRadius {
            total_impacted: total,
            ..CodeintelBlastRadius::default()
        };
        radius.layers.items = if total > 0 { vec![layer] } else { Vec::new() };
        CodeintelLayeredImpact {
            available: true,
            blast_radius: radius,
            ..CodeintelLayeredImpact::default()
        }
    }

    fn refused(why: &str) -> CodeintelLayeredImpact {
        CodeintelLayeredImpact {
            reason: Some(why.into()),
            ..CodeintelLayeredImpact::default()
        }
    }

    fn says(results: &[CodeintelLayeredImpact]) -> (String, &'static str) {
        let glance = glance(&compose(results));
        (glance.headline, glance.confidence.label())
    }

    #[test]
    fn a_count_is_never_surer_than_its_walk() {
        assert_eq!(
            says(&[answer(3)]),
            ("Reaches 3 symbols within 1 hop.".into(), "complete")
        );
        assert_eq!(
            says(&[answer(3), answer(1)]).0,
            "Reaches up to 4 symbols within 1 hop."
        );
        assert_eq!(
            says(&[answer(1), refused("no index")]).0,
            "Reaches at least 1 symbol within 1 hop."
        );
        let mut cut = answer(5);
        cut.blast_radius.layers.walk_incomplete = Some("edge cap reached".into());
        assert_eq!(
            says(&[cut, answer(5)]),
            (
                "Reaches roughly 10 symbols within 1 hop.".into(),
                "approximate"
            )
        );
        let (headline, label) = says(&[answer(3), refused("Query cancelled")]);
        assert_eq!(
            headline,
            "Interrupted after reaching 3 symbols within 1 hop — more remain."
        );
        assert_eq!(label, "interrupted");
    }

    #[test]
    fn no_answer_is_not_no_impact() {
        assert_eq!(
            says(&[answer(0)]).0,
            "Nothing else in the index references this change."
        );
        let mut lost = answer(0);
        lost.blast_radius.unmatched_targets = vec!["x".into()];
        assert_eq!(
            says(&[lost]).0,
            "No references found, but the search was incomplete."
        );
        for results in [vec![refused("the index is missing")], Vec::new()] {
            let (headline, label) = says(&results);
            assert!(headline.contains("not the same as no impact") && label == "unavailable");
        }
        let why = glance(&compose(&[refused("the index is missing.")])).caveats;
        assert_eq!(why, ["the index is missing"]);
    }

    #[test]
    fn one_depth_of_several_files_is_one_layer() {
        let mut other = answer(2);
        other.blast_radius.layers.items[0].nodes = vec!["a".into(), "b".into()];
        other.blast_radius.layers.items[0].lowest_confidence = Some(0.5);
        let blast = compose(&[answer(3), other]);
        assert_eq!(blast.layers.len(), 1);
        assert_eq!(
            (blast.layers[0].nodes.len(), blast.layers[0].node_count),
            (2, 5)
        );
        assert_eq!(blast.layers[0].lowest_confidence, Some(0.5));
        assert_eq!(hedged_count(1, false, "caller", "callers"), "1 caller");
        assert_eq!(
            hedged_count(1200, true, "caller", "callers"),
            "at least 1,200 callers"
        );
    }
}
