//! Live architectural layer, subsystem, and cross-subsystem edge queries over
//! normalized SQLite tables (`generation_*`) and stacked worktree delta
//! overlays (`delta.sqlite`).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use devmap_store::architecture::{
    build_subsystem_summary, infer_layer, layer_rank, parent_subsystem_of, subsystem_depth,
    subsystem_id_for_path, StoredArchitecture, StoredFileSubsystem, StoredLayer, StoredSubsystem,
    StoredSubsystemEdge, MAX_SAMPLE_SUBSYSTEM_EDGES,
};
use devmap_store::{
    DeltaArchitectureOverrides, DeltaEdgeRecord, DeltaSymbolRecord, GenerationEdges,
};
use serde::{Deserialize, Serialize};

use crate::engine::BYTES_PER_TOKEN;
use crate::honesty::{HonestyCategory, HonestyCaveat, HonestySummary};
use crate::model::{ResolutionAvailability, SourceFreshness};

/// Default token budget for `devmap architecture` / `devmap_architecture`.
pub const DEFAULT_ARCHITECTURE_BUDGET: u32 = 2_000;

/// Compact default cap on inline sample file-to-file paths emitted per edge.
pub const DEFAULT_EDGE_SAMPLE_CAP: usize = 2;

/// Query parameters for architectural layer/subsystem inspection.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ArchitectureQuery {
    /// Restrict to a subsystem id or directory prefix (e.g. `"rust/devmap-store"`).
    pub subsystem: Option<String>,
    /// Restrict to an architectural layer (case-insensitive, e.g. `"data"`, `"api"`).
    pub layer: Option<String>,
    /// Maximum directory hierarchy depth to include (`0` = top-level areas).
    pub depth: Option<u32>,
    /// Token budget bounding the returned subsystems and edges.
    pub budget: u32,
}

/// One architectural layer in an [`ArchitectureReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchitectureLayer {
    pub layer: String,
    pub rank: i32,
    pub subsystem_count: u32,
    pub file_count: u32,
}

/// One subsystem in an [`ArchitectureReport`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArchitectureSubsystem {
    pub subsystem_id: String,
    pub name: String,
    pub layer: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    pub depth: u32,
    pub summary: String,
    pub cohesion_score: f32,
    pub file_count: u32,
    pub symbol_count: u32,
    pub entry_points: Vec<String>,
    pub outbound_edges: u32,
    pub inbound_edges: u32,
}

/// One directed cross-subsystem dependency edge in an [`ArchitectureReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchitectureEdge {
    pub source_subsystem: String,
    pub target_subsystem: String,
    pub edge_count: u32,
    pub sample_edges: Vec<String>,
    #[serde(default)]
    pub sample_edges_truncated: bool,
    #[serde(default)]
    pub sample_edges_omitted: u32,
}

/// Live architectural query response with standard truncation and freshness
/// envelope fields.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchitectureReport {
    #[serde(default)]
    pub index_state: crate::model::IndexState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_action: Option<crate::model::RecoveryAction>,
    pub generation_id: u32,
    pub layers: Vec<ArchitectureLayer>,
    pub subsystems: Vec<ArchitectureSubsystem>,
    pub edges: Vec<ArchitectureEdge>,
    pub shown: u32,
    pub hidden: u32,
    pub total: u32,
    pub truncated: bool,
    pub total_layers: u32,
    pub edges_shown: u32,
    pub edges_hidden: u32,
    pub edges_total: u32,
    pub edges_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub walk_incomplete: Option<String>,
    #[serde(default, skip_serializing_if = "HonestySummary::is_empty")]
    pub honesty: HonestySummary,
    pub resolution: ResolutionAvailability,
    pub source_freshness: SourceFreshness,
}

impl ArchitectureReport {
    /// Unavailable report when no persisted generation exists.
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            index_state: crate::model::IndexState::Unbuilt,
            recovery_action: Some(crate::model::RecoveryAction::build_index()),
            generation_id: 0,
            layers: Vec::new(),
            subsystems: Vec::new(),
            edges: Vec::new(),
            shown: 0,
            hidden: 0,
            total: 0,
            truncated: false,
            total_layers: 0,
            edges_shown: 0,
            edges_hidden: 0,
            edges_total: 0,
            edges_truncated: false,
            walk_incomplete: None,
            honesty: HonestySummary::default(),
            resolution: ResolutionAvailability::Unavailable {
                reason: reason.into(),
            },
            source_freshness: SourceFreshness::unverified("no persisted generation is available"),
        }
    }
}

struct MergedArchitectureStructure {
    generation_id: u32,
    layers: Vec<StoredLayer>,
    subsystems: Vec<StoredSubsystem>,
    merged_files: BTreeMap<String, StoredFileSubsystem>,
    base_edges: Vec<StoredSubsystemEdge>,
}

