//! Synthetic structural boundary nodes (`contract:<repo-relative-path>`) and
//! deterministic source-to-contract bindings.
//!
//! Checked-in protocol and schema artifacts collected by `devmap-extract`
//! (`ProjectManifests::contracts`) are materialized as synthetic structural
//! nodes, following the same `Resolution::Structural` pattern as Go package
//! nodes (`package:<dir>/<pkg>`). Source files and contract tests bind to a
//! contract node with `EdgeKind::DependsOn` only when their extracted string
//! literals contain:
//!
//! 1. An exact declared contract identifier matching a unique contract
//!    artifact, OR
//! 2. A verified repo-relative path literal (or same-line path-join segment
//!    sequence such as `filepath.Join("..", "..", "protocols", ...)`) that
//!    resolves to a checked-in contract artifact.
//!
//! Free-text comments and fuzzy naming are never consulted.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use devmap_extract::model::{EdgeKind, Extraction};

use super::Resolver;
use crate::model::{Resolution, ResolvedEdge};

/// Prefix for synthetic structural contract nodes, kept outside real file paths.
pub const CONTRACT_NODE_PREFIX: &str = "contract:";

/// Maximum number of contiguous same-line string literals joined when
/// recognizing path-join calls (`filepath.Join`, `os.path.join`, `path.join`).
const MAX_PATH_JOIN_SEGMENTS: usize = 12;

/// Canonical synthetic node ID for a checked-in contract artifact.
pub fn contract_node_id(rel_path: &str) -> String {
    format!("{CONTRACT_NODE_PREFIX}{rel_path}")
}

/// The self-`Defines` edge that stands for the contract node `node_id`.
fn contract_node_edge(node_id: &str) -> ResolvedEdge {
    ResolvedEdge::resolved(
        node_id.to_string(),
        node_id.to_string(),
        node_id.to_string(),
        node_id.to_string(),
        EdgeKind::Defines,
        Arc::new(Resolution::Structural {
            target_symbol: node_id.to_string(),
            target_file: node_id.to_string(),
        }),
        Some("Shared protocol/schema contract boundary node".to_string()),
    )
}

/// The boundary node of every contract in `contracts`, as a full resolve
/// emits them.
///
/// Their source is the node itself, not a file, so they are in no file's
/// share of a resolution: whoever reassembles one from per-file state calls
/// this to put them back
/// ([`super::ResolutionEdgesSnapshot::restore_contract_nodes`]).
pub fn contract_node_edges(contracts: &[devmap_extract::ContractArtifact]) -> Vec<ResolvedEdge> {
    contracts
        .iter()
        .map(|contract| contract_node_edge(&contract_node_id(&contract.path)))
        .collect()
}

impl Resolver {
    /// Emit synthetic structural contract nodes and deterministic `DependsOn`
    /// edges from source/test files whose static string literals reference a
    /// unique contract artifact by path or declared contract ID.
    pub(super) fn emit_contract_edges(
        &self,
        extractions: &[Extraction],
        edges: &mut Vec<ResolvedEdge>,
    ) {
        self.emit_contract_edges_inner(extractions, true, edges);
    }

    /// Emit only per-file `DependsOn` contract edges for `extractions`, without
    /// duplicating the synthetic `contract:<path>` self-`Defines` nodes already
    /// present in a persisted resolution snapshot.
    pub(super) fn emit_contract_edges_for_files(
        &self,
        extractions: &[Extraction],
        edges: &mut Vec<ResolvedEdge>,
    ) {
        self.emit_contract_edges_inner(extractions, false, edges);
    }

    pub(super) fn contract_matcher(&self) -> ContractMatcher<'_> {
        let mut contract_by_path: BTreeMap<&str, String> = BTreeMap::new();
        let mut contract_filenames: BTreeSet<&str> = BTreeSet::new();
        let mut id_counts: BTreeMap<&str, usize> = BTreeMap::new();
        let mut id_target: BTreeMap<&str, String> = BTreeMap::new();
        let mut synthetic_nodes: Vec<String> = Vec::with_capacity(self.contracts.len());

        for contract in &self.contracts {
            let node_id = contract_node_id(&contract.path);
            contract_by_path.insert(contract.path.as_str(), node_id.clone());
            if let Some(file_name) = contract.path.rsplit('/').next() {
                if !file_name.is_empty() {
                    contract_filenames.insert(file_name);
                }
            }
            for id in &contract.ids {
                *id_counts.entry(id.as_str()).or_insert(0) += 1;
                id_target.insert(id.as_str(), node_id.clone());
            }
            synthetic_nodes.push(node_id);
        }

