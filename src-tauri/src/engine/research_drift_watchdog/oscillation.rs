// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Deterministic rolling file-hash oscillation detector for Study 008.

use super::FileHashSample;
use std::collections::{BTreeMap, HashSet};

/// Appends `sample` while keeping at most `max_per_path` recent entries for the
/// same path so persisted watchdog telemetry stays strictly bounded.
pub fn append_bounded_sample(
    history: &mut Vec<FileHashSample>,
    sample: FileHashSample,
    max_per_path: usize,
) {
    let cap = max_per_path.max(1);
    history.push(sample);
    let mut per_path_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut keep = vec![false; history.len()];
    for (idx, item) in history.iter().enumerate().rev() {
        let count = per_path_counts.entry(item.path.clone()).or_insert(0);
        if *count < cap {
            *count += 1;
            keep[idx] = true;
        }
    }
    let mut idx = 0;
    history.retain(|_| {
        let k = keep[idx];
        idx += 1;
        k
    });
}

/// Detects paths whose recent content-hash sequence oscillates across distinct
/// states (e.g., `H1 -> H2 -> H1 -> H2`).
///
/// Consecutive identical hashes are collapsed first so no-op saves never trigger
/// false positives. A single linear multi-step edit sequence (`H1 -> H2 -> H3 -> H4`)
/// has 0 revisits, and a single intentional revert (`H1 -> H2 -> H1`) has 1 revisit;
/// with `min_revisits = 2`, only genuine alternating oscillations are flagged.
pub fn detect_oscillating_paths(
    history: &[FileHashSample],
    window_size: usize,
    min_revisits: usize,
) -> Vec<String> {
    if history.is_empty() || window_size < 3 || min_revisits == 0 {
        return Vec::new();
    }

    let mut by_path: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for sample in history {
        let path = sample.path.trim();
        let hash = sample.sha256.trim();
        if path.is_empty() || hash.is_empty() {
            continue;
        }
        by_path.entry(path).or_default().push(hash);
    }

    let mut oscillating = Vec::new();
    for (path, hashes) in by_path {
        let start = hashes.len().saturating_sub(window_size);
        let window = &hashes[start..];

        // Collapse consecutive duplicates so repeated identical writes do not count.
        let mut transitions: Vec<&str> = Vec::with_capacity(window.len());
        for &h in window {
            if transitions.last().copied() != Some(h) {
                transitions.push(h);
            }
        }
        if transitions.len() < 3 {
            continue;
        }

        let mut seen: HashSet<&str> = HashSet::with_capacity(transitions.len());
        let mut revisits = 0usize;
        for &h in &transitions {
            if !seen.insert(h) {
                revisits += 1;
            }
        }

        if revisits >= min_revisits {
            oscillating.push(path.to_string());
        }
    }

    oscillating
}
