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
use std::fmt;
use std::path::Path;
use std::str::FromStr;

use devmap_extract::model::{confidence_millis, EdgeKind};
use devmap_resolve::model::ResolvedEdge;
use serde::{Deserialize, Serialize};

use crate::dead_clusters::strongly_connected_components;

/// Default minimum edge confidence for subsystem cycle and boundary checks.
pub const DEFAULT_SUBSYSTEM_MIN_CONFIDENCE: f32 = 0.9;

/// Rule action / source label for heuristic default layer-direction violations
/// when no explicit `[[rules]]` exist in `.devcouncil/boundaries.toml`.
pub const DEFAULT_LAYER_DIRECTION_ACTION: &str = "default_layer_direction";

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
        EdgeKind::Imports
            | EdgeKind::Calls
            | EdgeKind::Implements
            | EdgeKind::Extends
            | EdgeKind::WiredTo
    )
}

/// Lowercase canonical label for an architectural edge kind.
pub fn edge_kind_label(kind: EdgeKind) -> &'static str {
    match kind {
        EdgeKind::Imports => "imports",
        EdgeKind::Calls => "calls",
        EdgeKind::Implements => "implements",
        EdgeKind::Extends => "extends",
        EdgeKind::WiredTo => "wired_to",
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
        "wired_to" | "wiredto" | "wired-to" => Ok(EdgeKind::WiredTo),
        other => anyhow::bail!(
            "unknown architectural edge kind {other:?}; expected one of imports, calls, implements, extends, wired_to"
        ),
    }
}

/// Resolution granularity for automatic subsystem grouping when no
/// `.devcouncil/boundaries.toml` `[[subsystems]]` glob matches a path.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubsystemGranularity {
    /// Group files by longest matching non-root package root (from
    /// `generation_packages`), falling back to parent directory.
    #[default]
    Package,
    /// Group files by immediate parent directory (or owning Go package dir).
    Directory,
    /// Group files by inferred architectural layer (`ui`, `cli`, `api`,
    /// `service`, `core`, `data`, `infra`, `tests`, `other`).
    Layer,
}

impl SubsystemGranularity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Package => "package",
            Self::Directory => "directory",
            Self::Layer => "layer",
        }
    }
}

impl fmt::Display for SubsystemGranularity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SubsystemGranularity {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "package" => Ok(Self::Package),
            "directory" => Ok(Self::Directory),
            "layer" => Ok(Self::Layer),
            other => Err(format!(
                "invalid granularity {other:?}; expected one of package, directory, layer"
            )),
        }
    }
}

/// Deterministic architectural layer name and ordering rank for a subsystem.
///
/// Lower rank sits closer to external entry points (`ui`/`cli`/`api`); higher
/// rank sits closer to storage, infrastructure, or tests.
pub fn infer_layer(subsystem_id: &str, file_paths: &[&str]) -> (&'static str, i32) {
    let lower_area = format!("/{}/", subsystem_id.replace('\\', "/").to_ascii_lowercase());
    let has_seg = |needle: &str| lower_area.contains(needle);

    if has_seg("/test/")
        || has_seg("/tests/")
        || has_seg("/__tests__/")
        || has_seg("/spec/")
        || has_seg("/specs/")
        || has_seg("/testdata/")
        || has_seg("/fixtures/")
        || has_seg("/benchmarks/")
        || (!file_paths.is_empty() && file_paths.iter().all(|p| is_layer_test_path(p)))
    {
        return ("tests", 6);
    }
    if has_seg("/ui/")
        || has_seg("/web/")
        || has_seg("/frontend/")
        || has_seg("/components/")
        || has_seg("/pages/")
        || has_seg("/views/")
        || has_seg("/app/")
    {
        return ("ui", 0);
    }
    if has_seg("/cli/")
        || has_seg("/cmd/")
        || has_seg("/commands/")
        || has_seg("/bin/")
        || lower_area.contains("-cli/")
    {
        return ("cli", 1);
    }
    if has_seg("/api/")
        || has_seg("/routes/")
        || has_seg("/handlers/")
        || has_seg("/controllers/")
        || has_seg("/endpoints/")
        || has_seg("/rpc/")
        || has_seg("/http/")
        || has_seg("/serve/")
        || has_seg("/server/")
        || lower_area.contains("-serve/")
    {
        return ("api", 2);
    }
    if has_seg("/service/")
        || has_seg("/services/")
        || has_seg("/query/")
        || has_seg("/engine/")
        || has_seg("/workflow/")
        || has_seg("/workflows/")
        || lower_area.contains("-query/")
    {
        return ("service", 3);
    }
    if has_seg("/store/")
        || has_seg("/storage/")
        || has_seg("/db/")
        || has_seg("/database/")
        || has_seg("/repo/")
        || has_seg("/repositories/")
        || has_seg("/models/")
        || has_seg("/schema/")
        || has_seg("/migrations/")
        || lower_area.contains("-store/")
    {
        return ("data", 4);
    }
    if has_seg("/infra/")
        || has_seg("/scripts/")
        || has_seg("/tools/")
        || has_seg("/config/")
        || has_seg("/deploy/")
        || has_seg("/ci/")
        || has_seg("/docs/")
        || has_seg("/vendor/")
    {
        return ("infra", 5);
    }
    if has_seg("/core/")
        || has_seg("/domain/")
        || has_seg("/lib/")
        || has_seg("/src/")
        || has_seg("/pkg/")
        || has_seg("/internal/")
        || has_seg("/extract/")
        || has_seg("/resolve/")
        || has_seg("/analyze/")
        || lower_area.contains("-extract/")
        || lower_area.contains("-resolve/")
        || lower_area.contains("-analyze/")
    {
        return ("core", 3);
    }
    ("other", 7)
}

