//! Normalized architectural layer, subsystem, file-membership, and cross-subsystem
//! edge derivation and storage records.
//!
//! Used by both generation builds (`db/write.rs`) and incremental worktree delta
//! updates (`delta.rs`), and queried directly from normalized SQLite tables
//! without reading `generations.analysis_json`.

use std::collections::{BTreeMap, BTreeSet};

use devmap_analyze::model::AnalysisSummary;
use devmap_extract::model::{EdgeKind, Extraction, WiringKind};
use devmap_resolve::interned::ResolutionView;
use devmap_resolve::model::ResolutionResult;
use serde::{Deserialize, Serialize};

/// Maximum number of sample file-to-file handoff edges stored per subsystem pair.
pub const MAX_SAMPLE_SUBSYSTEM_EDGES: usize = 8;

/// Normalized row from `generation_layers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredLayer {
    pub layer_name: String,
    pub rank: i32,
    pub subsystem_count: u32,
    pub file_count: u32,
}

/// Normalized row from `generation_subsystems`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredSubsystem {
    pub subsystem_id: String,
    pub name: String,
    pub layer_name: String,
    pub parent_id: Option<String>,
    pub depth: u32,
    pub summary: String,
    pub cohesion_score: f32,
    pub file_count: u32,
    pub symbol_count: u32,
    pub entry_points: Vec<String>,
}

/// Normalized row from `generation_file_subsystems` joined with `paths`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredFileSubsystem {
    pub file_path: String,
    pub subsystem_id: String,
    pub layer_name: String,
    pub is_entry_point: bool,
}

/// Normalized row from `generation_subsystem_edges`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredSubsystemEdge {
    pub source_subsystem: String,
    pub target_subsystem: String,
    pub edge_count: u32,
    pub sample_edges: Vec<String>,
}

/// Complete normalized architectural snapshot for a generation.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StoredArchitecture {
    pub generation_id: u32,
    pub layers: Vec<StoredLayer>,
    pub subsystems: Vec<StoredSubsystem>,
    pub files: Vec<StoredFileSubsystem>,
    pub edges: Vec<StoredSubsystemEdge>,
}

/// Canonical subsystem identifier for a repository-relative file path.
///
/// Uses the file's normalized parent directory (`/`-separated), or `"."` for
/// top-level files. Matches `devmap-query`'s `file_area` convention.
pub fn subsystem_id_for_path(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    let trimmed = normalized.trim_start_matches("./").trim_start_matches('/');
    match trimmed.rsplit_once('/') {
        Some((parent, _)) if !parent.is_empty() && parent != "." => parent.to_string(),
        _ => ".".to_string(),
    }
}

/// Immediate parent subsystem in the directory hierarchy, if any.
pub fn parent_subsystem_of(subsystem_id: &str) -> Option<String> {
    if subsystem_id == "." || subsystem_id.is_empty() {
        return None;
    }
    subsystem_id
        .rsplit_once('/')
        .map(|(parent, _)| parent.to_string())
        .filter(|parent| !parent.is_empty() && parent != ".")
}

/// Zero-based hierarchy depth of a subsystem identifier.
///
/// `"."` and single-segment areas (`"src"`, `"crates"`) have depth `0`;
/// `"src/auth"` has depth `1`; `"rust/devmap-store/src"` has depth `2`.
pub fn subsystem_depth(subsystem_id: &str) -> u32 {
    if subsystem_id == "." || subsystem_id.is_empty() {
        return 0;
    }
    subsystem_id.split('/').count().saturating_sub(1) as u32
}

/// Deterministic architectural layer name and ordering rank for a subsystem.
///
/// Lower rank sits closer to external entry points (UI/CLI/API); higher rank
/// sits closer to storage, infrastructure, or tests.
pub fn infer_layer(subsystem_id: &str, file_paths: &[&str]) -> (&'static str, i32) {
    devmap_analyze::infer_layer(subsystem_id, file_paths)
}

/// Deterministic layer rank for a known layer name.
pub fn layer_rank(layer_name: &str) -> i32 {
    devmap_analyze::layer_rank(layer_name)
}

/// Whether wiring evidence marks this extraction as an entry point.
pub fn is_entry_point_extraction(ext: &Extraction) -> bool {
    ext.wiring.iter().any(|w| {
        matches!(
            w.kind,
            WiringKind::ScriptEntry
                | WiringKind::FrameworkDecorator
                | WiringKind::TargetRoot
                | WiringKind::ToolConfig
        )
    })
}

