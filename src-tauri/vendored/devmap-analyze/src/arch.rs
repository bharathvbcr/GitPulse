//! Subsystem-level cycle detection, declarative boundary rules, and
//! generation-over-generation structural diffs.
//!
//! Pure function of edges and configuration: this module performs no filesystem
//! or git I/O. Callers in `devmap-query` or `devmap-store` load optional
//! `.devcouncil/boundaries.toml` files and pass the parsed [`BoundaryConfig`]
//! here.
//!
//! Every collection uses [`BTreeMap`] / [`BTreeSet`] and explicit tie-breakers
//! so repeated runs on the same generation produce identical bytes.

use std::collections::{BTreeMap, BTreeSet};

use devmap_extract::model::{confidence_millis, EdgeKind};
use devmap_resolve::model::ResolvedEdge;
use serde::{Deserialize, Serialize};

use crate::dead_clusters::strongly_connected_components;

/// Default minimum edge confidence for subsystem cycle and boundary checks.
pub const DEFAULT_SUBSYSTEM_MIN_CONFIDENCE: f32 = 0.9;

/// Maximum subsystem cycles emitted in `code_graph.json` `meta.subsystem_cycles`.
pub const SUBSYSTEM_CYCLE_CAP: usize = 30;

/// Maximum offending edges retained per subsystem cycle in serialized output
/// so a massive tangled SCC does not blow up JSON payloads.
pub const SUBSYSTEM_CYCLE_EDGE_CAP: usize = 100;

/// Module barrel / root files excluded from cycle detection because they
/// re-export siblings and create non-actionable hub cycles: Python
/// `__init__.py`, Rust `lib.rs` / `mod.rs`, and every JS/TS `index.*`
/// variant the import-cycle pass already exempted.
const MODULE_BARREL_NAMES: &[&str] = &[
    "__init__.py",
    "lib.rs",
    "mod.rs",
    "index.js",
    "index.jsx",
    "index.mjs",
    "index.cjs",
    "index.ts",
    "index.tsx",
    "index.mts",
    "index.cts",
    "index.d.ts",
];

/// Whether `path` is a module barrel file (see [`MODULE_BARREL_NAMES`]).
/// Accepts both `/` and `\` separators.
pub fn is_module_barrel(path: &str) -> bool {
    let normalized = path.replace('\\', "/");
    let file_name = normalized.rsplit('/').next().unwrap_or(&normalized);
    MODULE_BARREL_NAMES.contains(&file_name)
}

/// Whether `path` should be excluded from production cycle/boundary analysis
/// because it is a test file or a module barrel root.
pub fn is_excluded_cycle_path(path: &str) -> bool {
    dc_glob::is_test_path(path) || is_module_barrel(path)
}

/// Map a synthetic Go `package:<dir>/<pkg_name>` import target onto its owning
/// repository package directory.
///
/// `devmap-resolve` emits synthetic `package:{dir}/{pkg_name}` targets for Go
/// package imports (e.g. `package:internal/svc/svc` → `internal/svc`,
/// `package:/main` → `.`). Returns `None` if `path` is not a synthetic Go
/// package target.
pub fn normalize_go_package_target(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("package:")?;
    if rest.is_empty() {
        return Some(".");
    }
    match rest.rsplit_once('/') {
        Some(("", _)) => Some("."),
        Some((dir, _)) => Some(dir),
        None => Some(rest),
    }
}

/// Infer a subsystem identifier purely from a repo-relative file path (or a
/// synthetic Go `package:*` target) when no boundary config assigns one.
///
/// - Synthetic Go `package:<dir>/<pkg>` targets map to their owning package
///   directory `<dir>` (or `"."` at repo root).
/// - All regular files map to their parent directory (representing Rust module
///   directories, Go packages, JS/TS/Python package directories), or `"."` for
///   root-level files. Coarser crate/layer groupings can be declared via
///   `[[subsystems]]` in `.devcouncil/boundaries.toml`.
pub fn infer_subsystem(path: &str) -> String {
    if let Some(go_dir) = normalize_go_package_target(path) {
        return normalize_dir(go_dir);
    }
    let normalized = normalize_path(path);
    match normalized.rsplit_once('/') {
        Some((dir, _)) if !dir.is_empty() => dir.to_string(),
        _ => ".".to_string(),
    }
}

fn normalize_path(path: &str) -> String {
    let replaced = path.replace('\\', "/");
    replaced
        .strip_prefix("./")
        .unwrap_or(&replaced)
        .trim_end_matches('/')
        .to_string()
}