fn merge_architecture_structure(
    base: StoredArchitecture,
    overrides: &DeltaArchitectureOverrides,
) -> MergedArchitectureStructure {
    let dirty_set: BTreeSet<&str> = overrides.dirty_paths.iter().map(String::as_str).collect();
    let tombstone_set: BTreeSet<&str> = overrides
        .tombstoned_paths
        .iter()
        .map(String::as_str)
        .collect();

    // Base subsystem metadata (cohesion, base symbol counts) keyed by subsystem_id.
    let base_sub_map: BTreeMap<String, StoredSubsystem> = base
        .subsystems
        .into_iter()
        .map(|s| (s.subsystem_id.clone(), s))
        .collect();

    // Start from base files minus any dirty/tombstoned paths.
    let mut merged_files: BTreeMap<String, StoredFileSubsystem> = BTreeMap::new();
    let mut base_file_counts: BTreeMap<String, u32> = BTreeMap::new();
    for f in base.files {
        *base_file_counts.entry(f.subsystem_id.clone()).or_default() += 1;
        if !dirty_set.contains(f.file_path.as_str()) {
            merged_files.insert(f.file_path.clone(), f);
        }
    }

    // Track delta symbol counts per subsystem for dirty non-tombstoned files.
    let mut delta_symbol_counts_by_sub: BTreeMap<String, u32> = BTreeMap::new();
    let mut delta_file_counts_by_sub: BTreeMap<String, u32> = BTreeMap::new();
    for rec in &overrides.file_subsystems {
        if tombstone_set.contains(rec.path.as_str()) {
            continue;
        }
        merged_files.insert(
            rec.path.clone(),
            StoredFileSubsystem {
                file_path: rec.path.clone(),
                subsystem_id: rec.subsystem_id.clone(),
                layer_name: rec.layer_name.clone(),
                is_entry_point: rec.is_entry_point,
            },
        );
        *delta_symbol_counts_by_sub
            .entry(rec.subsystem_id.clone())
            .or_default() += rec.symbol_count;
        *delta_file_counts_by_sub
            .entry(rec.subsystem_id.clone())
            .or_default() += 1;
    }

    // Group merged files by subsystem_id.
    let mut files_by_sub: BTreeMap<String, Vec<&StoredFileSubsystem>> = BTreeMap::new();
    for file in merged_files.values() {
        files_by_sub
            .entry(file.subsystem_id.clone())
            .or_default()
            .push(file);
    }

    // Materialize intermediate ancestor directories so every non-root `parent_id`
    // references an existing subsystem row, matching `derive_generation_architecture`.
    let leaf_ids: Vec<String> = files_by_sub.keys().cloned().collect();
    for leaf_id in leaf_ids {
        let mut cursor = parent_subsystem_of(&leaf_id);
        while let Some(parent_id) = cursor {
            files_by_sub.entry(parent_id.clone()).or_default();
            cursor = parent_subsystem_of(&parent_id);
        }
    }

    let mut subsystems = Vec::with_capacity(files_by_sub.len());
    let mut layer_acc: BTreeMap<String, (i32, u32, u32)> = BTreeMap::new();

    for (sub_id, sub_files) in &files_by_sub {
        let paths: Vec<&str> = sub_files.iter().map(|f| f.file_path.as_str()).collect();
        let (inferred_layer, inferred_rank) = infer_layer(sub_id, &paths);
        let parent_id = parent_subsystem_of(sub_id);
        let depth = subsystem_depth(sub_id);
        let file_count = sub_files.len() as u32;
        let base_fc = base_file_counts.get(sub_id).copied().unwrap_or(0);
        let delta_fc = delta_file_counts_by_sub.get(sub_id).copied().unwrap_or(0);
        let untouched_non_empty = base_fc > 0 && delta_fc == 0 && file_count == base_fc;
        let layer_name = if untouched_non_empty {
            base_sub_map
                .get(sub_id)
                .map(|b| b.layer_name.as_str())
                .unwrap_or(inferred_layer)
        } else {
            inferred_layer
        };
        let rank = if untouched_non_empty && base_sub_map.contains_key(sub_id) {
            layer_rank(layer_name)
        } else {
            inferred_rank
        };
        let mut entry_points: Vec<String> = sub_files
            .iter()
            .filter(|f| f.is_entry_point)
            .map(|f| f.file_path.clone())
            .collect();
        entry_points.sort();
        entry_points.dedup();

        // Approximate updated symbol count: preserve base symbol count adjusted
        // for delta additions/removals.
        let base_sym = base_sub_map
            .get(sub_id)
            .map(|b| b.symbol_count)
            .unwrap_or(0);
        let delta_syms = delta_symbol_counts_by_sub.get(sub_id).copied().unwrap_or(0);
        let symbol_count = if base_fc == 0 {
            delta_syms
        } else if delta_fc == 0 && file_count == base_fc {
            base_sym
        } else {
            // Pro-rate surviving base files and add delta symbol counts.
            let surviving_base = file_count.saturating_sub(delta_fc);
            let scaled_base = ((u64::from(base_sym) * u64::from(surviving_base))
                / u64::from(base_fc.max(1))) as u32;
            scaled_base.saturating_add(delta_syms)
        };

        let cohesion_score = if file_count == 0 {
            0.0
        } else {
            base_sub_map
                .get(sub_id)
                .map(|b| b.cohesion_score)
                .unwrap_or(0.0)
        };
        let summary =
            build_subsystem_summary(sub_id, layer_name, file_count, symbol_count, &entry_points);

        let layer_entry = layer_acc
            .entry(layer_name.to_string())
            .or_insert((rank, 0, 0));
        layer_entry.1 = layer_entry.1.saturating_add(1);
        layer_entry.2 = layer_entry.2.saturating_add(file_count);

        subsystems.push(StoredSubsystem {
            subsystem_id: sub_id.clone(),
            name: sub_id.clone(),
            layer_name: layer_name.to_string(),
            parent_id,
            depth,
            summary,
            cohesion_score,
            file_count,
            symbol_count,
            entry_points,
        });
    }

    let mut layers: Vec<StoredLayer> = layer_acc
        .into_iter()
        .map(
            |(layer_name, (rank, subsystem_count, file_count))| StoredLayer {
                layer_name,
                rank,
                subsystem_count,
                file_count,
            },
        )
        .collect();
    layers.sort_by(|a, b| {
        a.rank
            .cmp(&b.rank)
            .then_with(|| a.layer_name.cmp(&b.layer_name))
    });

    MergedArchitectureStructure {
        generation_id: base.generation_id,
        layers,
        subsystems,
        merged_files,
        base_edges: base.edges,
    }
}

/// Merge base generation architecture with per-worktree `delta.sqlite` file
/// overrides and exact cross-subsystem edges derived from the stacked
/// language-aware [`GenerationEdges`] index.
///
/// Mirrors `derive_generation_architecture` on full builds: every edge must
/// connect two active indexed files in distinct subsystems, giving exact
/// per-file edge accounting without sample-cap drift or external-import leaks.
pub fn merge_architecture_with_resolved_edges(
    base: StoredArchitecture,
    overrides: &DeltaArchitectureOverrides,
    resolved_edges: &GenerationEdges,
) -> StoredArchitecture {
    if overrides.dirty_paths.is_empty()
        && overrides.file_subsystems.is_empty()
        && overrides.subsystem_edges.is_empty()
    {
        return base;
    }

    let structure = merge_architecture_structure(base, overrides);
    let mut edge_acc: BTreeMap<(String, String), (u32, BTreeSet<String>)> = BTreeMap::new();
    for id in 0..resolved_edges.len() as u32 {
        let src_file = resolved_edges.source_file(id);
        let dst_file = resolved_edges.target_file(id);
        let Some(src_sub) = structure
            .merged_files
            .get(src_file)
            .map(|f| f.subsystem_id.as_str())
        else {
            continue;
        };
        let Some(dst_sub) = structure
            .merged_files
            .get(dst_file)
            .map(|f| f.subsystem_id.as_str())
        else {
            continue;
        };
        if src_sub == dst_sub {
            continue;
        }
        let entry = edge_acc
            .entry((src_sub.to_string(), dst_sub.to_string()))
            .or_insert_with(|| (0, BTreeSet::new()));
        entry.0 = entry.0.saturating_add(1);
        if entry.1.len() < MAX_SAMPLE_SUBSYSTEM_EDGES {
            entry.1.insert(format!("{src_file} -> {dst_file}"));
        }
    }

    let mut edges: Vec<StoredSubsystemEdge> = edge_acc
        .into_iter()
        .map(
            |((source_subsystem, target_subsystem), (edge_count, samples))| StoredSubsystemEdge {
                source_subsystem,
                target_subsystem,
                edge_count,
                sample_edges: samples.into_iter().collect(),
            },
        )
        .collect();
    edges.sort_by(|a, b| {
        b.edge_count
            .cmp(&a.edge_count)
            .then_with(|| a.source_subsystem.cmp(&b.source_subsystem))
            .then_with(|| a.target_subsystem.cmp(&b.target_subsystem))
    });

    StoredArchitecture {
        generation_id: structure.generation_id,
        layers: structure.layers,
        subsystems: structure.subsystems,
        files: structure.merged_files.into_values().collect(),
        edges,
    }
}