/// Resolve a relative import specifier (e.g. `../store/db` or `./util`) against
/// `source_file` into a normalized repo-relative target path candidate.
pub fn resolve_relative_import_path(source_file: &str, specifier: &str) -> Option<String> {
    let spec = specifier.trim();
    if !(spec.starts_with("./") || spec.starts_with("../")) {
        return None;
    }
    let normalized_source = source_file.replace('\\', "/");
    let mut parts: Vec<&str> = match normalized_source.rsplit_once('/') {
        Some((dir, _)) if !dir.is_empty() && dir != "." => dir.split('/').collect(),
        _ => Vec::new(),
    };
    for seg in spec.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

/// Build a concise deterministic summary for a subsystem.
pub fn build_subsystem_summary(
    subsystem_id: &str,
    layer_name: &str,
    file_count: u32,
    symbol_count: u32,
    entry_points: &[String],
) -> String {
    if entry_points.is_empty() {
        format!(
            "{layer_name} subsystem `{subsystem_id}` ({file_count} files, {symbol_count} symbols)"
        )
    } else {
        format!(
            "{layer_name} subsystem `{subsystem_id}` ({file_count} files, {symbol_count} symbols, {} entry points)",
            entry_points.len()
        )
    }
}

/// Derive all normalized architecture table rows for a generation from its
/// extractions, resolved edges, and community analysis.
pub fn derive_generation_architecture(
    generation_id: u32,
    extractions: &[Extraction],
    resolution: &ResolutionResult,
    analysis: &AnalysisSummary,
) -> StoredArchitecture {
    derive_generation_architecture_view(generation_id, extractions, resolution, analysis)
}

/// Derive all normalized architecture table rows for a generation from any
/// [`ResolutionView`].
pub fn derive_generation_architecture_view<R: ResolutionView>(
    generation_id: u32,
    extractions: &[Extraction],
    resolution: &R,
    analysis: &AnalysisSummary,
) -> StoredArchitecture {
    // Map file_path -> (subsystem_id, symbol_count, is_entry_point)
    let mut sub_files: BTreeMap<String, Vec<&Extraction>> = BTreeMap::new();
    let mut file_to_subsystem: BTreeMap<String, String> = BTreeMap::new();
    for ext in extractions {
        let sub_id = subsystem_id_for_path(&ext.file_path);
        file_to_subsystem.insert(ext.file_path.clone(), sub_id.clone());
        sub_files.entry(sub_id).or_default().push(ext);
    }

    // Materialize intermediate ancestor directories so every non-root `parent_id`
    // references an existing subsystem row in `generation_subsystems`.
    let leaf_ids: Vec<String> = sub_files.keys().cloned().collect();
    for leaf_id in leaf_ids {
        let mut cursor = parent_subsystem_of(&leaf_id);
        while let Some(parent_id) = cursor {
            sub_files.entry(parent_id.clone()).or_default();
            cursor = parent_subsystem_of(&parent_id);
        }
    }

    // Best community cohesion per subsystem from analysis.communities (without
    // relying on analysis_json at query time).
    let mut sub_cohesion: BTreeMap<String, (f32, usize)> = BTreeMap::new();
    for comm in &analysis.communities {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for member in &comm.members {
            let sub_id = subsystem_id_for_path(member);
            *counts.entry(sub_id).or_default() += 1;
        }
        for (sub_id, member_count) in counts {
            let entry = sub_cohesion.entry(sub_id).or_insert((0.0, 0));
            if member_count > entry.1 {
                *entry = (comm.cohesion_score, member_count);
            }
        }
    }

    let mut subsystems = Vec::with_capacity(sub_files.len());
    let mut files = Vec::with_capacity(extractions.len());
    let mut layer_acc: BTreeMap<String, (i32, u32, u32)> = BTreeMap::new();

    for (sub_id, exts) in &sub_files {
        let mut paths: Vec<&str> = exts.iter().map(|e| e.file_path.as_str()).collect();
        paths.sort_unstable();
        let (layer_name, rank) = infer_layer(sub_id, &paths);
        let parent_id = parent_subsystem_of(sub_id);
        let depth = subsystem_depth(sub_id);
        let mut entry_points: Vec<String> = exts
            .iter()
            .filter(|e| is_entry_point_extraction(e))
            .map(|e| e.file_path.clone())
            .collect();
        entry_points.sort();
        entry_points.dedup();
        let symbol_count: u32 = exts
            .iter()
            .map(|e| e.symbols.len() as u32)
            .fold(0u32, u32::saturating_add);
        let file_count = exts.len() as u32;
        let cohesion_score = sub_cohesion
            .get(sub_id)
            .map(|(score, _)| *score)
            .unwrap_or(0.0);
        let summary =
            build_subsystem_summary(sub_id, layer_name, file_count, symbol_count, &entry_points);

        for ext in exts {
            files.push(StoredFileSubsystem {
                file_path: ext.file_path.clone(),
                subsystem_id: sub_id.clone(),
                layer_name: layer_name.to_string(),
                is_entry_point: is_entry_point_extraction(ext),
            });
        }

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

    files.sort_by(|a, b| a.file_path.cmp(&b.file_path));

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

    // Cross-subsystem edges from resolved edges.
    let mut edge_counts: BTreeMap<(String, String), (u32, BTreeSet<String>)> = BTreeMap::new();
    for edge in resolution.edges_iter() {
        let Some(src_sub) = file_to_subsystem.get(edge.source_file) else {
            continue;
        };
        let Some(dst_sub) = file_to_subsystem.get(edge.target_file) else {
            continue;
        };
        if src_sub == dst_sub {
            continue;
        }
        let entry = edge_counts
            .entry((src_sub.clone(), dst_sub.clone()))
            .or_insert_with(|| (0, BTreeSet::new()));
        entry.0 = entry.0.saturating_add(1);
        if entry.1.len() < MAX_SAMPLE_SUBSYSTEM_EDGES {
            entry
                .1
                .insert(format!("{} -> {}", edge.source_file, edge.target_file));
        }
    }

    let edges: Vec<StoredSubsystemEdge> = edge_counts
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

    StoredArchitecture {
        generation_id,
        layers,
        subsystems,
        files,
        edges,
    }
}

/// Attempt to incrementally update a cached [`StoredArchitecture`] using ONLY
/// affected-file `prev_extractions`/`new_extractions` and affected-file
/// resolution slices (`prev_resolution`/`new_resolution`) plus `total_files`.
///
/// Returns `None` when full recomputation via [`derive_generation_architecture`]
/// is required (communities changed, files added/deleted, too many affected
/// files, missing prior/new extraction for an affected path, or cross-subsystem
/// edges changed). When `Some`, produces results identical to
/// [`derive_generation_architecture`].
#[allow(clippy::too_many_arguments)]
pub fn derive_generation_architecture_incremental_view<R: ResolutionView>(
    generation_id: u32,
    prev_arch: &StoredArchitecture,
    prev_extractions: &[Extraction],
    new_extractions: &[Extraction],
    prev_resolution: &ResolutionResult,
    new_resolution: &R,
    analysis: &AnalysisSummary,
    affected_files: &BTreeSet<String>,
    deleted_files: &BTreeSet<String>,
    communities_changed: bool,
) -> StoredArchitecture {
    let _ = prev_extractions;
    if communities_changed
        || !deleted_files.is_empty()
        || prev_arch.files.len() != new_extractions.len()
        || affected_files.len() > (new_extractions.len() / 4).max(32)
    {
        return derive_generation_architecture_view(
            generation_id,
            new_extractions,
            new_resolution,
            analysis,
        );
    }

    if affected_files.is_empty() {
        let mut out = prev_arch.clone();
        out.generation_id = generation_id;
        return out;
    }

    let affected_subs: BTreeSet<String> = affected_files
        .iter()
        .map(|p| subsystem_id_for_path(p))
        .collect();

    // Check if any cross-subsystem edge incident to affected_files changed.
    let mut prev_cross_edges: Vec<(&str, &str)> = prev_resolution
        .edges
        .iter()
        .filter(|e| {
            affected_files.contains(&e.source_file) || affected_files.contains(&e.target_file)
        })
        .filter(|e| subsystem_id_for_path(&e.source_file) != subsystem_id_for_path(&e.target_file))
        .map(|e| (e.source_file.as_str(), e.target_file.as_str()))
        .collect();
    prev_cross_edges.sort_unstable();
    let mut new_cross_edges: Vec<(&str, &str)> = new_resolution
        .edges_iter()
        .filter(|e| {
            affected_files.contains(e.source_file) || affected_files.contains(e.target_file)
        })
        .filter(|e| subsystem_id_for_path(e.source_file) != subsystem_id_for_path(e.target_file))
        .map(|e| (e.source_file, e.target_file))
        .collect();
    new_cross_edges.sort_unstable();

    if prev_cross_edges != new_cross_edges {
        // Cross-subsystem handoff edges changed; derive cleanly so sample_edges
        // and edge_count match full derivation byte-for-byte.
        return derive_generation_architecture_view(
            generation_id,
            new_extractions,
            new_resolution,
            analysis,
        );
    }

    // Group only extractions belonging to affected subsystems.
    let mut sub_files: BTreeMap<String, Vec<&Extraction>> = BTreeMap::new();
    for ext in new_extractions {
        let sub_id = subsystem_id_for_path(&ext.file_path);
        if affected_subs.contains(&sub_id) {
            sub_files.entry(sub_id).or_default().push(ext);
        }
    }

    // Preserve previous cohesion_score per affected subsystem (since communities_changed == false).
    let prev_cohesion: BTreeMap<&str, f32> = prev_arch
        .subsystems
        .iter()
        .map(|s| (s.subsystem_id.as_str(), s.cohesion_score))
        .collect();

    let mut updated_subsystems: BTreeMap<String, StoredSubsystem> = prev_arch
        .subsystems
        .iter()
        .cloned()
        .map(|s| (s.subsystem_id.clone(), s))
        .collect();
    let mut updated_files_by_path: BTreeMap<String, StoredFileSubsystem> = BTreeMap::new();

    for (sub_id, exts) in &sub_files {
        let mut paths: Vec<&str> = exts.iter().map(|e| e.file_path.as_str()).collect();
        paths.sort_unstable();
        let (layer_name, _rank) = infer_layer(sub_id, &paths);
        let parent_id = parent_subsystem_of(sub_id);
        let depth = subsystem_depth(sub_id);
        let mut entry_points: Vec<String> = exts
            .iter()
            .filter(|e| is_entry_point_extraction(e))
            .map(|e| e.file_path.clone())
            .collect();
        entry_points.sort();
        entry_points.dedup();
        let symbol_count: u32 = exts
            .iter()
            .map(|e| e.symbols.len() as u32)
            .fold(0u32, u32::saturating_add);
        let file_count = exts.len() as u32;
        let cohesion_score = prev_cohesion.get(sub_id.as_str()).copied().unwrap_or(0.0);
        let summary =
            build_subsystem_summary(sub_id, layer_name, file_count, symbol_count, &entry_points);

        for ext in exts {
            updated_files_by_path.insert(
                ext.file_path.clone(),
                StoredFileSubsystem {
                    file_path: ext.file_path.clone(),
                    subsystem_id: sub_id.clone(),
                    layer_name: layer_name.to_string(),
                    is_entry_point: is_entry_point_extraction(ext),
                },
            );
        }

        updated_subsystems.insert(
            sub_id.clone(),
            StoredSubsystem {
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
            },
        );
    }

    let subsystems: Vec<StoredSubsystem> = updated_subsystems.into_values().collect();

    let mut layer_acc: BTreeMap<String, (i32, u32, u32)> = BTreeMap::new();
    for sub in &subsystems {
        let rank = layer_rank(&sub.layer_name);
        let entry = layer_acc
            .entry(sub.layer_name.clone())
            .or_insert((rank, 0, 0));
        entry.1 = entry.1.saturating_add(1);
        entry.2 = entry.2.saturating_add(sub.file_count);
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

    let mut files = prev_arch.files.clone();
    for file in &mut files {
        if let Some(replacement) = updated_files_by_path.remove(&file.file_path) {
            *file = replacement;
        }
    }
    if !updated_files_by_path.is_empty() {
        files.extend(updated_files_by_path.into_values());
        files.sort_by(|a, b| a.file_path.cmp(&b.file_path));
    }

    StoredArchitecture {
        generation_id,
        subsystems,
        layers,
        files,
        edges: prev_arch.edges.clone(),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn try_derive_generation_architecture_incremental(
    generation_id: u32,
    prev_arch: &StoredArchitecture,
    prev_extractions: &[Extraction],
    new_extractions: &[Extraction],
    prev_resolution: &ResolutionResult,
    new_resolution: &ResolutionResult,
    total_files: usize,
    affected_files: &BTreeSet<String>,
    deleted_files: &BTreeSet<String>,
    communities_changed: bool,
) -> Option<StoredArchitecture> {
    if communities_changed
        || !deleted_files.is_empty()
        || prev_arch.files.len() != total_files
        || affected_files.len() > (total_files / 4).max(32)
    {
        return None;
    }

    if affected_files.is_empty() {
        let mut out = prev_arch.clone();
        out.generation_id = generation_id;
        return Some(out);
    }

    // Check if any cross-subsystem edge incident to affected_files (or any
    // WiredTo cross-subsystem edge) changed.
    let mut prev_cross_edges: Vec<(&str, &str)> = prev_resolution
        .edges
        .iter()
        .filter(|e| {
            e.edge_kind == EdgeKind::WiredTo
                || affected_files.contains(&e.source_file)
                || affected_files.contains(&e.target_file)
        })
        .filter(|e| subsystem_id_for_path(&e.source_file) != subsystem_id_for_path(&e.target_file))
        .map(|e| (e.source_file.as_str(), e.target_file.as_str()))
        .collect();
    prev_cross_edges.sort_unstable();
    let mut new_cross_edges: Vec<(&str, &str)> = new_resolution
        .edges
        .iter()
        .filter(|e| {
            e.edge_kind == EdgeKind::WiredTo
                || affected_files.contains(&e.source_file)
                || affected_files.contains(&e.target_file)
        })
        .filter(|e| subsystem_id_for_path(&e.source_file) != subsystem_id_for_path(&e.target_file))
        .map(|e| (e.source_file.as_str(), e.target_file.as_str()))
        .collect();
    new_cross_edges.sort_unstable();

    if prev_cross_edges != new_cross_edges {
        // Cross-subsystem handoff edges changed; derive cleanly so sample_edges
        // and edge_count match full derivation byte-for-byte.
        return None;
    }

    let prev_ext_by_path: BTreeMap<&str, &Extraction> = prev_extractions
        .iter()
        .filter(|e| affected_files.contains(&e.file_path))
        .map(|e| (e.file_path.as_str(), e))
        .collect();
    let new_ext_by_path: BTreeMap<&str, &Extraction> = new_extractions
        .iter()
        .filter(|e| affected_files.contains(&e.file_path))
        .map(|e| (e.file_path.as_str(), e))
        .collect();

    if affected_files.iter().any(|p| {
        !prev_ext_by_path.contains_key(p.as_str()) || !new_ext_by_path.contains_key(p.as_str())
    }) {
        return None;
    }

    // Group affected files by subsystem so we can delta-adjust `symbol_count`
    // and `entry_points` without touching unaffected files in those subsystems.
    let mut affected_by_sub: BTreeMap<String, Vec<(&Extraction, &Extraction)>> = BTreeMap::new();
    for path in affected_files {
        let old_ext = prev_ext_by_path[path.as_str()];
        let new_ext = new_ext_by_path[path.as_str()];
        let sub_id = subsystem_id_for_path(path);
        affected_by_sub
            .entry(sub_id)
            .or_default()
            .push((old_ext, new_ext));
    }

    let mut updated_subsystems: BTreeMap<String, StoredSubsystem> = prev_arch
        .subsystems
        .iter()
        .cloned()
        .map(|s| (s.subsystem_id.clone(), s))
        .collect();
    let mut updated_files_by_path: BTreeMap<String, StoredFileSubsystem> = BTreeMap::new();

    for (sub_id, pairs) in &affected_by_sub {
        let sub = updated_subsystems.get_mut(sub_id)?;
        let mut old_syms = 0u32;
        let mut new_syms = 0u32;
        let mut sub_affected_paths: BTreeSet<&str> = BTreeSet::new();
        for &(old_ext, new_ext) in pairs {
            old_syms = old_syms.saturating_add(old_ext.symbols.len() as u32);
            new_syms = new_syms.saturating_add(new_ext.symbols.len() as u32);
            sub_affected_paths.insert(new_ext.file_path.as_str());
        }
        sub.symbol_count = sub
            .symbol_count
            .saturating_sub(old_syms)
            .saturating_add(new_syms);
        sub.entry_points
            .retain(|p| !sub_affected_paths.contains(p.as_str()));
        for &(_, new_ext) in pairs {
            let is_entry = is_entry_point_extraction(new_ext);
            if is_entry {
                sub.entry_points.push(new_ext.file_path.clone());
            }
            updated_files_by_path.insert(
                new_ext.file_path.clone(),
                StoredFileSubsystem {
                    file_path: new_ext.file_path.clone(),
                    subsystem_id: sub_id.clone(),
                    layer_name: sub.layer_name.clone(),
                    is_entry_point: is_entry,
                },
            );
        }
        sub.entry_points.sort();
        sub.entry_points.dedup();
        sub.summary = build_subsystem_summary(
            sub_id,
            &sub.layer_name,
            sub.file_count,
            sub.symbol_count,
            &sub.entry_points,
        );
    }

    let subsystems: Vec<StoredSubsystem> = updated_subsystems.into_values().collect();

    let mut files = prev_arch.files.clone();
    for file in &mut files {
        if let Some(replacement) = updated_files_by_path.remove(&file.file_path) {
            *file = replacement;
        }
    }
    if !updated_files_by_path.is_empty() {
        return None;
    }

    Some(StoredArchitecture {
        generation_id,
        layers: prev_arch.layers.clone(),
        subsystems,
        files,
        edges: prev_arch.edges.clone(),
    })
}

/// Incrementally update a cached [`StoredArchitecture`] for `affected_files ∪ deleted_files`
/// when community cohesion has not shifted across the workspace.
///
/// Falls back to [`derive_generation_architecture`] whenever `communities_changed`
/// is `true`, a file was added or deleted across many subsystems, or cross-subsystem
/// edges changed in a way that requires full recomputation. When incremental,
/// produces results identical to [`derive_generation_architecture`].
#[allow(clippy::too_many_arguments)]
pub fn derive_generation_architecture_incremental(
    generation_id: u32,
    prev_arch: &StoredArchitecture,
    prev_extractions: &[Extraction],
    new_extractions: &[Extraction],
    prev_resolution: &ResolutionResult,
    new_resolution: &ResolutionResult,
    analysis: &AnalysisSummary,
    affected_files: &BTreeSet<String>,
    deleted_files: &BTreeSet<String>,
    communities_changed: bool,
) -> StoredArchitecture {
    try_derive_generation_architecture_incremental(
        generation_id,
        prev_arch,
        prev_extractions,
        new_extractions,
        prev_resolution,
        new_resolution,
        new_extractions.len(),
        affected_files,
        deleted_files,
        communities_changed,
    )
    .unwrap_or_else(|| {
        derive_generation_architecture(generation_id, new_extractions, new_resolution, analysis)
    })
}

#[cfg(all(test, feature = "parse"))]
mod tests {
    use crate::delta::{DeltaEdgeRecord, DeltaStore};
    use crate::v45_shape;
    use crate::Store;
    use devmap_analyze::analyze;
    use devmap_extract::extract_file;
    use devmap_resolve::Resolver;

    #[test]
    fn fresh_v36_and_migrated_v35_stores_persist_architecture_tables() {
        let dir = std::env::temp_dir().join(format!(
            "devmap-arch-v36-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let extractions = vec![
            extract_file(
                "api/handler.ts",
                "import { query } from '../store/db';\nexport function handle() {\n  return query();\n}\n",
            ),
            extract_file(
                "store/db.ts",
                "export function query() {\n  return 1;\n}\n",
            ),
        ];
        let mut resolver = Resolver::new();
        resolver.index_extractions(&extractions);
        let resolution = resolver.resolve_all(&extractions).expect("resolve");
        let analysis = analyze(&extractions, &resolution);

        // 1. Fresh v36 store
        let fresh_path = dir.join("fresh.sqlite");
        let fresh = Store::open(&fresh_path).expect("open fresh v36 store");
        let gen_id = fresh
            .save_generation(&extractions, &resolution, &analysis)
            .expect("save generation");
        let arch = fresh
            .latest_architecture()
            .expect("read arch")
            .expect("some arch");
        assert_eq!(arch.generation_id, gen_id);
        assert_eq!(arch.layers.len(), 2);
        assert_eq!(arch.subsystems.len(), 2);
        assert_eq!(arch.files.len(), 2);
        assert_eq!(arch.edges.len(), 1);
        assert_eq!(arch.edges[0].source_subsystem, "api");
        assert_eq!(arch.edges[0].target_subsystem, "store");
        assert!(arch.edges[0].edge_count >= 1);

        // 2. Simulate a v35 store (drop v36 tables + stamp user_version = 35),
        //    then reopen to migrate v35 -> v36 and verify schema & writes.
        let v30_path = dir.join("migrated.sqlite");
        {
            let seed = Store::open(&v30_path).expect("seed");
            drop(seed);
            let conn = rusqlite::Connection::open(&v30_path).unwrap();
            conn.execute_batch(v45_shape::REDUCE_V47_TO_V45).unwrap();
            conn.execute_batch(
                "DROP TABLE generation_layers;
                 DROP TABLE generation_subsystems;
                 DROP TABLE generation_file_subsystems;
                 DROP TABLE generation_subsystem_edges;
                 PRAGMA user_version = 35;",
            )
            .unwrap();
        }
        let migrated = Store::open(&v30_path).expect("migrate v35 to v36");
        migrated
            .save_generation(&extractions, &resolution, &analysis)
            .expect("save after migration");
        let mig_arch = migrated
            .latest_architecture()
            .expect("read migrated arch")
            .expect("some migrated arch");
        assert_eq!(mig_arch.subsystems.len(), 2);
        assert_eq!(mig_arch.edges.len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delta_architecture_upsert_tombstone_and_legacy_readonly_compat() {
        let dir = std::env::temp_dir().join(format!(
            "devmap-delta-arch-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        // 1. Fresh delta persists file subsystem and cross-subsystem import edge.
        let delta_path = dir.join("delta.sqlite");
        let delta = DeltaStore::open(&delta_path).expect("open delta");
        let ext = extract_file(
            "api/routes.py",
            "def get_user():\n    return 1\n\nif __name__ == '__main__':\n    get_user()\n",
        );
        let edges = vec![DeltaEdgeRecord {
            path: "api/routes.py".to_string(),
            source_symbol: "api/routes.py".to_string(),
            target_symbol: "../store/users.py".to_string(),
            edge_kind: "Imports".to_string(),
            confidence: 95,
        }];
        delta
            .upsert_extracted_file("api/routes.py", "hash1", &ext, &edges, 1000)
            .expect("upsert");

        let overrides = delta.load_architecture_overrides().expect("load overrides");
        assert_eq!(overrides.file_subsystems.len(), 1);
        assert_eq!(overrides.file_subsystems[0].subsystem_id, "api");
        assert_eq!(overrides.file_subsystems[0].layer_name, "api");
        assert!(overrides.file_subsystems[0].is_entry_point);
        assert_eq!(overrides.subsystem_edges.len(), 1);
        assert_eq!(overrides.subsystem_edges[0].source_subsystem, "api");
        assert_eq!(overrides.subsystem_edges[0].target_subsystem, "store");

        // Tombstoning cascades away file_subsystems and subsystem_edges.
        delta
            .tombstone_file("api/routes.py", "TOMBSTONE", 2000)
            .expect("tombstone");
        let after_tombstone = delta.load_architecture_overrides().expect("load overrides");
        assert!(after_tombstone.file_subsystems.is_empty());
        assert!(after_tombstone.subsystem_edges.is_empty());
        assert_eq!(after_tombstone.tombstoned_paths, vec!["api/routes.py"]);

        // 2. Legacy 3-table delta.sqlite opens read-only and returns empty arch overrides.
        let legacy_path = dir.join("legacy.sqlite");
        {
            let conn = rusqlite::Connection::open(&legacy_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE delta_files (path TEXT PRIMARY KEY, content_hash TEXT NOT NULL, tombstoned INTEGER NOT NULL, extraction_json TEXT, updated_at_ms INTEGER NOT NULL);
                 CREATE TABLE delta_symbols (path TEXT NOT NULL, qualified_name TEXT NOT NULL, name TEXT NOT NULL, kind TEXT NOT NULL, span_start INTEGER NOT NULL, span_end INTEGER NOT NULL, is_exported INTEGER NOT NULL, content_hash INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (path, qualified_name));
                 CREATE TABLE delta_edges (id INTEGER PRIMARY KEY AUTOINCREMENT, path TEXT NOT NULL, source_symbol TEXT NOT NULL, target_symbol TEXT NOT NULL, edge_kind TEXT NOT NULL, confidence INTEGER NOT NULL);",
            )
            .unwrap();
        }
        let legacy = DeltaStore::open_read_only(&legacy_path)
            .expect("open legacy read-only")
            .expect("some legacy delta");
        let legacy_overrides = legacy
            .load_architecture_overrides()
            .expect("legacy overrides");
        assert!(legacy_overrides.file_subsystems.is_empty());
        assert!(legacy_overrides.subsystem_edges.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delta_insert_file_architecture_ignores_external_slash_imports() {
        let dir = std::env::temp_dir().join(format!(
            "devmap-delta-arch-ext-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let delta = DeltaStore::open(dir.join("delta.sqlite")).expect("open delta");
        let ext = extract_file(
            "api/handler.go",
            "package api\nimport \"encoding/json\"\nimport \"net/http\"\nfunc Handle() {}\n",
        );
        let edges = vec![
            DeltaEdgeRecord {
                path: "api/handler.go".to_string(),
                source_symbol: "api/handler.go".to_string(),
                target_symbol: "encoding/json".to_string(),
                edge_kind: "Imports".to_string(),
                confidence: 95,
            },
            DeltaEdgeRecord {
                path: "api/handler.go".to_string(),
                source_symbol: "api/handler.go".to_string(),
                target_symbol: "github.com/pkg/errors".to_string(),
                edge_kind: "Imports".to_string(),
                confidence: 95,
            },
            DeltaEdgeRecord {
                path: "api/handler.go".to_string(),
                source_symbol: "api/handler.go".to_string(),
                target_symbol: "@types/node".to_string(),
                edge_kind: "Imports".to_string(),
                confidence: 95,
            },
        ];
        delta
            .upsert_extracted_file("api/handler.go", "hash1", &ext, &edges, 1000)
            .expect("upsert");

        let overrides = delta.load_architecture_overrides().expect("load overrides");
        assert!(
            overrides.subsystem_edges.is_empty(),
            "external slash imports must not create delta_subsystem_edges: {:?}",
            overrides.subsystem_edges
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn differential_write_persists_precomputed_architecture_stamped_with_committed_gen_id() {
        let store = Store::open_in_memory().expect("open store");
        let cold_store = Store::open_in_memory().expect("open cold store");

        let api_v1 = extract_file(
            "api/handler.ts",
            "import { query } from '../store/db';\nimport { check } from '../auth/session';\nexport function handle() {\n  return check() + query();\n}\n",
        );
        let store_db = extract_file("store/db.ts", "export function query() {\n  return 1;\n}\n");
        let auth_session = extract_file(
            "auth/session.ts",
            "export function check() {\n  return 2;\n}\n",
        );
        let initial = vec![api_v1, store_db.clone(), auth_session.clone()];
        let mut r1 = Resolver::new();
        r1.index_extractions(&initial);
        let res1 = r1.resolve_all(&initial).expect("resolve initial");
        let ana1 = analyze(&initial, &res1);
        let gen1 = store
            .save_generation(&initial, &res1, &ana1)
            .expect("cold save");
        assert_eq!(gen1, 1);

        // 1. Differential single-file edit passing only the partial `&fresh` slice
        //    plus a precomputed whole-tree architecture stamped with placeholder ID 999.
        let api_v2 = extract_file(
            "api/handler.ts",
            "import { query } from '../store/db';\nimport { check } from '../auth/session';\nexport function handle() {\n  return check() + query() + 1;\n}\n",
        );
        let merged_edit = vec![api_v2.clone(), store_db.clone(), auth_session.clone()];
        let mut r2 = Resolver::new();
        r2.index_extractions(&merged_edit);
        let res2 = r2.resolve_all(&merged_edit).expect("resolve edit");
        let ana2 = analyze(&merged_edit, &res2);
        let precomputed_edit =
            super::derive_generation_architecture(999, &merged_edit, &res2, &ana2);

        let gen2 = store
            .save_generation_with_opts(
                std::slice::from_ref(&api_v2),
                &res2,
                &ana2,
                crate::GenerationWriteOpts {
                    affected_paths: vec!["api/handler.ts".into()],
                    architecture: Some(precomputed_edit),
                    ..Default::default()
                },
            )
            .expect("differential edit with precomputed architecture");
        assert_eq!(gen2, 2);

        cold_store
            .save_generation(&merged_edit, &res2, &ana2)
            .expect("cold edit");
        let actual_edit = store
            .latest_architecture()
            .expect("read edit arch")
            .expect("some edit arch");
        let expected_edit = cold_store
            .latest_architecture()
            .expect("read cold edit arch")
            .expect("some cold edit arch");
        assert_eq!(
            actual_edit.generation_id, gen2,
            "committed gen_id must replace caller placeholder generation_id"
        );
        assert_eq!(actual_edit.layers, expected_edit.layers);
        assert_eq!(actual_edit.subsystems, expected_edit.subsystems);
        assert_eq!(actual_edit.files, expected_edit.files);
        assert_eq!(actual_edit.edges, expected_edit.edges);

        // 2. Differential delete-only write passing an empty `extractions` slice
        //    plus the precomputed whole-tree architecture of the remaining files.
        let remaining = vec![api_v2, store_db];
        let mut r3 = Resolver::new();
        r3.index_extractions(&remaining);
        let res3 = r3.resolve_all(&remaining).expect("resolve delete");
        let ana3 = analyze(&remaining, &res3);
        let precomputed_delete = super::derive_generation_architecture(0, &remaining, &res3, &ana3);

        let gen3 = store
            .save_generation_with_opts(
                &[],
                &res3,
                &ana3,
                crate::GenerationWriteOpts {
                    deleted_paths: vec!["auth/session.ts".into()],
                    architecture: Some(precomputed_delete),
                    ..Default::default()
                },
            )
            .expect("differential delete-only with precomputed architecture");
        assert_eq!(gen3, 3);

        let cold_delete = Store::open_in_memory().expect("open cold delete store");
        cold_delete
            .save_generation(&remaining, &res3, &ana3)
            .expect("cold delete");
        let actual_delete = store
            .latest_architecture()
            .expect("read delete arch")
            .expect("some delete arch");
        let expected_delete = cold_delete
            .latest_architecture()
            .expect("read cold delete arch")
            .expect("some cold delete arch");
        assert_eq!(actual_delete.generation_id, gen3);
        assert_eq!(actual_delete.layers, expected_delete.layers);
        assert_eq!(actual_delete.subsystems, expected_delete.subsystems);
        assert_eq!(actual_delete.files, expected_delete.files);
        assert_eq!(actual_delete.edges, expected_delete.edges);
        assert_eq!(actual_delete.subsystems.len(), 2);
        assert_eq!(actual_delete.edges.len(), 1);
    }

    #[test]
    fn differential_write_without_architecture_is_refused_when_carrying_files() {
        let store = Store::open_in_memory().expect("open store");
        let api_v1 = extract_file(
            "api/handler.ts",
            "import { query } from '../store/db';\nexport function handle() {\n  return query();\n}\n",
        );
        let store_db = extract_file("store/db.ts", "export function query() {\n  return 1;\n}\n");
        let initial = vec![api_v1, store_db.clone()];
        let mut r1 = Resolver::new();
        r1.index_extractions(&initial);
        let res1 = r1.resolve_all(&initial).expect("resolve initial");
        let ana1 = analyze(&initial, &res1);
        let gen1 = store
            .save_generation(&initial, &res1, &ana1)
            .expect("cold save");
        let arch_before = store
            .latest_architecture()
            .expect("read before")
            .expect("some before");

        // 1. Differential edit with non-empty `carry` (`store/db.ts`) and `architecture: None`
        //    must be refused instead of persisting truncated architecture tables.
        let api_v2 = extract_file(
            "api/handler.ts",
            "import { query } from '../store/db';\nexport function handle() {\n  return query() + 1;\n}\n",
        );
        let merged = vec![api_v2.clone(), store_db];
        let mut r2 = Resolver::new();
        r2.index_extractions(&merged);
        let res2 = r2.resolve_all(&merged).expect("resolve edit");
        let ana2 = analyze(&merged, &res2);
        let edit_err = store
            .save_generation_with_opts(
                std::slice::from_ref(&api_v2),
                &res2,
                &ana2,
                crate::GenerationWriteOpts {
                    affected_paths: vec!["api/handler.ts".into()],
                    architecture: None,
                    ..Default::default()
                },
            )
            .expect_err("differential edit without architecture must be refused")
            .to_string();
        assert!(
            edit_err.contains("GenerationWriteOpts::architecture")
                && edit_err.contains("architecture"),
            "refusal should name the missing architecture snapshot: {edit_err}"
        );
        assert_eq!(store.latest_generation_id().unwrap(), Some(gen1));
        assert_eq!(
            store.latest_architecture().unwrap().unwrap().subsystems,
            arch_before.subsystems
        );

        // 2. Differential delete-only with non-empty `carry` (`store/db.ts`) and `architecture: None`
        //    must also be refused.
        let delete_err = store
            .save_generation_with_opts(
                &[],
                &res2,
                &ana2,
                crate::GenerationWriteOpts {
                    deleted_paths: vec!["api/handler.ts".into()],
                    architecture: None,
                    ..Default::default()
                },
            )
            .expect_err("differential delete-only without architecture must be refused")
            .to_string();
        assert!(
            delete_err.contains("GenerationWriteOpts::architecture"),
            "refusal should name the missing architecture snapshot: {delete_err}"
        );
        assert_eq!(store.latest_generation_id().unwrap(), Some(gen1));

        // 3. Differential write where `carry` is empty (every prior file is affected or deleted)
        //    succeeds with `architecture: None` by deriving from `extractions`.
        let only_api = vec![api_v2];
        let mut r3 = Resolver::new();
        r3.index_extractions(&only_api);
        let res3 = r3.resolve_all(&only_api).expect("resolve only_api");
        let ana3 = analyze(&only_api, &res3);
        let gen2 = store
            .save_generation_with_opts(
                &only_api,
                &res3,
                &ana3,
                crate::GenerationWriteOpts {
                    affected_paths: vec!["api/handler.ts".into()],
                    deleted_paths: vec!["store/db.ts".into()],
                    architecture: None,
                    ..Default::default()
                },
            )
            .expect("differential write with empty carry may derive architecture from extractions");
        assert_eq!(gen2, 2);
        let arch_after = store
            .latest_architecture()
            .expect("read after")
            .expect("some after");
        assert_eq!(arch_after.generation_id, gen2);
        assert_eq!(arch_after.files.len(), 1);
        assert_eq!(arch_after.files[0].file_path, "api/handler.ts");
    }

    #[test]
    fn derive_generation_architecture_materializes_intermediate_ancestors_with_zero_dangling_parents(
    ) {
        let extractions = vec![
            extract_file(
                "rust/devmap-store/src/db/write.rs",
                "pub fn save_row() -> i32 { 1 }\n",
            ),
            extract_file(
                "rust/devmap-query/src/engine/run.rs",
                "pub fn run_query() -> i32 { 2 }\n",
            ),
            extract_file("README.md", "# root doc\n"),
        ];
        let mut resolver = Resolver::new();
        resolver.index_extractions(&extractions);
        let resolution = resolver.resolve_all(&extractions).expect("resolve");
        let analysis = analyze(&extractions, &resolution);

        let arch = super::derive_generation_architecture(1, &extractions, &resolution, &analysis);
        let sub_ids: std::collections::BTreeSet<&str> = arch
            .subsystems
            .iter()
            .map(|s| s.subsystem_id.as_str())
            .collect();

        // Every non-root parent_id must reference an existing materialized subsystem.
        for sub in &arch.subsystems {
            if let Some(ref parent) = sub.parent_id {
                assert!(
                    sub_ids.contains(parent.as_str()),
                    "dangling parent_id `{parent}` for subsystem `{}` (known: {sub_ids:?})",
                    sub.subsystem_id
                );
            }
        }

        // Intermediate ancestors must exist with 0 direct files (no double-counting).
        for expected in [
            ".",
            "rust",
            "rust/devmap-store",
            "rust/devmap-store/src",
            "rust/devmap-store/src/db",
            "rust/devmap-query",
            "rust/devmap-query/src",
            "rust/devmap-query/src/engine",
        ] {
            assert!(
                sub_ids.contains(expected),
                "expected materialized subsystem `{expected}`, got {sub_ids:?}"
            );
        }

        let total_direct_files: u32 = arch.subsystems.iter().map(|s| s.file_count).sum();
        assert_eq!(
            total_direct_files,
            extractions.len() as u32,
            "materialized ancestors must not double-count direct files"
        );

        // Persisting to SQLite must also preserve zero dangling parent_ids.
        let store = Store::open_in_memory().expect("open in-memory store");
        store
            .save_generation(&extractions, &resolution, &analysis)
            .expect("save generation");
        let persisted = store
            .latest_architecture()
            .expect("read arch")
            .expect("some arch");
        let persisted_ids: std::collections::BTreeSet<&str> = persisted
            .subsystems
            .iter()
            .map(|s| s.subsystem_id.as_str())
            .collect();
        for sub in &persisted.subsystems {
            if let Some(ref parent) = sub.parent_id {
                assert!(
                    persisted_ids.contains(parent.as_str()),
                    "persisted dangling parent_id `{parent}` for `{}`",
                    sub.subsystem_id
                );
            }
        }
    }
}
