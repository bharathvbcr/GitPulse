//! File-level unwiredness scan: source files nothing in production depends on.
//!
//! Owned by `devmap-analyze` so both persisted generations (`generations.analysis_json`)
//! and static artifacts (`code_graph.json`, `repo_map.json`) compute file unwiredness
//! from one place and never disagree.

use devmap_extract::framework_registry::{
    matches_framework_route, parse_route_root_target, RouteConvention,
};
use devmap_extract::languages::Capability;
use devmap_extract::model::{
    confidence_millis, EdgeKind, Extraction, FileLiveness, ParseOutcome, WiringKind,
};
use devmap_resolve::model::ResolvedEdge;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

/// Milliconfidence floor for the confident (`extracted`) tier.
///
/// Compared in milliconfidence rather than as `f32` because SQLite REAL cannot
/// round-trip `f32` 0.9: an edge persisted at HIGH reads back as 0.89999997,
/// so a `>= 0.9` float comparison would silently stop counting every
/// unique-global call as wiring on a store round trip while counting it
/// in-process.
const EXTRACTED_FLOOR_MILLIS: i64 = 900;

/// Confidence for a file with zero inbound authoring edges on a complete corpus.
pub const UNWIRED_DIRECT_CONFIDENCE: f32 = 0.90;
/// Confidence for a file whose authoring importers were themselves peeled as unwired.
pub const UNWIRED_PEELED_CHAIN_CONFIDENCE: f32 = 0.75;
/// Confidence for a file inside an isolated import cycle (or tail off one).
pub const UNWIRED_ISOLATED_CYCLE_CONFIDENCE: f32 = 0.60;
/// Conservative fallback confidence for legacy persisted [`UnwiredScan`] records
/// written before per-candidate confidence was stored.
pub const UNWIRED_LEGACY_CONFIDENCE: f32 = 0.50;

/// How the unwired scan proved a file has no live production wiring.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnwiredReason {
    /// File has zero inbound authoring wiring edges directly.
    DirectZeroInbound,
    /// File had inbound edges only from other unwired files (Phase 1 Kahn peeling).
    PeeledDeadChain,
    /// File sits in an isolated import cycle or tail off one (Phase 2 Tarjan SCC).
    IsolatedImportCycle,
}

impl UnwiredReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DirectZeroInbound => "direct_zero_inbound",
            Self::PeeledDeadChain => "peeled_dead_chain",
            Self::IsolatedImportCycle => "isolated_import_cycle",
        }
    }
}

/// One unwired production file with calibrated confidence and provenance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnwiredCandidate {
    pub path: String,
    pub confidence: f32,
    pub reason: UnwiredReason,
}

/// Calibrate unwired confidence from provenance reason and corpus completeness.
///
/// Partial coverage (`excluded_coverage_loss > 0` or `excluded_import_blind > 0`)
/// degrades confidence below the `0.90` extracted tier so missing importers
/// never read as high-certainty unwired findings.
pub fn calibrate_unwired_confidence(
    reason: UnwiredReason,
    excluded_coverage_loss: usize,
    excluded_import_blind: usize,
) -> f32 {
    let base = match reason {
        UnwiredReason::DirectZeroInbound => UNWIRED_DIRECT_CONFIDENCE,
        UnwiredReason::PeeledDeadChain => UNWIRED_PEELED_CHAIN_CONFIDENCE,
        UnwiredReason::IsolatedImportCycle => UNWIRED_ISOLATED_CYCLE_CONFIDENCE,
    };
    degrade_unwired_confidence(base, excluded_coverage_loss, excluded_import_blind)
}

fn degrade_unwired_confidence(
    base: f32,
    excluded_coverage_loss: usize,
    excluded_import_blind: usize,
) -> f32 {
    let mut conf = base;
    if excluded_coverage_loss > 0 {
        conf = (conf - 0.15).min(0.75);
    }
    if excluded_import_blind > 0 {
        conf = (conf - 0.10).min(0.80);
    }
    if excluded_coverage_loss > 0 && excluded_import_blind > 0 {
        conf = conf.min(0.65);
    }
    ((conf.clamp(0.30, 1.0)) * 100.0).round() / 100.0
}

/// Result of scanning a corpus for unwired source files, alongside the counts
/// of files excluded by each gate so an empty list can be distinguished from a
/// corpus the gates swallowed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UnwiredScan {
    pub paths: Vec<String>,
    /// Per-file unwired candidates with calibrated confidence and provenance.
    /// Empty on older persisted generations that only stored `paths`; use
    /// [`Self::resolved_candidates`] for backward-compatible reading.
    #[serde(default)]
    pub candidates: Vec<UnwiredCandidate>,
    /// Files dropped because their own imports were never extracted.
    #[serde(default)]
    pub excluded_coverage_loss: usize,
    /// Files dropped because **no importer could ever have been seen** — their
    /// language has no import extractor in this build.
    #[serde(default)]
    pub excluded_import_blind: usize,
    /// Paths dropped by the import-blind gate, sorted.
    #[serde(default)]
    pub excluded_import_blind_paths: Vec<String>,
    /// Files that were never in the population: prose, data, configuration,
    /// lockfiles, environment files.
    #[serde(default)]
    pub excluded_not_code: usize,
    /// How many of each kind, keyed by the reason `FileLiveness::NotCode`
    /// carries.
    #[serde(default)]
    pub excluded_not_code_reasons: BTreeMap<String, usize>,
    /// Files that are code, reached by something no import edge records: an
    /// entry root, a test, a fixture, a package marker, a tool config, an
    /// ambient declaration, a vendored or generated file.
    #[serde(default)]
    pub excluded_exempt: usize,
    /// The subset of `excluded_exempt` whose language puts the unit of use at
    /// the directory (for example, a Terraform `.tf` file).
    #[serde(default)]
    pub excluded_directory_unit: usize,
    /// Auditable exemption provenance for files exempted as framework route
    /// roots by the manifest-driven router registry, keyed by file path and
    /// naming the activating manifest and framework rule.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub framework_route_exemptions: BTreeMap<String, String>,
}

/// Coverage / exclusion counts from an [`UnwiredScan`], without duplicating the
/// candidate path list. Carried on live query responses beside
/// `unwired_candidates`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnwiredExcluded {
    #[serde(default)]
    pub excluded_coverage_loss: usize,
    #[serde(default)]
    pub excluded_import_blind: usize,
    #[serde(default)]
    pub excluded_import_blind_paths: Vec<String>,
    #[serde(default)]
    pub excluded_not_code: usize,
    #[serde(default)]
    pub excluded_not_code_reasons: BTreeMap<String, usize>,
    #[serde(default)]
    pub excluded_exempt: usize,
    #[serde(default)]
    pub excluded_directory_unit: usize,
}

impl UnwiredScan {
    /// Extract the coverage / exclusion metadata without duplicating `paths`.
    pub fn excluded(&self) -> UnwiredExcluded {
        UnwiredExcluded {
            excluded_coverage_loss: self.excluded_coverage_loss,
            excluded_import_blind: self.excluded_import_blind,
            excluded_import_blind_paths: self.excluded_import_blind_paths.clone(),
            excluded_not_code: self.excluded_not_code,
            excluded_not_code_reasons: self.excluded_not_code_reasons.clone(),
            excluded_exempt: self.excluded_exempt,
            excluded_directory_unit: self.excluded_directory_unit,
        }
    }