/// Deterministic layer rank for a known layer name.
pub fn layer_rank(layer_name: &str) -> i32 {
    match layer_name {
        "ui" => 0,
        "cli" => 1,
        "api" => 2,
        "service" | "core" => 3,
        "data" => 4,
        "infra" => 5,
        "tests" => 6,
        _ => 7,
    }
}

fn is_layer_test_path(path: &str) -> bool {
    let lower = path.replace('\\', "/").to_ascii_lowercase();
    lower.contains("/test/")
        || lower.contains("/tests/")
        || lower.contains("__tests__")
        || lower.ends_with("_test.rs")
        || lower.ends_with("_test.go")
        || lower.ends_with("_test.py")
        || lower.ends_with(".test.ts")
        || lower.ends_with(".test.tsx")
        || lower.ends_with(".test.js")
        || lower.ends_with(".spec.ts")
        || lower.ends_with(".spec.js")
        || Path::new(&lower)
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| name.starts_with("test_"))
}

/// Pure, in-memory architectural metadata supplied to
/// [`analyze_architecture_with_context`] and [`diff_architecture_with_context`]
/// without coupling `devmap-analyze` to SQLite or filesystem I/O.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchContext {
    /// Subsystem grouping granularity when no explicit `[[subsystems]]` glob
    /// matches. Defaults to [`SubsystemGranularity::Package`].
    pub granularity: SubsystemGranularity,
    /// Non-root package root directories (e.g. from `generation_packages` where
    /// `is_root == 0`). Used for longest-prefix matching in `package` mode.
    pub package_roots: Vec<String>,
    /// Optional map of subsystem/directory ID -> architectural layer name.
    pub subsystem_layers: BTreeMap<String, String>,
    /// Optional map of layer name -> rank (e.g. from `generation_layers`).
    /// Layers not present here fall back to [`layer_rank`].
    pub layer_ranks: BTreeMap<String, i32>,
    /// Whether default layer-direction checks run when no explicit `[[rules]]`
    /// exist in `.devcouncil/boundaries.toml`. Defaults to `true`.
    pub default_layer_checks: bool,
}

impl Default for ArchContext {
    fn default() -> Self {
        Self {
            granularity: SubsystemGranularity::Package,
            package_roots: Vec::new(),
            subsystem_layers: BTreeMap::new(),
            layer_ranks: BTreeMap::new(),
            default_layer_checks: true,
        }
    }
}

impl ArchContext {
    /// Look up the effective rank for a layer name, consulting `layer_ranks`
    /// first and falling back to [`layer_rank`].
    pub fn rank_of(&self, layer_name: &str) -> i32 {
        self.layer_ranks
            .get(layer_name)
            .copied()
            .unwrap_or_else(|| layer_rank(layer_name))
    }

