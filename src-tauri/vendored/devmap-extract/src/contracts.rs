//! Checked-in protocol and schema contract artifacts collected alongside
//! project manifests.
//!
//! Shared interface specifications (`protocols/`, `.proto`, OpenAPI, JSON
//! Schema) bind producers and consumers across language boundaries. Collecting
//! them in the manifest pass lets `devmap-resolve` emit synthetic structural
//! contract nodes (`contract:<repo-relative-path>`) and bind explicit static
//! references in source and contract tests deterministically.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// One checked-in protocol or schema contract artifact in the indexed tree.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
pub struct ContractArtifact {
    /// Repo-relative path with `/` separators (e.g. `protocols/devmap/stdio.v1.json`).
    pub path: String,
    /// Declared contract identifiers extracted from the artifact itself
    /// (e.g. JSON `"contract"` or `"$id"`), sorted and deduplicated.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ids: Vec<String>,
}

/// Cheap filename-only prefilter for the parallel manifest walk.
///
/// Matches any file name that *might* be a contract artifact so the walker
/// avoids `stat` calls on ordinary source files. Callers still verify the
/// full repo-relative path with [`is_contract_artifact_path`].
pub(crate) fn is_potential_contract_file_name(file_name: &str) -> bool {
    is_standalone_contract_file_name(file_name)
        || file_name.ends_with(".json")
        || file_name.ends_with(".md")
}

/// File names that are contract artifacts regardless of directory:
/// `.proto`, JSON Schema (`*.schema.json`), and OpenAPI/Swagger specs.
fn is_standalone_contract_file_name(file_name: &str) -> bool {
    file_name.ends_with(".proto")
        || file_name.ends_with(".schema.json")
        || matches!(
            file_name,
            "openapi.json"
                | "openapi.yaml"
                | "openapi.yml"
                | "swagger.json"
                | "swagger.yaml"
                | "swagger.yml"
        )
        || file_name.ends_with(".openapi.json")
        || file_name.ends_with(".openapi.yaml")
        || file_name.ends_with(".openapi.yml")
}

/// Whether `rel_path` (repo-relative, `/` or `\` separated) names a checked-in
/// contract artifact that should be indexed as a structural boundary node.
///
/// Admits:
/// - JSON and Markdown protocol specs under `protocols/`
/// - Standard `.proto` files
/// - Standard JSON Schema files (`*.schema.json`)
/// - Standard OpenAPI / Swagger specification files
pub fn is_contract_artifact_path(rel_path: &str) -> bool {
    let normalized = rel_path.replace('\\', "/");
    let normalized = normalized.trim_start_matches("./");
    let file_name = normalized.rsplit('/').next().unwrap_or(normalized);
    if file_name.is_empty() {
        return false;
    }
    if is_standalone_contract_file_name(file_name) {
        return true;
    }
    if normalized.starts_with("protocols/")
        && (file_name.ends_with(".json") || file_name.ends_with(".md"))
    {
        return true;
    }
    false
}

/// Extract explicit, declared contract identifiers from a contract artifact's
/// bytes. Never infers identifiers from free-text prose or comments.
///
/// Currently reads:
/// - JSON top-level string fields `"contract"` and `"$id"`
/// - YAML top-level scalar fields `x-contract` and `$id`
pub fn parse_contract_ids(rel_path: &str, source: &str) -> Vec<String> {
    let mut ids = BTreeSet::new();
    let lower = rel_path.to_ascii_lowercase();
    if lower.ends_with(".json") {
        if let Ok(serde_json::Value::Object(map)) =
            serde_json::from_str::<serde_json::Value>(source)
        {
            for key in ["contract", "$id"] {
                if let Some(value) = map.get(key).and_then(serde_json::Value::as_str) {
                    let trimmed = value.trim();
                    if is_valid_contract_id(trimmed) {
                        ids.insert(trimmed.to_string());
                    }
                }
            }
        }
    } else if lower.ends_with(".yaml") || lower.ends_with(".yml") {
        for raw_line in source.lines() {
            // Only top-level (unindented) keys.
            if raw_line.starts_with(' ') || raw_line.starts_with('\t') {
                continue;
            }
            let line = raw_line.trim();
            for prefix in ["x-contract:", "$id:"] {
                if let Some(rest) = line.strip_prefix(prefix) {
                    let value = rest
                        .split('#')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .trim_matches('"')
                        .trim_matches('\'')
                        .trim();
                    if is_valid_contract_id(value) {
                        ids.insert(value.to_string());
                    }
                }
            }
        }
    }
    ids.into_iter().collect()
}

fn is_valid_contract_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_whitespace)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_protocols_proto_schema_and_openapi_artifacts() {
        for path in [
            "protocols/example/wire.v1.json",
            "protocols/example/notes.v1.md",
            "protocols/example/negotiation.v1.json",
            "protocols/example/versions.v1.json",
            "protocols/example/paths.v1.json",
            "protocols/example/v1.schema.json",
            "api/v1/service.proto",
            "backend/contracts/event.schema.json",
            "docs/openapi.yaml",
            "api/billing.openapi.json",
            "spec/swagger.yml",
        ] {
            assert!(is_contract_artifact_path(path), "should match {path}");
        }
        for path in [
            "package.json",
            "tsconfig.json",
            "README.md",
            "docs/guide.md",
            "src/data.json",
            "protocols/README.txt",
        ] {
            assert!(!is_contract_artifact_path(path), "should not match {path}");
        }
    }

    #[test]
    fn parses_declared_json_and_yaml_contract_ids() {
        let json = r#"{
            "contract": "example-wire/v1",
            "$id": "https://example.local/protocols/example/wire.v1.json",
            "about": "prose ignored"
        }"#;
        assert_eq!(
            parse_contract_ids("protocols/example/wire.v1.json", json),
            vec![
                "example-wire/v1".to_string(),
                "https://example.local/protocols/example/wire.v1.json".to_string(),
            ]
        );

        let yaml = "openapi: 3.1.0\nx-contract: \"billing-api/v2\"\ninfo:\n  title: Billing\n";
        assert_eq!(
            parse_contract_ids("api/openapi.yaml", yaml),
            vec!["billing-api/v2".to_string()]
        );

        // Markdown prose is never mined for contract IDs.
        assert!(
            parse_contract_ids("protocols/example/notes.v1.md", "# Notes v1\ncontract: foo")
                .is_empty()
        );
    }
}
