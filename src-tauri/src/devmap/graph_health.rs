//! Typed loader for `code_graph.json` health panels (`god_nodes`,
//! `circular_imports`, `hotspots`) and their `devmap_rust` provenance flags.
//!
//! Reads `meta` directly from on-disk `code_graph.json` without running
//! `devmap_query::viz::build_payload` or projecting canvas nodes. Does not
//! compute any graph metrics locally — it surfaces only what `devmap-query`
//! and `devmap-analyze` already wrote into the artifact.

use crate::engine::git_cli::validate_repo;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::viz::code_graph_path;

/// One heavily-connected node from `code_graph.json`'s `meta.god_nodes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeGraphGodNode {
    pub id: String,
    pub path: String,
    pub name: String,
    pub degree: u32,
    pub fan_in: u32,
    pub fan_out: u32,
}

/// One file-import strongly connected component from `meta.circular_imports`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeGraphImportCycle {
    pub nodes: Vec<String>,
    pub length: usize,
}

/// One churn x coupling hotspot from `meta.hotspots`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodeGraphHotspot {
    pub path: String,
    pub churn: u32,
    pub fan_in: u32,
    pub score: f64,
}

/// Health panels and provenance metadata read directly from `code_graph.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodeGraphHealth {
    pub available: bool,
    pub reason: Option<String>,
    pub path: Option<String>,
    #[serde(default)]
    pub generation_id: Option<i64>,
    #[serde(default)]
    pub analysis_status: Option<String>,
    #[serde(default)]
    pub god_nodes: Vec<CodeGraphGodNode>,
    #[serde(default)]
    pub god_nodes_computed: bool,
    #[serde(default)]
    pub god_nodes_shown: usize,
    #[serde(default)]
    pub god_nodes_total: usize,
    #[serde(default)]
    pub god_nodes_truncated: bool,
    #[serde(default)]
    pub circular_imports: Vec<CodeGraphImportCycle>,
    #[serde(default)]
    pub circular_imports_computed: bool,
    #[serde(default)]
    pub circular_imports_shown: usize,
    #[serde(default)]
    pub circular_imports_total: usize,
    #[serde(default)]
    pub circular_imports_truncated: bool,
    #[serde(default)]
    pub hotspots: Vec<CodeGraphHotspot>,
    #[serde(default)]
    pub hotspots_computed: bool,
    #[serde(default)]
    pub hotspots_unavailable_reason: String,
    #[serde(default)]
    pub hotspots_shown: usize,
    #[serde(default)]
    pub hotspots_total: usize,
    #[serde(default)]
    pub hotspots_truncated: bool,
    #[serde(default)]
    pub hotspots_churn_truncated: bool,
    #[serde(default)]
    pub unavailable: Vec<String>,
}

impl CodeGraphHealth {
    pub fn unavailable(reason: impl Into<String>, path: Option<String>) -> Self {
        let reason = reason.into();
        Self {
            available: false,
            reason: Some(reason.clone()),
            path,
            generation_id: None,
            analysis_status: None,
            god_nodes: Vec::new(),
            god_nodes_computed: false,
            god_nodes_shown: 0,
            god_nodes_total: 0,
            god_nodes_truncated: false,
            circular_imports: Vec::new(),
            circular_imports_computed: false,
            circular_imports_shown: 0,
            circular_imports_total: 0,
            circular_imports_truncated: false,
            hotspots: Vec::new(),
            hotspots_computed: false,
            hotspots_unavailable_reason: reason,
            hotspots_shown: 0,
            hotspots_total: 0,
            hotspots_truncated: false,
            hotspots_churn_truncated: false,
            unavailable: Vec::new(),
        }
    }
}