    fn normalized_package_roots(&self) -> Vec<String> {
        let mut roots: Vec<String> = self
            .package_roots
            .iter()
            .map(|r| normalize_path(r))
            .filter(|r| !r.is_empty() && r != ".")
            .collect();
        roots.sort();
        roots.dedup();
        roots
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
    #[serde(default)]
    pub granularity: Option<SubsystemGranularity>,
    #[serde(default)]
    pub default_layer_checks: Option<bool>,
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

    /// Match `path` against declared `[[subsystems]]` globs only, returning
    /// `None` if no declared glob matches.
    pub fn match_declared_subsystem(&self, path: &str) -> Option<String> {
        let candidate = match normalize_go_package_target(path) {
            Some(dir) => normalize_dir(dir),
            None => normalize_path(path),
        };
        for sub in &self.subsystems {
            for glob in &sub.globs {
                if dc_glob::matches(glob, &candidate) {
                    return Some(sub.name.clone());
                }
                // For synthetic Go package targets like `package:internal/svc/svc`
                // normalized to `internal/svc`, also match globs written with a
                // trailing `/*` (e.g. `internal/svc/*`).
                if normalize_go_package_target(path).is_some()
                    && dc_glob::matches(glob, &format!("{candidate}/_pkg"))
                {
                    return Some(sub.name.clone());
                }
            }
        }
        None
    }

    /// Resolve a repo-relative path (or synthetic Go `package:*` target) to its
    /// subsystem name using declared globs first, falling back to automatic
    /// inference when no glob matches.
    pub fn resolve_subsystem(&self, path: &str) -> String {
        self.match_declared_subsystem(path)
            .unwrap_or_else(|| infer_subsystem(path))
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

/// Find the longest matching non-root package root for `path` (normalized on
/// `/` segment boundaries).
fn longest_package_root<'a>(path: &str, package_roots: &'a [String]) -> Option<&'a str> {
    let candidate = match normalize_go_package_target(path) {
        Some(dir) => normalize_dir(dir),
        None => normalize_path(path),
    };
    if candidate.is_empty() || candidate == "." {
        return None;
    }
    let mut best: Option<&str> = None;
    for root in package_roots {
        if root.is_empty() || root == "." {
            continue;
        }
        let matches = candidate == *root
            || (candidate.len() > root.len()
                && candidate.starts_with(root.as_str())
                && candidate.as_bytes()[root.len()] == b'/');
        if matches {
            let is_better = match best {
                None => true,
                Some(prev) => {
                    root.len() > prev.len() || (root.len() == prev.len() && root.as_str() < prev)
                }
            };
            if is_better {
                best = Some(root.as_str());
            }
        }
    }
    best
}

/// Resolve the architectural layer name for a subsystem (and optional backing
/// file path) using `context.subsystem_layers` and [`infer_layer`].
fn resolve_layer_for_subsystem<'a>(
    subsystem: &'a str,
    file_path: Option<&str>,
    context: &'a ArchContext,
) -> &'a str {
    if let Some(layer) = context.subsystem_layers.get(subsystem) {
        return layer.as_str();
    }
    let inferred = infer_layer(subsystem, &[]).0;
    if inferred != "other" {
        return inferred;
    }
    if let Some(path) = file_path {
        let dir_sub = infer_subsystem(path);
        if let Some(layer) = context.subsystem_layers.get(&dir_sub) {
            return layer.as_str();
        }
        return infer_layer(&dir_sub, &[]).0;
    }
    inferred
}

