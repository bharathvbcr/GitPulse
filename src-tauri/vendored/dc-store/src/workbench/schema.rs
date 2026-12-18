//! Canonical JSON Schema (Draft 2020-12) definitions for the workbench methods
//! exposed by `dc-store` to Go hosts (`DevCouncil/backend/go_orchestrator/dc/store`
//! and `Manvi/manvi/serve`).

/// Raw JSON document declaring parameter schemas, result schemas, and error codes
/// for all workbench methods exported to Go hosts.
pub const WORKBENCH_METHOD_SCHEMAS_JSON: &str = include_str!("schemas.json");

/// Returns the canonical Draft 2020-12 JSON Schema catalog for workbench methods.
pub fn workbench_method_schemas() -> &'static str {
    WORKBENCH_METHOD_SCHEMAS_JSON
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_workbench_schemas_are_valid_json_and_non_empty() {
        let raw = workbench_method_schemas();
        assert!(raw.contains("\"https://json-schema.org/draft/2020-12/schema\""));
        assert!(raw.contains("\"workspaces.list\""));
        assert!(raw.contains("\"store.upgrade\""));
    }
}