    /// Return per-file candidates, synthesizing conservative fallback records
    /// for legacy persisted scans that recorded `paths` without `candidates`.
    pub fn resolved_candidates(&self) -> Vec<UnwiredCandidate> {
        if !self.candidates.is_empty() || self.paths.is_empty() {
            return self.candidates.clone();
        }
        let fallback_conf = degrade_unwired_confidence(
            UNWIRED_LEGACY_CONFIDENCE,
            self.excluded_coverage_loss,
            self.excluded_import_blind,
        );
        self.paths
            .iter()
            .map(|path| UnwiredCandidate {
                path: path.clone(),
                confidence: fallback_conf,
                reason: UnwiredReason::DirectZeroInbound,
            })
            .collect()
    }

    /// Retain only candidates whose path satisfies `pred`, keeping `paths` and
    /// `candidates` synchronized.
    pub fn retain_paths<F>(&mut self, mut pred: F)
    where
        F: FnMut(&str) -> bool,
    {
        self.paths.retain(|p| pred(p));
        self.candidates.retain(|c| pred(&c.path));
    }

    /// Filter candidates by `min_confidence` (compared in milliconfidence) and
    /// synchronize `paths` to match the surviving candidates.
    pub fn filter_by_confidence(&mut self, min_confidence: f32) {
        if min_confidence <= 0.0 {
            if self.candidates.is_empty() && !self.paths.is_empty() {
                self.candidates = self.resolved_candidates();
            }
            return;
        }
        let min_millis = confidence_millis(min_confidence);
        let mut resolved = self.resolved_candidates();
        resolved.retain(|c| confidence_millis(c.confidence) >= min_millis);
        self.paths = resolved.iter().map(|c| c.path.clone()).collect();
        self.candidates = resolved;
    }
}

/// Whether any dynamic reference in the corpus names this file.
///
/// Three spellings, because a specifier does not have to name a file the way
/// the filesystem does:
///
/// * the path as written — `import('./src/App.tsx')`;
/// * the path without its extension — `import('./src/App')`, and `pkg.mod`
///   arriving as the form `pkg/mod` for `pkg/mod.py`;
/// * the package directory, for `importlib.import_module("pkg")` reaching
///   `pkg/__init__.py`.
pub fn reached_dynamically(path: &str, forms: &BTreeSet<&str>) -> bool {
    if forms.contains(path) {
        return true;
    }
    if let Some((stem, _)) = path.rsplit_once('.') {
        if forms.contains(stem) {
            return true;
        }
    }
    for init in [
        "/__init__.py",
        "/index.ts",
        "/index.tsx",
        "/index.js",
        "/index.mjs",
        "/index.cjs",
        "/mod.rs",
    ] {
        if let Some(package) = path.strip_suffix(init) {
            if forms.contains(package) {
                return true;
            }
        }
    }
    false
}

/// Whether one resolved edge is evidence that another file depends on this one.
fn is_wiring_evidence_fields(edge_kind: EdgeKind, confidence: f32) -> bool {
    if matches!(
        edge_kind,
        EdgeKind::Contains | EdgeKind::Defines | EdgeKind::MemberOf
    ) {
        return false;
    }
    edge_kind == EdgeKind::Imports || confidence_millis(confidence) >= EXTRACTED_FLOOR_MILLIS
}

fn is_wiring_evidence(edge: &ResolvedEdge) -> bool {
    is_wiring_evidence_fields(edge.edge_kind, edge.confidence.0)
}

/// Iterative Tarjan's SCC over a file dependency graph.
///
/// Returns components in reverse topological order (sinks before sources), so
/// iterating in reverse visits sources before sinks.
fn file_strongly_connected_components(adjacency: &[Vec<u32>]) -> Vec<Vec<u32>> {
    let n = adjacency.len();
    const UNVISITED: u32 = u32::MAX;

    let mut index = vec![UNVISITED; n];
    let mut lowlink = vec![0u32; n];
    let mut on_stack = vec![false; n];
    let mut stack: Vec<u32> = Vec::new();
    let mut components: Vec<Vec<u32>> = Vec::new();
    let mut next_index: u32 = 0;

    for root in 0..n {
        if index[root] != UNVISITED {
            continue;
        }
        let mut call_stack: Vec<(u32, usize)> = vec![(root as u32, 0)];
        index[root] = next_index;
        lowlink[root] = next_index;
        next_index += 1;
        stack.push(root as u32);
        on_stack[root] = true;

        while let Some(&mut (node, ref mut child_position)) = call_stack.last_mut() {
            let neighbours = &adjacency[node as usize];
            if *child_position < neighbours.len() {
                let child = neighbours[*child_position];
                *child_position += 1;
                if index[child as usize] == UNVISITED {
                    index[child as usize] = next_index;
                    lowlink[child as usize] = next_index;
                    next_index += 1;
                    stack.push(child);
                    on_stack[child as usize] = true;
                    call_stack.push((child, 0));
                } else if on_stack[child as usize] {
                    lowlink[node as usize] = lowlink[node as usize].min(index[child as usize]);
                }
                continue;
            }

            call_stack.pop();
            if let Some(&(parent, _)) = call_stack.last() {
                lowlink[parent as usize] = lowlink[parent as usize].min(lowlink[node as usize]);
            }
            if lowlink[node as usize] == index[node as usize] {
                let mut component = Vec::new();
                while let Some(member) = stack.pop() {
                    on_stack[member as usize] = false;
                    component.push(member);
                    if member == node {
                        break;
                    }
                }
                components.push(component);
            }
        }
    }
    components
}

/// One package-scoped framework route-root claim extracted from a manifest or
/// framework config file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameworkRouteRootEntry {
    pub framework_id: String,
    pub package_dir: String,
    pub route_root: String,
    pub convention: RouteConvention,
    pub is_custom_root: bool,
    pub provenance: String,
}

/// Compact per-file metadata needed for file-level unwiredness analysis without
/// retaining full `Extraction` payloads in memory.
#[derive(Debug, Clone)]
pub struct UnwiredFileSummary {
    pub file_path: String,
    pub language: String,
    pub file_liveness: FileLiveness,
    pub has_entry_wiring: bool,
    pub is_non_authoring_importer: bool,
    pub is_parse_failure_or_fallback: bool,
    pub has_imports_capability: bool,
    pub dynamic_import_targets: Vec<String>,
    pub is_js_package_manifest: bool,
    pub framework_route_roots: Vec<FrameworkRouteRootEntry>,
}

