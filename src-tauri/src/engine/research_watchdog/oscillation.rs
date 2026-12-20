// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Deterministic, revert-safe rolling file-hash oscillation detector for Study 008.
//!
//! Consecutive identical hashes are collapsed first so no-op saves never count.
//! A linear multi-step edit (`H1 -> H2 -> H3 -> H4`) has 0 revisits, and a
//! single intentional revert (`A -> B -> A`) has 1 revisit. With the default
//! `min_revisits = 2`, only genuine alternating oscillations (`A -> B -> A -> B`)
//! trigger an `EditOscillation` finding.

use super::watchdog::FileHashSample;
use std::collections::{BTreeMap, HashSet, VecDeque};

/// Appends `sample` to a bounded per-path `VecDeque<FileHashSample>`, coalescing
/// consecutive identical hashes for the same path.
pub fn append_bounded_sample(
    history: &mut VecDeque<FileHashSample>,
    sample: FileHashSample,
    max_window: usize,
) {
    let cap = max_window.max(3);
    if history.back().map(|s| s.sha256.as_str()) == Some(sample.sha256.as_str()) {
        if let Some(last) = history.back_mut() {
            last.observed_at_ms = last.observed_at_ms.max(sample.observed_at_ms);
        }
        return;
    }
    while history.len() >= cap {
        history.pop_front();
    }
    history.push_back(sample);
}

/// Evaluates a single path's ordered content-hash slice against `window_size`
/// and `min_revisits`.
///
/// - Collapses consecutive identical hashes first.
/// - Requires at least 3 distinct transitions and `revisits >= min_revisits`.
/// - With `min_revisits = 2`:
///   - `A -> B -> C` -> 0 revisits -> `false`
///   - `A -> B -> A` (single intentional revert) -> 1 revisit -> `false`
///   - `A -> B -> A -> B` -> 2 revisits -> `true`
pub fn is_hash_sequence_oscillating(
    hashes: &[&str],
    window_size: usize,
    min_revisits: usize,
) -> bool {
    if hashes.is_empty() || window_size < 3 || min_revisits == 0 {
        return false;
    }

    let start = hashes.len().saturating_sub(window_size);
    let window = &hashes[start..];

    let mut transitions: Vec<&str> = Vec::with_capacity(window.len());
    for &raw in window {
        let h = raw.trim();
        if h.is_empty() {
            continue;
        }
        if transitions.last().copied() != Some(h) {
            transitions.push(h);
        }
    }
    if transitions.len() < 3 {
        return false;
    }

    let mut seen: HashSet<&str> = HashSet::with_capacity(transitions.len());
    let mut revisits = 0usize;
    for &h in &transitions {
        if !seen.insert(h) {
            revisits += 1;
        }
    }
    revisits >= min_revisits
}

/// Detects oscillating paths from a per-path `BTreeMap<String, VecDeque<FileHashSample>>`.
/// Returns sorted path names for deterministic reporting.
pub fn detect_oscillating_paths(
    history_by_path: &BTreeMap<String, VecDeque<FileHashSample>>,
    window_size: usize,
    min_revisits: usize,
) -> Vec<String> {
    if history_by_path.is_empty() || window_size < 3 || min_revisits == 0 {
        return Vec::new();
    }

    let mut oscillating = Vec::new();
    for (path, samples) in history_by_path {
        let trimmed_path = path.trim();
        if trimmed_path.is_empty() || samples.is_empty() {
            continue;
        }
        let hashes: Vec<&str> = samples.iter().map(|s| s.sha256.as_str()).collect();
        if is_hash_sequence_oscillating(&hashes, window_size, min_revisits) {
            oscillating.push(trimmed_path.to_string());
        }
    }
    oscillating
}
