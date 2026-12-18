//! Architectural subsystem cycle detection, boundary rule enforcement, and
//! generation-over-generation structural diffs over a persisted [`Store`].
//!
//! Kept separate from [`crate::doc_drift`], which stays focused on Markdown
//! documentation link and symbol-span drift.

use std::path::PathBuf;

use devmap_analyze::{
    analyze_architecture, diff_architecture, ArchDiff, BoundaryConfig, BoundaryViolation,
    SubsystemCycle, DEFAULT_SUBSYSTEM_MIN_CONFIDENCE,
};
use devmap_resolve::model::ResolvedEdge;
use devmap_store::Store;
use serde::{Deserialize, Serialize};

use crate::engine::resolved_edge_from_stored;

/// Default repo-relative path for declarative boundary rules.
pub const DEFAULT_BOUNDARIES_CONFIG: &str = ".devcouncil/boundaries.toml";

/// Maximum added/removed cross-subsystem edges included in a generation diff.
pub const DEFAULT_DIFF_EDGE_CAP: usize = 200;

/// Options controlling an architectural check run.
#[derive(Debug, Clone, Default)]
pub struct ArchCheckOptions {
    /// Optional explicit path to a boundaries TOML config file. When `None`,
    /// checks `<repo_root>/.devcouncil/boundaries.toml` if present.
    pub config_path: Option<String>,
    /// Minimum edge confidence (`0.0..=1.0`). Defaults to config's
    /// `defaults.min_confidence` or [`DEFAULT_SUBSYSTEM_MIN_CONFIDENCE`] (`0.9`).
    pub min_confidence: Option<f32>,
    /// Optional baseline generation ID to diff against using `edge_rows`.
    pub since_generation: Option<u32>,
}

/// Generation-over-generation architectural diff section of [`ArchCheckReport`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchDiffReport {
    pub baseline_generation: u32,
    pub current_generation: u32,
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
    pub retained_generations: Vec<u32>,
    #[serde(flatten)]
    pub diff: ArchDiff,
}

/// Structured, deterministic report returned by `devmap arch-check` and
/// `devmap_arch_check`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArchCheckReport {
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation_id: Option<u32>,
    pub min_confidence: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_path: Option<String>,
    pub subsystems_analyzed: usize,
    pub cross_subsystem_edges_total: usize,
    pub cross_subsystem_pairs: usize,
    pub subsystem_cycles: Vec<SubsystemCycle>,
    pub subsystem_cycles_total: usize,
    pub boundary_violations: Vec<BoundaryViolation>,
    pub boundary_violations_total: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_cycles: Option<usize>,
    pub budget_exceeded: bool,
    pub passed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff: Option<ArchDiffReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Run an architectural check against the store's latest generation.