/// Resolve a repo-relative path (or synthetic Go `package:*` target) to its
/// subsystem identifier under the active config, granularity, and package/layer
/// context.
///
/// Declared `[[subsystems]]` globs in `config` always take precedence.
pub fn resolve_subsystem_with_context(
    path: &str,
    config: Option<&BoundaryConfig>,
    context: &ArchContext,
    normalized_package_roots: &[String],
) -> String {
    if let Some(declared) = config.and_then(|cfg| cfg.match_declared_subsystem(path)) {
        return declared;
    }
    match context.granularity {
        SubsystemGranularity::Package => longest_package_root(path, normalized_package_roots)
            .map(ToString::to_string)
            .unwrap_or_else(|| infer_subsystem(path)),
        SubsystemGranularity::Directory => infer_subsystem(path),
        SubsystemGranularity::Layer => {
            let dir_sub = infer_subsystem(path);
            if let Some(layer) = context.subsystem_layers.get(&dir_sub) {
                return layer.clone();
            }
            if let Some(pkg_root) = longest_package_root(path, normalized_package_roots) {
                if let Some(layer) = context.subsystem_layers.get(pkg_root) {
                    return layer.clone();
                }
                let pkg_layer = infer_layer(pkg_root, &[]).0;
                if pkg_layer != "other" {
                    return pkg_layer.to_string();
                }
            }
            infer_layer(&dir_sub, &[]).0.to_string()
        }
    }
}

fn is_deeper_layer(layer: &str) -> bool {
    matches!(layer, "data" | "core" | "service" | "infra")
}

fn is_entry_layer(layer: &str) -> bool {
    matches!(layer, "ui" | "cli" | "api")
}

/// Check a cross-subsystem edge against the default layer-direction rule:
/// deeper layers (`data`, `core`, `service`, `infra`) must not depend on
/// strictly lower-rank entry layers (`ui`, `cli`, `api`). Excludes `tests`
/// and `other`.
fn check_default_layer_direction(
    sub_edge: &SubsystemEdge,
    context: &ArchContext,
) -> Option<BoundaryViolation> {
    let (source_layer, target_layer) = if context.granularity == SubsystemGranularity::Layer {
        (
            sub_edge.source_subsystem.as_str(),
            sub_edge.target_subsystem.as_str(),
        )
    } else {
        (
            resolve_layer_for_subsystem(
                &sub_edge.source_subsystem,
                Some(&sub_edge.source_file),
                context,
            ),
            resolve_layer_for_subsystem(
                &sub_edge.target_subsystem,
                Some(&sub_edge.target_file),
                context,
            ),
        )
    };

    if matches!(source_layer, "tests" | "other") || matches!(target_layer, "tests" | "other") {
        return None;
    }
    if !(is_deeper_layer(source_layer) && is_entry_layer(target_layer)) {
        return None;
    }

    let source_rank = context.rank_of(source_layer);
    let target_rank = context.rank_of(target_layer);
    if source_rank <= target_rank {
        return None;
    }

    Some(BoundaryViolation {
        rule_from: source_layer.to_string(),
        rule_to: target_layer.to_string(),
        action: DEFAULT_LAYER_DIRECTION_ACTION.to_string(),
        reason: Some(format!(
            "default layer check: deeper layer `{source_layer}` (rank {source_rank}) depends on entry layer `{target_layer}` (rank {target_rank})"
        )),
        edge: sub_edge.clone(),
    })
}