        let contract_by_unique_id: BTreeMap<&str, String> = id_target
            .into_iter()
            .filter(|(id, _)| id_counts.get(id).copied() == Some(1))
            .collect();

        ContractMatcher {
            contract_by_path,
            contract_filenames,
            contract_by_unique_id,
            synthetic_nodes,
        }
    }

    fn emit_contract_edges_inner(
        &self,
        extractions: &[Extraction],
        emit_synthetic_nodes: bool,
        edges: &mut Vec<ResolvedEdge>,
    ) {
        if self.contracts.is_empty() {
            return;
        }
        let matcher = self.contract_matcher();
        if emit_synthetic_nodes {
            matcher.emit_synthetic_nodes(edges);
        }
        for ext in extractions {
            matcher.emit_for_file(ext, edges);
        }
    }
}

pub(super) struct ContractMatcher<'a> {
    contract_by_path: BTreeMap<&'a str, String>,
    contract_filenames: BTreeSet<&'a str>,
    contract_by_unique_id: BTreeMap<&'a str, String>,
    synthetic_nodes: Vec<String>,
}

impl<'a> ContractMatcher<'a> {
    pub(super) fn is_empty(&self) -> bool {
        self.synthetic_nodes.is_empty()
    }

    pub(super) fn emit_synthetic_nodes(&self, edges: &mut Vec<ResolvedEdge>) {
        edges.extend(self.synthetic_nodes.iter().map(|id| contract_node_edge(id)));
    }

    pub(super) fn emit_for_file(&self, ext: &Extraction, edges: &mut Vec<ResolvedEdge>) {
        if self.synthetic_nodes.is_empty() || ext.literals.is_empty() {
            return;
        }
        let mut matched_contracts: BTreeSet<String> = BTreeSet::new();
        let mut by_line: BTreeMap<u32, Vec<(usize, &str)>> = BTreeMap::new();

        for lit in &ext.literals {
            if lit.in_cfg_test {
                continue;
            }
            let value = lit.value.as_str();
            if let Some(node_id) = self.contract_by_unique_id.get(value) {
                matched_contracts.insert(node_id.clone());
            } else if let Some(node_id) =
                resolve_path_literal(&ext.file_path, value, &self.contract_by_path)
            {
                matched_contracts.insert(node_id);
            }
            by_line
                .entry(lit.line)
                .or_default()
                .push((lit.start_byte, value));
        }

        // Recognize multi-segment path joins on the same line, such as
        // Go `filepath.Join("..", "..", "protocols", "devmap", "stdio.v1.json")`.
        for mut line_literals in by_line.into_values() {
            if line_literals.len() < 2 {
                continue;
            }
            if !line_literals
                .iter()
                .any(|(_, val)| self.contract_filenames.contains(*val))
            {
                continue;
            }
            line_literals.sort_by_key(|(start_byte, _)| *start_byte);
            for end in 0..line_literals.len() {
                if !self.contract_filenames.contains(line_literals[end].1) {
                    continue;
                }
                let earliest = end.saturating_sub(MAX_PATH_JOIN_SEGMENTS - 1);
                for start in (earliest..end).rev() {
                    if !is_path_join_segment(line_literals[start].1) {
                        break;
                    }
                    let joined: String = line_literals[start..=end]
                        .iter()
                        .map(|(_, seg)| *seg)
                        .collect::<Vec<_>>()
                        .join("/");
                    if let Some(node_id) =
                        resolve_path_literal(&ext.file_path, &joined, &self.contract_by_path)
                    {
                        matched_contracts.insert(node_id);
                        break;
                    }
                }
            }
        }

        for contract_node in matched_contracts {
            let contract_path = contract_node
                .strip_prefix(CONTRACT_NODE_PREFIX)
                .unwrap_or(&contract_node);
            edges.push(ResolvedEdge::resolved(
                ext.file_path.clone(),
                contract_node.clone(),
                ext.file_path.clone(),
                contract_node.clone(),
                EdgeKind::DependsOn,
                Arc::new(Resolution::Structural {
                    target_symbol: contract_node.clone(),
                    target_file: contract_node.clone(),
                }),
                Some(format!("Contract reference: {contract_path}")),
            ));
        }
    }
}

fn is_path_join_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment.len() <= 256
        && !segment.starts_with('-')
        && !segment
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, ':' | ';' | '\0'))
}

