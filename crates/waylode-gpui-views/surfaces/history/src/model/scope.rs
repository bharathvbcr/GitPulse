// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the graph reads: which refs, how many, in which order, how many
//! commits. Ported from `src/lib/graph/{refScope,graphOrder}.ts` and the limits
//! of `src/lib/stores/graphStore.ts`.

use serde::{Deserialize, Serialize};

use crate::wire::{GraphOrder, LaneLayout};

pub const DEFAULT_COMMITS: usize = 5_000;
pub const LOAD_STEP: usize = 10_000;
pub const MAX_COMMITS: usize = 100_000;

/// The next page size, or `None` when all that can be loaded is.
pub fn next_limit(now: usize) -> Option<usize> {
    (now < MAX_COMMITS).then(|| (now + LOAD_STEP).min(MAX_COMMITS))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RefCap {
    #[default]
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "32")]
    Few,
    #[serde(rename = "64")]
    Some,
    #[serde(rename = "unlimited")]
    Unlimited,
}

impl RefCap {
    /// The host's `max_refs`: absent lets it choose, 0 is no cap.
    pub fn argument(self) -> Option<usize> {
        match self {
            Self::Auto => None,
            Self::Few => Some(32),
            Self::Some => Some(64),
            Self::Unlimited => Some(0),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CollapseRuns {
    #[default]
    Auto,
    On,
    Off,
}

impl CollapseRuns {
    pub fn argument(self) -> Option<bool> {
        match self {
            Self::Auto => None,
            Self::On => Some(true),
            Self::Off => Some(false),
        }
    }
}

/// The default order is not named, so the host's own default stays in force.
pub fn order_argument(order: GraphOrder) -> Option<GraphOrder> {
    (order != GraphOrder::Topo).then_some(order)
}

pub fn lanes_argument(lanes: LaneLayout) -> Option<LaneLayout> {
    (lanes != LaneLayout::Compact).then_some(lanes)
}

pub const REF_LABEL_MAX: usize = 32;

/// A ref name short enough for a chip: whole folders of it, or its start.
pub fn short_ref_label(name: &str, most: usize) -> String {
    let budget = most.max(4);
    let size = |text: &str| text.encode_utf16().count();
    if size(name) <= budget {
        return name.to_string();
    }
    let mut kept = String::new();
    for segment in name.split('/') {
        let next = if kept.is_empty() {
            segment.to_string()
        } else {
            format!("{kept}/{segment}")
        };
        if size(&next) > budget - 2 {
            break;
        }
        kept = next;
    }
    if !kept.is_empty() {
        return format!("{kept}/…");
    }
    format!("{}…", name.chars().take(budget - 1).collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_a_page_more_until_the_ceiling() {
        assert_eq!(
            next_limit(DEFAULT_COMMITS),
            Some(DEFAULT_COMMITS + LOAD_STEP)
        );
        assert_eq!(next_limit(MAX_COMMITS - 1), Some(MAX_COMMITS));
        assert_eq!(next_limit(MAX_COMMITS), None);
        assert_eq!(next_limit(MAX_COMMITS + 5_000), None);
    }

    #[test]
    fn sends_a_cap_as_the_host_reads_it() {
        let sent = |text: &str| {
            serde_json::from_str::<RefCap>(&format!("\"{text}\""))
                .ok()
                .map(RefCap::argument)
        };
        assert_eq!(sent("32"), Some(Some(32)));
        assert_eq!(sent("64"), Some(Some(64)));
        assert_eq!(sent("auto"), Some(None));
        assert_eq!(sent("unlimited"), Some(Some(0)));
        assert_eq!(sent("16"), None);
        assert_eq!(sent(" 32"), None);
    }

    #[test]
    fn leaves_defaults_to_the_host() {
        assert_eq!(order_argument(GraphOrder::Topo), None);
        assert_eq!(order_argument(GraphOrder::Date), Some(GraphOrder::Date));
        assert_eq!(lanes_argument(LaneLayout::Compact), None);
        assert_eq!(
            lanes_argument(LaneLayout::HeadBesideMain),
            Some(LaneLayout::HeadBesideMain)
        );
        assert_eq!(CollapseRuns::Auto.argument(), None);
        assert_eq!(CollapseRuns::Off.argument(), Some(false));
    }

    #[test]
    fn leaves_ordinary_names_alone_and_folds_long_ones() {
        for name in ["main", "origin/feature", "v1.2.0", "release/2026-01"] {
            assert_eq!(short_ref_label(name, REF_LABEL_MAX), name);
        }
        let long = format!(
            "codex/turn-diffs/checkpoints/{}/{}/1788535046539/ca796ac6-5927-4170-9a4b-ccadae440ddb",
            "1".repeat(64),
            "3".repeat(64)
        );
        assert_eq!(
            short_ref_label(&long, REF_LABEL_MAX),
            "codex/turn-diffs/checkpoints/…"
        );
    }

    #[test]
    fn never_passes_its_budget() {
        for name in [
            "a".repeat(500),
            "a/".repeat(200),
            "/".repeat(64),
            "cmux/last-turn/57db0327a7aa1e33c506aa2ca75c30f9a2f366b2".into(),
            "pull/17/head".into(),
            String::new(),
        ] {
            for most in [0, 1, 4, 8, 16, REF_LABEL_MAX, 64] {
                let short = short_ref_label(&name, most);
                assert!(
                    short.chars().count() <= most.max(4),
                    "{name} @ {most}: {short}"
                );
                assert!(name.is_empty() || short != "…");
            }
        }
        let trees = short_ref_label(&"🌱".repeat(40), 10);
        assert!(trees.ends_with('…') && trees.trim_end_matches('…').chars().all(|c| c == '🌱'));
    }
}
