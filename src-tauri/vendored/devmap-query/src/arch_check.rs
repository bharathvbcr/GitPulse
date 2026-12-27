//! Architectural subsystem cycle detection, boundary rule enforcement, and
//! generation-over-generation structural diffs over a persisted [`Store`].
//!
//! Kept separate from [`crate::doc_drift`], which stays focused on Markdown
//! documentation link and symbol-span drift.

use std::collections::BTreeMap;
use std::path::PathBuf;

use devmap_analyze::{
    analyze_architecture_with_context, diff_architecture_with_context, ArchContext, ArchDiff,
    BoundaryConfig, BoundaryViolation, SubsystemCycle, SubsystemGranularity,
    DEFAULT_SUBSYSTEM_MIN_CONFIDENCE,
};
use devmap_resolve::model::ResolvedEdge;
use devmap_store::Store;
use serde::{Deserialize, Serialize};

use crate::cancel::Cancel;
use crate::engine::resolved_edge_from_stored;
use crate::honesty::{HonestyCategory, HonestyCaveat};
use crate::model::{CompletenessReport, CompositeCompleteness, IndexState, RecoveryAction};
use crate::query_view::QueryView;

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
    /// Optional subsystem grouping granularity (`package`, `directory`, or
    /// `layer`). Defaults to config's `defaults.granularity` or `package`.
    pub granularity: Option<SubsystemGranularity>,
    /// Optional maximum number of `subsystem_cycles` and `boundary_violations`
    /// returned in each list. Exact totals and `passed` verdicts are preserved.
    pub limit: Option<usize>,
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
    /// Machine-readable health state of the index backing this report.
    #[serde(default)]
    pub index_state: IndexState,
    /// Structured recovery action when `index_state` is not `Ready`; omitted
    /// from JSON on healthy `Ready` answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_action: Option<RecoveryAction>,
    #[serde(flatten)]
    pub completeness: CompositeCompleteness,
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation_id: Option<u32>,
    pub granularity: SubsystemGranularity,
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

impl CompletenessReport for ArchCheckReport {
    fn completeness(&self) -> &CompositeCompleteness {
        &self.completeness
    }

    fn completeness_mut(&mut self) -> &mut CompositeCompleteness {
        &mut self.completeness
    }
}

/// Run an architectural check against the store's latest generation.
pub fn arch_check_report(
    store: &Store,
    opts: &ArchCheckOptions,
) -> anyhow::Result<ArchCheckReport> {
    arch_check_report_on_view(store, &Cancel::default(), opts)
}