fn normalize_dir(dir: &str) -> String {
    let trimmed = normalize_path(dir);
    if trimmed.is_empty() {
        ".".to_string()
    } else {
        trimmed
    }
}

/// Whether an edge kind participates in architectural subsystem analysis.
pub fn is_architectural_edge_kind(kind: EdgeKind) -> bool {
    matches!(
        kind,
        EdgeKind::Imports | EdgeKind::Calls | EdgeKind::Implements | EdgeKind::Extends
    )
}

/// Lowercase canonical label for an architectural edge kind.
pub fn edge_kind_label(kind: EdgeKind) -> &'static str {
    match kind {
        EdgeKind::Imports => "imports",
        EdgeKind::Calls => "calls",
        EdgeKind::Implements => "implements",
        EdgeKind::Extends => "extends",
        _ => "other",
    }
}

/// Parse an edge kind label from a boundary config rule.
fn parse_edge_kind_label(label: &str) -> anyhow::Result<EdgeKind> {
    match label.trim().to_ascii_lowercase().as_str() {
        "imports" | "import" => Ok(EdgeKind::Imports),
        "calls" | "call" => Ok(EdgeKind::Calls),
        "implements" | "implement" => Ok(EdgeKind::Implements),
        "extends" | "extend" => Ok(EdgeKind::Extends),
        other => anyhow::bail!(
            "unknown architectural edge kind {other:?}; expected one of imports, calls, implements, extends"
        ),
    }
}

/// Action declared on a boundary dependency rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleAction {
    Allow,
    Deny,
}

/// Optional defaults / budgets section in `.devcouncil/boundaries.toml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BoundaryDefaults {
    #[serde(default)]
    pub min_confidence: Option<f32>,
    #[serde(default)]
    pub max_cycles: Option<usize>,
}

/// One named subsystem declared in `.devcouncil/boundaries.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubsystemDef {
    pub name: String,
    pub globs: Vec<String>,
}

/// One dependency direction rule declared in `.devcouncil/boundaries.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoundaryRule {
    pub from: String,
    pub to: String,
    pub action: RuleAction,
    /// Optional list of edge kinds (`imports`, `calls`, `implements`, `extends`).
    /// Empty or omitted means all four architectural edge kinds.
    #[serde(default)]
    pub edge_kinds: Vec<String>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Declarative repository architecture boundary configuration.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BoundaryConfig {
    #[serde(default)]
    pub defaults: BoundaryDefaults,
    /// Optional top-level alias for `defaults.max_cycles`.
    #[serde(default)]
    pub max_cycles: Option<usize>,
    #[serde(default)]
    pub subsystems: Vec<SubsystemDef>,
    #[serde(default)]
    pub rules: Vec<BoundaryRule>,
}