fn resolve_path_literal(
    source_file: &str,
    raw: &str,
    contract_by_path: &BTreeMap<&str, String>,
) -> Option<String> {
    if raw.is_empty() || raw.len() > 512 || raw.chars().any(|c| c.is_whitespace() || c == '\0') {
        return None;
    }
    let normalized = raw.replace('\\', "/");

    // 1. Direct repo-relative path literal (with optional leading `./`).
    let direct = normalized.trim_start_matches("./");
    if let Some(node_id) = contract_by_path.get(direct) {
        return Some(node_id.clone());
    }

    // 2. Relative path resolved from the source file's parent directory.
    let parent_dir = source_file
        .rsplit_once('/')
        .map(|(dir, _)| dir)
        .unwrap_or("");
    if let Some(resolved) = resolve_relative_repo_path(parent_dir, &normalized) {
        if let Some(node_id) = contract_by_path.get(resolved.as_str()) {
            return Some(node_id.clone());
        }
    }

    // 3. Root/manifest-dir anchored path with leading `/` and/or `../`
    //    (e.g. `concat!(env!("CARGO_MANIFEST_DIR"), "/../../protocols/schema-versions/v1.json")`).
    let had_leading_slash = normalized.starts_with('/');
    let mut rest = normalized.trim_start_matches('/');
    let mut stripped_parent = false;
    loop {
        if let Some(after) = rest.strip_prefix("../") {
            rest = after;
            stripped_parent = true;
        } else if let Some(after) = rest.strip_prefix("./") {
            rest = after;
        } else {
            break;
        }
    }
    if (had_leading_slash || stripped_parent) && rest.contains('/') {
        if let Some(node_id) = contract_by_path.get(rest) {
            return Some(node_id.clone());
        }
    }

    None
}

