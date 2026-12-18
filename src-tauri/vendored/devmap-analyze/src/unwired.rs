//! File-level unwiredness scan: source files nothing in production depends on.
//!
//! Owned by `devmap-analyze` so both persisted generations (`generations.analysis_json`)
//! and static artifacts (`code_graph.json`, `repo_map.json`) compute file unwiredness
//! from one place and never disagree.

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

/// Result of scanning a corpus for unwired source files, alongside the counts
/// of files excluded by each gate so an empty list can be distinguished from a
/// corpus the gates swallowed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnwiredScan {
    pub paths: Vec<String>,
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
fn is_wiring_evidence(edge: &ResolvedEdge) -> bool {
    if matches!(
        edge.edge_kind,
        EdgeKind::Contains | EdgeKind::Defines | EdgeKind::MemberOf
    ) {
        return false;
    }
    edge.edge_kind == EdgeKind::Imports
        || confidence_millis(edge.confidence.0) >= EXTRACTED_FLOOR_MILLIS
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

/// Scan `extractions` and `edges` for production code files with no inbound
/// production wiring evidence.
pub fn unwired_candidates(extractions: &[Extraction], edges: &[ResolvedEdge]) -> UnwiredScan {
    // Files whose *import* of something is not evidence that a human wired it.
    //
    // Only the *source* side is filtered. A vendored file can still be an
    // unwired candidate itself — that question is answered by the
    // `WiringKind::Vendored` exemption further down, on its own grounds.
    let non_authoring_importers: BTreeSet<&str> = extractions
        .iter()
        .filter(|ext| {
            ext.wiring.iter().any(|w| {
                matches!(
                    w.kind,
                    WiringKind::TestFile | WiringKind::Vendored | WiringKind::GeneratedFile
                )
            })
        })
        .map(|ext| ext.file_path.as_str())
        .collect();
    // W3.3: files a *dynamic* reference reaches, which no import edge records.
    // Filtered by `non_authoring_importers` (tests, vendored bundles and
    // generated files) for the same reason static edges are: a dynamic import
    // from one of those is not production wiring (#303).
    let dynamic_forms: BTreeSet<&str> = extractions
        .iter()
        .filter(|ext| !non_authoring_importers.contains(ext.file_path.as_str()))
        .flat_map(|ext| ext.wiring.iter())
        .filter(|wiring| wiring.kind == WiringKind::DynamicImport)
        .map(|wiring| wiring.target_symbol.as_str())
        .collect();

    // Assign compact node ids to every extracted file, plus any external file
    // referenced by wiring edges.
    let mut id_of: HashMap<&str, u32> = HashMap::with_capacity(extractions.len());
    let mut is_peelable: Vec<bool> = Vec::with_capacity(extractions.len());
    let mut go_files_by_dir: HashMap<&str, Vec<u32>> = HashMap::new();

    for ext in extractions {
        let path = ext.file_path.as_str();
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
        let peelable = matches!(ext.file_liveness(), FileLiveness::Candidate)
            && !has_entry_wiring
            && !ext.is_parse_failure()
            && !matches!(ext.parse_outcome, ParseOutcome::Fallback { .. })
            && ext.capabilities().contains(Capability::Imports)
            && !reached_dynamically(path, &dynamic_forms);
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
        if ext.language == "go" {
            let directory = match path.rsplit_once('/') {
                Some((directory, _file)) => directory,
                None => "",
            };
            go_files_by_dir.entry(directory).or_default().push(id);
        }
    }

    let mut out_adj: Vec<Vec<u32>> = vec![Vec::new(); is_peelable.len()];
    let mut in_adj: Vec<Vec<u32>> = vec![Vec::new(); is_peelable.len()];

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
        let source_id = match id_of.get(edge.source_file.as_str()) {
            Some(&id) => id,
            None => {
                let id = is_peelable.len() as u32;
                id_of.insert(edge.source_file.as_str(), id);
                is_peelable.push(false);
                out_adj.push(Vec::new());
                in_adj.push(Vec::new());
                id
            }
        };
        if let Some(package_node) = edge.target_file.strip_prefix("package:") {
            // `package:<dir>/<pkg>` — expand to every Go file in `<dir>` so
            // Go package imports participate in both peeling and cycle checks.
            // The resolver spells the repository root `.` (`package:./pkg`,
            // from `parent_dir`), and a slashless `package:pkg` names it too; a
            // root file's directory is keyed `""` above. Without this a root Go
            // package imported by name has no inbound edge and is reported
            // unwired.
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
        let target_id = match id_of.get(edge.target_file.as_str()) {
            Some(&id) => id,
            None => {
                let id = is_peelable.len() as u32;
                id_of.insert(edge.target_file.as_str(), id);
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
    let mut unwired = vec![false; n];

    // Phase 1: Kahn-style iterative peeling over the file dependency graph.
    // Any peelable candidate whose only authoring importers are themselves
    // unwired is peeled, uncovering multi-hop dead import chains (`A -> B -> C`)
    // and dead entries into import cycles (`A -> B <-> C`).
    let mut in_degree: Vec<usize> = in_adj.iter().map(Vec::len).collect();
    let mut queue: VecDeque<u32> = VecDeque::new();
    for id in 0..n {
        if is_peelable[id] && in_degree[id] == 0 {
            unwired[id] = true;
            queue.push_back(id as u32);
        }
    }
    while let Some(u) = queue.pop_front() {
        for &v in &out_adj[u as usize] {
            in_degree[v as usize] = in_degree[v as usize].saturating_sub(1);
            if in_degree[v as usize] == 0 && is_peelable[v as usize] && !unwired[v as usize] {
                unwired[v as usize] = true;
                queue.push_back(v);
            }
        }
    }

    // Phase 2: Residual file-level SCC check in topological order.
    // An isolated import cycle (`A <-> B`) or a tail off an isolated import
    // cycle (`A <-> B -> C`) whose members are all peelable candidates and
    // whose external inbound edges come only from already-unwired files is
    // marked unwired as well.
    let mut residual_id_of: Vec<u32> = vec![u32::MAX; n];
    let mut orig_id_of: Vec<u32> = Vec::new();
    for id in 0..n {
        if !unwired[id] {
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
                    unwired[orig_id_of[res_id as usize] as usize] = true;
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
    let mut candidates: Vec<String> = Vec::new();

    for ext in extractions {
        let id = id_of[ext.file_path.as_str()] as usize;
        if is_peelable[id] {
            if unwired[id] {
                candidates.push(ext.file_path.clone());
            }
            continue;
        }
        // Wiring evidence first, and uncounted: a file something live depends
        // on is not *excluded* from the finding, it simply is not one.
        let has_live_wiring = reached_dynamically(&ext.file_path, &dynamic_forms)
            || in_adj[id].iter().any(|&src| !unwired[src as usize]);
        if has_live_wiring {
            continue;
        }
        match ext.file_liveness() {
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
            FileLiveness::Candidate => {}
        }
        if ext.is_parse_failure() || matches!(ext.parse_outcome, ParseOutcome::Fallback { .. }) {
            excluded_coverage_loss += 1;
            continue;
        }
        if !ext.capabilities().contains(Capability::Imports) {
            excluded_import_blind += 1;
            excluded_import_blind_paths.push(ext.file_path.clone());
            continue;
        }
    }
    candidates.sort();
    candidates.dedup();
    excluded_import_blind_paths.sort();
    UnwiredScan {
        paths: candidates,
        excluded_coverage_loss,
        excluded_import_blind,
        excluded_import_blind_paths,
        excluded_not_code,
        excluded_not_code_reasons,
        excluded_exempt,
        excluded_directory_unit,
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
}