impl BoundaryConfig {
    /// Parse a boundary configuration from TOML text (pure, no filesystem I/O).
    pub fn from_toml(content: &str) -> anyhow::Result<Self> {
        let cfg: Self = toml::from_str(content)?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Validate subsystem names, confidence bounds, and edge kind labels.
    pub fn validate(&self) -> anyhow::Result<()> {
        if let Some(conf) = self.defaults.min_confidence {
            if !conf.is_finite() || !(0.0..=1.0).contains(&conf) {
                anyhow::bail!(
                    "boundary config defaults.min_confidence must be in 0.0..=1.0, got {conf}"
                );
            }
        }
        let mut seen_names = BTreeSet::new();
        for sub in &self.subsystems {
            if sub.name.trim().is_empty() {
                anyhow::bail!("subsystem name in boundary config must not be empty");
            }
            if !seen_names.insert(sub.name.as_str()) {
                anyhow::bail!("duplicate subsystem name {:?} in boundary config", sub.name);
            }
            if sub.globs.is_empty() {
                anyhow::bail!(
                    "subsystem {:?} in boundary config must declare at least one glob",
                    sub.name
                );
            }
        }
        for rule in &self.rules {
            if rule.from.trim().is_empty() || rule.to.trim().is_empty() {
                anyhow::bail!("boundary rule `from` and `to` must not be empty");
            }
            for kind in &rule.edge_kinds {
                parse_edge_kind_label(kind)?;
            }
        }
        Ok(())
    }

    /// Effective cycle budget (`max_cycles` top-level overrides `defaults.max_cycles`).
    pub fn effective_max_cycles(&self) -> Option<usize> {
        self.max_cycles.or(self.defaults.max_cycles)
    }

    /// Resolve a repo-relative path (or synthetic Go `package:*` target) to its
    /// subsystem name using declared globs first, falling back to automatic
    /// inference when no glob matches.
    pub fn resolve_subsystem(&self, path: &str) -> String {
        let candidate = match normalize_go_package_target(path) {
            Some(dir) => normalize_dir(dir),
            None => normalize_path(path),
        };
        for sub in &self.subsystems {
            for glob in &sub.globs {
                if dc_glob::matches(glob, &candidate) {
                    return sub.name.clone();
                }
                // For synthetic Go package targets like `package:internal/svc/svc`
                // normalized to `internal/svc`, also match globs written with a
                // trailing `/*` (e.g. `internal/svc/*`).
                if normalize_go_package_target(path).is_some()
                    && dc_glob::matches(glob, &format!("{candidate}/_pkg"))
                {
                    return sub.name.clone();
                }
            }
        }
        infer_subsystem(path)
    }

    fn check_rule_violation(
        &self,
        source_subsystem: &str,
        target_subsystem: &str,
        edge_kind: EdgeKind,
    ) -> Option<(&BoundaryRule, &'static str)> {
        let kind_matches = |rule: &BoundaryRule| -> bool {
            if rule.edge_kinds.is_empty() {
                return true;
            }
            rule.edge_kinds
                .iter()
                .filter_map(|k| parse_edge_kind_label(k).ok())
                .any(|k| k == edge_kind)
        };

        // 1. Explicit deny always wins.
        for rule in &self.rules {
            if rule.action == RuleAction::Deny
                && rule.from == source_subsystem
                && (rule.to == target_subsystem || rule.to == "*")
                && kind_matches(rule)
            {
                return Some((rule, "deny"));
            }
        }

        // 2. If `source_subsystem` has any `allow` rules for this edge kind,
        //    the target must be explicitly allowed.
        let allow_rules: Vec<&BoundaryRule> = self
            .rules
            .iter()
            .filter(|r| {
                r.action == RuleAction::Allow && r.from == source_subsystem && kind_matches(r)
            })
            .collect();
        if !allow_rules.is_empty() {
            let allowed = allow_rules
                .iter()
                .any(|r| r.to == target_subsystem || r.to == "*");
            if !allowed {
                return Some((allow_rules[0], "not_allowed"));
            }
        }
        None
    }
}

/// One cross-subsystem production edge.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SubsystemEdge {
    pub source_subsystem: String,
    pub target_subsystem: String,
    pub source_file: String,
    pub target_file: String,
    pub source_symbol: String,
    pub target_symbol: String,
    pub edge_kind: String,
    /// Confidence in milliconfidence (0..=1000) for exact deterministic sorting
    /// and equality.
    pub confidence_millis: i64,
}

/// One strongly connected component of two or more subsystems.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubsystemCycle {
    pub subsystems: Vec<String>,
    pub length: usize,
    pub edge_count: usize,
    pub edges: Vec<SubsystemEdge>,
}

/// One edge violating a declarative boundary rule.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct BoundaryViolation {
    pub rule_from: String,
    pub rule_to: String,
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub edge: SubsystemEdge,
}

/// Complete deterministic result of architectural subsystem & boundary analysis.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchAnalysis {
    pub subsystems_analyzed: usize,
    pub cross_subsystem_edges_total: usize,
    pub cross_subsystem_pairs: usize,
    pub subsystem_cycles: Vec<SubsystemCycle>,
    pub subsystem_cycles_total: usize,
    pub boundary_violations: Vec<BoundaryViolation>,
    pub boundary_violations_total: usize,
    pub max_cycles: Option<usize>,
    pub budget_exceeded: bool,
}

impl ArchAnalysis {
    pub fn subsystem_cycles_truncated(&self) -> bool {
        self.subsystem_cycles_total > self.subsystem_cycles.len()
    }

    pub fn passed(&self) -> bool {
        self.boundary_violations_total == 0 && !self.budget_exceeded
    }
}