fn resolve_relative_repo_path(base_dir: &str, rel: &str) -> Option<String> {
    if rel.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&str> = if base_dir.is_empty() {
        Vec::new()
    } else {
        base_dir.split('/').filter(|p| !p.is_empty()).collect()
    };
    for segment in rel.split('/') {
        match segment {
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

#[cfg(all(test, feature = "parse"))]
mod tests {
    use super::*;
    use devmap_extract::{extract_file, ContractArtifact, ProjectManifests};

    #[test]
    fn binds_exact_relative_manifest_and_path_join_literals_and_unique_ids() {
        let manifests = ProjectManifests {
            contracts: vec![
                ContractArtifact {
                    path: "protocols/example/wire.v1.json".to_string(),
                    ids: vec!["example-wire/v1".to_string()],
                },
                ContractArtifact {
                    path: "protocols/example/versions.v1.json".to_string(),
                    ids: vec![],
                },
                ContractArtifact {
                    path: "protocols/example/notes.v1.md".to_string(),
                    ids: vec![],
                },
            ],
            ..Default::default()
        };

        let extractions = vec![
            // Go test using filepath.Join("..", "..", "..", "..", "protocols", "example", "wire.v1.json")
            extract_file(
                "backend/go_orchestrator/dc/example/wire_contract_test.go",
                r#"package example
import "path/filepath"
var contractPath = filepath.Join("..", "..", "..", "..", "protocols", "example", "wire.v1.json")
"#,
            ),
            // Rust test using CARGO_MANIFEST_DIR + "/../../protocols/example/versions.v1.json"
            extract_file(
                "rust/example-cli/tests/versions_manifest.rs",
                r#"fn manifest() -> &'static str {
    concat!(env!("CARGO_MANIFEST_DIR"), "/../../protocols/example/versions.v1.json")
}
"#,
            ),
            // Rust producer referencing exact contract ID
            extract_file(
                "rust/example-cli/src/main.rs",
                r#"const CONTRACT_ID: &str = "example-wire/v1";
fn main() { let _ = CONTRACT_ID; }
"#,
            ),
            // Free-text error message and comment containing path must NOT bind
            extract_file(
                "backend/go_orchestrator/dc/verify/interop_test.go",
                r#"package verify
// protocols/example/notes.v1.md is documented here
func check() string { return "health carries no schema_version; protocols/example/notes.v1.md" }
"#,
            ),
        ];

        let mut resolver = Resolver::new();
        resolver.index_project_manifests(&manifests);
        resolver.index_extractions(&extractions);
        let result = resolver.resolve_all(&extractions).unwrap();

        let depends_on: Vec<(&str, &str)> = result
            .edges
            .iter()
            .filter(|e| e.edge_kind == EdgeKind::DependsOn)
            .map(|e| (e.source_file.as_str(), e.target_file.as_str()))
            .collect();

        assert_eq!(
            depends_on,
            vec![
                (
                    "backend/go_orchestrator/dc/example/wire_contract_test.go",
                    "contract:protocols/example/wire.v1.json",
                ),
                (
                    "rust/example-cli/src/main.rs",
                    "contract:protocols/example/wire.v1.json",
                ),
                (
                    "rust/example-cli/tests/versions_manifest.rs",
                    "contract:protocols/example/versions.v1.json",
                ),
            ]
        );

        // All 3 contracts have structural self-defining nodes even if unreferenced.
        let defined_contracts: Vec<&str> = result
            .edges
            .iter()
            .filter(|e| e.edge_kind == EdgeKind::Defines && e.target_file.starts_with("contract:"))
            .map(|e| e.target_file.as_str())
            .collect();
        assert_eq!(
            defined_contracts,
            vec![
                "contract:protocols/example/notes.v1.md",
                "contract:protocols/example/versions.v1.json",
                "contract:protocols/example/wire.v1.json",
            ]
        );
    }

    #[test]
    fn duplicate_contract_ids_do_not_bind_ambiguously() {
        let manifests = ProjectManifests {
            contracts: vec![
                ContractArtifact {
                    path: "protocols/a.json".to_string(),
                    ids: vec!["shared-id/v1".to_string()],
                },
                ContractArtifact {
                    path: "protocols/b.json".to_string(),
                    ids: vec!["shared-id/v1".to_string()],
                },
            ],
            ..Default::default()
        };
        let extractions = vec![extract_file(
            "src/app.rs",
            r#"const ID: &str = "shared-id/v1"; fn f() { let _ = ID; }"#,
        )];

        let mut resolver = Resolver::new();
        resolver.index_project_manifests(&manifests);
        resolver.index_extractions(&extractions);
        let result = resolver.resolve_all(&extractions).unwrap();

        assert!(
            !result
                .edges
                .iter()
                .any(|e| e.edge_kind == EdgeKind::DependsOn),
            "ambiguous contract ID must not bind"
        );
    }

    #[test]
    fn cfg_test_literals_do_not_emit_contract_depends_on_edges() {
        let manifests = ProjectManifests {
            contracts: vec![
                ContractArtifact {
                    path: "protocols/test-paths/v1.json".to_string(),
                    ids: vec!["test-paths/v1".to_string()],
                },
                ContractArtifact {
                    path: "protocols/devmap/tools.v1.json".to_string(),
                    ids: vec!["devmap-tools/v1".to_string()],
                },
            ],
            ..Default::default()
        };

        let extractions = vec![
            // Production module whose only reference to test-paths/v1.json sits inside #[cfg(test)].
            extract_file(
                "rust/dc-verify/src/rigor.rs",
                r#"pub fn check() -> bool { true }

#[cfg(test)]
mod tests {
    const FIXTURE: &str = include_str!("../../../protocols/test-paths/v1.json");
    const ID: &str = "test-paths/v1";

    #[test]
    fn conformance() {
        let joined = format!("{}/{}/{}", "protocols", "test-paths", "v1.json");
        let _ = (FIXTURE, ID, joined);
    }
}
"#,
            ),
            // Production module referencing a production contract outside #[cfg(test)] and a test fixture inside #[cfg(test)].
            extract_file(
                "rust/devmap-query/src/guides.rs",
                r#"pub const TOOLS_CONTRACT: &str = "devmap-tools/v1";

#[cfg(test)]
mod tests {
    const FIXTURE: &str = include_str!("../../../protocols/test-paths/v1.json");
    #[test]
    fn check() { let _ = FIXTURE; }
}
"#,
            ),
        ];

        // `devmap literals` must still surface the #[cfg(test)] literal.
        assert!(
            extractions[0]
                .literals
                .iter()
                .any(|lit| lit.value == "../../../protocols/test-paths/v1.json" && lit.in_cfg_test),
            "cfg(test) literal must remain indexed with in_cfg_test = true"
        );

        let mut resolver = Resolver::new();
        resolver.index_project_manifests(&manifests);
        resolver.index_extractions(&extractions);
        let result = resolver.resolve_all(&extractions).unwrap();

        let depends_on: Vec<(&str, &str)> = result
            .edges
            .iter()
            .filter(|e| e.edge_kind == EdgeKind::DependsOn)
            .map(|e| (e.source_file.as_str(), e.target_file.as_str()))
            .collect();

        assert_eq!(
            depends_on,
            vec![(
                "rust/devmap-query/src/guides.rs",
                "contract:protocols/devmap/tools.v1.json",
            )]
        );
    }
}