/// Merge base generation architecture tables with per-worktree `delta.sqlite`
/// overrides.
///
/// When `overrides` has no dirty paths (e.g. an older `delta.sqlite` without
/// architecture rows or a clean worktree), returns `base` unchanged.
pub fn merge_architecture_with_delta(
    base: StoredArchitecture,
    overrides: &DeltaArchitectureOverrides,
    delta_symbols: &[DeltaSymbolRecord],
    delta_edges: &[DeltaEdgeRecord],
) -> StoredArchitecture {
    if overrides.dirty_paths.is_empty()
        && overrides.file_subsystems.is_empty()
        && overrides.subsystem_edges.is_empty()
    {
        return base;
    }

    let dirty_set: BTreeSet<&str> = overrides.dirty_paths.iter().map(String::as_str).collect();
    let tombstone_set: BTreeSet<&str> = overrides
        .tombstoned_paths
        .iter()
        .map(String::as_str)
        .collect();

    let structure = merge_architecture_structure(base, overrides);
    // Only non-empty subsystems (those owning at least one live file) can be
    // edge endpoints, matching `derive_generation_architecture` on cold builds.
    let active_subs: BTreeSet<&str> = structure
        .subsystems
        .iter()
        .filter(|s| s.file_count > 0)
        .map(|s| s.subsystem_id.as_str())
        .collect();

    // Merge cross-subsystem edges.
    let mut edge_acc: BTreeMap<(String, String), (u32, BTreeSet<String>)> = BTreeMap::new();
    for edge in structure.base_edges {
        if !active_subs.contains(edge.source_subsystem.as_str())
            || !active_subs.contains(edge.target_subsystem.as_str())
        {
            continue;
        }
        // Filter out sample edges whose source or target file was modified/tombstoned.
        let mut surviving_samples = BTreeSet::new();
        let mut removed_samples = 0u32;
        for sample in &edge.sample_edges {
            let involves_dirty = sample.split_once(" -> ").is_some_and(|(src, dst)| {
                dirty_set.contains(src.trim()) || tombstone_set.contains(dst.trim())
            });
            if involves_dirty {
                removed_samples = removed_samples.saturating_add(1);
            } else {
                surviving_samples.insert(sample.clone());
            }
        }
        let adjusted_count = edge.edge_count.saturating_sub(removed_samples);
        if adjusted_count > 0 {
            edge_acc.insert(
                (edge.source_subsystem, edge.target_subsystem),
                (adjusted_count, surviving_samples),
            );
        }
    }

    // Apply persisted `delta_subsystem_edges` rows, validating both endpoints
    // against `active_subs` so external packages never leak into the graph.
    for d_edge in &overrides.subsystem_edges {
        if tombstone_set.contains(d_edge.path.as_str()) {
            continue;
        }
        if d_edge.source_subsystem == d_edge.target_subsystem {
            continue;
        }
        if !active_subs.contains(d_edge.source_subsystem.as_str())
            || !active_subs.contains(d_edge.target_subsystem.as_str())
        {
            continue;
        }
        let entry = edge_acc
            .entry((
                d_edge.source_subsystem.clone(),
                d_edge.target_subsystem.clone(),
            ))
            .or_insert_with(|| (0, BTreeSet::new()));
        entry.0 = entry.0.saturating_add(1);
        if entry.1.len() < MAX_SAMPLE_SUBSYSTEM_EDGES {
            entry
                .1
                .insert(format!("{} -> {}", d_edge.source_file, d_edge.target_file));
        }
    }

    // Also resolve any delta call edges whose target matches a delta symbol in
    // another active subsystem.
    let mut delta_sym_to_file: BTreeMap<&str, &str> = BTreeMap::new();
    for sym in delta_symbols {
        if !tombstone_set.contains(sym.path.as_str()) {
            delta_sym_to_file
                .entry(sym.qualified_name.as_str())
                .or_insert(sym.path.as_str());
            delta_sym_to_file
                .entry(sym.name.as_str())
                .or_insert(sym.path.as_str());
        }
    }
    let mut seen_delta_calls: BTreeSet<(&str, &str)> = BTreeSet::new();
    for d_edge in delta_edges {
        if d_edge.edge_kind != "Calls" || tombstone_set.contains(d_edge.path.as_str()) {
            continue;
        }
        let Some(&target_file) = delta_sym_to_file.get(d_edge.target_symbol.as_str()) else {
            continue;
        };
        let src_sub = subsystem_id_for_path(&d_edge.path);
        let dst_sub = subsystem_id_for_path(target_file);
        if src_sub != dst_sub
            && active_subs.contains(src_sub.as_str())
            && active_subs.contains(dst_sub.as_str())
            && seen_delta_calls.insert((d_edge.path.as_str(), target_file))
        {
            let entry = edge_acc
                .entry((src_sub, dst_sub))
                .or_insert_with(|| (0, BTreeSet::new()));
            entry.0 = entry.0.saturating_add(1);
            if entry.1.len() < MAX_SAMPLE_SUBSYSTEM_EDGES {
                entry
                    .1
                    .insert(format!("{} -> {}", d_edge.path, target_file));
            }
        }
    }

    let mut edges: Vec<StoredSubsystemEdge> = edge_acc
        .into_iter()
        .map(
            |((source_subsystem, target_subsystem), (edge_count, samples))| StoredSubsystemEdge {
                source_subsystem,
                target_subsystem,
                edge_count,
                sample_edges: samples.into_iter().collect(),
            },
        )
        .collect();
    edges.sort_by(|a, b| {
        b.edge_count
            .cmp(&a.edge_count)
            .then_with(|| a.source_subsystem.cmp(&b.source_subsystem))
            .then_with(|| a.target_subsystem.cmp(&b.target_subsystem))
    });

    StoredArchitecture {
        generation_id: structure.generation_id,
        layers: structure.layers,
        subsystems: structure.subsystems,
        files: structure.merged_files.into_values().collect(),
        edges,
    }
}

fn estimate_subsystem_tokens(sub: &ArchitectureSubsystem) -> u32 {
    let bytes = sub.subsystem_id.len()
        + sub.layer.len()
        + sub.summary.len()
        + sub.entry_points.iter().map(String::len).sum::<usize>()
        + 64;
    ((bytes as u32).div_ceil(BYTES_PER_TOKEN)).max(1)
}

fn estimate_edge_tokens(edge: &ArchitectureEdge) -> u32 {
    let bytes = edge.source_subsystem.len()
        + edge.target_subsystem.len()
        + edge.sample_edges.iter().map(String::len).sum::<usize>()
        + 32;
    ((bytes as u32).div_ceil(BYTES_PER_TOKEN)).max(1)
}

/// Map a subsystem identifier up to its ancestor at `max_depth`.
fn rollup_subsystem_id(subsystem_id: &str, max_depth: u32) -> String {
    let mut id = subsystem_id.to_string();
    while subsystem_depth(&id) > max_depth {
        match parent_subsystem_of(&id) {
            Some(parent) => id = parent,
            None => break,
        }
    }
    id
}