/// Structural diff between a baseline generation and the current generation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchDiff {
    pub new_cycles: Vec<SubsystemCycle>,
    pub resolved_cycles: Vec<SubsystemCycle>,
    pub new_violations: Vec<BoundaryViolation>,
    pub resolved_violations: Vec<BoundaryViolation>,
    pub added_cross_subsystem_edges: Vec<SubsystemEdge>,
    pub removed_cross_subsystem_edges: Vec<SubsystemEdge>,
    pub added_cross_subsystem_edges_total: usize,
    pub removed_cross_subsystem_edges_total: usize,
}

/// Extract deterministic, filtered, high-confidence cross-subsystem edges from
/// a slice of resolved edges.
fn collect_cross_subsystem_edges(
    edges: &[ResolvedEdge],
    config: Option<&BoundaryConfig>,
    min_confidence: f32,
) -> (BTreeSet<String>, Vec<(EdgeKind, SubsystemEdge)>) {
    let floor_millis = confidence_millis(min_confidence);
    let mut subsystems_seen: BTreeSet<String> = BTreeSet::new();
    let mut deduped: BTreeMap<SubsystemEdge, EdgeKind> = BTreeMap::new();

    for edge in edges {
        if !is_architectural_edge_kind(edge.edge_kind) {
            continue;
        }
        let conf_millis = confidence_millis(edge.confidence.0);
        if conf_millis < floor_millis {
            continue;
        }
        let source_file = edge.source_file.as_str();
        let target_file = edge.target_file.as_str();

        // Exclude test files and module barrel files. For synthetic Go
        // `package:*` targets, check the owning package directory for test paths.
        if is_excluded_cycle_path(source_file) {
            continue;
        }
        if let Some(go_dir) = normalize_go_package_target(target_file) {
            if dc_glob::is_test_path(&format!("{go_dir}/pkg.go")) {
                continue;
            }
        } else if is_excluded_cycle_path(target_file) {
            continue;
        }

        let source_sub = match config {
            Some(cfg) => cfg.resolve_subsystem(source_file),
            None => infer_subsystem(source_file),
        };
        let target_sub = match config {
            Some(cfg) => cfg.resolve_subsystem(target_file),
            None => infer_subsystem(target_file),
        };
        subsystems_seen.insert(source_sub.clone());
        subsystems_seen.insert(target_sub.clone());

        if source_sub == target_sub {
            continue;
        }

        let sub_edge = SubsystemEdge {
            source_subsystem: source_sub,
            target_subsystem: target_sub,
            source_file: source_file.to_string(),
            target_file: target_file.to_string(),
            source_symbol: edge.source_symbol.clone(),
            target_symbol: edge.target_symbol.clone(),
            edge_kind: edge_kind_label(edge.edge_kind).to_string(),
            confidence_millis: conf_millis,
        };
        deduped.entry(sub_edge).or_insert(edge.edge_kind);
    }

    let result: Vec<(EdgeKind, SubsystemEdge)> = deduped
        .into_iter()
        .map(|(edge, kind)| (kind, edge))
        .collect();
    (subsystems_seen, result)
}