impl UnwiredFileSummary {
    /// Summarize one extraction into the minimal metadata required by
    /// [`unwired_candidates_from_summaries`].
    pub fn from_extraction(ext: &Extraction) -> Self {
        let is_non_authoring_importer = ext.wiring.iter().any(|w| {
            matches!(
                w.kind,
                WiringKind::TestFile | WiringKind::Vendored | WiringKind::GeneratedFile
            )
        });
        let is_fixture = ext.wiring.iter().any(|w| w.kind == WiringKind::Fixture);
        let has_entry_wiring = ext.wiring.iter().any(|w| {
            matches!(
                w.kind,
                WiringKind::RuntimeEntryPoint
                    | WiringKind::ConfigEntryPoint
                    | WiringKind::FrameworkDecorator
                    | WiringKind::Launcher
                    | WiringKind::ScriptEntry
            )
        });
        let dynamic_import_targets = if is_non_authoring_importer {
            Vec::new()
        } else {
            ext.wiring
                .iter()
                .filter(|w| w.kind == WiringKind::DynamicImport)
                .map(|w| w.target_symbol.clone())
                .collect()
        };
        let norm_path = ext.file_path.replace('\\', "/");
        let is_js_package_manifest = !is_non_authoring_importer
            && !is_fixture
            && norm_path.rsplit('/').next() == Some("package.json");
        let framework_route_roots = if is_non_authoring_importer || is_fixture {
            Vec::new()
        } else {
            ext.wiring
                .iter()
                .filter(|w| w.kind == WiringKind::ConfigEntryPoint)
                .filter_map(|w| {
                    let parsed = parse_route_root_target(&w.target_symbol)?;
                    Some(FrameworkRouteRootEntry {
                        framework_id: parsed.framework_id.to_string(),
                        package_dir: parsed.package_dir.to_string(),
                        route_root: parsed.route_root.to_string(),
                        convention: parsed.convention,
                        is_custom_root: parsed.is_custom_root,
                        provenance: w.details.clone(),
                    })
                })
                .collect()
        };
        Self {
            file_path: ext.file_path.clone(),
            language: ext.language.clone(),
            file_liveness: ext.file_liveness(),
            has_entry_wiring,
            is_non_authoring_importer,
            is_parse_failure_or_fallback: ext.is_parse_failure()
                || matches!(ext.parse_outcome, ParseOutcome::Fallback { .. }),
            has_imports_capability: ext.capabilities().contains(Capability::Imports),
            dynamic_import_targets,
            is_js_package_manifest,
            framework_route_roots,
        }
    }
}

/// Package-scoped framework route-root rules indexed by manifest directory.
///
/// Mirrors `ManifestScopes` in `liveness.rs`: every `package.json` registers
/// its directory even when it activates no framework, so a plain JS subpackage
/// nested under a framework app shadows the outer framework's route roots.
struct FrameworkRouteScopes<'a> {
    by_dir: HashMap<String, Vec<&'a FrameworkRouteRootEntry>>,
}

impl<'a> FrameworkRouteScopes<'a> {
    fn build(files: &'a [UnwiredFileSummary]) -> Self {
        let mut by_dir: HashMap<String, Vec<&'a FrameworkRouteRootEntry>> = HashMap::new();
        for file in files {
            if file.is_js_package_manifest {
                let norm = file.file_path.replace('\\', "/");
                let dir = norm.rsplit_once('/').map_or("", |(d, _)| d).to_string();
                by_dir.entry(dir).or_default();
            }
            for entry in &file.framework_route_roots {
                by_dir
                    .entry(entry.package_dir.clone())
                    .or_default()
                    .push(entry);
            }
        }
        // Within each package directory, if a framework config declares a
        // custom route root (e.g. Expo Router `root: "./screens"`), suppress
        // that framework's default roots for that package directory.
        for entries in by_dir.values_mut() {
            let custom_frameworks: BTreeSet<&str> = entries
                .iter()
                .filter(|e| e.is_custom_root)
                .map(|e| e.framework_id.as_str())
                .collect();
            if !custom_frameworks.is_empty() {
                entries.retain(|e| {
                    e.is_custom_root || !custom_frameworks.contains(e.framework_id.as_str())
                });
            }
        }
        Self { by_dir }
    }

    /// Return auditable exemption provenance if `path` matches a route root
    /// declared by its nearest manifest scope directory.
    fn match_route_root(&self, path: &str) -> Option<&'a str> {
        if self.by_dir.is_empty() {
            return None;
        }
        let norm = path.replace('\\', "/");
        let (nearest_dir, entries) = self
            .by_dir
            .iter()
            .filter(|(dir, _)| {
                dir.is_empty()
                    || (norm.len() > dir.len()
                        && norm.starts_with(dir.as_str())
                        && norm.as_bytes()[dir.len()] == b'/')
            })
            .max_by_key(|(dir, _)| dir.len())?;

        let rel_path = if nearest_dir.is_empty() {
            norm.as_str()
        } else {
            &norm[nearest_dir.len() + 1..]
        };

        entries
            .iter()
            .find(|entry| matches_framework_route(&entry.route_root, entry.convention, rel_path))
            .map(|entry| entry.provenance.as_str())
    }
}

/// Extract compact per-file unwired summaries and deduplicated file-to-file
/// wiring edges from one repository's extractions and resolved edges.
pub fn extract_unwired_repo_summary(
    extractions: &[Extraction],
    edges: &[ResolvedEdge],
) -> (Vec<UnwiredFileSummary>, Vec<(String, String)>) {
    let files: Vec<UnwiredFileSummary> = extractions
        .iter()
        .map(UnwiredFileSummary::from_extraction)
        .collect();
    let non_authoring: BTreeSet<&str> = files
        .iter()
        .filter(|f| f.is_non_authoring_importer)
        .map(|f| f.file_path.as_str())
        .collect();
    let mut seen: std::collections::HashSet<(&str, &str)> = std::collections::HashSet::new();
    let mut wiring_edges: Vec<(String, String)> = Vec::new();
    for edge in edges {
        if !is_wiring_evidence(edge) || edge.source_file == edge.target_file {
            continue;
        }
        if non_authoring.contains(edge.source_file.as_str()) {
            continue;
        }
        if edge.target_file.starts_with("module:") {
            continue;
        }
        if seen.insert((edge.source_file.as_str(), edge.target_file.as_str())) {
            wiring_edges.push((edge.source_file.clone(), edge.target_file.clone()));
        }
    }
    (files, wiring_edges)
}

/// Filter resolved edges down to deduplicated `(source_file, target_file)`
/// wiring edges, excluding edges from `non_authoring_importers`.
pub fn extract_wiring_file_edges(
    edges: &[ResolvedEdge],
    non_authoring_importers: &BTreeSet<&str>,
) -> Vec<(String, String)> {
    let mut seen: std::collections::HashSet<(&str, &str)> = std::collections::HashSet::new();
    let mut wiring_edges: Vec<(String, String)> = Vec::new();
    for edge in edges {
        if !is_wiring_evidence(edge) || edge.source_file == edge.target_file {
            continue;
        }
        if non_authoring_importers.contains(edge.source_file.as_str()) {
            continue;
        }
        if edge.target_file.starts_with("module:") {
            continue;
        }
        if seen.insert((edge.source_file.as_str(), edge.target_file.as_str())) {
            wiring_edges.push((edge.source_file.clone(), edge.target_file.clone()));
        }
    }
    wiring_edges
}

/// Scan `extractions` and `edges` for production code files with no inbound
/// production wiring evidence.
pub fn unwired_candidates(extractions: &[Extraction], edges: &[ResolvedEdge]) -> UnwiredScan {
    let (files, wiring_edges) = extract_unwired_repo_summary(extractions, edges);
    unwired_candidates_from_summaries(&files, &wiring_edges)
}