/// Hierarchically roll up subsystems deeper than `max_depth` into their
/// ancestor nodes at `max_depth`, aggregating `file_count`, `symbol_count`,
/// `entry_points`, cohesion, and cross-subsystem edges.
///
/// Returns `(rolled_subsystems, rolled_edges, did_rollup)`.
fn rollup_architecture_to_depth(
    subsystems: &[StoredSubsystem],
    edges: &[StoredSubsystemEdge],
    max_depth: u32,
) -> (Vec<StoredSubsystem>, Vec<StoredSubsystemEdge>, bool) {
    struct RollupAcc {
        layer_name: Option<String>,
        parent_id: Option<String>,
        depth: u32,
        file_count: u32,
        symbol_count: u32,
        entry_points: BTreeSet<String>,
        weighted_cohesion: f64,
        cohesion_weight: u64,
        fallback_cohesion: f32,
    }

    let mut did_rollup = false;
    let mut acc: BTreeMap<String, RollupAcc> = BTreeMap::new();

    for sub in subsystems {
        let is_deeper = sub.depth > max_depth;
        if is_deeper {
            did_rollup = true;
        }
        let target_id = if is_deeper {
            rollup_subsystem_id(&sub.subsystem_id, max_depth)
        } else {
            sub.subsystem_id.clone()
        };

        let entry = acc.entry(target_id.clone()).or_insert_with(|| RollupAcc {
            layer_name: None,
            parent_id: parent_subsystem_of(&target_id),
            depth: subsystem_depth(&target_id),
            file_count: 0,
            symbol_count: 0,
            entry_points: BTreeSet::new(),
            weighted_cohesion: 0.0,
            cohesion_weight: 0,
            fallback_cohesion: 0.0,
        });

        // Preserve the ancestor's own layer_name when the ancestor node itself is present.
        if !is_deeper {
            entry.layer_name = Some(sub.layer_name.clone());
            entry.fallback_cohesion = sub.cohesion_score;
        }

        entry.file_count = entry.file_count.saturating_add(sub.file_count);
        entry.symbol_count = entry.symbol_count.saturating_add(sub.symbol_count);
        for ep in &sub.entry_points {
            entry.entry_points.insert(ep.clone());
        }
        if sub.file_count > 0 {
            let weight = u64::from(sub.file_count);
            entry.weighted_cohesion += f64::from(sub.cohesion_score) * (weight as f64);
            entry.cohesion_weight = entry.cohesion_weight.saturating_add(weight);
        }
    }

    let rolled_subsystems: Vec<StoredSubsystem> = acc
        .into_iter()
        .map(|(sub_id, state)| {
            let layer_name = state
                .layer_name
                .unwrap_or_else(|| infer_layer(&sub_id, &[]).0.to_string());
            let entry_points: Vec<String> = state.entry_points.into_iter().collect();
            let cohesion_score = if state.cohesion_weight > 0 {
                (state.weighted_cohesion / (state.cohesion_weight as f64)) as f32
            } else {
                state.fallback_cohesion
            };
            let summary = build_subsystem_summary(
                &sub_id,
                &layer_name,
                state.file_count,
                state.symbol_count,
                &entry_points,
            );
            StoredSubsystem {
                subsystem_id: sub_id.clone(),
                name: sub_id,
                layer_name,
                parent_id: state.parent_id,
                depth: state.depth,
                summary,
                cohesion_score,
                file_count: state.file_count,
                symbol_count: state.symbol_count,
                entry_points,
            }
        })
        .collect();

    let mut edge_acc: BTreeMap<(String, String), (u32, BTreeSet<String>)> = BTreeMap::new();
    for edge in edges {
        let src = rollup_subsystem_id(&edge.source_subsystem, max_depth);
        let dst = rollup_subsystem_id(&edge.target_subsystem, max_depth);
        if src == dst {
            continue;
        }
        let entry = edge_acc
            .entry((src, dst))
            .or_insert_with(|| (0, BTreeSet::new()));
        entry.0 = entry.0.saturating_add(edge.edge_count);
        for sample in &edge.sample_edges {
            entry.1.insert(sample.clone());
        }
    }

    let rolled_edges: Vec<StoredSubsystemEdge> = edge_acc
        .into_iter()
        .map(
            |((source_subsystem, target_subsystem), (edge_count, samples))| StoredSubsystemEdge {
                source_subsystem,
                target_subsystem,
                edge_count,
                sample_edges: samples.into_iter().collect(),
            },
        )
        .collect();

    (rolled_subsystems, rolled_edges, did_rollup)
}