/// Run subsystem cycle detection and optional boundary rule evaluation.
///
/// Pure function: no filesystem or git I/O.
pub fn analyze_architecture(
    edges: &[ResolvedEdge],
    config: Option<&BoundaryConfig>,
    min_confidence: f32,
    cycle_cap: usize,
) -> ArchAnalysis {
    let (subsystems_seen, cross_edges) =
        collect_cross_subsystem_edges(edges, config, min_confidence);

    let mut index_of: BTreeMap<&str, u32> = BTreeMap::new();
    let mut names: Vec<&str> = Vec::new();
    let mut pairs: BTreeSet<(u32, u32)> = BTreeSet::new();
    let mut edges_by_pair: BTreeMap<(&str, &str), Vec<SubsystemEdge>> = BTreeMap::new();

    for (_, sub_edge) in &cross_edges {
        let s = sub_edge.source_subsystem.as_str();
        let t = sub_edge.target_subsystem.as_str();
        let s_idx = match index_of.get(s) {
            Some(existing) => *existing,
            None => {
                let next = names.len() as u32;
                names.push(s);
                index_of.insert(s, next);
                next
            }
        };
        let t_idx = match index_of.get(t) {
            Some(existing) => *existing,
            None => {
                let next = names.len() as u32;
                names.push(t);
                index_of.insert(t, next);
                next
            }
        };
        pairs.insert((s_idx, t_idx));
        edges_by_pair
            .entry((s, t))
            .or_default()
            .push(sub_edge.clone());
    }

    let mut adjacency: Vec<Vec<u32>> = vec![Vec::new(); names.len()];
    for (s, t) in &pairs {
        adjacency[*s as usize].push(*t);
    }

    let mut components: Vec<Vec<String>> = strongly_connected_components(&adjacency)
        .into_iter()
        .filter(|component| component.len() >= 2)
        .map(|component| {
            let mut members: Vec<String> = component
                .into_iter()
                .map(|index| names[index as usize].to_string())
                .collect();
            members.sort();
            members
        })
        .collect();

    // Smallest cycles first, tie-broken lexicographically by member list.
    components.sort_by(|left, right| left.len().cmp(&right.len()).then_with(|| left.cmp(right)));

    let subsystem_cycles_total = components.len();
    let subsystem_cycles: Vec<SubsystemCycle> = components
        .into_iter()
        .take(cycle_cap)
        .map(|members| {
            let member_set: BTreeSet<&str> = members.iter().map(String::as_str).collect();
            let mut cycle_edges: Vec<SubsystemEdge> = Vec::new();
            for ((s, t), list) in &edges_by_pair {
                if member_set.contains(s) && member_set.contains(t) {
                    cycle_edges.extend(list.iter().cloned());
                }
            }
            cycle_edges.sort();
            let edge_count = cycle_edges.len();
            cycle_edges.truncate(SUBSYSTEM_CYCLE_EDGE_CAP);
            SubsystemCycle {
                length: members.len(),
                subsystems: members,
                edge_count,
                edges: cycle_edges,
            }
        })
        .collect();

    let mut boundary_violations: Vec<BoundaryViolation> = Vec::new();
    if let Some(cfg) = config {
        for (kind, sub_edge) in &cross_edges {
            if let Some((rule, violation_action)) = cfg.check_rule_violation(
                &sub_edge.source_subsystem,
                &sub_edge.target_subsystem,
                *kind,
            ) {
                boundary_violations.push(BoundaryViolation {
                    rule_from: rule.from.clone(),
                    rule_to: rule.to.clone(),
                    action: violation_action.to_string(),
                    reason: rule.reason.clone(),
                    edge: sub_edge.clone(),
                });
            }
        }
    }
    boundary_violations.sort();

    let max_cycles = config.and_then(BoundaryConfig::effective_max_cycles);
    let budget_exceeded = max_cycles.is_some_and(|cap| subsystem_cycles_total > cap);

    ArchAnalysis {
        subsystems_analyzed: subsystems_seen.len(),
        cross_subsystem_edges_total: cross_edges.len(),
        cross_subsystem_pairs: pairs.len(),
        subsystem_cycles,
        subsystem_cycles_total,
        boundary_violations_total: boundary_violations.len(),
        boundary_violations,
        max_cycles,
        budget_exceeded,
    }
}