/// Run an architectural check against a unified [`QueryView`] (plain store or
/// stacked worktree overlay).
pub(crate) fn arch_check_report_on_view(
    view: &dyn QueryView,
    cancel: &Cancel,
    opts: &ArchCheckOptions,
) -> anyhow::Result<ArchCheckReport> {
    cancel.check()?;
    if let Some(conf) = opts.min_confidence {
        if !conf.is_finite() || !(0.0..=1.0).contains(&conf) {
            anyhow::bail!("min_confidence must be a finite number in 0.0..=1.0, got {conf}");
        }
    }
    if opts.limit == Some(0) {
        anyhow::bail!("limit must be at least 1, got 0");
    }

    let freshness = view.source_freshness();
    let Some(gen_id) = view.latest_generation_id()? else {
        let min_conf = opts
            .min_confidence
            .unwrap_or(DEFAULT_SUBSYSTEM_MIN_CONFIDENCE);
        let note = "no generation is persisted — run `devmap build` first".to_string();
        let mut completeness = CompositeCompleteness {
            source_freshness: freshness,
            ..CompositeCompleteness::default()
        };
        completeness.push_caveat(HonestyCaveat::coverage_gap(
            HonestyCategory::CoverageGap,
            None,
            note.clone(),
        ));
        return Ok(ArchCheckReport {
            index_state: IndexState::Unbuilt,
            recovery_action: Some(RecoveryAction::build_index()),
            completeness,
            available: false,
            generation_id: None,
            granularity: opts.granularity.unwrap_or_default(),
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
            passed: false,
            diff: None,
            note: Some(note),
        });
    };

    let repo_root = view.latest_repo_root()?;
    let (loaded_path, config) =
        load_boundary_config(repo_root.as_deref(), opts.config_path.as_deref())?;

    let granularity = opts
        .granularity
        .or_else(|| config.as_ref().and_then(|c| c.defaults.granularity))
        .unwrap_or_default();
    let default_layer_checks = config
        .as_ref()
        .and_then(|c| c.defaults.default_layer_checks)
        .unwrap_or(true);
    let min_confidence = opts
        .min_confidence
        .or_else(|| config.as_ref().and_then(|c| c.defaults.min_confidence))
        .unwrap_or(DEFAULT_SUBSYSTEM_MIN_CONFIDENCE);
    let min_confidence = devmap_store::checked_min_confidence(min_confidence)?;

    let mut current_edges = Vec::new();
    if let Some((_, index)) = view.generation_edges_with_id(cancel)? {
        for id in 0..index.len() as u32 {
            cancel.check_every(id as usize + 1)?;
            if !index.admits(id, min_confidence) {
                continue;
            }
            current_edges.push(resolved_edge_from_stored(index.stored_edge(id))?);
        }
    }
    cancel.check()?;

    let current_ctx = build_arch_context(
        view.persisted_store(),
        None,
        granularity,
        default_layer_checks,
    )?;
    let analysis = analyze_architecture_with_context(
        &current_edges,
        config.as_ref(),
        min_confidence,
        opts.limit.unwrap_or(usize::MAX),
        &current_ctx,
    );

    let diff = if let Some(since_id) = opts.since_generation {
        let retained = view.retained_generation_ids()?;
        match view.edges_for_generation(since_id, min_confidence)? {
            Some(base_stored) => {
                let base_edges: Vec<ResolvedEdge> = base_stored
                    .into_iter()
                    .enumerate()
                    .map(|(idx, edge)| {
                        cancel.check_every(idx + 1)?;
                        resolved_edge_from_stored(edge)
                    })
                    .collect::<anyhow::Result<_>>()?;
                let baseline_ctx = build_arch_context(
                    view.persisted_store(),
                    Some(since_id),
                    granularity,
                    default_layer_checks,
                )?;
                let arch_diff = diff_architecture_with_context(
                    &base_edges,
                    &current_edges,
                    config.as_ref(),
                    min_confidence,
                    DEFAULT_DIFF_EDGE_CAP,
                    &baseline_ctx,
                    &current_ctx,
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

    let diff_available = diff.as_ref().is_none_or(|d| d.available);
    let diff_truncated = diff.as_ref().is_some_and(|d| {
        d.available
            && (d.diff.added_cross_subsystem_edges.len() < d.diff.added_cross_subsystem_edges_total
                || d.diff.removed_cross_subsystem_edges.len()
                    < d.diff.removed_cross_subsystem_edges_total)
    });
    let truncated = analysis.subsystem_cycles.len() < analysis.subsystem_cycles_total
        || analysis.boundary_violations.len() < analysis.boundary_violations_total
        || diff_truncated;
    let mut completeness = CompositeCompleteness {
        truncated,
        source_freshness: freshness,
        ..CompositeCompleteness::default()
    };
    if let Some(d) = diff.as_ref().filter(|d| !d.available) {
        completeness.push_caveat(HonestyCaveat::coverage_gap(
            HonestyCategory::CoverageGap,
            None,
            d.unavailable_reason
                .as_deref()
                .unwrap_or("requested baseline generation is unavailable"),
        ));
    }
    let passed = analysis.passed() && diff_available;
    Ok(ArchCheckReport {
        index_state: IndexState::Ready,
        recovery_action: None,
        completeness,
        available: true,
        generation_id: Some(gen_id),
        granularity,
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

fn build_arch_context(
    store: &Store,
    generation_id: Option<u32>,
    granularity: SubsystemGranularity,
    default_layer_checks: bool,
) -> anyhow::Result<ArchContext> {
    let manifests = match generation_id {
        Some(gen_id) => store.package_manifests_for_generation(gen_id)?,
        None => store.latest_package_manifests()?,
    };
    let package_roots: Vec<String> = manifests
        .non_root_packages()
        .into_iter()
        .map(|pkg| pkg.root_dir.clone())
        .filter(|dir| !dir.is_empty() && dir != ".")
        .collect();

    let stored_arch = match generation_id {
        Some(gen_id) => Some(store.architecture_for_generation(gen_id)?),
        None => store.latest_architecture()?,
    };
    let mut layer_ranks = BTreeMap::new();
    let mut subsystem_layers = BTreeMap::new();
    if let Some(arch) = stored_arch {
        for layer in arch.layers {
            layer_ranks.insert(layer.layer_name, layer.rank);
        }
        for sub in arch.subsystems {
            subsystem_layers.insert(sub.subsystem_id, sub.layer_name);
        }
    }

    Ok(ArchContext {
        granularity,
        package_roots,
        subsystem_layers,
        layer_ranks,
        default_layer_checks,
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

#[cfg(all(test, feature = "parse"))]
mod tests {
    use super::*;
    use devmap_analyze::{analyze, DEFAULT_LAYER_DIRECTION_ACTION};
    use devmap_extract::model::{Confidence, EdgeKind};
    use devmap_extract::{extract_file, PackageBoundary, PackageManifestSet};
    use devmap_store::GenerationWriteOpts;

    fn temp_store(tag: &str) -> (PathBuf, Store) {
        let dir = std::env::temp_dir().join(format!(
            "devmap-query-arch-check-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(dir.join("index.sqlite")).unwrap();
        (dir, store)
    }

    fn resolved_edge(src: &str, dst: &str, kind: EdgeKind, confidence: f32) -> ResolvedEdge {
        ResolvedEdge {
            source_file: src.to_string(),
            target_file: dst.to_string(),
            source_symbol: format!("{src}::src"),
            target_symbol: format!("{dst}::dst"),
            edge_kind: kind,
            confidence: Confidence(confidence),
            resolution: None,
            details: None,
            evidence: None,
            access_mode: None,
        }
    }

    #[test]
    fn arch_check_report_respects_granularity_wired_to_and_default_layer_checks() {
        let (dir, store) = temp_store("granularity-layers");
        let extractions = vec![
            extract_file("rust/devmap-store/src/a.rs", "pub fn a() {}\n"),
            extract_file("rust/devmap-store/src/db/b.rs", "pub fn b() {}\n"),
            extract_file("rust/devmap-serve/src/api.rs", "pub fn api() {}\n"),
            extract_file(
                "backend/go_orchestrator/dc/client.go",
                "package dc\nfunc Client() {}\n",
            ),
        ];
        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_extractions(&extractions);
        let mut resolution = resolver.resolve_all(&extractions).unwrap();
        resolution.edges.extend(vec![
            // Intra-crate cycle inside rust/devmap-store
            resolved_edge(
                "rust/devmap-store/src/a.rs",
                "rust/devmap-store/src/db/b.rs",
                EdgeKind::Imports,
                1.0,
            ),
            resolved_edge(
                "rust/devmap-store/src/db/b.rs",
                "rust/devmap-store/src/a.rs",
                EdgeKind::Calls,
                1.0,
            ),
            // Layer inversion: data (devmap-store) -> api (devmap-serve)
            resolved_edge(
                "rust/devmap-store/src/db/b.rs",
                "rust/devmap-serve/src/api.rs",
                EdgeKind::Calls,
                0.95,
            ),
            // Polyglot WiredTo seam: Go -> Rust api
            resolved_edge(
                "backend/go_orchestrator/dc/client.go",
                "rust/devmap-serve/src/api.rs",
                EdgeKind::WiredTo,
                0.9,
            ),
        ]);
        let analysis = analyze(&extractions, &resolution);
        let manifests = PackageManifestSet::from_packages(vec![
            PackageBoundary {
                package_id: "cargo:rust/devmap-store".to_string(),
                name: "devmap-store".to_string(),
                ecosystem: "cargo".to_string(),
                root_dir: "rust/devmap-store".to_string(),
                manifest_path: "rust/devmap-store/Cargo.toml".to_string(),
                is_root: false,
                member_prefixes: vec!["rust/devmap-store".to_string()],
                dependencies: Vec::new(),
            },
            PackageBoundary {
                package_id: "cargo:rust/devmap-serve".to_string(),
                name: "devmap-serve".to_string(),
                ecosystem: "cargo".to_string(),
                root_dir: "rust/devmap-serve".to_string(),
                manifest_path: "rust/devmap-serve/Cargo.toml".to_string(),
                is_root: false,
                member_prefixes: vec!["rust/devmap-serve".to_string()],
                dependencies: Vec::new(),
            },
            PackageBoundary {
                package_id: "go:backend/go_orchestrator".to_string(),
                name: "go_orchestrator".to_string(),
                ecosystem: "go".to_string(),
                root_dir: "backend/go_orchestrator".to_string(),
                manifest_path: "backend/go_orchestrator/go.mod".to_string(),
                is_root: false,
                member_prefixes: vec!["backend/go_orchestrator".to_string()],
                dependencies: Vec::new(),
            },
        ]);
        let opts = GenerationWriteOpts {
            repo_root: Some(dir.to_string_lossy().into_owned()),
            package_manifests: Some(manifests),
            ..Default::default()
        };
        store
            .save_generation_with_opts(&extractions, &resolution, &analysis, opts)
            .unwrap();

        // Default package mode: 0 intra-crate cycles, WiredTo included, 1 default layer violation.
        let pkg = arch_check_report(&store, &ArchCheckOptions::default()).unwrap();
        assert_eq!(pkg.granularity, SubsystemGranularity::Package);
        assert_eq!(pkg.subsystem_cycles_total, 0);
        assert_eq!(pkg.cross_subsystem_edges_total, 2); // store->serve + go->serve (wired_to)
        assert_eq!(pkg.boundary_violations_total, 1);
        assert_eq!(
            pkg.boundary_violations[0].action,
            DEFAULT_LAYER_DIRECTION_ACTION
        );
        assert!(!pkg.passed);

        // Directory mode reproduces the intra-crate cycle.
        let dir_report = arch_check_report(
            &store,
            &ArchCheckOptions {
                granularity: Some(SubsystemGranularity::Directory),
                ..ArchCheckOptions::default()
            },
        )
        .unwrap();
        assert_eq!(dir_report.granularity, SubsystemGranularity::Directory);
        assert_eq!(dir_report.subsystem_cycles_total, 1);

        // Layer mode groups into `data`, `api`, `other`.
        let layer_report = arch_check_report(
            &store,
            &ArchCheckOptions {
                granularity: Some(SubsystemGranularity::Layer),
                ..ArchCheckOptions::default()
            },
        )
        .unwrap();
        assert_eq!(layer_report.granularity, SubsystemGranularity::Layer);
        assert_eq!(layer_report.subsystem_cycles_total, 0);
        assert_eq!(layer_report.boundary_violations_total, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn arch_check_report_on_empty_store_is_unbuilt_and_failed() {
        let (dir, store) = temp_store("empty-unbuilt");
        let report = arch_check_report(&store, &ArchCheckOptions::default()).unwrap();
        assert!(!report.available);
        assert!(!report.passed);
        assert_eq!(report.index_state, IndexState::Unbuilt);
        assert!(report.recovery_action.is_some());
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["index_state"], serde_json::json!("unbuilt"));
        assert!(json["recovery_action"]["command"].is_string());
        assert_eq!(json["passed"], serde_json::json!(false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn arch_check_report_with_missing_since_generation_is_failed() {
        let (dir, store) = temp_store("missing-since");
        let extractions = vec![
            extract_file("pkg/api/handler.py", "def handle():\n    return 1\n"),
            extract_file("pkg/core/service.py", "def run():\n    return 2\n"),
        ];
        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_extractions(&extractions);
        let resolution = resolver.resolve_all(&extractions).unwrap();
        let analysis = analyze(&extractions, &resolution);
        let opts = GenerationWriteOpts {
            repo_root: Some(dir.to_string_lossy().into_owned()),
            ..Default::default()
        };
        let gen_id = store
            .save_generation_with_opts(&extractions, &resolution, &analysis, opts)
            .unwrap();

        let baseline = arch_check_report(&store, &ArchCheckOptions::default()).unwrap();
        assert!(baseline.available);
        assert!(baseline.passed);
        assert!(baseline.diff.is_none());
        let baseline_json = serde_json::to_value(&baseline).unwrap();
        assert_eq!(baseline_json["truncated"], serde_json::json!(false));
        assert!(baseline_json["source_freshness"].is_object());
        assert!(
            baseline_json.get("walk_incomplete").is_none(),
            "clean arch_check must omit walk_incomplete: {baseline_json}"
        );
        assert!(
            baseline_json.get("honesty").is_none(),
            "clean arch_check must omit honesty: {baseline_json}"
        );

        let missing_gen = gen_id + 99;
        let report = arch_check_report(
            &store,
            &ArchCheckOptions {
                since_generation: Some(missing_gen),
                ..ArchCheckOptions::default()
            },
        )
        .unwrap();
        assert!(
            report.available,
            "missing --since must keep report.available true to distinguish from unbuilt store"
        );
        assert_eq!(report.index_state, IndexState::Ready);
        assert!(
            !report.passed,
            "missing --since baseline must mark report.passed as false"
        );
        assert!(
            report
                .completeness()
                .walk_incomplete
                .as_deref()
                .is_some_and(|s| s.contains(&missing_gen.to_string())),
            "missing --since must roll up into completeness.walk_incomplete: {:?}",
            report.completeness()
        );
        let diff = report.diff.expect("diff section expected when --since set");
        assert!(!diff.available);
        assert_eq!(diff.baseline_generation, missing_gen);
        assert_eq!(diff.current_generation, gen_id);
        assert!(diff.retained_generations.contains(&gen_id));
        let reason = diff
            .unavailable_reason
            .as_deref()
            .expect("unavailable_reason must be preserved");
        assert!(
            reason.contains(&missing_gen.to_string()) && reason.contains("not retained"),
            "unexpected unavailable_reason: {reason}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