/// Filter and budget a [`StoredArchitecture`] snapshot into an
/// [`ArchitectureReport`].
pub fn build_architecture_report(
    arch: StoredArchitecture,
    query: &ArchitectureQuery,
) -> ArchitectureReport {
    let budget = if query.budget == 0 {
        DEFAULT_ARCHITECTURE_BUDGET
    } else {
        query.budget
    };

    let sub_filter = query
        .subsystem
        .as_deref()
        .map(|raw| raw.trim().replace('\\', "/").trim_matches('/').to_string())
        .filter(|s| !s.is_empty());
    let layer_filter = query
        .layer
        .as_deref()
        .map(|raw| raw.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    // When `depth` is specified, hierarchically roll up deeper subsystems and
    // their edges into ancestor nodes at `max_depth` rather than dropping them.
    let (working_subsystems, working_edges, did_depth_rollup) = if let Some(max_depth) = query.depth
    {
        rollup_architecture_to_depth(&arch.subsystems, &arch.edges, max_depth)
    } else {
        (arch.subsystems, arch.edges, false)
    };

    // Precompute inbound/outbound edge counts per subsystem across the working snapshot.
    let mut outbound_counts: BTreeMap<&str, u32> = BTreeMap::new();
    let mut inbound_counts: BTreeMap<&str, u32> = BTreeMap::new();
    for edge in &working_edges {
        *outbound_counts
            .entry(edge.source_subsystem.as_str())
            .or_default() += edge.edge_count;
        *inbound_counts
            .entry(edge.target_subsystem.as_str())
            .or_default() += edge.edge_count;
    }

    // Filter subsystems.
    let matched_subsystems: Vec<ArchitectureSubsystem> = working_subsystems
        .iter()
        .filter(|sub| {
            if let Some(ref f) = sub_filter {
                if sub.subsystem_id != *f && !sub.subsystem_id.starts_with(&format!("{f}/")) {
                    return false;
                }
            }
            if let Some(ref lf) = layer_filter {
                if sub.layer_name.to_ascii_lowercase() != *lf {
                    return false;
                }
            }
            true
        })
        .map(|sub| ArchitectureSubsystem {
            subsystem_id: sub.subsystem_id.clone(),
            name: sub.name.clone(),
            layer: sub.layer_name.clone(),
            parent_id: sub.parent_id.clone(),
            depth: sub.depth,
            summary: sub.summary.clone(),
            cohesion_score: sub.cohesion_score,
            file_count: sub.file_count,
            symbol_count: sub.symbol_count,
            entry_points: sub.entry_points.clone(),
            outbound_edges: outbound_counts
                .get(sub.subsystem_id.as_str())
                .copied()
                .unwrap_or(0),
            inbound_edges: inbound_counts
                .get(sub.subsystem_id.as_str())
                .copied()
                .unwrap_or(0),
        })
        .collect();

    // Recompute layer summaries for the matched set.
    let mut layer_acc: BTreeMap<String, (i32, u32, u32)> = BTreeMap::new();
    for sub in &matched_subsystems {
        let entry = layer_acc
            .entry(sub.layer.clone())
            .or_insert((layer_rank(&sub.layer), 0, 0));
        entry.1 = entry.1.saturating_add(1);
        entry.2 = entry.2.saturating_add(sub.file_count);
    }
    let mut layers: Vec<ArchitectureLayer> = layer_acc
        .into_iter()
        .map(
            |(layer, (rank, subsystem_count, file_count))| ArchitectureLayer {
                layer,
                rank,
                subsystem_count,
                file_count,
            },
        )
        .collect();
    layers.sort_by(|a, b| a.rank.cmp(&b.rank).then_with(|| a.layer.cmp(&b.layer)));

    let matched_ids: BTreeSet<String> = matched_subsystems
        .iter()
        .map(|s| s.subsystem_id.clone())
        .collect();

    // Apply token budget: reserve ~70% for subsystems and ~30% for edges (with
    // leftover subsystem budget rolling into edges).
    //
    // Use layer-stratified round-robin ordered by `file_count` descending
    // within each layer so every active non-empty layer is represented instead
    // of letting `ui`/`cli` starve deeper layers.
    let total = matched_subsystems.len() as u32;
    let sub_budget = ((u64::from(budget) * 7) / 10).max(1) as u32;

    let mut non_empty_by_layer: BTreeMap<(i32, String), Vec<ArchitectureSubsystem>> =
        BTreeMap::new();
    let mut empty_by_layer: BTreeMap<(i32, String), Vec<ArchitectureSubsystem>> = BTreeMap::new();
    for sub in matched_subsystems {
        let key = (layer_rank(&sub.layer), sub.layer.clone());
        if sub.file_count > 0 {
            non_empty_by_layer.entry(key).or_default().push(sub);
        } else {
            empty_by_layer.entry(key).or_default().push(sub);
        }
    }

    let to_queues = |map: BTreeMap<(i32, String), Vec<ArchitectureSubsystem>>| -> Vec<VecDeque<ArchitectureSubsystem>> {
        map.into_values()
            .map(|mut subs| {
                subs.sort_by(|a, b| {
                    b.file_count
                        .cmp(&a.file_count)
                        .then_with(|| a.subsystem_id.cmp(&b.subsystem_id))
                });
                VecDeque::from(subs)
            })
            .collect()
    };

    let round_robin_fill =
        |queues: &mut [VecDeque<ArchitectureSubsystem>],
         sub_budget: u32,
         spent_sub: &mut u32,
         kept_subsystems: &mut Vec<ArchitectureSubsystem>| {
            loop {
                let mut progressed = false;
                let mut any_remaining = false;
                for queue in queues.iter_mut() {
                    while let Some(sub) = queue.front() {
                        let cost = estimate_subsystem_tokens(sub);
                        if kept_subsystems.is_empty()
                            || spent_sub.saturating_add(cost) <= sub_budget
                        {
                            let sub = queue.pop_front().expect("checked front");
                            *spent_sub = spent_sub.saturating_add(cost);
                            kept_subsystems.push(sub);
                            progressed = true;
                            break;
                        } else {
                            queue.pop_front();
                        }
                    }
                    if !queue.is_empty() {
                        any_remaining = true;
                    }
                }
                if !progressed || !any_remaining {
                    break;
                }
            }
        };

    let mut spent_sub = 0u32;
    let mut kept_subsystems = Vec::new();
    let mut non_empty_queues = to_queues(non_empty_by_layer);
    round_robin_fill(
        &mut non_empty_queues,
        sub_budget,
        &mut spent_sub,
        &mut kept_subsystems,
    );
    let mut empty_queues = to_queues(empty_by_layer);
    round_robin_fill(
        &mut empty_queues,
        sub_budget,
        &mut spent_sub,
        &mut kept_subsystems,
    );

    // Deterministic output order: layer rank, then file_count descending, then subsystem_id.
    kept_subsystems.sort_by(|a, b| {
        layer_rank(&a.layer)
            .cmp(&layer_rank(&b.layer))
            .then_with(|| b.file_count.cmp(&a.file_count))
            .then_with(|| a.subsystem_id.cmp(&b.subsystem_id))
    });

    let kept_ids: BTreeSet<&str> = kept_subsystems
        .iter()
        .map(|s| s.subsystem_id.as_str())
        .collect();
    let scoped_filter = sub_filter.is_some() || layer_filter.is_some();

    let mut edges_omitted_by_hidden_subsystems = 0u32;
    let mut matched_edges: Vec<ArchitectureEdge> = working_edges
        .iter()
        .filter(|edge| {
            if scoped_filter {
                matched_ids.contains(edge.source_subsystem.as_str())
                    || matched_ids.contains(edge.target_subsystem.as_str())
            } else {
                let both_kept = kept_ids.contains(edge.source_subsystem.as_str())
                    && kept_ids.contains(edge.target_subsystem.as_str());
                if !both_kept {
                    edges_omitted_by_hidden_subsystems =
                        edges_omitted_by_hidden_subsystems.saturating_add(1);
                }
                both_kept
            }
        })
        .map(|edge| {
            let total_samples = edge.sample_edges.len();
            let sample_edges: Vec<String> = edge
                .sample_edges
                .iter()
                .take(DEFAULT_EDGE_SAMPLE_CAP)
                .cloned()
                .collect();
            let sample_edges_omitted = total_samples.saturating_sub(sample_edges.len()) as u32;
            let sample_edges_truncated = sample_edges_omitted > 0;
            ArchitectureEdge {
                source_subsystem: edge.source_subsystem.clone(),
                target_subsystem: edge.target_subsystem.clone(),
                edge_count: edge.edge_count,
                sample_edges,
                sample_edges_truncated,
                sample_edges_omitted,
            }
        })
        .collect();
    matched_edges.sort_by(|a, b| {
        b.edge_count
            .cmp(&a.edge_count)
            .then_with(|| a.source_subsystem.cmp(&b.source_subsystem))
            .then_with(|| a.target_subsystem.cmp(&b.target_subsystem))
    });

    let edges_total = matched_edges.len() as u32;
    let edge_budget = budget.saturating_sub(spent_sub);
    let mut spent_edges = 0u32;
    let mut kept_edges = Vec::new();
    for edge in matched_edges {
        let cost = estimate_edge_tokens(&edge);
        if !kept_edges.is_empty() && spent_edges.saturating_add(cost) > edge_budget {
            break;
        }
        if kept_edges.is_empty() && edge_budget == 0 {
            break;
        }
        spent_edges = spent_edges.saturating_add(cost);
        kept_edges.push(edge);
    }

    let shown = kept_subsystems.len() as u32;
    let hidden = total.saturating_sub(shown);
    let edges_shown = kept_edges.len() as u32;
    let edges_hidden = edges_total.saturating_sub(edges_shown);
    let edges_truncated = edges_hidden > 0;
    let truncated = hidden > 0 || edges_truncated;

    let mut honesty = HonestySummary::default();
    if let Some(max_depth) = query.depth {
        if did_depth_rollup {
            honesty.push(HonestyCaveat::DepthStop {
                depth: max_depth as usize,
                message: format!(
                    "subsystems deeper than depth {max_depth} rolled up into ancestor nodes"
                ),
            });
        }
    }
    if hidden > 0 {
        honesty.push(HonestyCaveat::WalkCap {
            category: HonestyCategory::NodeLimit,
            count: Some(hidden as usize),
            message: format!("{hidden} of {total} subsystems hidden by token budget ({budget})"),
        });
    }
    if edges_hidden > 0 {
        honesty.push(HonestyCaveat::WalkCap {
            category: HonestyCategory::EdgeCap,
            count: Some(edges_hidden as usize),
            message: format!(
                "{edges_hidden} of {edges_total} cross-subsystem edges hidden by token budget ({budget})"
            ),
        });
    }
    if edges_omitted_by_hidden_subsystems > 0 {
        honesty.push(HonestyCaveat::WalkCap {
            category: HonestyCategory::EdgeCap,
            count: Some(edges_omitted_by_hidden_subsystems as usize),
            message: format!(
                "{edges_omitted_by_hidden_subsystems} cross-subsystem edges omitted because one or both endpoints were hidden by budget"
            ),
        });
    }
    let truncated_sample_edges_count = kept_edges
        .iter()
        .filter(|e| e.sample_edges_truncated)
        .count();
    let total_sample_edges_omitted: u32 = kept_edges
        .iter()
        .map(|e| e.sample_edges_omitted)
        .fold(0u32, u32::saturating_add);
    if truncated_sample_edges_count > 0 {
        honesty.push(HonestyCaveat::note(
            HonestyCategory::EdgeCap,
            format!(
                "inline sample paths capped at {DEFAULT_EDGE_SAMPLE_CAP} per edge ({truncated_sample_edges_count} edges truncated, {total_sample_edges_omitted} samples omitted)"
            ),
        ));
    }
    let walk_incomplete = honesty.legacy_walk_incomplete();

    ArchitectureReport {
        index_state: crate::model::IndexState::Ready,
        recovery_action: None,
        generation_id: arch.generation_id,
        total_layers: layers.len() as u32,
        layers,
        subsystems: kept_subsystems,
        edges: kept_edges,
        shown,
        hidden,
        total,
        truncated,
        edges_shown,
        edges_hidden,
        edges_total,
        edges_truncated,
        walk_incomplete,
        honesty,
        resolution: ResolutionAvailability::Available,
        source_freshness: SourceFreshness::unverified("pending verdict"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use devmap_store::{DeltaFileSubsystemRecord, DeltaSubsystemEdgeRecord};

    fn sample_base_architecture() -> StoredArchitecture {
        StoredArchitecture {
            generation_id: 1,
            layers: vec![
                StoredLayer {
                    layer_name: "api".to_string(),
                    rank: 2,
                    subsystem_count: 1,
                    file_count: 1,
                },
                StoredLayer {
                    layer_name: "data".to_string(),
                    rank: 4,
                    subsystem_count: 1,
                    file_count: 1,
                },
                StoredLayer {
                    layer_name: "core".to_string(),
                    rank: 3,
                    subsystem_count: 1,
                    file_count: 1,
                },
            ],
            subsystems: vec![
                StoredSubsystem {
                    subsystem_id: "api".to_string(),
                    name: "api".to_string(),
                    layer_name: "api".to_string(),
                    parent_id: None,
                    depth: 0,
                    summary: "api subsystem".to_string(),
                    cohesion_score: 0.9,
                    file_count: 1,
                    symbol_count: 4,
                    entry_points: vec!["api/handler.ts".to_string()],
                },
                StoredSubsystem {
                    subsystem_id: "core/domain".to_string(),
                    name: "core/domain".to_string(),
                    layer_name: "core".to_string(),
                    parent_id: Some("core".to_string()),
                    depth: 1,
                    summary: "domain subsystem".to_string(),
                    cohesion_score: 0.8,
                    file_count: 1,
                    symbol_count: 6,
                    entry_points: Vec::new(),
                },
                StoredSubsystem {
                    subsystem_id: "store".to_string(),
                    name: "store".to_string(),
                    layer_name: "data".to_string(),
                    parent_id: None,
                    depth: 0,
                    summary: "store subsystem".to_string(),
                    cohesion_score: 0.95,
                    file_count: 1,
                    symbol_count: 5,
                    entry_points: Vec::new(),
                },
            ],
            files: vec![
                StoredFileSubsystem {
                    file_path: "api/handler.ts".to_string(),
                    subsystem_id: "api".to_string(),
                    layer_name: "api".to_string(),
                    is_entry_point: true,
                },
                StoredFileSubsystem {
                    file_path: "core/domain/model.ts".to_string(),
                    subsystem_id: "core/domain".to_string(),
                    layer_name: "core".to_string(),
                    is_entry_point: false,
                },
                StoredFileSubsystem {
                    file_path: "store/db.ts".to_string(),
                    subsystem_id: "store".to_string(),
                    layer_name: "data".to_string(),
                    is_entry_point: false,
                },
            ],
            edges: vec![StoredSubsystemEdge {
                source_subsystem: "api".to_string(),
                target_subsystem: "core/domain".to_string(),
                edge_count: 2,
                sample_edges: vec!["api/handler.ts -> core/domain/model.ts".to_string()],
            }],
        }
    }

    #[test]
    fn filters_by_subsystem_layer_depth_and_enforces_budget() {
        let base = sample_base_architecture();

        let by_layer = build_architecture_report(
            base.clone(),
            &ArchitectureQuery {
                layer: Some("data".to_string()),
                budget: 2000,
                ..Default::default()
            },
        );
        assert_eq!(by_layer.total, 1);
        assert_eq!(by_layer.subsystems[0].subsystem_id, "store");
        assert!(!by_layer.truncated);

        let by_depth = build_architecture_report(
            base.clone(),
            &ArchitectureQuery {
                depth: Some(0),
                budget: 2000,
                ..Default::default()
            },
        );
        // Hierarchical rollup collapses `core/domain` into `core`, retaining 100% of files.
        assert_eq!(by_depth.total, 3);
        assert!(by_depth.subsystems.iter().all(|s| s.depth == 0));
        let total_files: u32 = by_depth.subsystems.iter().map(|s| s.file_count).sum();
        assert_eq!(total_files, 3);
        assert!(by_depth
            .edges
            .iter()
            .any(|e| e.source_subsystem == "api" && e.target_subsystem == "core"));

        let by_sub = build_architecture_report(
            base.clone(),
            &ArchitectureQuery {
                subsystem: Some("core".to_string()),
                budget: 2000,
                ..Default::default()
            },
        );
        assert_eq!(by_sub.total, 1);
        assert_eq!(by_sub.subsystems[0].subsystem_id, "core/domain");
        assert_eq!(by_sub.edges.len(), 1);

        // Tiny budget truncates accurately.
        let budgeted = build_architecture_report(
            base,
            &ArchitectureQuery {
                budget: 30,
                ..Default::default()
            },
        );
        assert_eq!(budgeted.total, 3);
        assert!(budgeted.shown < budgeted.total);
        assert_eq!(budgeted.shown + budgeted.hidden, budgeted.total);
        assert!(budgeted.truncated);
    }

    #[test]
    fn merge_with_delta_reflects_new_boundary_edge_and_tombstone() {
        let base = sample_base_architecture();
        let overrides = DeltaArchitectureOverrides {
            file_subsystems: vec![DeltaFileSubsystemRecord {
                path: "api/handler.ts".to_string(),
                subsystem_id: "api".to_string(),
                layer_name: "api".to_string(),
                is_entry_point: true,
                symbol_count: 5,
            }],
            subsystem_edges: vec![DeltaSubsystemEdgeRecord {
                path: "api/handler.ts".to_string(),
                source_subsystem: "api".to_string(),
                target_subsystem: "store".to_string(),
                source_file: "api/handler.ts".to_string(),
                target_file: "store/db.ts".to_string(),
            }],
            tombstoned_paths: vec!["core/domain/model.ts".to_string()],
            dirty_paths: vec![
                "api/handler.ts".to_string(),
                "core/domain/model.ts".to_string(),
            ],
        };

        let merged = merge_architecture_with_delta(base, &overrides, &[], &[]);
        // Tombstoned sole file in `core/domain` removes that subsystem.
        assert!(!merged
            .subsystems
            .iter()
            .any(|s| s.subsystem_id == "core/domain"));
        // New cross-subsystem edge `api -> store` appears immediately.
        assert!(merged
            .edges
            .iter()
            .any(|e| e.source_subsystem == "api" && e.target_subsystem == "store"));
        // Old edge into tombstoned `core/domain` is removed.
        assert!(!merged
            .edges
            .iter()
            .any(|e| e.target_subsystem == "core/domain"));
    }

    #[test]
    fn merge_with_delta_recomputes_layer_and_drops_edges_when_subsystem_becomes_empty_ancestor() {
        let mut base = sample_base_architecture();
        // Add a child file under `api/v2/routes.ts` so `api` remains a materialized
        // ancestor after `api/handler.ts` is tombstoned, and add an edge targeting `api`.
        base.subsystems.push(StoredSubsystem {
            subsystem_id: "api/v2".to_string(),
            name: "api/v2".to_string(),
            layer_name: "api".to_string(),
            parent_id: Some("api".to_string()),
            depth: 1,
            summary: "api/v2 subsystem".to_string(),
            cohesion_score: 0.7,
            file_count: 1,
            symbol_count: 3,
            entry_points: Vec::new(),
        });
        base.files.push(StoredFileSubsystem {
            file_path: "api/v2/routes.ts".to_string(),
            subsystem_id: "api/v2".to_string(),
            layer_name: "api".to_string(),
            is_entry_point: false,
        });
        base.edges.push(StoredSubsystemEdge {
            source_subsystem: "store".to_string(),
            target_subsystem: "api".to_string(),
            edge_count: 10,
            sample_edges: vec!["store/db.ts -> api/handler.ts".to_string()],
        });

        let overrides = DeltaArchitectureOverrides {
            file_subsystems: vec![],
            subsystem_edges: vec![],
            tombstoned_paths: vec!["api/handler.ts".to_string()],
            dirty_paths: vec!["api/handler.ts".to_string()],
        };

        let merged = merge_architecture_with_delta(base, &overrides, &[], &[]);
        // `api` stays materialized as a 0-file ancestor because `api/v2` still exists.
        let api_sub = merged
            .subsystems
            .iter()
            .find(|s| s.subsystem_id == "api")
            .expect("api materialized ancestor");
        assert_eq!(api_sub.file_count, 0);
        assert_eq!(api_sub.cohesion_score, 0.0);
        // No edge may target or originate from a 0-file materialized ancestor.
        assert!(
            !merged
                .edges
                .iter()
                .any(|e| e.source_subsystem == "api" || e.target_subsystem == "api"),
            "0-file ancestor must not carry edges: {:?}",
            merged.edges
        );
    }

    #[test]
    fn depth_zero_rollup_retains_100_percent_of_files_symbols_and_aggregates_edges() {
        let arch = StoredArchitecture {
            generation_id: 1,
            layers: vec![],
            subsystems: vec![
                StoredSubsystem {
                    subsystem_id: "rust".to_string(),
                    name: "rust".to_string(),
                    layer_name: "core".to_string(),
                    parent_id: None,
                    depth: 0,
                    summary: "core subsystem `rust` (0 files, 0 symbols)".to_string(),
                    cohesion_score: 0.0,
                    file_count: 0,
                    symbol_count: 0,
                    entry_points: vec![],
                },
                StoredSubsystem {
                    subsystem_id: "rust/store".to_string(),
                    name: "rust/store".to_string(),
                    layer_name: "data".to_string(),
                    parent_id: Some("rust".to_string()),
                    depth: 1,
                    summary: "data subsystem `rust/store` (0 files, 0 symbols)".to_string(),
                    cohesion_score: 0.0,
                    file_count: 0,
                    symbol_count: 0,
                    entry_points: vec![],
                },
                StoredSubsystem {
                    subsystem_id: "rust/store/db".to_string(),
                    name: "rust/store/db".to_string(),
                    layer_name: "data".to_string(),
                    parent_id: Some("rust/store".to_string()),
                    depth: 2,
                    summary: "data subsystem `rust/store/db` (4 files, 20 symbols)".to_string(),
                    cohesion_score: 0.9,
                    file_count: 4,
                    symbol_count: 20,
                    entry_points: vec!["rust/store/db/mod.rs".to_string()],
                },
                StoredSubsystem {
                    subsystem_id: "rust/query/engine".to_string(),
                    name: "rust/query/engine".to_string(),
                    layer_name: "service".to_string(),
                    parent_id: Some("rust/query".to_string()),
                    depth: 2,
                    summary: "service subsystem `rust/query/engine` (6 files, 30 symbols)"
                        .to_string(),
                    cohesion_score: 0.8,
                    file_count: 6,
                    symbol_count: 30,
                    entry_points: vec![],
                },
                StoredSubsystem {
                    subsystem_id: "web/app/pages".to_string(),
                    name: "web/app/pages".to_string(),
                    layer_name: "ui".to_string(),
                    parent_id: Some("web/app".to_string()),
                    depth: 2,
                    summary: "ui subsystem `web/app/pages` (5 files, 15 symbols)".to_string(),
                    cohesion_score: 0.7,
                    file_count: 5,
                    symbol_count: 15,
                    entry_points: vec!["web/app/pages/index.tsx".to_string()],
                },
            ],
            files: vec![],
            edges: vec![
                // Internal to `rust` at depth 0, must collapse away at depth 0.
                StoredSubsystemEdge {
                    source_subsystem: "rust/query/engine".to_string(),
                    target_subsystem: "rust/store/db".to_string(),
                    edge_count: 7,
                    sample_edges: vec!["rust/query/engine/run.rs -> rust/store/db/mod.rs".into()],
                },
                // Cross top-level `web -> rust` edges that must aggregate at depth 0.
                StoredSubsystemEdge {
                    source_subsystem: "web/app/pages".to_string(),
                    target_subsystem: "rust/query/engine".to_string(),
                    edge_count: 3,
                    sample_edges: vec!["web/app/pages/index.tsx -> rust/query/engine/run.rs".into()],
                },
                StoredSubsystemEdge {
                    source_subsystem: "web/app/pages".to_string(),
                    target_subsystem: "rust/store/db".to_string(),
                    edge_count: 2,
                    sample_edges: vec!["web/app/pages/index.tsx -> rust/store/db/mod.rs".into()],
                },
            ],
        };

        let depth0 = build_architecture_report(
            arch.clone(),
            &ArchitectureQuery {
                depth: Some(0),
                budget: 5_000,
                ..Default::default()
            },
        );
        assert_eq!(depth0.total, 2, "expected `rust` and `web` top-level nodes");
        assert!(depth0.subsystems.iter().all(|s| s.depth == 0));

        let total_files: u32 = depth0.subsystems.iter().map(|s| s.file_count).sum();
        let total_symbols: u32 = depth0.subsystems.iter().map(|s| s.symbol_count).sum();
        assert_eq!(total_files, 15, "depth 0 must retain 100% of indexed files");
        assert_eq!(
            total_symbols, 65,
            "depth 0 must retain 100% of indexed symbols"
        );

        let rust_node = depth0
            .subsystems
            .iter()
            .find(|s| s.subsystem_id == "rust")
            .expect("rust node");
        assert_eq!(rust_node.file_count, 10);
        assert_eq!(rust_node.symbol_count, 50);
        assert_eq!(rust_node.inbound_edges, 5);
        assert_eq!(rust_node.outbound_edges, 0);

        // Internal `rust -> rust` edge collapsed; `web -> rust` aggregated to 3 + 2 = 5.
        assert_eq!(depth0.edges.len(), 1);
        assert_eq!(depth0.edges[0].source_subsystem, "web");
        assert_eq!(depth0.edges[0].target_subsystem, "rust");
        assert_eq!(depth0.edges[0].edge_count, 5);

        // Depth 1 preserves `rust/query -> rust/store` as a cross-subsystem edge.
        let depth1 = build_architecture_report(
            arch,
            &ArchitectureQuery {
                depth: Some(1),
                budget: 5_000,
                ..Default::default()
            },
        );
        assert!(depth1.subsystems.iter().all(|s| s.depth <= 1));
        let d1_files: u32 = depth1.subsystems.iter().map(|s| s.file_count).sum();
        assert_eq!(d1_files, 15);
        assert!(depth1
            .edges
            .iter()
            .any(|e| e.source_subsystem == "rust/query"
                && e.target_subsystem == "rust/store"
                && e.edge_count == 7));
    }

    #[test]
    fn layer_stratified_budget_surfaces_all_active_layers_without_ui_cli_starvation() {
        // Construct a repo with 40 `ui` + 40 `cli` subsystems (which would completely
        // exhaust the 2,000-token budget under ascending layer_rank sorting) plus
        // active subsystems in api, service, core, data, infra, and tests.
        let mut subsystems = Vec::new();
        for i in 0..40 {
            subsystems.push(StoredSubsystem {
                subsystem_id: format!("web/ui/component_{i:02}"),
                name: format!("web/ui/component_{i:02}"),
                layer_name: "ui".to_string(),
                parent_id: Some("web/ui".to_string()),
                depth: 2,
                summary: format!("ui subsystem `web/ui/component_{i:02}` (10 files, 50 symbols)"),
                cohesion_score: 0.8,
                file_count: 10 + i,
                symbol_count: 50,
                entry_points: vec![],
            });
            subsystems.push(StoredSubsystem {
                subsystem_id: format!("cmd/cli/command_{i:02}"),
                name: format!("cmd/cli/command_{i:02}"),
                layer_name: "cli".to_string(),
                parent_id: Some("cmd/cli".to_string()),
                depth: 2,
                summary: format!("cli subsystem `cmd/cli/command_{i:02}` (8 files, 40 symbols)"),
                cohesion_score: 0.8,
                file_count: 8 + i,
                symbol_count: 40,
                entry_points: vec![],
            });
        }
        let deeper_layers = [
            ("api", "api/routes"),
            ("service", "service/engine"),
            ("core", "core/domain"),
            ("data", "store/sqlite"),
            ("infra", "infra/deploy"),
            ("tests", "tests/integration"),
        ];
        for (layer, sub_id) in deeper_layers {
            subsystems.push(StoredSubsystem {
                subsystem_id: sub_id.to_string(),
                name: sub_id.to_string(),
                layer_name: layer.to_string(),
                parent_id: None,
                depth: 1,
                summary: format!("{layer} subsystem `{sub_id}` (12 files, 60 symbols)"),
                cohesion_score: 0.9,
                file_count: 12,
                symbol_count: 60,
                entry_points: vec![],
            });
        }

        let arch = StoredArchitecture {
            generation_id: 1,
            layers: vec![],
            subsystems,
            files: vec![],
            edges: vec![],
        };

        let report = build_architecture_report(
            arch.clone(),
            &ArchitectureQuery {
                budget: DEFAULT_ARCHITECTURE_BUDGET,
                ..Default::default()
            },
        );
        let represented_layers: BTreeSet<&str> =
            report.subsystems.iter().map(|s| s.layer.as_str()).collect();
        for expected_layer in [
            "ui", "cli", "api", "service", "core", "data", "infra", "tests",
        ] {
            assert!(
                represented_layers.contains(expected_layer),
                "expected active layer `{expected_layer}` in default 2,000-token report; got {represented_layers:?}"
            );
        }
        assert!(report.truncated);
        assert!(report.hidden > 0);
        assert!(report.walk_incomplete.is_some());
        assert!(!report.honesty.is_empty());

        // Deterministic JSON across repeated runs.
        let report_b = build_architecture_report(
            arch,
            &ArchitectureQuery {
                budget: DEFAULT_ARCHITECTURE_BUDGET,
                ..Default::default()
            },
        );
        assert_eq!(
            serde_json::to_string(&report).unwrap(),
            serde_json::to_string(&report_b).unwrap()
        );
    }

    #[test]
    fn unfiltered_edges_require_both_endpoints_kept_and_compact_samples_with_honesty() {
        let mut subsystems = Vec::new();
        for i in 0..10 {
            subsystems.push(StoredSubsystem {
                subsystem_id: format!("core/mod_{i:02}"),
                name: format!("core/mod_{i:02}"),
                layer_name: "core".to_string(),
                parent_id: Some("core".to_string()),
                depth: 1,
                summary: format!(
                    "core subsystem `core/mod_{i:02}` ({} files, 20 symbols)",
                    20 - i
                ),
                cohesion_score: 0.8,
                file_count: 20 - i,
                symbol_count: 20,
                entry_points: vec![],
            });
        }
        let edges = vec![
            // Edge between top two kept subsystems (`mod_00` and `mod_01`) with 8 sample paths.
            StoredSubsystemEdge {
                source_subsystem: "core/mod_00".to_string(),
                target_subsystem: "core/mod_01".to_string(),
                edge_count: 12,
                sample_edges: (0..8)
                    .map(|k| format!("core/mod_00/f{k}.rs -> core/mod_01/g{k}.rs"))
                    .collect(),
            },
            // Higher-count edge between two hidden subsystems (`mod_08` and `mod_09`).
            StoredSubsystemEdge {
                source_subsystem: "core/mod_08".to_string(),
                target_subsystem: "core/mod_09".to_string(),
                edge_count: 99,
                sample_edges: vec!["core/mod_08/a.rs -> core/mod_09/b.rs".to_string()],
            },
        ];

        let arch = StoredArchitecture {
            generation_id: 1,
            layers: vec![],
            subsystems,
            files: vec![],
            edges,
        };

        // Small budget keeps only the top subsystems (`mod_00`, `mod_01`, ...), hiding `mod_08`/`mod_09`.
        let report = build_architecture_report(
            arch,
            &ArchitectureQuery {
                budget: 220,
                ..Default::default()
            },
        );
        let kept_ids: BTreeSet<&str> = report
            .subsystems
            .iter()
            .map(|s| s.subsystem_id.as_str())
            .collect();
        assert!(kept_ids.contains("core/mod_00"));
        assert!(kept_ids.contains("core/mod_01"));
        assert!(!kept_ids.contains("core/mod_08"));
        assert!(!kept_ids.contains("core/mod_09"));

        // Every emitted edge in an unfiltered report must connect two kept subsystems.
        assert_eq!(report.edges.len(), 1);
        for edge in &report.edges {
            assert!(
                kept_ids.contains(edge.source_subsystem.as_str())
                    && kept_ids.contains(edge.target_subsystem.as_str()),
                "disconnected edge emitted: {} -> {}",
                edge.source_subsystem,
                edge.target_subsystem
            );
        }

        // Inline sample paths must be compacted to DEFAULT_EDGE_SAMPLE_CAP (2) with honesty metadata.
        let edge = &report.edges[0];
        assert_eq!(edge.sample_edges.len(), DEFAULT_EDGE_SAMPLE_CAP);
        assert!(edge.sample_edges_truncated);
        assert_eq!(edge.sample_edges_omitted, 6);
        assert!(report.walk_incomplete.is_some());
        assert!(!report.honesty.is_empty());
    }
}