/// Diff two generations' architectural state (baseline vs current).
///
/// Pure function of two edge slices and optional boundary config.
pub fn diff_architecture(
    baseline_edges: &[ResolvedEdge],
    current_edges: &[ResolvedEdge],
    config: Option<&BoundaryConfig>,
    min_confidence: f32,
    edge_cap: usize,
) -> ArchDiff {
    let baseline = analyze_architecture(baseline_edges, config, min_confidence, usize::MAX);
    let current = analyze_architecture(current_edges, config, min_confidence, usize::MAX);

    let baseline_cycle_keys: BTreeSet<&[String]> = baseline
        .subsystem_cycles
        .iter()
        .map(|c| c.subsystems.as_slice())
        .collect();
    let current_cycle_keys: BTreeSet<&[String]> = current
        .subsystem_cycles
        .iter()
        .map(|c| c.subsystems.as_slice())
        .collect();

    let new_cycles: Vec<SubsystemCycle> = current
        .subsystem_cycles
        .iter()
        .filter(|c| !baseline_cycle_keys.contains(c.subsystems.as_slice()))
        .cloned()
        .collect();
    let resolved_cycles: Vec<SubsystemCycle> = baseline
        .subsystem_cycles
        .iter()
        .filter(|c| !current_cycle_keys.contains(c.subsystems.as_slice()))
        .cloned()
        .collect();

    let baseline_violations: BTreeSet<&BoundaryViolation> =
        baseline.boundary_violations.iter().collect();
    let current_violations: BTreeSet<&BoundaryViolation> =
        current.boundary_violations.iter().collect();

    let new_violations: Vec<BoundaryViolation> = current
        .boundary_violations
        .iter()
        .filter(|v| !baseline_violations.contains(v))
        .cloned()
        .collect();
    let resolved_violations: Vec<BoundaryViolation> = baseline
        .boundary_violations
        .iter()
        .filter(|v| !current_violations.contains(v))
        .cloned()
        .collect();

    let (_, base_cross) = collect_cross_subsystem_edges(baseline_edges, config, min_confidence);
    let (_, curr_cross) = collect_cross_subsystem_edges(current_edges, config, min_confidence);

    let base_edge_set: BTreeSet<SubsystemEdge> = base_cross.into_iter().map(|(_, e)| e).collect();
    let curr_edge_set: BTreeSet<SubsystemEdge> = curr_cross.into_iter().map(|(_, e)| e).collect();

    let mut added: Vec<SubsystemEdge> = curr_edge_set.difference(&base_edge_set).cloned().collect();
    let mut removed: Vec<SubsystemEdge> =
        base_edge_set.difference(&curr_edge_set).cloned().collect();

    let added_total = added.len();
    let removed_total = removed.len();
    added.truncate(edge_cap);
    removed.truncate(edge_cap);

    ArchDiff {
        new_cycles,
        resolved_cycles,
        new_violations,
        resolved_violations,
        added_cross_subsystem_edges: added,
        removed_cross_subsystem_edges: removed,
        added_cross_subsystem_edges_total: added_total,
        removed_cross_subsystem_edges_total: removed_total,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use devmap_extract::model::Confidence;

    fn edge(source_file: &str, target_file: &str, kind: EdgeKind, confidence: f32) -> ResolvedEdge {
        ResolvedEdge {
            source_file: source_file.to_string(),
            target_file: target_file.to_string(),
            source_symbol: format!("{source_file}::src"),
            target_symbol: format!("{target_file}::dst"),
            edge_kind: kind,
            confidence: Confidence(confidence),
            resolution: None,
            details: None,
            evidence: None,
            access_mode: None,
        }
    }

    #[test]
    fn module_barrels_are_detected_across_languages_and_separators() {
        assert!(is_module_barrel("pkg/__init__.py"));
        assert!(is_module_barrel("pkg\\__init__.py"));
        assert!(is_module_barrel("rust/foo/src/lib.rs"));
        assert!(is_module_barrel("rust/foo/src/sub/mod.rs"));
        assert!(is_module_barrel("web/components/index.ts"));
        assert!(!is_module_barrel("rust/foo/src/main.rs"));
        assert!(!is_module_barrel("web/components/app.ts"));
    }

    #[test]
    fn go_package_targets_map_to_owning_directory() {
        assert_eq!(
            normalize_go_package_target("package:backend/go_orchestrator/dc/dc"),
            Some("backend/go_orchestrator/dc")
        );
        assert_eq!(
            normalize_go_package_target("package:internal/svc/svc"),
            Some("internal/svc")
        );
        assert_eq!(normalize_go_package_target("package:/main"), Some("."));
        assert_eq!(normalize_go_package_target("pkg/a.go"), None);
    }

    #[test]
    fn go_synthetic_package_imports_form_detectable_cycles() {
        let edges = vec![
            edge(
                "backend/pkg_a/a.go",
                "package:backend/pkg_b/pkg_b",
                EdgeKind::Imports,
                1.0,
            ),
            edge(
                "backend/pkg_b/b.go",
                "package:backend/pkg_a/pkg_a",
                EdgeKind::Imports,
                1.0,
            ),
        ];
        let analysis = analyze_architecture(&edges, None, DEFAULT_SUBSYSTEM_MIN_CONFIDENCE, 30);
        assert_eq!(analysis.subsystem_cycles_total, 1);
        assert_eq!(
            analysis.subsystem_cycles[0].subsystems,
            vec!["backend/pkg_a", "backend/pkg_b"]
        );
        assert_eq!(analysis.subsystem_cycles[0].edge_count, 2);
    }

    #[test]
    fn subsystem_cycles_aggregate_all_four_kinds_and_filter_low_confidence() {
        let edges = vec![
            // High-confidence cycle: a -> b (Calls), b -> c (Implements), c -> a (Extends)
            edge("rust/a/src/f.rs", "rust/b/src/g.rs", EdgeKind::Calls, 0.95),
            edge(
                "rust/b/src/g.rs",
                "rust/c/src/h.rs",
                EdgeKind::Implements,
                0.9,
            ),
            edge("rust/c/src/h.rs", "rust/a/src/f.rs", EdgeKind::Extends, 1.0),
            // Low-confidence cycle between d and e must be ignored at >= 0.9
            edge("rust/d/src/x.rs", "rust/e/src/y.rs", EdgeKind::Calls, 0.5),
            edge("rust/e/src/y.rs", "rust/d/src/x.rs", EdgeKind::Calls, 0.5),
            // Test files and barrel files must be ignored
            edge(
                "rust/t1/tests/a.rs",
                "rust/t2/src/b.rs",
                EdgeKind::Imports,
                1.0,
            ),
            edge(
                "rust/t2/src/b.rs",
                "rust/t1/tests/a.rs",
                EdgeKind::Imports,
                1.0,
            ),
            edge(
                "rust/b1/src/lib.rs",
                "rust/b2/src/mod.rs",
                EdgeKind::Imports,
                1.0,
            ),
            edge(
                "rust/b2/src/mod.rs",
                "rust/b1/src/lib.rs",
                EdgeKind::Imports,
                1.0,
            ),
        ];
        let analysis = analyze_architecture(&edges, None, DEFAULT_SUBSYSTEM_MIN_CONFIDENCE, 30);
        assert_eq!(analysis.subsystem_cycles_total, 1);
        assert_eq!(
            analysis.subsystem_cycles[0].subsystems,
            vec!["rust/a/src", "rust/b/src", "rust/c/src"]
        );
    }

    #[test]
    fn boundary_rules_flag_deny_and_allow_violations_across_all_edge_kinds() {
        let toml = r#"
            max_cycles = 0

            [[subsystems]]
            name = "domain"
            globs = ["src/domain/*"]

            [[subsystems]]
            name = "infra"
            globs = ["src/infra/*"]

            [[subsystems]]
            name = "api"
            globs = ["src/api/*"]

            [[rules]]
            from = "domain"
            to = "infra"
            action = "deny"
            reason = "domain must not depend on infra"

            [[rules]]
            from = "api"
            to = "domain"
            action = "allow"
        "#;
        let cfg = BoundaryConfig::from_toml(toml).unwrap();
        let edges = vec![
            edge("src/domain/a.rs", "src/infra/db.rs", EdgeKind::Imports, 1.0),
            edge("src/domain/b.rs", "src/infra/db.rs", EdgeKind::Calls, 0.95),
            edge(
                "src/domain/c.rs",
                "src/infra/db.rs",
                EdgeKind::Implements,
                0.9,
            ),
            edge("src/domain/d.rs", "src/infra/db.rs", EdgeKind::Extends, 1.0),
            // Allowed: api -> domain
            edge(
                "src/api/handler.rs",
                "src/domain/a.rs",
                EdgeKind::Calls,
                1.0,
            ),
            // Forbidden by allow-list: api -> infra
            edge(
                "src/api/handler.rs",
                "src/infra/db.rs",
                EdgeKind::Calls,
                1.0,
            ),
        ];
        let analysis = analyze_architecture(&edges, Some(&cfg), 0.9, 30);
        assert_eq!(analysis.boundary_violations_total, 5);
        assert!(!analysis.passed());
        let kinds: BTreeSet<&str> = analysis
            .boundary_violations
            .iter()
            .map(|v| v.edge.edge_kind.as_str())
            .collect();
        assert_eq!(
            kinds,
            BTreeSet::from(["imports", "calls", "implements", "extends"])
        );
    }

    #[test]
    fn diff_architecture_detects_new_and_resolved_cycles_and_edges() {
        let base = vec![edge(
            "rust/a/src/a.rs",
            "rust/b/src/b.rs",
            EdgeKind::Calls,
            1.0,
        )];
        let curr = vec![
            edge("rust/a/src/a.rs", "rust/b/src/b.rs", EdgeKind::Calls, 1.0),
            edge("rust/b/src/b.rs", "rust/a/src/a.rs", EdgeKind::Imports, 1.0),
        ];
        let diff = diff_architecture(&base, &curr, None, 0.9, 50);
        assert_eq!(diff.new_cycles.len(), 1);
        assert_eq!(
            diff.new_cycles[0].subsystems,
            vec!["rust/a/src", "rust/b/src"]
        );
        assert!(diff.resolved_cycles.is_empty());
        assert_eq!(diff.added_cross_subsystem_edges_total, 1);
        assert_eq!(diff.removed_cross_subsystem_edges_total, 0);
    }
}