/// [`unwired_candidates`] generalized over any [`devmap_resolve::interned::ResolutionView`].
pub fn unwired_candidates_view<R: devmap_resolve::interned::ResolutionView>(
    extractions: &[Extraction],
    resolution: &R,
) -> UnwiredScan {
    let files: Vec<UnwiredFileSummary> = extractions
        .iter()
        .map(UnwiredFileSummary::from_extraction)
        .collect();
    let non_authoring: BTreeSet<&str> = files
        .iter()
        .filter(|f| f.is_non_authoring_importer)
        .map(|f| f.file_path.as_str())
        .collect();
    let mut seen: std::collections::HashSet<(&str, &str)> = std::collections::HashSet::new();
    let mut wiring_edges: Vec<(String, String)> = Vec::new();
    for edge in resolution.edges_iter() {
        if !is_wiring_evidence_fields(edge.edge_kind, edge.confidence.0)
            || edge.source_file == edge.target_file
        {
            continue;
        }
        if non_authoring.contains(edge.source_file) {
            continue;
        }
        if edge.target_file.starts_with("module:") {
            continue;
        }
        if seen.insert((edge.source_file, edge.target_file)) {
            wiring_edges.push((edge.source_file.to_string(), edge.target_file.to_string()));
        }
    }
    unwired_candidates_from_summaries(&files, &wiring_edges)
}