/// Extract deterministic, filtered, high-confidence cross-subsystem edges from
/// an iterator of [`devmap_resolve::interned::EdgeRef`] values.
fn collect_cross_subsystem_edges_iter<'a, I>(
    edges: I,
    config: Option<&BoundaryConfig>,
    min_confidence: f32,
    context: &ArchContext,
) -> (BTreeSet<String>, Vec<(EdgeKind, SubsystemEdge)>)
where
    I: IntoIterator<Item = devmap_resolve::interned::EdgeRef<'a>>,
{
    let floor_millis = confidence_millis(min_confidence);
    let normalized_roots = context.normalized_package_roots();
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
        let source_file = edge.source_file;
        let target_file = edge.target_file;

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

        let source_sub =
            resolve_subsystem_with_context(source_file, config, context, &normalized_roots);
        let target_sub =
            resolve_subsystem_with_context(target_file, config, context, &normalized_roots);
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
            source_symbol: edge.source_symbol.to_string(),
            target_symbol: edge.target_symbol.to_string(),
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

fn collect_cross_subsystem_edges(
    edges: &[ResolvedEdge],
    config: Option<&BoundaryConfig>,
    min_confidence: f32,
    context: &ArchContext,
) -> (BTreeSet<String>, Vec<(EdgeKind, SubsystemEdge)>) {
    collect_cross_subsystem_edges_iter(
        edges
            .iter()
            .map(devmap_resolve::interned::EdgeRef::from_resolved),
        config,
        min_confidence,
        context,
    )
}

/// Run subsystem cycle detection and optional boundary rule evaluation with
/// default [`ArchContext`].
///
/// Pure function: no filesystem or git I/O.
pub fn analyze_architecture(
    edges: &[ResolvedEdge],
    config: Option<&BoundaryConfig>,
    min_confidence: f32,
    item_cap: usize,
) -> ArchAnalysis {
    let mut ctx = ArchContext::default();
    if let Some(cfg) = config {
        if let Some(g) = cfg.defaults.granularity {
            ctx.granularity = g;
        }
        if let Some(enabled) = cfg.defaults.default_layer_checks {
            ctx.default_layer_checks = enabled;
        }
    }
    analyze_architecture_with_context(edges, config, min_confidence, item_cap, &ctx)
}

/// Run subsystem cycle detection and boundary/default-layer evaluation using
/// explicit package-root, subsystem-layer, and layer-rank context.
///
/// Pure function: no filesystem or git I/O.
pub fn analyze_architecture_with_context(
    edges: &[ResolvedEdge],
    config: Option<&BoundaryConfig>,
    min_confidence: f32,
    item_cap: usize,
    context: &ArchContext,
) -> ArchAnalysis {
    analyze_architecture_with_context_iter(
        edges
            .iter()
            .map(devmap_resolve::interned::EdgeRef::from_resolved),
        config,
        min_confidence,
        item_cap,
        context,
    )
}

/// [`ResolutionView`]-generic variant of [`analyze_architecture_with_context`].
pub fn analyze_architecture_with_context_view<R: devmap_resolve::interned::ResolutionView>(
    resolution: &R,
    config: Option<&BoundaryConfig>,
    min_confidence: f32,
    item_cap: usize,
    context: &ArchContext,
) -> ArchAnalysis {
    analyze_architecture_with_context_iter(
        resolution.edges_iter(),
        config,
        min_confidence,
        item_cap,
        context,
    )
}

fn analyze_architecture_with_context_iter<'a, I>(
    edges: I,
    config: Option<&BoundaryConfig>,
    min_confidence: f32,
    item_cap: usize,
    context: &ArchContext,
) -> ArchAnalysis
where
    I: IntoIterator<Item = devmap_resolve::interned::EdgeRef<'a>>,
{
    let (subsystems_seen, cross_edges) =
        collect_cross_subsystem_edges_iter(edges, config, min_confidence, context);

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
        .take(item_cap)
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
    let has_explicit_rules = config.is_some_and(|cfg| !cfg.rules.is_empty());
    if has_explicit_rules {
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
    } else {
        let default_checks_enabled = config
            .and_then(|cfg| cfg.defaults.default_layer_checks)
            .unwrap_or(context.default_layer_checks);
        if default_checks_enabled {
            for (_, sub_edge) in &cross_edges {
                if let Some(violation) = check_default_layer_direction(sub_edge, context) {
                    boundary_violations.push(violation);
                }
            }
        }
    }
    boundary_violations.sort();
    let boundary_violations_total = boundary_violations.len();
    boundary_violations.truncate(item_cap);

    let max_cycles = config.and_then(BoundaryConfig::effective_max_cycles);
    let budget_exceeded = max_cycles.is_some_and(|cap| subsystem_cycles_total > cap);

    ArchAnalysis {
        subsystems_analyzed: subsystems_seen.len(),
        cross_subsystem_edges_total: cross_edges.len(),
        cross_subsystem_pairs: pairs.len(),
        subsystem_cycles,
        subsystem_cycles_total,
        boundary_violations_total,
        boundary_violations,
        max_cycles,
        budget_exceeded,
    }
}