pub fn arch_check_report(
    store: &Store,
    opts: &ArchCheckOptions,
) -> anyhow::Result<ArchCheckReport> {
    if let Some(conf) = opts.min_confidence {
        if !conf.is_finite() || !(0.0..=1.0).contains(&conf) {
            anyhow::bail!("min_confidence must be a finite number in 0.0..=1.0, got {conf}");
        }
    }

    let Some(gen_id) = store.latest_generation_id()? else {
        let min_conf = opts
            .min_confidence
            .unwrap_or(DEFAULT_SUBSYSTEM_MIN_CONFIDENCE);
        return Ok(ArchCheckReport {
            available: false,
            generation_id: None,
            min_confidence: min_conf,
            config_path: None,
            subsystems_analyzed: 0,
            cross_subsystem_edges_total: 0,
            cross_subsystem_pairs: 0,
            subsystem_cycles: Vec::new(),
            subsystem_cycles_total: 0,
            boundary_violations: Vec::new(),
            boundary_violations_total: 0,
            max_cycles: None,
            budget_exceeded: false,
            passed: true,
            diff: None,
            note: Some("no generation is persisted — run `devmap build` first".to_string()),
        });
    };

    let repo_root = store.latest_generation_repo_root()?;
    let (loaded_path, config) =
        load_boundary_config(repo_root.as_deref(), opts.config_path.as_deref())?;

    let min_confidence = opts
        .min_confidence
        .or_else(|| config.as_ref().and_then(|c| c.defaults.min_confidence))
        .unwrap_or(DEFAULT_SUBSYSTEM_MIN_CONFIDENCE);

    let stored_edges = store.latest_edges(min_confidence)?;
    let current_edges: Vec<ResolvedEdge> = stored_edges
        .into_iter()
        .map(resolved_edge_from_stored)
        .collect::<anyhow::Result<_>>()?;

    let analysis =
        analyze_architecture(&current_edges, config.as_ref(), min_confidence, usize::MAX);

    let diff = if let Some(since_id) = opts.since_generation {
        let retained = store.retained_generation_ids()?;
        match store.edges_for_generation(since_id, min_confidence)? {
            Some(base_stored) => {
                let base_edges: Vec<ResolvedEdge> = base_stored
                    .into_iter()
                    .map(resolved_edge_from_stored)
                    .collect::<anyhow::Result<_>>()?;
                let arch_diff = diff_architecture(
                    &base_edges,
                    &current_edges,
                    config.as_ref(),
                    min_confidence,
                    DEFAULT_DIFF_EDGE_CAP,
                );
                Some(ArchDiffReport {
                    baseline_generation: since_id,
                    current_generation: gen_id,
                    available: true,
                    unavailable_reason: None,
                    retained_generations: retained,
                    diff: arch_diff,
                })
            }
            None => Some(ArchDiffReport {
                baseline_generation: since_id,
                current_generation: gen_id,
                available: false,
                unavailable_reason: Some(format!(
                    "generation {since_id} is not retained in this store (retained: {retained:?})"
                )),
                retained_generations: retained,
                diff: ArchDiff::default(),
            }),
        }
    } else {
        None
    };

    let passed = analysis.passed();
    Ok(ArchCheckReport {
        available: true,
        generation_id: Some(gen_id),
        min_confidence,
        config_path: loaded_path,
        subsystems_analyzed: analysis.subsystems_analyzed,
        cross_subsystem_edges_total: analysis.cross_subsystem_edges_total,
        cross_subsystem_pairs: analysis.cross_subsystem_pairs,
        subsystem_cycles: analysis.subsystem_cycles,
        subsystem_cycles_total: analysis.subsystem_cycles_total,
        boundary_violations: analysis.boundary_violations,
        boundary_violations_total: analysis.boundary_violations_total,
        max_cycles: analysis.max_cycles,
        budget_exceeded: analysis.budget_exceeded,
        passed,
        diff,
        note: None,
    })
}

fn load_boundary_config(
    repo_root: Option<&str>,
    explicit_path: Option<&str>,
) -> anyhow::Result<(Option<String>, Option<BoundaryConfig>)> {
    if let Some(raw) = explicit_path {
        let candidate = PathBuf::from(raw);
        let resolved = if candidate.is_absolute() {
            candidate
        } else if let Some(root) = repo_root {
            PathBuf::from(root).join(&candidate)
        } else {
            candidate
        };
        let text = std::fs::read_to_string(&resolved).map_err(|err| {
            anyhow::anyhow!(
                "failed to read boundary config {}: {err}",
                resolved.display()
            )
        })?;
        let cfg = BoundaryConfig::from_toml(&text).map_err(|err| {
            anyhow::anyhow!("invalid boundary config {}: {err}", resolved.display())
        })?;
        return Ok((Some(raw.to_string()), Some(cfg)));
    }

    if let Some(root) = repo_root {
        let default_path = PathBuf::from(root).join(DEFAULT_BOUNDARIES_CONFIG);
        if default_path.is_file() {
            let text = std::fs::read_to_string(&default_path).map_err(|err| {
                anyhow::anyhow!(
                    "failed to read boundary config {}: {err}",
                    default_path.display()
                )
            })?;
            let cfg = BoundaryConfig::from_toml(&text).map_err(|err| {
                anyhow::anyhow!("invalid boundary config {}: {err}", default_path.display())
            })?;
            return Ok((Some(DEFAULT_BOUNDARIES_CONFIG.to_string()), Some(cfg)));
        }
    }

    Ok((None, None))
}