/// Scan compact [`UnwiredFileSummary`] records and deduplicated file-to-file
/// `(source_file, target_file)` wiring edges for unwired production files.
///
/// Produces identical results to [`unwired_candidates`] while using O(files)
/// memory instead of retaining full `Extraction` and `ResolvedEdge` payloads.
pub fn unwired_candidates_from_summaries(
    files: &[UnwiredFileSummary],
    wiring_edges: &[(String, String)],
) -> UnwiredScan {
    let non_authoring_importers: BTreeSet<&str> = files
        .iter()
        .filter(|f| f.is_non_authoring_importer)
        .map(|f| f.file_path.as_str())
        .collect();
    // W3.3: files a *dynamic* reference reaches, which no import edge records.
    // Filtered by `non_authoring_importers` (tests, vendored bundles and
    // generated files) for the same reason static edges are: a dynamic import
    // from one of those is not production wiring (#303).
    let dynamic_forms: BTreeSet<&str> = files
        .iter()
        .filter(|f| !non_authoring_importers.contains(f.file_path.as_str()))
        .flat_map(|f| f.dynamic_import_targets.iter().map(String::as_str))
        .collect();
    let framework_route_scopes = FrameworkRouteScopes::build(files);
    let mut framework_route_exemptions: BTreeMap<String, String> = BTreeMap::new();

    // Assign compact node ids to every extracted file, plus any external file
    // referenced by wiring edges.
    let mut id_of: HashMap<&str, u32> = HashMap::with_capacity(files.len());
    let mut is_peelable: Vec<bool> = Vec::with_capacity(files.len());
    let mut go_files_by_dir: HashMap<&str, Vec<u32>> = HashMap::new();

    for file in files {
        let path = file.file_path.as_str();
        let framework_route_provenance = if matches!(file.file_liveness, FileLiveness::Candidate) {
            framework_route_scopes.match_route_root(path)
        } else {
            None
        };
        if let Some(provenance) = framework_route_provenance {
            framework_route_exemptions
                .entry(file.file_path.clone())
                .or_insert_with(|| provenance.to_string());
        }
        let peelable = matches!(file.file_liveness, FileLiveness::Candidate)
            && !file.has_entry_wiring
            && !file.is_parse_failure_or_fallback
            && file.has_imports_capability
            && !reached_dynamically(path, &dynamic_forms)
            && framework_route_provenance.is_none();
        let id = match id_of.get(path) {
            Some(&existing) => {
                // If duplicated, stay conservative (non-peelable wins).
                is_peelable[existing as usize] &= peelable;
                existing
            }
            None => {
                let id = is_peelable.len() as u32;
                id_of.insert(path, id);
                is_peelable.push(peelable);
                id
            }
        };
        if file.language == "go" {
            let directory = match path.rsplit_once('/') {
                Some((directory, _file)) => directory,
                None => "",
            };
            go_files_by_dir.entry(directory).or_default().push(id);
        }
    }

    let mut out_adj: Vec<Vec<u32>> = vec![Vec::new(); is_peelable.len()];
    let mut in_adj: Vec<Vec<u32>> = vec![Vec::new(); is_peelable.len()];

    for (source_file, target_file) in wiring_edges {
        if source_file == target_file {
            continue;
        }
        if non_authoring_importers.contains(source_file.as_str()) {
            continue;
        }
        if target_file.starts_with("module:") {
            continue;
        }
        let source_id = match id_of.get(source_file.as_str()) {
            Some(&id) => id,
            None => {
                let id = is_peelable.len() as u32;
                id_of.insert(source_file.as_str(), id);
                is_peelable.push(false);
                out_adj.push(Vec::new());
                in_adj.push(Vec::new());
                id
            }
        };
        if let Some(package_node) = target_file.strip_prefix("package:") {
            // `package:<dir>/<pkg>` — expand to every Go file in `<dir>` so
            // Go package imports participate in both peeling and cycle checks.
            let directory = match package_node.rsplit_once('/') {
                Some((".", _)) | None => "",
                Some((directory, _package)) => directory,
            };
            if let Some(go_targets) = go_files_by_dir.get(directory) {
                for &target_id in go_targets {
                    if target_id != source_id {
                        out_adj[source_id as usize].push(target_id);
                        in_adj[target_id as usize].push(source_id);
                    }
                }
            }
            continue;
        }
        let target_id = match id_of.get(target_file.as_str()) {
            Some(&id) => id,
            None => {
                let id = is_peelable.len() as u32;
                id_of.insert(target_file.as_str(), id);
                is_peelable.push(false);
                out_adj.push(Vec::new());
                in_adj.push(Vec::new());
                id
            }
        };
        out_adj[source_id as usize].push(target_id);
        in_adj[target_id as usize].push(source_id);
    }

    for neighbours in &mut out_adj {
        neighbours.sort_unstable();
        neighbours.dedup();
    }
    for neighbours in &mut in_adj {
        neighbours.sort_unstable();
        neighbours.dedup();
    }

    let n = is_peelable.len();
    let mut unwired_reason: Vec<Option<UnwiredReason>> = vec![None; n];

    // Phase 1: Kahn-style iterative peeling over the file dependency graph.
    let mut in_degree: Vec<usize> = in_adj.iter().map(Vec::len).collect();
    let mut queue: VecDeque<u32> = VecDeque::new();
    for id in 0..n {
        if is_peelable[id] && in_degree[id] == 0 {
            unwired_reason[id] = Some(UnwiredReason::DirectZeroInbound);
            queue.push_back(id as u32);
        }
    }
    while let Some(u) = queue.pop_front() {
        for &v in &out_adj[u as usize] {
            in_degree[v as usize] = in_degree[v as usize].saturating_sub(1);
            if in_degree[v as usize] == 0
                && is_peelable[v as usize]
                && unwired_reason[v as usize].is_none()
            {
                unwired_reason[v as usize] = Some(UnwiredReason::PeeledDeadChain);
                queue.push_back(v);
            }
        }
    }

    // Phase 2: Residual file-level SCC check in topological order.
    let mut residual_id_of: Vec<u32> = vec![u32::MAX; n];
    let mut orig_id_of: Vec<u32> = Vec::new();
    for id in 0..n {
        if unwired_reason[id].is_none() {
            residual_id_of[id] = orig_id_of.len() as u32;
            orig_id_of.push(id as u32);
        }
    }
    if !orig_id_of.is_empty() {
        let mut residual_adj: Vec<Vec<u32>> = vec![Vec::new(); orig_id_of.len()];
        for (res_u, &orig_u) in orig_id_of.iter().enumerate() {
            for &orig_v in &out_adj[orig_u as usize] {
                let res_v = residual_id_of[orig_v as usize];
                if res_v != u32::MAX {
                    residual_adj[res_u].push(res_v);
                }
            }
        }
        let components = file_strongly_connected_components(&residual_adj);
        let mut comp_of: Vec<u32> = vec![u32::MAX; orig_id_of.len()];
        for (comp_id, members) in components.iter().enumerate() {
            for &member in members {
                comp_of[member as usize] = comp_id as u32;
            }
        }
        let mut comp_external_inbound: Vec<Vec<u32>> = vec![Vec::new(); components.len()];
        for (res_u, neighbours) in residual_adj.iter().enumerate() {
            let from = comp_of[res_u];
            for &res_v in neighbours {
                let into = comp_of[res_v as usize];
                if from != into {
                    comp_external_inbound[into as usize].push(from);
                }
            }
        }
        for inbound in &mut comp_external_inbound {
            inbound.sort_unstable();
            inbound.dedup();
        }

        let mut comp_unwired = vec![false; components.len()];
        for comp_id in (0..components.len()).rev() {
            let members = &components[comp_id];
            let all_peelable = members
                .iter()
                .all(|&res_id| is_peelable[orig_id_of[res_id as usize] as usize]);
            if !all_peelable {
                continue;
            }
            let all_inbound_unwired = comp_external_inbound[comp_id]
                .iter()
                .all(|&from_comp| comp_unwired[from_comp as usize]);
            if all_inbound_unwired {
                comp_unwired[comp_id] = true;
                for &res_id in members {
                    unwired_reason[orig_id_of[res_id as usize] as usize] =
                        Some(UnwiredReason::IsolatedImportCycle);
                }
            }
        }
    }

    let mut excluded_coverage_loss = 0usize;
    let mut excluded_import_blind = 0usize;
    let mut excluded_import_blind_paths: Vec<String> = Vec::new();
    let mut excluded_not_code = 0usize;
    let mut excluded_not_code_reasons: BTreeMap<String, usize> = BTreeMap::new();
    let mut excluded_exempt = 0usize;
    let mut excluded_directory_unit = 0usize;
    let mut unwired_items: Vec<(String, UnwiredReason)> = Vec::new();

    for file in files {
        let id = id_of[file.file_path.as_str()] as usize;
        if is_peelable[id] {
            if let Some(reason) = unwired_reason[id] {
                unwired_items.push((file.file_path.clone(), reason));
            }
            continue;
        }
        // Wiring evidence first, and uncounted: a file something live depends
        // on is not *excluded* from the finding, it simply is not one.
        let has_live_wiring = reached_dynamically(&file.file_path, &dynamic_forms)
            || in_adj[id]
                .iter()
                .any(|&src| unwired_reason[src as usize].is_none());
        if has_live_wiring {
            continue;
        }
        match file.file_liveness {
            FileLiveness::NotCode { reason } => {
                excluded_not_code += 1;
                *excluded_not_code_reasons
                    .entry(reason.to_string())
                    .or_default() += 1;
                continue;
            }
            FileLiveness::Exempt { kind, .. } => {
                excluded_exempt += 1;
                if kind == WiringKind::DirectoryUnit {
                    excluded_directory_unit += 1;
                }
                continue;
            }
            FileLiveness::Candidate => {
                if framework_route_exemptions.contains_key(&file.file_path) {
                    excluded_exempt += 1;
                    continue;
                }
            }
        }
        if file.is_parse_failure_or_fallback {
            excluded_coverage_loss += 1;
            continue;
        }
        if !file.has_imports_capability {
            excluded_import_blind += 1;
            excluded_import_blind_paths.push(file.file_path.clone());
            continue;
        }
    }
    unwired_items.sort_by(|a, b| a.0.cmp(&b.0));
    unwired_items.dedup_by(|a, b| a.0 == b.0);
    let detailed_candidates: Vec<UnwiredCandidate> = unwired_items
        .into_iter()
        .map(|(path, reason)| UnwiredCandidate {
            path,
            confidence: calibrate_unwired_confidence(
                reason,
                excluded_coverage_loss,
                excluded_import_blind,
            ),
            reason,
        })
        .collect();
    let paths: Vec<String> = detailed_candidates.iter().map(|c| c.path.clone()).collect();
    excluded_import_blind_paths.sort();
    UnwiredScan {
        paths,
        candidates: detailed_candidates,
        excluded_coverage_loss,
        excluded_import_blind,
        excluded_import_blind_paths,
        excluded_not_code,
        excluded_not_code_reasons,
        excluded_exempt,
        excluded_directory_unit,
        framework_route_exemptions,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use devmap_extract::model::{Confidence, WiringAnnotation};

    fn synthetic_extraction(
        path: &str,
        language: &str,
        wiring: Vec<WiringAnnotation>,
    ) -> Extraction {
        let mut ext: Extraction = serde_json::from_value(serde_json::json!({
            "file_path": path,
            "language": language,
            "content_hash": 0,
            "symbols": [],
            "imports": [],
            "calls": [],
            "exports": [],
            "references": [],
            "routes": [],
            "wiring": [],
            "diagnostics": [],
            "parse_outcome": "Clean",
            "engine": {"TreeSitter": {"grammar": language, "grammar_version": 1}}
        }))
        .expect("synthetic extraction");
        ext.wiring = wiring;
        ext
    }

    fn import_edge(source: &str, target: &str) -> ResolvedEdge {
        ResolvedEdge {
            source_file: source.to_string(),
            source_symbol: source.to_string(),
            target_file: target.to_string(),
            target_symbol: target.to_string(),
            edge_kind: EdgeKind::Imports,
            confidence: Confidence(1.0),
            resolution: None,
            evidence: None,
            details: None,
            access_mode: None,
        }
    }

    #[test]
    fn root_go_package_imported_via_dot_slash_is_not_unwired() {
        let extractions = vec![
            synthetic_extraction("util.go", "go", vec![]),
            // An entry point: since #300 an importer that is itself unwired
            // strands what it imports, so the importer has to be live.
            synthetic_extraction(
                "cmd/app/main.go",
                "go",
                vec![WiringAnnotation {
                    kind: WiringKind::RuntimeEntryPoint,
                    target_symbol: "main".to_string(),
                    details: "func main".to_string(),
                }],
            ),
        ];
        let edges = vec![import_edge("cmd/app/main.go", "package:./rootpkg")];
        let scan = unwired_candidates(&extractions, &edges);
        assert!(
            !scan.paths.iter().any(|p| p == "util.go"),
            "root Go file imported via package:./<pkg> must not be unwired: {:?}",
            scan.paths
        );
    }

    #[test]
    fn root_go_package_imported_via_slashless_package_node_is_not_unwired() {
        let extractions = vec![
            synthetic_extraction("util.go", "go", vec![]),
            // An entry point: since #300 an importer that is itself unwired
            // strands what it imports, so the importer has to be live.
            synthetic_extraction(
                "cmd/app/main.go",
                "go",
                vec![WiringAnnotation {
                    kind: WiringKind::RuntimeEntryPoint,
                    target_symbol: "main".to_string(),
                    details: "func main".to_string(),
                }],
            ),
        ];
        let edges = vec![import_edge("cmd/app/main.go", "package:rootpkg")];
        let scan = unwired_candidates(&extractions, &edges);
        assert!(
            !scan.paths.iter().any(|p| p == "util.go"),
            "root Go file imported via slashless package:<pkg> must not be unwired: {:?}",
            scan.paths
        );
    }

    #[test]
    fn vendored_and_generated_dynamic_imports_do_not_clear_unwired_files() {
        let extractions = vec![
            synthetic_extraction("src/stranded_vendored.ts", "typescript", vec![]),
            synthetic_extraction("src/stranded_generated.ts", "typescript", vec![]),
            synthetic_extraction("src/wired_prod.ts", "typescript", vec![]),
            synthetic_extraction(
                "vendor/bundle.ts",
                "typescript",
                vec![
                    WiringAnnotation {
                        kind: WiringKind::Vendored,
                        target_symbol: "vendor/bundle.ts".to_string(),
                        details: "vendored".to_string(),
                    },
                    WiringAnnotation {
                        kind: WiringKind::DynamicImport,
                        target_symbol: "src/stranded_vendored".to_string(),
                        details: "dynamic".to_string(),
                    },
                ],
            ),
            synthetic_extraction(
                "gen/registry.ts",
                "typescript",
                vec![
                    WiringAnnotation {
                        kind: WiringKind::GeneratedFile,
                        target_symbol: "gen/registry.ts".to_string(),
                        details: "generated".to_string(),
                    },
                    WiringAnnotation {
                        kind: WiringKind::DynamicImport,
                        target_symbol: "src/stranded_generated".to_string(),
                        details: "dynamic".to_string(),
                    },
                ],
            ),
            synthetic_extraction(
                "src/app.ts",
                "typescript",
                vec![WiringAnnotation {
                    kind: WiringKind::DynamicImport,
                    target_symbol: "src/wired_prod".to_string(),
                    details: "dynamic".to_string(),
                }],
            ),
        ];
        let scan = unwired_candidates(&extractions, &[]);
        assert!(
            scan.paths.iter().any(|p| p == "src/stranded_vendored.ts"),
            "vendored dynamic import must not clear production file: {:?}",
            scan.paths
        );
        assert!(
            scan.paths.iter().any(|p| p == "src/stranded_generated.ts"),
            "generated dynamic import must not clear production file: {:?}",
            scan.paths
        );
        assert!(
            !scan.paths.iter().any(|p| p == "src/wired_prod.ts"),
            "production dynamic import must clear production file: {:?}",
            scan.paths
        );
    }

    #[test]
    fn analysis_summary_without_unwired_deserializes_as_none() {
        let legacy = r#"{
            "total_files": 2,
            "total_symbols": 3,
            "total_edges": 1,
            "status": "Ok",
            "dead_symbols": [],
            "communities": []
        }"#;
        let summary: crate::AnalysisSummary =
            serde_json::from_str(legacy).expect("legacy summary without unwired must deserialize");
        assert!(
            summary.unwired.is_none(),
            "older generations without unwired must report None, not empty"
        );
    }

    #[test]
    fn unwired_candidates_distinguish_reasons_and_calibrate_confidence() {
        // Direct zero inbound: src/direct.ts
        // Peeled dead chain: src/direct.ts -> src/chained.ts
        // Isolated import cycle: src/cycle_a.ts <-> src/cycle_b.ts
        let extractions = vec![
            synthetic_extraction("src/direct.ts", "typescript", vec![]),
            synthetic_extraction("src/chained.ts", "typescript", vec![]),
            synthetic_extraction("src/cycle_a.ts", "typescript", vec![]),
            synthetic_extraction("src/cycle_b.ts", "typescript", vec![]),
        ];
        let edges = vec![
            import_edge("src/direct.ts", "src/chained.ts"),
            import_edge("src/cycle_a.ts", "src/cycle_b.ts"),
            import_edge("src/cycle_b.ts", "src/cycle_a.ts"),
        ];
        let scan = unwired_candidates(&extractions, &edges);
        assert_eq!(scan.paths.len(), 4);
        assert_eq!(scan.candidates.len(), 4);

        let by_path: HashMap<&str, &UnwiredCandidate> = scan
            .candidates
            .iter()
            .map(|c| (c.path.as_str(), c))
            .collect();

        let direct = by_path["src/direct.ts"];
        assert_eq!(direct.reason, UnwiredReason::DirectZeroInbound);
        assert_eq!(direct.confidence, UNWIRED_DIRECT_CONFIDENCE);

        let chained = by_path["src/chained.ts"];
        assert_eq!(chained.reason, UnwiredReason::PeeledDeadChain);
        assert_eq!(chained.confidence, UNWIRED_PEELED_CHAIN_CONFIDENCE);

        let cycle_a = by_path["src/cycle_a.ts"];
        let cycle_b = by_path["src/cycle_b.ts"];
        assert_eq!(cycle_a.reason, UnwiredReason::IsolatedImportCycle);
        assert_eq!(cycle_b.reason, UnwiredReason::IsolatedImportCycle);
        assert_eq!(cycle_a.confidence, UNWIRED_ISOLATED_CYCLE_CONFIDENCE);
        assert!(direct.confidence > chained.confidence);
        assert!(chained.confidence > cycle_a.confidence);
    }

    #[test]
    fn unwired_confidence_degrades_on_partial_coverage() {
        let mut broken = synthetic_extraction("src/broken.ts", "typescript", vec![]);
        broken.parse_outcome = ParseOutcome::Failed {
            reason: "syntax error".to_string(),
        };
        let extractions = vec![
            synthetic_extraction("src/direct.ts", "typescript", vec![]),
            broken,
        ];
        let scan = unwired_candidates(&extractions, &[]);
        assert_eq!(scan.excluded_coverage_loss, 1);
        assert_eq!(scan.candidates.len(), 1);
        assert!(
            scan.candidates[0].confidence < UNWIRED_DIRECT_CONFIDENCE,
            "partial coverage must degrade unwired confidence below {}: got {}",
            UNWIRED_DIRECT_CONFIDENCE,
            scan.candidates[0].confidence
        );
    }

    #[test]
    fn legacy_unwired_scan_without_candidates_falls_back_conservatively() {
        let legacy = r#"{
            "paths": ["src/old_orphan.ts"],
            "excluded_coverage_loss": 0,
            "excluded_import_blind": 0
        }"#;
        let mut scan: UnwiredScan =
            serde_json::from_str(legacy).expect("legacy UnwiredScan must deserialize");
        assert!(scan.candidates.is_empty());
        let resolved = scan.resolved_candidates();
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].path, "src/old_orphan.ts");
        assert!(
            resolved[0].confidence <= UNWIRED_LEGACY_CONFIDENCE,
            "legacy fallback must not fabricate high confidence: {}",
            resolved[0].confidence
        );
        scan.filter_by_confidence(0.9);
        assert!(scan.paths.is_empty());
        assert!(scan.candidates.is_empty());
    }

    #[cfg(feature = "parse")]
    #[test]
    fn imported_csharp_protobuf_and_powershell_files_are_not_unwired() {
        use devmap_extract::extract_file;
        use devmap_resolve::Resolver;

        let files = [
            // C# entry point importing non-folder-aligned namespace & static type
            (
                "src/Program.cs",
                "using MyApp.Services;\n\
                 using static MyApp.Math.MathUtil;\n\
                 class Program { static void Main(string[] args) {} }\n",
            ),
            (
                "weird/Svc.cs",
                "namespace MyApp.Services;\npublic class BillingService {}\n",
            ),
            (
                "misc/MathUtil.cs",
                "namespace MyApp.Math;\npublic static class MathUtil {}\n",
            ),
            // Protobuf entry schema importing relative and root-based schemas
            (
                "proto/api/v1/service.proto",
                "syntax = \"proto3\";\n\
                 import \"./common.proto\";\n\
                 import \"api/v1/user.proto\";\n\
                 service Api {}\n",
            ),
            (
                "proto/api/v1/common.proto",
                "syntax = \"proto3\";\nmessage Common {}\n",
            ),
            (
                "proto/api/v1/user.proto",
                "syntax = \"proto3\";\nmessage User {}\n",
            ),
            // PowerShell entry script dot-sourcing and importing a module
            (
                "scripts/run.ps1",
                ". ./helper.ps1\n\
                 Import-Module MyMod\n\
                 Write-Host 'ok'\n",
            ),
            ("scripts/helper.ps1", "function Get-Helper { 1 }\n"),
            ("modules/MyMod/MyMod.psm1", "function Invoke-MyMod { 2 }\n"),
        ];

        let mut extractions: Vec<Extraction> = files
            .iter()
            .map(|(path, source)| extract_file(path, source))
            .collect();
        // Mark the three entry files as live entry points so peeling only tests
        // whether the imported targets are kept alive by EdgeKind::Imports.
        for ext in &mut extractions {
            if matches!(
                ext.file_path.as_str(),
                "src/Program.cs" | "proto/api/v1/service.proto" | "scripts/run.ps1"
            ) {
                ext.wiring.push(WiringAnnotation {
                    kind: WiringKind::RuntimeEntryPoint,
                    target_symbol: ext.file_path.clone(),
                    details: "test entry point".to_string(),
                });
            }
        }

        let mut resolver = Resolver::new();
        resolver.index_extractions(&extractions);
        let resolved = resolver.resolve_all(&extractions).unwrap();
        let scan = unwired_candidates(&extractions, &resolved.edges);

        for expected_wired in [
            "weird/Svc.cs",
            "misc/MathUtil.cs",
            "proto/api/v1/common.proto",
            "proto/api/v1/user.proto",
            "scripts/helper.ps1",
            "modules/MyMod/MyMod.psm1",
        ] {
            assert!(
                !scan.paths.iter().any(|p| p == expected_wired),
                "imported file {expected_wired} must not be reported as unwired: {:?}",
                scan.paths
            );
        }
    }

    #[cfg(feature = "parse")]
    #[test]
    fn expo_router_routes_imported_helpers_and_registered_plugins_are_wired() {
        use devmap_extract::extract_file;
        use devmap_resolve::Resolver;

        let files = [
            (
                "apps/mobile/package.json",
                r#"{ "name": "@acme/mobile", "main": "expo-router/entry" }"#,
            ),
            (
                "apps/mobile/app.config.ts",
                r#"
                export default function config() {
                    return {
                        name: "Acme",
                        plugins: [
                            "expo-router",
                            ["./plugins/with-nse", { appGroup: "group.com.acme" }],
                        ],
                    };
                }
                "#,
            ),
            (
                "apps/mobile/app/_layout.tsx",
                "import { ThemeProvider } from '../src/theme';\nexport default function Layout() { return ThemeProvider(); }\n",
            ),
            (
                "apps/mobile/app/index.tsx",
                "import { Card } from '../src/components/Card';\nexport default function Home() { return Card(); }\n",
            ),
            (
                "apps/mobile/src/theme.ts",
                "export function ThemeProvider() { return null; }\n",
            ),
            (
                "apps/mobile/src/components/Card.tsx",
                "export function Card() { return null; }\n",
            ),
            (
                "apps/mobile/plugins/with-nse.ts",
                "import { patchPlist } from './plist-helper';\nexport default function withNse(cfg: any) { return patchPlist(cfg); }\n",
            ),
            (
                "apps/mobile/plugins/plist-helper.ts",
                "export function patchPlist(cfg: any) { return cfg; }\n",
            ),
            // Unregistered plugin must remain flagged as unwired.
            (
                "apps/mobile/plugins/unregistered.ts",
                "export default function unusedPlugin(cfg: any) { return cfg; }\n",
            ),
        ];

        let extractions: Vec<Extraction> = files
            .iter()
            .map(|(path, source)| extract_file(path, source))
            .collect();
        let mut resolver = Resolver::new();
        resolver.index_extractions(&extractions);
        let resolved = resolver.resolve_all(&extractions).unwrap();
        let scan = unwired_candidates(&extractions, &resolved.edges);

        assert_eq!(
            scan.paths,
            vec!["apps/mobile/plugins/unregistered.ts".to_string()],
            "only the unregistered Expo plugin should be unwired; got {:?}",
            scan.paths
        );

        let provenance = scan
            .framework_route_exemptions
            .get("apps/mobile/app/index.tsx")
            .expect("route root must record auditable provenance");
        assert!(
            provenance.contains("Expo Router")
                && (provenance.contains("apps/mobile/package.json")
                    || provenance.contains("apps/mobile/app.config.ts")),
            "provenance must name framework and activating manifest: {provenance}"
        );
    }

    #[cfg(feature = "parse")]
    #[test]
    fn nextjs_routes_are_wired_while_colocated_app_helpers_remain_unwired() {
        use devmap_extract::extract_file;
        use devmap_resolve::Resolver;

        let files = [
            (
                "apps/web/package.json",
                r#"{ "name": "@acme/web", "dependencies": { "next": "15.1.0" } }"#,
            ),
            ("apps/web/next.config.mjs", "export default {};\n"),
            (
                "apps/web/pages/about.tsx",
                "export default function About() { return null; }\n",
            ),
            (
                "apps/web/app/layout.tsx",
                "export default function RootLayout({ children }: any) { return children; }\n",
            ),
            (
                "apps/web/app/page.tsx",
                "import { formatTitle } from './used-helper';\nexport default function Page() { return formatTitle(); }\n",
            ),
            (
                "apps/web/app/used-helper.ts",
                "export function formatTitle() { return 'hi'; }\n",
            ),
            (
                "apps/web/app/api/health/route.ts",
                "export function GET() { return { ok: true }; }\n",
            ),
            (
                "apps/web/middleware.ts",
                "export function middleware() { return null; }\n",
            ),
            // Colocated unused helper under app/ must remain flagged as unwired.
            (
                "apps/web/app/dashboard/unused-helper.ts",
                "export function deadHelper() { return 42; }\n",
            ),
        ];

        let extractions: Vec<Extraction> = files
            .iter()
            .map(|(path, source)| extract_file(path, source))
            .collect();
        let mut resolver = Resolver::new();
        resolver.index_extractions(&extractions);
        let resolved = resolver.resolve_all(&extractions).unwrap();
        let scan = unwired_candidates(&extractions, &resolved.edges);

        assert_eq!(
            scan.paths,
            vec!["apps/web/app/dashboard/unused-helper.ts".to_string()],
            "only colocated unused helper under Next.js app/ should be unwired; got {:?}",
            scan.paths
        );
        assert!(scan
            .framework_route_exemptions
            .get("apps/web/app/page.tsx")
            .is_some_and(|p| p.contains("Next.js")));
    }

    #[cfg(feature = "parse")]
    #[test]
    fn sveltekit_routes_and_hooks_are_wired_while_colocated_helpers_remain_unwired() {
        use devmap_extract::extract_file;
        use devmap_resolve::Resolver;

        let files = [
            (
                "package.json",
                r#"{ "name": "kit-app", "devDependencies": { "@sveltejs/kit": "^2.5.0" } }"#,
            ),
            ("svelte.config.js", "export default {};\n"),
            (
                "src/routes/+page.svelte",
                "<script lang=\"ts\">\nimport { greet } from '../lib/greet';\nconst x = greet();\n</script>\n<p>{x}</p>\n",
            ),
            (
                "src/lib/greet.ts",
                "export function greet() { return 'hello'; }\n",
            ),
            (
                "src/routes/+layout.ts",
                "export function load() { return {}; }\n",
            ),
            (
                "src/routes/api/+server.ts",
                "export function GET() { return new Response('ok'); }\n",
            ),
            ("src/routes/+error.svelte", "<h1>Error</h1>\n"),
            (
                "src/hooks.server.ts",
                "export function handle({ event, resolve }: any) { return resolve(event); }\n",
            ),
            (
                "src/hooks.client.ts",
                "export function handleError() {}\n",
            ),
            // Colocated unused helper under src/routes/ must remain flagged.
            (
                "src/routes/unused-helper.ts",
                "export function nope() { return 1; }\n",
            ),
        ];

        let extractions: Vec<Extraction> = files
            .iter()
            .map(|(path, source)| extract_file(path, source))
            .collect();
        let mut resolver = Resolver::new();
        resolver.index_extractions(&extractions);
        let resolved = resolver.resolve_all(&extractions).unwrap();
        let scan = unwired_candidates(&extractions, &resolved.edges);

        assert_eq!(
            scan.paths,
            vec!["src/routes/unused-helper.ts".to_string()],
            "only colocated unused helper in SvelteKit src/routes/ should be unwired; got {:?}",
            scan.paths
        );
    }

    #[cfg(feature = "parse")]
    #[test]
    fn nuxt_routes_and_local_config_modules_are_wired() {
        use devmap_extract::extract_file;
        use devmap_resolve::Resolver;

        let files = [
            (
                "package.json",
                r#"{ "name": "nuxt-app", "dependencies": { "nuxt": "^3.15.0" } }"#,
            ),
            (
                "nuxt.config.ts",
                r#"
                export default defineNuxtConfig({
                    modules: ['./modules/analytics'],
                    plugins: ['./plugins-extra/telemetry'],
                });
                "#,
            ),
            ("pages/index.ts", "export default function Page() {}\n"),
            (
                "layouts/default.ts",
                "export default function Layout() {}\n",
            ),
            ("middleware/auth.ts", "export default function auth() {}\n"),
            ("plugins/init.ts", "export default function init() {}\n"),
            ("server/api/ping.ts", "export default function ping() {}\n"),
            (
                "modules/analytics.ts",
                "export default function analytics() {}\n",
            ),
            (
                "plugins-extra/telemetry.ts",
                "export default function telemetry() {}\n",
            ),
            ("lib/orphan.ts", "export function orphan() { return 0; }\n"),
        ];

        let extractions: Vec<Extraction> = files
            .iter()
            .map(|(path, source)| extract_file(path, source))
            .collect();
        let mut resolver = Resolver::new();
        resolver.index_extractions(&extractions);
        let resolved = resolver.resolve_all(&extractions).unwrap();
        let scan = unwired_candidates(&extractions, &resolved.edges);

        assert_eq!(
            scan.paths,
            vec!["lib/orphan.ts".to_string()],
            "only lib/orphan.ts should be unwired in Nuxt fixture; got {:?}",
            scan.paths
        );
    }

    #[cfg(feature = "parse")]
    #[test]
    fn nearest_manifest_scoping_isolates_mixed_framework_monorepo_and_negative_controls() {
        use devmap_extract::extract_file;
        use devmap_resolve::Resolver;

        let files = [
            // Expo app package
            (
                "apps/mobile/package.json",
                r#"{ "name": "@mono/mobile", "main": "expo-router/entry" }"#,
            ),
            (
                "apps/mobile/app/index.tsx",
                "export default function MobileHome() { return null; }\n",
            ),
            // Plain JS subpackage nested INSIDE apps/mobile/ — nearest manifest is
            // apps/mobile/packages/sublib/package.json (non-Expo), so its app/ must NOT be exempted.
            (
                "apps/mobile/packages/sublib/package.json",
                r#"{ "name": "@mono/sublib" }"#,
            ),
            (
                "apps/mobile/packages/sublib/app/orphan.tsx",
                "export default function SublibOrphan() { return null; }\n",
            ),
            // Sibling non-Expo plain JS package with its own app/ folder.
            (
                "packages/plain/package.json",
                r#"{ "name": "@mono/plain" }"#,
            ),
            (
                "packages/plain/app/index.tsx",
                "export default function PlainOrphan() { return null; }\n",
            ),
            // Standalone top-level app/index.tsx with no matching manifest at root.
            (
                "app/index.tsx",
                "export default function StandaloneOrphan() { return null; }\n",
            ),
        ];

        let extractions: Vec<Extraction> = files
            .iter()
            .map(|(path, source)| extract_file(path, source))
            .collect();
        let mut resolver = Resolver::new();
        resolver.index_extractions(&extractions);
        let resolved = resolver.resolve_all(&extractions).unwrap();
        let scan = unwired_candidates(&extractions, &resolved.edges);

        assert_eq!(
            scan.paths,
            vec![
                "app/index.tsx".to_string(),
                "apps/mobile/packages/sublib/app/orphan.tsx".to_string(),
                "packages/plain/app/index.tsx".to_string(),
            ],
            "non-framework app/ directories must remain flagged as unwired; got {:?}",
            scan.paths
        );
    }

    #[cfg(feature = "parse")]
    #[test]
    fn framework_route_root_exemption_does_not_hide_uncalled_internal_helpers_from_liveness() {
        use devmap_extract::extract_file;
        use devmap_resolve::Resolver;

        let files = [
            (
                "apps/mobile/package.json",
                r#"{ "name": "@acme/mobile", "main": "expo-router/entry" }"#,
            ),
            (
                "apps/mobile/app/index.tsx",
                "function deadInternalHelper() { return 1; }\nexport default function Home() { return null; }\n",
            ),
        ];

        let extractions: Vec<Extraction> = files
            .iter()
            .map(|(path, source)| extract_file(path, source))
            .collect();
        let mut resolver = Resolver::new();
        resolver.index_extractions(&extractions);
        let resolved = resolver.resolve_all(&extractions).unwrap();

        // File-level unwired scan exempts the Expo route file.
        let unwired = unwired_candidates(&extractions, &resolved.edges);
        assert!(
            unwired.paths.is_empty(),
            "Expo route file should not be unwired: {:?}",
            unwired.paths
        );

        // Symbol-level liveness still reports the uncalled internal helper inside it.
        let dead_symbols = crate::analyze_liveness(&extractions, &resolved);
        assert!(
            dead_symbols
                .iter()
                .any(|d| d.file_path == "apps/mobile/app/index.tsx"
                    && d.symbol_name == "deadInternalHelper"),
            "uncalled internal helper inside a route file must remain detectable by symbol liveness: {:?}",
            dead_symbols
        );
    }
}