/// Parse health panels and provenance flags from raw `code_graph.json` text.
pub fn parse_code_graph_health(raw: &str, path: Option<String>) -> CodeGraphHealth {
    let doc: Value = match serde_json::from_str(raw) {
        Ok(doc) => doc,
        Err(error) => {
            return CodeGraphHealth::unavailable(
                format!("failed to parse code_graph.json: {error}"),
                path,
            );
        }
    };
    let Some(meta) = doc.get("meta").and_then(Value::as_object) else {
        return CodeGraphHealth::unavailable("code_graph.json is missing a `meta` object", path);
    };
    let rust_meta = meta.get("devmap_rust").and_then(Value::as_object);

    let god_nodes: Vec<CodeGraphGodNode> = match meta.get("god_nodes") {
        Some(value) => match serde_json::from_value(value.clone()) {
            Ok(items) => items,
            Err(error) => {
                return CodeGraphHealth::unavailable(
                    format!("invalid meta.god_nodes in code_graph.json: {error}"),
                    path,
                );
            }
        },
        None => Vec::new(),
    };
    let circular_imports: Vec<CodeGraphImportCycle> = match meta.get("circular_imports") {
        Some(value) => match serde_json::from_value(value.clone()) {
            Ok(items) => items,
            Err(error) => {
                return CodeGraphHealth::unavailable(
                    format!("invalid meta.circular_imports in code_graph.json: {error}"),
                    path,
                );
            }
        },
        None => Vec::new(),
    };
    let hotspots: Vec<CodeGraphHotspot> = match meta.get("hotspots") {
        Some(value) => match serde_json::from_value(value.clone()) {
            Ok(items) => items,
            Err(error) => {
                return CodeGraphHealth::unavailable(
                    format!("invalid meta.hotspots in code_graph.json: {error}"),
                    path,
                );
            }
        },
        None => Vec::new(),
    };

    let bool_field = |key: &str| -> bool {
        rust_meta
            .and_then(|m| m.get(key))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    };
    let usize_field = |key: &str, fallback: usize| -> usize {
        rust_meta
            .and_then(|m| m.get(key))
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(fallback)
    };
    let str_field = |key: &str| -> String {
        rust_meta
            .and_then(|m| m.get(key))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };

    let god_nodes_shown = usize_field("god_nodes_shown", god_nodes.len());
    let god_nodes_total = usize_field("god_nodes_total", god_nodes_shown);
    let circular_imports_shown = usize_field("circular_imports_shown", circular_imports.len());
    let circular_imports_total = usize_field("circular_imports_total", circular_imports_shown);
    let hotspots_shown = usize_field("hotspots_shown", hotspots.len());
    let hotspots_total = usize_field("hotspots_total", hotspots_shown);
    let hotspots_computed = bool_field("hotspots_computed");
    let mut hotspots_unavailable_reason = str_field("hotspots_unavailable_reason");
    if !hotspots_computed && hotspots_unavailable_reason.is_empty() {
        hotspots_unavailable_reason =
            "hotspots were not computed in this code_graph.json".to_string();
    }

    let generation_id = rust_meta
        .and_then(|m| m.get("generation_id"))
        .and_then(Value::as_i64);
    let analysis_status = rust_meta
        .and_then(|m| m.get("analysis_status"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let unavailable = rust_meta
        .and_then(|m| m.get("unavailable"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    CodeGraphHealth {
        available: true,
        reason: None,
        path,
        generation_id,
        analysis_status,
        god_nodes,
        god_nodes_computed: bool_field("god_nodes_computed"),
        god_nodes_shown,
        god_nodes_total,
        god_nodes_truncated: bool_field("god_nodes_truncated"),
        circular_imports,
        circular_imports_computed: bool_field("circular_imports_computed"),
        circular_imports_shown,
        circular_imports_total,
        circular_imports_truncated: bool_field("circular_imports_truncated"),
        hotspots,
        hotspots_computed,
        hotspots_unavailable_reason,
        hotspots_shown,
        hotspots_total,
        hotspots_truncated: bool_field("hotspots_truncated"),
        hotspots_churn_truncated: bool_field("hotspots_churn_truncated"),
        unavailable,
    }
}

/// Load health panels directly from a repository's on-disk `code_graph.json`.
pub fn load_code_graph_health(repo_path: &str) -> CodeGraphHealth {
    let repo = match validate_repo(repo_path) {
        Ok(repo) => repo,
        Err(error) => return CodeGraphHealth::unavailable(error.into_message(), None),
    };
    let path = code_graph_path(&repo);
    let path_str = path.to_string_lossy().into_owned();
    if !path.is_file() {
        return CodeGraphHealth::unavailable(
            format!("no code graph at {path_str}; run Build Map first"),
            Some(path_str),
        );
    }
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) => {
            return CodeGraphHealth::unavailable(
                format!("failed to read code graph at {path_str}: {error}"),
                Some(path_str),
            );
        }
    };
    parse_code_graph_health(&raw, Some(path_str))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_god_nodes_circular_imports_hotspots_and_provenance_flags() {
        let raw = serde_json::json!({
            "nodes": [],
            "edges": [],
            "meta": {
                "god_nodes": [
                    {
                        "id": "src/hub.rs::dispatch",
                        "path": "src/hub.rs",
                        "name": "dispatch",
                        "degree": 42,
                        "fan_in": 30,
                        "fan_out": 12
                    }
                ],
                "circular_imports": [
                    {
                        "nodes": ["src/a.rs", "src/b.rs"],
                        "length": 2
                    }
                ],
                "hotspots": [
                    {
                        "path": "src/hub.rs",
                        "churn": 18,
                        "fan_in": 30,
                        "score": 540.0
                    }
                ],
                "devmap_rust": {
                    "generation_id": 7,
                    "analysis_status": "clean",
                    "god_nodes_computed": true,
                    "god_nodes_shown": 1,
                    "god_nodes_total": 18,
                    "god_nodes_truncated": true,
                    "circular_imports_computed": true,
                    "circular_imports_shown": 1,
                    "circular_imports_total": 3,
                    "circular_imports_truncated": true,
                    "hotspots_computed": true,
                    "hotspots_unavailable_reason": "",
                    "hotspots_shown": 1,
                    "hotspots_total": 25,
                    "hotspots_truncated": true,
                    "hotspots_churn_truncated": true,
                    "unavailable": ["partial_parse"]
                }
            }
        })
        .to_string();

        let health = parse_code_graph_health(&raw, Some("/repo/code_graph.json".into()));
        assert!(health.available);
        assert_eq!(health.reason, None);
        assert_eq!(health.generation_id, Some(7));
        assert_eq!(health.analysis_status.as_deref(), Some("clean"));
        assert_eq!(health.god_nodes.len(), 1);
        assert_eq!(health.god_nodes[0].name, "dispatch");
        assert!(health.god_nodes_computed);
        assert_eq!(health.god_nodes_shown, 1);
        assert_eq!(health.god_nodes_total, 18);
        assert!(health.god_nodes_truncated);
        assert_eq!(health.circular_imports.len(), 1);
        assert_eq!(health.circular_imports[0].length, 2);
        assert!(health.circular_imports_computed);
        assert_eq!(health.circular_imports_shown, 1);
        assert_eq!(health.circular_imports_total, 3);
        assert!(health.circular_imports_truncated);
        assert_eq!(health.hotspots.len(), 1);
        assert_eq!(health.hotspots[0].score, 540.0);
        assert!(health.hotspots_computed);
        assert_eq!(health.hotspots_unavailable_reason, "");
        assert_eq!(health.hotspots_shown, 1);
        assert_eq!(health.hotspots_total, 25);
        assert!(health.hotspots_truncated);
        assert!(health.hotspots_churn_truncated);
        assert_eq!(health.unavailable, vec!["partial_parse"]);
    }

    #[test]
    fn preserves_uncomputed_hotspots_reason_without_claiming_zero_hotspots() {
        let raw = serde_json::json!({
            "meta": {
                "god_nodes": [],
                "circular_imports": [],
                "hotspots": [],
                "devmap_rust": {
                    "god_nodes_computed": true,
                    "god_nodes_shown": 0,
                    "god_nodes_total": 0,
                    "god_nodes_truncated": false,
                    "circular_imports_computed": true,
                    "circular_imports_shown": 0,
                    "circular_imports_total": 0,
                    "circular_imports_truncated": false,
                    "hotspots_computed": false,
                    "hotspots_unavailable_reason": "no git history in churn window",
                    "hotspots_shown": 0,
                    "hotspots_total": 0,
                    "hotspots_truncated": false,
                    "hotspots_churn_truncated": false
                }
            }
        })
        .to_string();

        let health = parse_code_graph_health(&raw, None);
        assert!(health.available);
        assert!(!health.hotspots_computed);
        assert_eq!(
            health.hotspots_unavailable_reason,
            "no git history in churn window"
        );
    }

    #[test]
    fn reports_unavailable_cleanly_when_code_graph_file_is_missing() {
        let tmp = tempfile::tempdir().expect("tempdir");
        crate::test_support::git_in(tmp.path(), &["init", "-q"]);

        let health = load_code_graph_health(tmp.path().to_str().unwrap());
        assert!(!health.available);
        assert!(
            health
                .reason
                .as_deref()
                .is_some_and(|r| r.contains("no code graph")),
            "unexpected reason: {:?}",
            health.reason
        );
        assert!(health.path.is_some());
        assert!(!health.god_nodes_computed);
        assert!(!health.circular_imports_computed);
        assert!(!health.hotspots_computed);
        assert!(!health.hotspots_unavailable_reason.is_empty());
    }
}