/// Diff two generations' architectural state (baseline vs current) using
/// default [`ArchContext`].
///
/// Pure function of two edge slices and optional boundary config.
pub fn diff_architecture(
    baseline_edges: &[ResolvedEdge],
    current_edges: &[ResolvedEdge],
    config: Option<&BoundaryConfig>,
    min_confidence: f32,
    edge_cap: usize,
) -> ArchDiff {
    let mut ctx = ArchContext::default();
    if let Some(cfg) = config {
        if let Some(g) = cfg.defaults.granularity {
            ctx.granularity = g;
        }
        if let Some(enabled) = cfg.defaults.default_layer_checks {
            ctx.default_layer_checks = enabled;
        }
    }
    diff_architecture_with_context(
        baseline_edges,
        current_edges,
        config,
        min_confidence,
        edge_cap,
        &ctx,
        &ctx,
    )
}

/// Diff two generations' architectural state (baseline vs current) with
/// explicit per-generation [`ArchContext`].
///
/// Pure function of two edge slices, optional boundary config, and contexts.
pub fn diff_architecture_with_context(
    baseline_edges: &[ResolvedEdge],
    current_edges: &[ResolvedEdge],
    config: Option<&BoundaryConfig>,
    min_confidence: f32,
    edge_cap: usize,
    baseline_context: &ArchContext,
    current_context: &ArchContext,
) -> ArchDiff {
    let baseline = analyze_architecture_with_context(
        baseline_edges,
        config,
        min_confidence,
        usize::MAX,
        baseline_context,
    );
    let current = analyze_architecture_with_context(
        current_edges,
        config,
        min_confidence,
        usize::MAX,
        current_context,
    );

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

    let (_, base_cross) =
        collect_cross_subsystem_edges(baseline_edges, config, min_confidence, baseline_context);
    let (_, curr_cross) =
        collect_cross_subsystem_edges(current_edges, config, min_confidence, current_context);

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

    #[test]
    fn package_directory_and_layer_granularity_modes() {
        // Intra-crate cycle between `rust/devmap-store/src/a.rs` and
        // `rust/devmap-store/src/db/b.rs`, plus cross-crate call to `rust/devmap-cli/src/main.rs`.
        let edges = vec![
            edge(
                "rust/devmap-store/src/a.rs",
                "rust/devmap-store/src/db/b.rs",
                EdgeKind::Imports,
                1.0,
            ),
            edge(
                "rust/devmap-store/src/db/b.rs",
                "rust/devmap-store/src/a.rs",
                EdgeKind::Calls,
                1.0,
            ),
            edge(
                "rust/devmap-cli/src/main.rs",
                "rust/devmap-store/src/a.rs",
                EdgeKind::Calls,
                1.0,
            ),
        ];

        // 1. Package mode eliminates the intra-crate Rust submodule cycle.
        let pkg_ctx = ArchContext {
            granularity: SubsystemGranularity::Package,
            package_roots: vec![
                "rust/devmap-store".to_string(),
                "rust/devmap-cli".to_string(),
            ],
            ..ArchContext::default()
        };
        let pkg_res = analyze_architecture_with_context(&edges, None, 0.9, 30, &pkg_ctx);
        assert_eq!(pkg_res.subsystem_cycles_total, 0);
        assert_eq!(pkg_res.subsystems_analyzed, 2);
        assert_eq!(pkg_res.cross_subsystem_edges_total, 1);
        assert_eq!(pkg_res.boundary_violations_total, 0); // cli -> data is valid

        // 2. Directory mode reproduces the intra-crate cycle.
        let dir_ctx = ArchContext {
            granularity: SubsystemGranularity::Directory,
            package_roots: pkg_ctx.package_roots.clone(),
            ..ArchContext::default()
        };
        let dir_res = analyze_architecture_with_context(&edges, None, 0.9, 30, &dir_ctx);
        assert_eq!(dir_res.subsystem_cycles_total, 1);
        assert_eq!(
            dir_res.subsystem_cycles[0].subsystems,
            vec!["rust/devmap-store/src", "rust/devmap-store/src/db"]
        );

        // 3. Layer mode groups into `cli` and `data`.
        let layer_ctx = ArchContext {
            granularity: SubsystemGranularity::Layer,
            package_roots: pkg_ctx.package_roots.clone(),
            ..ArchContext::default()
        };
        let layer_res = analyze_architecture_with_context(&edges, None, 0.9, 30, &layer_ctx);
        assert_eq!(layer_res.subsystem_cycles_total, 0);
        assert_eq!(layer_res.subsystems_analyzed, 2);
        assert_eq!(layer_res.cross_subsystem_edges_total, 1);
    }

    #[test]
    fn package_mode_uses_longest_prefix_and_falls_back_to_infer_subsystem() {
        let ctx = ArchContext {
            granularity: SubsystemGranularity::Package,
            package_roots: vec![
                ".".to_string(),
                "rust".to_string(),
                "rust/devmap-store".to_string(),
            ],
            ..ArchContext::default()
        };
        let roots = ctx.normalized_package_roots();
        assert_eq!(
            resolve_subsystem_with_context("rust/devmap-store/src/db/write.rs", None, &ctx, &roots),
            "rust/devmap-store"
        );
        // Must not match `rust/devmap-store` as a prefix of `rust/devmap-store-extra`.
        assert_eq!(
            resolve_subsystem_with_context("rust/devmap-store-extra/src/a.rs", None, &ctx, &roots),
            "rust"
        );
        // Unmatched path falls back to infer_subsystem (parent directory).
        assert_eq!(
            resolve_subsystem_with_context("scripts/check/run.py", None, &ctx, &roots),
            "scripts/check"
        );
    }

    #[test]
    fn wired_to_edges_participate_in_cycles_rules_and_diffs() {
        assert!(is_architectural_edge_kind(EdgeKind::WiredTo));
        assert_eq!(edge_kind_label(EdgeKind::WiredTo), "wired_to");
        assert_eq!(
            parse_edge_kind_label("wired_to").unwrap(),
            EdgeKind::WiredTo
        );

        let base = vec![edge(
            "backend/go_orchestrator/dc/client.go",
            "rust/devmap-cli/src/main.rs",
            EdgeKind::WiredTo,
            0.9,
        )];
        let curr = vec![
            edge(
                "backend/go_orchestrator/dc/client.go",
                "rust/devmap-cli/src/main.rs",
                EdgeKind::WiredTo,
                0.9,
            ),
            edge(
                "rust/devmap-cli/src/main.rs",
                "backend/go_orchestrator/dc/client.go",
                EdgeKind::WiredTo,
                0.9,
            ),
        ];

        let ctx = ArchContext {
            granularity: SubsystemGranularity::Package,
            package_roots: vec![
                "backend/go_orchestrator".to_string(),
                "rust/devmap-cli".to_string(),
            ],
            ..ArchContext::default()
        };
        let diff = diff_architecture_with_context(&base, &curr, None, 0.9, 50, &ctx, &ctx);
        assert_eq!(diff.new_cycles.len(), 1);
        assert_eq!(
            diff.new_cycles[0].subsystems,
            vec!["backend/go_orchestrator", "rust/devmap-cli"]
        );
        assert_eq!(diff.added_cross_subsystem_edges_total, 1);
        assert_eq!(diff.added_cross_subsystem_edges[0].edge_kind, "wired_to");

        // Explicit boundary rule targeting `wired_to`.
        let cfg = BoundaryConfig::from_toml(
            r#"
            [[subsystems]]
            name = "go"
            globs = ["backend/go_orchestrator/**"]

            [[subsystems]]
            name = "cli"
            globs = ["rust/devmap-cli/**"]

            [[rules]]
            from = "go"
            to = "cli"
            action = "deny"
            edge_kinds = ["wired_to"]
            reason = "no direct wiring"
        "#,
        )
        .unwrap();
        let res = analyze_architecture_with_context(&base, Some(&cfg), 0.9, 30, &ctx);
        assert_eq!(res.boundary_violations_total, 1);
        assert_eq!(res.boundary_violations[0].edge.edge_kind, "wired_to");
        assert_eq!(res.boundary_violations[0].action, "deny");
    }

    #[test]
    fn default_layer_checks_flag_inversions_and_respect_exclusions_and_overrides() {
        let edges = vec![
            // Inversion: data -> api (rank 4 -> rank 2)
            edge(
                "rust/devmap-store/src/db.rs",
                "rust/devmap-serve/src/api.rs",
                EdgeKind::Calls,
                0.95,
            ),
            // Inversion via WiredTo: data -> ui (rank 4 -> rank 0)
            edge(
                "pkg/store/repo.ts",
                "pkg/ui/view.ts",
                EdgeKind::WiredTo,
                0.9,
            ),
            // Valid downward edge: api -> data (rank 2 -> rank 4)
            edge(
                "rust/devmap-serve/src/handler.rs",
                "rust/devmap-store/src/db.rs",
                EdgeKind::Calls,
                0.95,
            ),
            // Excluded `other` layer: must not trigger default layer violation
            edge("misc/alpha/a.rs", "pkg/ui/view.ts", EdgeKind::Calls, 0.95),
        ];

        // 1. Default layer checks enabled with no boundaries.toml
        let res = analyze_architecture(&edges, None, 0.9, 30);
        assert_eq!(res.boundary_violations_total, 2);
        assert!(!res.passed());
        assert!(res
            .boundary_violations
            .iter()
            .all(|v| v.action == DEFAULT_LAYER_DIRECTION_ACTION));

        // 2. Disabled via `defaults.default_layer_checks = false`
        let disabled_cfg = BoundaryConfig::from_toml(
            r#"
            [defaults]
            default_layer_checks = false
        "#,
        )
        .unwrap();
        let disabled_res = analyze_architecture(&edges, Some(&disabled_cfg), 0.9, 30);
        assert_eq!(disabled_res.boundary_violations_total, 0);
        assert!(disabled_res.passed());

        // 3. Overridden by explicit `[[rules]]`
        let explicit_cfg = BoundaryConfig::from_toml(
            r#"
            [[rules]]
            from = "nonexistent_a"
            to = "nonexistent_b"
            action = "deny"
        "#,
        )
        .unwrap();
        let explicit_res = analyze_architecture(&edges, Some(&explicit_cfg), 0.9, 30);
        assert_eq!(explicit_res.boundary_violations_total, 0);
        assert!(explicit_res.passed());
    }

    #[test]
    fn item_cap_bounds_cycles_and_violations_while_preserving_totals_and_passed() {
        let cfg = BoundaryConfig::from_toml(
            r#"
max_cycles = 1

[[subsystems]]
name = "a"
globs = ["src/a/**"]

[[subsystems]]
name = "b"
globs = ["src/b/**"]

[[subsystems]]
name = "c"
globs = ["src/c/**"]

[[subsystems]]
name = "d"
globs = ["src/d/**"]

[[rules]]
from = "a"
to = "b"
action = "deny"

[[rules]]
from = "c"
to = "d"
action = "deny"
"#,
        )
        .unwrap();

        let edges = vec![
            // Cycle 1: a <-> b (also 1 boundary violation a -> b)
            edge("src/a/x.rs", "src/b/y.rs", EdgeKind::Calls, 1.0),
            edge("src/b/y.rs", "src/a/x.rs", EdgeKind::Calls, 1.0),
            // Cycle 2: c <-> d (also 2 boundary violations c -> d)
            edge("src/c/x.rs", "src/d/y.rs", EdgeKind::Calls, 1.0),
            edge("src/c/z.rs", "src/d/y.rs", EdgeKind::Imports, 1.0),
            edge("src/d/y.rs", "src/c/x.rs", EdgeKind::Calls, 1.0),
        ];

        let capped = analyze_architecture(&edges, Some(&cfg), 0.9, 1);
        assert_eq!(capped.subsystem_cycles.len(), 1);
        assert_eq!(capped.subsystem_cycles_total, 2);
        assert!(capped.subsystem_cycles_truncated());
        assert_eq!(capped.boundary_violations.len(), 1);
        assert_eq!(capped.boundary_violations_total, 3);
        assert!(capped.budget_exceeded);
        assert!(!capped.passed());

        let uncapped = analyze_architecture(&edges, Some(&cfg), 0.9, usize::MAX);
        assert_eq!(uncapped.subsystem_cycles.len(), 2);
        assert_eq!(uncapped.boundary_violations.len(), 3);
        assert_eq!(capped.passed(), uncapped.passed());
        assert_eq!(
            capped.subsystem_cycles_total,
            uncapped.subsystem_cycles_total
        );
        assert_eq!(
            capped.boundary_violations_total,
            uncapped.boundary_violations_total
        );
    }
}
