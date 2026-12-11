//! DevMap tool-name and schema parity for `waylode-mcp` (legacy alias `gitpulse-mcp`).
//!
//! All 12 shared `devmap_*` tool schemas, canonical argument types, and the
//! 15-field `devmap_status` payload builder come from the vendored,
//! transport-free `devmap-mcp-contract` crate (shared with upstream
//! `devmap-serve` without pulling `tokio`/`hyper`/`notify` or tree-sitter
//! grammars).
//!
//! Every call still requires Waylode's `repo_path` — this process mediates
//! many repositories. The standalone `devmap mcp` server accepts the same
//! argument and refuses first-wins when more than one store is in scope.

use crate::ipc_error::CommandError;
use serde_json::{json, Map, Value};

use crate::codeintel::{NameQueryOptions, WalkBounds};

use super::validate::{exact_int, validate, ToolArgs, Violation};
use super::{parse, repo_spec, tool};

/// The 12 shared `devmap_*` tools served by both `waylode-mcp` and `devmap mcp`.
///
/// Kept as a literal array so `scripts/check-schema-parity.mjs` can parse it
/// statically, while the compile-time assertion below guarantees exact parity
/// with `devmap_mcp_contract::SHARED_TOOL_NAMES`.
pub const TOOL_NAMES: &[&str] = &[
    "devmap_status",
    "devmap_search",
    "devmap_dependencies",
    "devmap_impact",
    "devmap_trace",
    "devmap_neighbors",
    "devmap_dead_symbols",
    "devmap_clones",
    "devmap_preview",
    "devmap_explore",
    "devmap_affected_tests",
    "devmap_ask_evidence",
];

const _: () = {
    assert!(
        TOOL_NAMES.len() == devmap_mcp_contract::SHARED_TOOL_NAMES.len(),
        "TOOL_NAMES length drifted from devmap_mcp_contract::SHARED_TOOL_NAMES"
    );
    let mut i = 0;
    while i < TOOL_NAMES.len() {
        let a = TOOL_NAMES[i].as_bytes();
        let b = devmap_mcp_contract::SHARED_TOOL_NAMES[i].as_bytes();
        assert!(a.len() == b.len(), "TOOL_NAMES entry drifted from contract");
        let mut j = 0;
        while j < a.len() {
            assert!(a[j] == b[j], "TOOL_NAMES entry drifted from contract");
            j += 1;
        }
        i += 1;
    }
};

/// Builds Waylode's `inputSchema.properties` for a shared `devmap_*` tool
/// directly from `devmap-mcp-contract`, prepending Waylode's required
/// `repo_path` property and annotating bounded string descriptions with their
/// character unit so Waylode's schema-unit invariants stay explicit.
fn contract_properties(tool_name: &str) -> Value {
    let schema = devmap_mcp_contract::tool_input_schema(tool_name)
        .unwrap_or_else(|| panic!("missing contract schema for {tool_name}"));
    let mut out = Map::new();
    out.insert("repo_path".into(), repo_spec().schema());
    if let Some(props) = schema.get("properties").and_then(Value::as_object) {
        for (key, value) in props {
            out.insert(key.clone(), with_char_unit_note(value.clone()));
        }
    }
    Value::Object(out)
}

fn with_char_unit_note(mut prop: Value) -> Value {
    let Some(obj) = prop.as_object_mut() else {
        return prop;
    };
    let ty = obj.get("type").and_then(Value::as_str);
    if ty == Some("string") && obj.get("enum").is_none() {
        if let Some(max) = obj.get("maxLength").and_then(Value::as_u64) {
            let desc = obj.get("description").and_then(Value::as_str).unwrap_or("");
            if !desc.contains("characters)") && !desc.contains("bytes, UTF-8)") {
                obj.insert(
                    "description".into(),
                    Value::String(format!("{desc} (at most {max} characters)")),
                );
            }
        }
    } else if ty == Some("array") {
        let item_max = obj
            .get("items")
            .and_then(|items| items.get("maxLength"))
            .and_then(Value::as_u64);
        if let Some(max) = item_max {
            let desc = obj.get("description").and_then(Value::as_str).unwrap_or("");
            if !desc.contains("characters)") && !desc.contains("bytes, UTF-8)") {
                obj.insert(
                    "description".into(),
                    Value::String(format!("{desc} (each item at most {max} characters)")),
                );
            }
        }
    }
    prop
}

/// Builds the schema `from_args` enforces: everything in `object_schema()`
/// (`type`, `required`, `additionalProperties: false`, `enum`, string/array
/// bounds) except numeric `minimum`/`maximum` (other than `minimum: 0` on
/// unsigned integer fields), matching `tool_args!` so direct `handle()` calls
/// let `WalkBounds::resolve()` refuse out-of-range numbers with `available: false`
/// while `handle_tool_call` enforces full `object_schema()` via `validate()`.
fn from_args_schema(mut schema: Value) -> Value {
    if let Some(props) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        for prop in props.values_mut() {
            if let Some(obj) = prop.as_object_mut() {
                match obj.get("type").and_then(Value::as_str) {
                    Some("integer") => {
                        obj.insert("maximum".into(), json!(u32::MAX));
                        if obj
                            .get("minimum")
                            .and_then(Value::as_i64)
                            .is_some_and(|m| m > 0)
                        {
                            obj.insert("minimum".into(), json!(0));
                        }
                    }
                    Some("number") => {
                        obj.remove("minimum");
                        obj.remove("maximum");
                    }
                    _ => {}
                }
            }
        }
    }
    schema
}

fn validated_object<'a>(
    schema: &Value,
    arguments: &'a Value,
) -> Result<&'a Map<String, Value>, Vec<Violation>> {
    let violations = validate(arguments, &from_args_schema(schema.clone()));
    if !violations.is_empty() {
        return Err(violations);
    }
    Ok(arguments
        .as_object()
        .expect("validate guarantees an object"))
}

fn get_str(obj: &Map<String, Value>, key: &str) -> Option<String> {
    obj.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn get_bool(obj: &Map<String, Value>, key: &str) -> Option<bool> {
    obj.get(key).and_then(Value::as_bool)
}

fn get_u32(obj: &Map<String, Value>, key: &str) -> Option<u32> {
    obj.get(key)
        .and_then(Value::as_number)
        .and_then(exact_int)
        .and_then(|n| u32::try_from(n).ok())
}

fn get_usize(obj: &Map<String, Value>, key: &str) -> Option<usize> {
    obj.get(key)
        .and_then(Value::as_number)
        .and_then(exact_int)
        .and_then(|n| usize::try_from(n).ok())
}

fn get_f32(obj: &Map<String, Value>, key: &str) -> Option<f32> {
    obj.get(key).and_then(Value::as_f64).map(|v| v as f32)
}

fn get_str_vec(obj: &Map<String, Value>, key: &str) -> Option<Vec<String>> {
    obj.get(key).and_then(Value::as_array).map(|arr| {
        arr.iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    })
}

#[cfg(test)]
fn insert_opt<T: serde::Serialize>(map: &mut Map<String, Value>, key: &str, value: &Option<T>) {
    if let Some(v) = value {
        map.insert(key.into(), json!(v));
    }
}

// ---------------------------------------------------------------------------
// Contract-backed ToolArgs structs for all 12 shared `devmap_*` tools.
// Each struct derives its JSON Schema from `devmap_mcp_contract` (+ required
// `repo_path`) and converts into the corresponding `devmap_mcp_contract::*Args`
// struct literal for compile-time drift detection.
// ---------------------------------------------------------------------------

pub(super) struct StatusArgs {
    pub repo_path: String,
}

impl StatusArgs {
    fn into_contract(self) -> (String, devmap_mcp_contract::StatusArgs) {
        (self.repo_path, devmap_mcp_contract::StatusArgs {})
    }
}

impl ToolArgs for StatusArgs {
    const FIELDS: &'static [&'static str] = &["repo_path"];
    fn properties() -> Value {
        contract_properties("devmap_status")
    }
    fn required() -> Vec<&'static str> {
        vec!["repo_path"]
    }
    fn from_args(arguments: &Value) -> Result<Self, Vec<Violation>> {
        let obj = validated_object(&Self::object_schema(), arguments)?;
        Ok(Self {
            repo_path: get_str(obj, "repo_path").expect("required"),
        })
    }
    #[cfg(test)]
    fn to_value(&self) -> Value {
        json!({ "repo_path": self.repo_path })
    }
}

pub(super) struct SearchArgs {
    pub repo_path: String,
    pub query: String,
    pub budget: Option<u32>,
    pub semantic: Option<bool>,
    pub paths: Option<Vec<String>>,
    pub path: Option<String>,
    pub languages: Option<Vec<String>>,
    pub language: Option<String>,
    pub kinds: Option<Vec<String>>,
    pub kind: Option<String>,
}

impl SearchArgs {
    fn into_contract(self) -> (String, devmap_mcp_contract::SearchArgs) {
        (
            self.repo_path,
            devmap_mcp_contract::SearchArgs {
                query: self.query,
                budget: self.budget.unwrap_or(devmap_mcp_contract::DEFAULT_BUDGET),
                semantic: self.semantic.unwrap_or(false),
                paths: self.paths.unwrap_or_default(),
                path: self.path,
                languages: self.languages.unwrap_or_default(),
                language: self.language,
                kinds: self.kinds.unwrap_or_default(),
                kind: self.kind,
            },
        )
    }
}

impl ToolArgs for SearchArgs {
    const FIELDS: &'static [&'static str] = &[
        "repo_path",
        "query",
        "budget",
        "semantic",
        "paths",
        "path",
        "languages",
        "language",
        "kinds",
        "kind",
    ];
    fn properties() -> Value {
        contract_properties("devmap_search")
    }
    fn required() -> Vec<&'static str> {
        vec!["repo_path", "query"]
    }
    fn from_args(arguments: &Value) -> Result<Self, Vec<Violation>> {
        let obj = validated_object(&Self::object_schema(), arguments)?;
        Ok(Self {
            repo_path: get_str(obj, "repo_path").expect("required"),
            query: get_str(obj, "query").expect("required"),
            budget: get_u32(obj, "budget"),
            semantic: get_bool(obj, "semantic"),
            paths: get_str_vec(obj, "paths"),
            path: get_str(obj, "path"),
            languages: get_str_vec(obj, "languages"),
            language: get_str(obj, "language"),
            kinds: get_str_vec(obj, "kinds"),
            kind: get_str(obj, "kind"),
        })
    }
    #[cfg(test)]
    fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert("repo_path".into(), json!(self.repo_path));
        map.insert("query".into(), json!(self.query));
        insert_opt(&mut map, "budget", &self.budget);
        insert_opt(&mut map, "semantic", &self.semantic);
        insert_opt(&mut map, "paths", &self.paths);
        insert_opt(&mut map, "path", &self.path);
        insert_opt(&mut map, "languages", &self.languages);
        insert_opt(&mut map, "language", &self.language);
        insert_opt(&mut map, "kinds", &self.kinds);
        insert_opt(&mut map, "kind", &self.kind);
        Value::Object(map)
    }
}

pub(super) struct DependenciesArgs {
    pub repo_path: String,
    pub target: String,
    pub budget: Option<u32>,
    pub min_confidence: Option<f32>,
    pub min_rung: Option<String>,
}

impl DependenciesArgs {
    fn into_contract(self) -> (String, devmap_mcp_contract::DependenciesArgs) {
        (
            self.repo_path,
            devmap_mcp_contract::DependenciesArgs {
                target: self.target,
                budget: self.budget.unwrap_or(devmap_mcp_contract::DEFAULT_BUDGET),
                min_confidence: self.min_confidence.unwrap_or(0.0),
                min_rung: self.min_rung,
            },
        )
    }
}

impl ToolArgs for DependenciesArgs {
    const FIELDS: &'static [&'static str] = &[
        "repo_path",
        "target",
        "budget",
        "min_confidence",
        "min_rung",
    ];
    fn properties() -> Value {
        contract_properties("devmap_dependencies")
    }
    fn required() -> Vec<&'static str> {
        vec!["repo_path", "target"]
    }
    fn from_args(arguments: &Value) -> Result<Self, Vec<Violation>> {
        let obj = validated_object(&Self::object_schema(), arguments)?;
        Ok(Self {
            repo_path: get_str(obj, "repo_path").expect("required"),
            target: get_str(obj, "target").expect("required"),
            budget: get_u32(obj, "budget"),
            min_confidence: get_f32(obj, "min_confidence"),
            min_rung: get_str(obj, "min_rung"),
        })
    }
    #[cfg(test)]
    fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert("repo_path".into(), json!(self.repo_path));
        map.insert("target".into(), json!(self.target));
        insert_opt(&mut map, "budget", &self.budget);
        insert_opt(&mut map, "min_confidence", &self.min_confidence);
        insert_opt(&mut map, "min_rung", &self.min_rung);
        Value::Object(map)
    }
}

pub(super) struct ImpactArgs {
    pub repo_path: String,
    pub target: String,
    pub budget: Option<u32>,
    pub depth: Option<usize>,
    pub min_rung: Option<String>,
    pub layers: Option<bool>,
}

impl ImpactArgs {
    fn into_contract(self) -> (String, devmap_mcp_contract::ImpactArgs) {
        (
            self.repo_path,
            devmap_mcp_contract::ImpactArgs {
                target: self.target,
                budget: self.budget.unwrap_or(devmap_mcp_contract::DEFAULT_BUDGET),
                depth: self.depth.unwrap_or(devmap_mcp_contract::DEFAULT_DEPTH),
                min_rung: self.min_rung,
                layers: self.layers.unwrap_or(false),
            },
        )
    }
}

impl ToolArgs for ImpactArgs {
    const FIELDS: &'static [&'static str] = &[
        "repo_path",
        "target",
        "budget",
        "depth",
        "min_rung",
        "layers",
    ];
    fn properties() -> Value {
        contract_properties("devmap_impact")
    }
    fn required() -> Vec<&'static str> {
        vec!["repo_path", "target"]
    }
    fn from_args(arguments: &Value) -> Result<Self, Vec<Violation>> {
        let obj = validated_object(&Self::object_schema(), arguments)?;
        Ok(Self {
            repo_path: get_str(obj, "repo_path").expect("required"),
            target: get_str(obj, "target").expect("required"),
            budget: get_u32(obj, "budget"),
            depth: get_usize(obj, "depth"),
            min_rung: get_str(obj, "min_rung"),
            layers: get_bool(obj, "layers"),
        })
    }
    #[cfg(test)]
    fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert("repo_path".into(), json!(self.repo_path));
        map.insert("target".into(), json!(self.target));
        insert_opt(&mut map, "budget", &self.budget);
        insert_opt(&mut map, "depth", &self.depth);
        insert_opt(&mut map, "min_rung", &self.min_rung);
        insert_opt(&mut map, "layers", &self.layers);
        Value::Object(map)
    }
}

pub(super) struct TraceArgs {
    pub repo_path: String,
    pub from: String,
    pub to: Option<String>,
    pub budget: Option<u32>,
    pub depth: Option<usize>,
    pub min_rung: Option<String>,
}

impl TraceArgs {
    fn into_contract(self) -> (String, devmap_mcp_contract::TraceArgs) {
        (
            self.repo_path,
            devmap_mcp_contract::TraceArgs {
                from: self.from,
                to: self.to,
                budget: self.budget.unwrap_or(devmap_mcp_contract::DEFAULT_BUDGET),
                depth: self.depth.unwrap_or(devmap_mcp_contract::DEFAULT_DEPTH),
                min_rung: self.min_rung,
            },
        )
    }
}

impl ToolArgs for TraceArgs {
    const FIELDS: &'static [&'static str] =
        &["repo_path", "from", "to", "budget", "depth", "min_rung"];
    fn properties() -> Value {
        contract_properties("devmap_trace")
    }
    fn required() -> Vec<&'static str> {
        vec!["repo_path", "from"]
    }
    fn from_args(arguments: &Value) -> Result<Self, Vec<Violation>> {
        let obj = validated_object(&Self::object_schema(), arguments)?;
        Ok(Self {
            repo_path: get_str(obj, "repo_path").expect("required"),
            from: get_str(obj, "from").expect("required"),
            to: get_str(obj, "to"),
            budget: get_u32(obj, "budget"),
            depth: get_usize(obj, "depth"),
            min_rung: get_str(obj, "min_rung"),
        })
    }
    #[cfg(test)]
    fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert("repo_path".into(), json!(self.repo_path));
        map.insert("from".into(), json!(self.from));
        insert_opt(&mut map, "to", &self.to);
        insert_opt(&mut map, "budget", &self.budget);
        insert_opt(&mut map, "depth", &self.depth);
        insert_opt(&mut map, "min_rung", &self.min_rung);
        Value::Object(map)
    }
}

pub(super) struct NeighborsArgs {
    pub repo_path: String,
    pub targets: Vec<String>,
    pub budget: Option<u32>,
    pub depth: Option<usize>,
    pub min_confidence: Option<f32>,
    pub min_rung: Option<String>,
}

impl NeighborsArgs {
    fn into_contract(self) -> (String, devmap_mcp_contract::NeighborsArgs) {
        (
            self.repo_path,
            devmap_mcp_contract::NeighborsArgs {
                targets: self.targets,
                budget: self.budget.unwrap_or(devmap_mcp_contract::DEFAULT_BUDGET),
                depth: self.depth.unwrap_or(devmap_mcp_contract::DEFAULT_DEPTH),
                min_confidence: self.min_confidence.unwrap_or(0.0),
                min_rung: self.min_rung,
            },
        )
    }
}

impl ToolArgs for NeighborsArgs {
    const FIELDS: &'static [&'static str] = &[
        "repo_path",
        "targets",
        "budget",
        "depth",
        "min_confidence",
        "min_rung",
    ];
    fn properties() -> Value {
        contract_properties("devmap_neighbors")
    }
    fn required() -> Vec<&'static str> {
        vec!["repo_path", "targets"]
    }
    fn from_args(arguments: &Value) -> Result<Self, Vec<Violation>> {
        let obj = validated_object(&Self::object_schema(), arguments)?;
        Ok(Self {
            repo_path: get_str(obj, "repo_path").expect("required"),
            targets: get_str_vec(obj, "targets").expect("required"),
            budget: get_u32(obj, "budget"),
            depth: get_usize(obj, "depth"),
            min_confidence: get_f32(obj, "min_confidence"),
            min_rung: get_str(obj, "min_rung"),
        })
    }
    #[cfg(test)]
    fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert("repo_path".into(), json!(self.repo_path));
        map.insert("targets".into(), json!(self.targets));
        insert_opt(&mut map, "budget", &self.budget);
        insert_opt(&mut map, "depth", &self.depth);
        insert_opt(&mut map, "min_confidence", &self.min_confidence);
        insert_opt(&mut map, "min_rung", &self.min_rung);
        Value::Object(map)
    }
}

pub(super) struct DeadSymbolsArgs {
    pub repo_path: String,
    pub budget: Option<u32>,
}

impl DeadSymbolsArgs {
    fn into_contract(self) -> (String, devmap_mcp_contract::DeadSymbolsArgs) {
        (
            self.repo_path,
            devmap_mcp_contract::DeadSymbolsArgs {
                budget: self.budget.unwrap_or(devmap_mcp_contract::DEFAULT_BUDGET),
            },
        )
    }
}

impl ToolArgs for DeadSymbolsArgs {
    const FIELDS: &'static [&'static str] = &["repo_path", "budget"];
    fn properties() -> Value {
        contract_properties("devmap_dead_symbols")
    }
    fn required() -> Vec<&'static str> {
        vec!["repo_path"]
    }
    fn from_args(arguments: &Value) -> Result<Self, Vec<Violation>> {
        let obj = validated_object(&Self::object_schema(), arguments)?;
        Ok(Self {
            repo_path: get_str(obj, "repo_path").expect("required"),
            budget: get_u32(obj, "budget"),
        })
    }
    #[cfg(test)]
    fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert("repo_path".into(), json!(self.repo_path));
        insert_opt(&mut map, "budget", &self.budget);
        Value::Object(map)
    }
}

pub(super) struct ClonesArgs {
    pub repo_path: String,
    pub budget: Option<u32>,
    pub kind: Option<String>,
    pub min_nodes: Option<usize>,
    pub path: Option<String>,
}

impl ClonesArgs {
    fn into_contract(self) -> (String, devmap_mcp_contract::ClonesArgs) {
        (
            self.repo_path,
            devmap_mcp_contract::ClonesArgs {
                budget: self.budget.unwrap_or(devmap_mcp_contract::DEFAULT_BUDGET),
                kind: self.kind,
                min_nodes: self.min_nodes,
                path: self.path,
            },
        )
    }
}

impl ToolArgs for ClonesArgs {
    const FIELDS: &'static [&'static str] = &["repo_path", "budget", "kind", "min_nodes", "path"];
    fn properties() -> Value {
        contract_properties("devmap_clones")
    }
    fn required() -> Vec<&'static str> {
        vec!["repo_path"]
    }
    fn from_args(arguments: &Value) -> Result<Self, Vec<Violation>> {
        let obj = validated_object(&Self::object_schema(), arguments)?;
        Ok(Self {
            repo_path: get_str(obj, "repo_path").expect("required"),
            budget: get_u32(obj, "budget"),
            kind: get_str(obj, "kind"),
            min_nodes: get_usize(obj, "min_nodes"),
            path: get_str(obj, "path"),
        })
    }
    #[cfg(test)]
    fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert("repo_path".into(), json!(self.repo_path));
        insert_opt(&mut map, "budget", &self.budget);
        insert_opt(&mut map, "kind", &self.kind);
        insert_opt(&mut map, "min_nodes", &self.min_nodes);
        insert_opt(&mut map, "path", &self.path);
        Value::Object(map)
    }
}

pub(super) struct PreviewArgs {
    pub repo_path: String,
    pub file: String,
    pub content: String,
    pub budget: Option<u32>,
    pub min_confidence: Option<f32>,
}

impl PreviewArgs {
    fn into_contract(self) -> (String, devmap_mcp_contract::PreviewArgs) {
        (
            self.repo_path,
            devmap_mcp_contract::PreviewArgs {
                file: self.file,
                content: self.content,
                budget: self.budget.unwrap_or(devmap_mcp_contract::DEFAULT_BUDGET),
                min_confidence: self
                    .min_confidence
                    .unwrap_or(devmap_query::PREVIEW_CALLER_MIN_CONFIDENCE),
            },
        )
    }
}

impl ToolArgs for PreviewArgs {
    const FIELDS: &'static [&'static str] =
        &["repo_path", "file", "content", "budget", "min_confidence"];
    fn properties() -> Value {
        contract_properties("devmap_preview")
    }
    fn required() -> Vec<&'static str> {
        vec!["repo_path", "file", "content"]
    }
    fn from_args(arguments: &Value) -> Result<Self, Vec<Violation>> {
        let obj = validated_object(&Self::object_schema(), arguments)?;
        Ok(Self {
            repo_path: get_str(obj, "repo_path").expect("required"),
            file: get_str(obj, "file").expect("required"),
            content: get_str(obj, "content").expect("required"),
            budget: get_u32(obj, "budget"),
            min_confidence: get_f32(obj, "min_confidence"),
        })
    }
    #[cfg(test)]
    fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert("repo_path".into(), json!(self.repo_path));
        map.insert("file".into(), json!(self.file));
        map.insert("content".into(), json!(self.content));
        insert_opt(&mut map, "budget", &self.budget);
        insert_opt(&mut map, "min_confidence", &self.min_confidence);
        Value::Object(map)
    }
}

pub(super) struct ExploreArgs {
    pub repo_path: String,
    pub query: String,
    pub budget: Option<u32>,
    pub limit: Option<usize>,
    pub depth: Option<usize>,
    pub min_confidence: Option<f32>,
    pub paths: Option<Vec<String>>,
    pub path: Option<String>,
    pub languages: Option<Vec<String>>,
    pub language: Option<String>,
    pub kinds: Option<Vec<String>>,
    pub kind: Option<String>,
}

impl ExploreArgs {
    fn into_contract(self) -> (String, devmap_mcp_contract::ExploreArgs) {
        (
            self.repo_path,
            devmap_mcp_contract::ExploreArgs {
                query: self.query,
                budget: self.budget.unwrap_or(devmap_mcp_contract::DEFAULT_BUDGET),
                limit: self
                    .limit
                    .unwrap_or(devmap_mcp_contract::DEFAULT_EXPLORE_LIMIT),
                depth: self.depth.unwrap_or(devmap_mcp_contract::DEFAULT_DEPTH),
                min_confidence: self.min_confidence.unwrap_or(0.0),
                paths: self.paths.unwrap_or_default(),
                path: self.path,
                languages: self.languages.unwrap_or_default(),
                language: self.language,
                kinds: self.kinds.unwrap_or_default(),
                kind: self.kind,
            },
        )
    }
}

impl ToolArgs for ExploreArgs {
    const FIELDS: &'static [&'static str] = &[
        "repo_path",
        "query",
        "budget",
        "limit",
        "depth",
        "min_confidence",
        "paths",
        "path",
        "languages",
        "language",
        "kinds",
        "kind",
    ];
    fn properties() -> Value {
        contract_properties("devmap_explore")
    }
    fn required() -> Vec<&'static str> {
        vec!["repo_path", "query"]
    }
    fn from_args(arguments: &Value) -> Result<Self, Vec<Violation>> {
        let obj = validated_object(&Self::object_schema(), arguments)?;
        Ok(Self {
            repo_path: get_str(obj, "repo_path").expect("required"),
            query: get_str(obj, "query").expect("required"),
            budget: get_u32(obj, "budget"),
            limit: get_usize(obj, "limit"),
            depth: get_usize(obj, "depth"),
            min_confidence: get_f32(obj, "min_confidence"),
            paths: get_str_vec(obj, "paths"),
            path: get_str(obj, "path"),
            languages: get_str_vec(obj, "languages"),
            language: get_str(obj, "language"),
            kinds: get_str_vec(obj, "kinds"),
            kind: get_str(obj, "kind"),
        })
    }
    #[cfg(test)]
    fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert("repo_path".into(), json!(self.repo_path));
        map.insert("query".into(), json!(self.query));
        insert_opt(&mut map, "budget", &self.budget);
        insert_opt(&mut map, "limit", &self.limit);
        insert_opt(&mut map, "depth", &self.depth);
        insert_opt(&mut map, "min_confidence", &self.min_confidence);
        insert_opt(&mut map, "paths", &self.paths);
        insert_opt(&mut map, "path", &self.path);
        insert_opt(&mut map, "languages", &self.languages);
        insert_opt(&mut map, "language", &self.language);
        insert_opt(&mut map, "kinds", &self.kinds);
        insert_opt(&mut map, "kind", &self.kind);
        Value::Object(map)
    }
}

/// The options both name queries run with on this surface: the caller's
/// filters, a verified freshness verdict, and (for `explore`) the neighbourhood.
fn name_query_options(
    paths: Vec<String>,
    path: Option<String>,
    languages: Vec<String>,
    language: Option<String>,
    kinds: Vec<String>,
    kind: Option<String>,
    neighborhood: bool,
) -> NameQueryOptions {
    let joined = |list: Vec<String>, one: Option<String>| -> Vec<String> {
        list.into_iter().chain(one).collect()
    };
    NameQueryOptions {
        paths: joined(paths, path),
        languages: joined(languages, language),
        kinds: joined(kinds, kind),
        verify_freshness: true,
        neighborhood,
    }
}

pub(super) struct AffectedTestsArgs {
    pub repo_path: String,
    pub targets: Vec<String>,
    pub budget: Option<u32>,
    pub depth: Option<usize>,
    pub min_confidence: Option<f32>,
}

impl AffectedTestsArgs {
    fn into_contract(self) -> (String, devmap_mcp_contract::AffectedTestsArgs) {
        (
            self.repo_path,
            devmap_mcp_contract::AffectedTestsArgs {
                targets: self.targets,
                budget: self.budget.unwrap_or(devmap_mcp_contract::DEFAULT_BUDGET),
                depth: self.depth.unwrap_or(devmap_mcp_contract::DEFAULT_DEPTH),
                min_confidence: self.min_confidence.unwrap_or(0.0),
            },
        )
    }
}

impl ToolArgs for AffectedTestsArgs {
    const FIELDS: &'static [&'static str] =
        &["repo_path", "targets", "budget", "depth", "min_confidence"];
    fn properties() -> Value {
        contract_properties("devmap_affected_tests")
    }
    fn required() -> Vec<&'static str> {
        vec!["repo_path", "targets"]
    }
    fn from_args(arguments: &Value) -> Result<Self, Vec<Violation>> {
        let obj = validated_object(&Self::object_schema(), arguments)?;
        Ok(Self {
            repo_path: get_str(obj, "repo_path").expect("required"),
            targets: get_str_vec(obj, "targets").expect("required"),
            budget: get_u32(obj, "budget"),
            depth: get_usize(obj, "depth"),
            min_confidence: get_f32(obj, "min_confidence"),
        })
    }
    #[cfg(test)]
    fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert("repo_path".into(), json!(self.repo_path));
        map.insert("targets".into(), json!(self.targets));
        insert_opt(&mut map, "budget", &self.budget);
        insert_opt(&mut map, "depth", &self.depth);
        insert_opt(&mut map, "min_confidence", &self.min_confidence);
        Value::Object(map)
    }
}

pub(super) struct AskEvidenceArgs {
    pub repo_path: String,
    pub query: String,
    pub budget: Option<u32>,
    pub min_confidence: Option<f32>,
    pub paths: Option<Vec<String>>,
    pub languages: Option<Vec<String>>,
}

impl AskEvidenceArgs {
    fn into_contract(self) -> (String, devmap_mcp_contract::AskEvidenceArgs) {
        (
            self.repo_path,
            devmap_mcp_contract::AskEvidenceArgs {
                query: self.query,
                budget: self.budget.unwrap_or(devmap_mcp_contract::DEFAULT_BUDGET),
                min_confidence: self.min_confidence.unwrap_or(1.0),
                paths: self.paths.unwrap_or_default(),
                languages: self.languages.unwrap_or_default(),
            },
        )
    }
}

impl ToolArgs for AskEvidenceArgs {
    const FIELDS: &'static [&'static str] = &[
        "repo_path",
        "query",
        "budget",
        "min_confidence",
        "paths",
        "languages",
    ];
    fn properties() -> Value {
        contract_properties("devmap_ask_evidence")
    }
    fn required() -> Vec<&'static str> {
        vec!["repo_path", "query"]
    }
    fn from_args(arguments: &Value) -> Result<Self, Vec<Violation>> {
        let obj = validated_object(&Self::object_schema(), arguments)?;
        Ok(Self {
            repo_path: get_str(obj, "repo_path").expect("required"),
            query: get_str(obj, "query").expect("required"),
            budget: get_u32(obj, "budget"),
            min_confidence: get_f32(obj, "min_confidence"),
            paths: get_str_vec(obj, "paths"),
            languages: get_str_vec(obj, "languages"),
        })
    }
    #[cfg(test)]
    fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert("repo_path".into(), json!(self.repo_path));
        map.insert("query".into(), json!(self.query));
        insert_opt(&mut map, "budget", &self.budget);
        insert_opt(&mut map, "min_confidence", &self.min_confidence);
        insert_opt(&mut map, "paths", &self.paths);
        insert_opt(&mut map, "languages", &self.languages);
        Value::Object(map)
    }
}

/// The `CodeintelResponse<T>` envelope an agent reads before treating an empty
/// list as "nothing exists": freshness, availability, and what was withheld.
/// `item` describes one element of `items`.
fn envelope_schema(item: Value) -> Value {
    json!({
        "type": "object",
        "properties": {
            "source_freshness": { "type": "object" },
            "available": { "type": "boolean" },
            "reason": { "type": ["string", "null"] },
            "items": { "type": "array", "items": item },
            "total": { "type": "integer", "minimum": 0 },
            "shown": { "type": "integer", "minimum": 0 },
            "truncated": { "type": "boolean" },
            "walk_incomplete": { "type": "string" },
            "rungs": { "type": "object" },
            "scope": { "type": "object" }
        },
        "required": ["source_freshness", "available", "items", "total", "shown", "truncated"]
    })
}

fn edge_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "source_file": { "type": "string" },
            "target_file": { "type": "string" },
            "source_symbol": { "type": "string" },
            "target_symbol": { "type": "string" },
            "confidence": { "type": "number" }
        },
        "required": ["source_file", "target_file", "source_symbol", "target_symbol", "confidence"]
    })
}

/// The `available` / `reason` pair every composite answer leads with, plus the
/// fields it requires beyond them.
fn composite_schema(mut properties: Value, required: &[&str]) -> Value {
    let base = properties.as_object_mut().expect("properties object");
    base.insert("available".into(), json!({ "type": "boolean" }));
    base.insert("reason".into(), json!({ "type": ["string", "null"] }));
    let mut required: Vec<&str> = required.to_vec();
    required.push("available");
    json!({ "type": "object", "properties": properties, "required": required })
}

fn blast_radius_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "seeds": { "type": "array", "items": { "type": "string" } },
            "unmatched_targets": { "type": "array", "items": { "type": "string" } },
            "layers": envelope_schema(json!({ "type": "object" })),
            "total_impacted": { "type": "integer", "minimum": 0 }
        },
        "required": ["seeds", "unmatched_targets", "layers", "total_impacted"]
    })
}

/// `devmap_neighbors` answers `CodeintelResponse<CodeintelNeighbors>`;
/// `items[].callers` / `.callees` are themselves edge envelopes.
fn neighbors_output_schema() -> Value {
    envelope_schema(json!({
        "type": "object",
        "properties": {
            "target": { "type": "string" },
            "callers": envelope_schema(edge_schema()),
            "callees": envelope_schema(edge_schema())
        },
        "required": ["target", "callers", "callees"]
    }))
}

fn status_output_schema() -> Value {
    devmap_mcp_contract::status_output_schema()
}

fn impact_output_schema() -> Value {
    let mut schema = envelope_schema(edge_schema());
    schema["properties"]
        .as_object_mut()
        .expect("envelope properties")
        .insert("blast_radius".into(), blast_radius_schema());
    schema
}

fn search_output_schema() -> Value {
    envelope_schema(json!({
        "type": "object",
        "properties": {
            "symbol_name": { "type": "string" },
            "file_path": { "type": "string" },
            "kind": { "type": "string" },
            "span_start_line": { "type": "integer" },
            "span_end_line": { "type": "integer" },
            "source_span": { "type": "string" },
            "source_unavailable_reason": { "type": ["string", "null"] },
            "source_span_omitted_bytes": { "type": ["integer", "null"] },
            "score": { "type": "number" }
        },
        "required": ["symbol_name", "file_path", "kind", "score"]
    }))
}

fn dead_symbols_output_schema() -> Value {
    envelope_schema(json!({
        "type": "object",
        "properties": {
            "symbol_name": { "type": "string" },
            "file_path": { "type": "string" },
            "confidence": { "type": "number" },
            "is_exempt": { "type": "boolean" },
            "exemption_reason": { "type": ["string", "null"] }
        },
        "required": ["symbol_name", "file_path", "confidence", "is_exempt"]
    }))
}

fn clones_output_schema() -> Value {
    composite_schema(
        json!({
            "groups": envelope_schema(json!({
                "type": "object",
                "properties": {
                    "size": { "type": "integer" },
                    "members": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["size", "members"]
            })),
            "signed_symbols": { "type": "integer", "minimum": 0 },
            "unsigned_symbols": { "type": "integer", "minimum": 0 }
        }),
        &["groups", "signed_symbols", "unsigned_symbols"],
    )
}

fn preview_output_schema() -> Value {
    composite_schema(
        json!({
            "file_path": { "type": "string" },
            "delta_available": { "type": "boolean" }
        }),
        &["file_path", "delta_available"],
    )
}

fn explore_output_schema() -> Value {
    composite_schema(
        json!({
            "definitions": envelope_schema(json!({
                "type": "object",
                "properties": {
                    "symbol_name": { "type": "string" },
                    "file_path": { "type": "string" },
                    "kind": { "type": "string" },
                    "id": { "type": "string" },
                    "span_start_line": { "type": "integer" },
                    "span_end_line": { "type": "integer" },
                    "source_span": { "type": "string" },
                    "source_unavailable_reason": { "type": "string" },
                    "source_span_omitted_bytes": { "type": "integer" },
                    "withheld": { "type": "string" },
                    "language": { "type": "string" },
                    "score": { "type": "number" },
                    "callers": envelope_schema(edge_schema()),
                    "callees": envelope_schema(edge_schema())
                },
                "required": [
                    "symbol_name", "file_path", "kind", "id", "source_span", "callers", "callees"
                ]
            })),
            "blast_radius": blast_radius_schema(),
            "limit": { "type": "integer", "minimum": 0 }
        }),
        &["definitions", "blast_radius", "limit"],
    )
}

fn affected_test_item_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "path": { "type": "string" },
            "depth": { "type": "integer", "minimum": 0 },
            "symbols": { "type": "array", "items": { "type": "string" } },
            "reached_symbols": { "type": "integer", "minimum": 0 }
        },
        "required": ["path", "depth", "symbols", "reached_symbols"]
    })
}

fn affected_tests_output_schema() -> Value {
    composite_schema(
        json!({
            "targets": { "type": "array", "items": { "type": "string" } },
            "tests": envelope_schema(affected_test_item_schema()),
            "blast_radius": blast_radius_schema(),
            "fail_closed": { "type": "boolean" },
            "fail_closed_reason": { "type": ["string", "null"] }
        }),
        &["targets", "tests", "blast_radius", "fail_closed"],
    )
}

fn ask_evidence_output_schema() -> Value {
    composite_schema(
        json!({
            "source_freshness": { "type": "object" },
            "files": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "file_path": { "type": "string" },
                        "role": { "type": "string", "enum": ["implementation", "test"] },
                        "score": { "type": "number" },
                        "units": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "symbol_name": { "type": "string" },
                                    "file_path": { "type": "string" },
                                    "kind": { "type": "string" },
                                    "span_start_line": { "type": "integer" },
                                    "span_end_line": { "type": "integer" },
                                    "source_span": { "type": "string" },
                                    "source_unavailable_reason": { "type": ["string", "null"] },
                                    "source_span_omitted_bytes": { "type": ["integer", "null"] },
                                    "score": { "type": "number" },
                                    "qualified_name": { "type": "string" },
                                    "role": { "type": "string", "enum": ["implementation", "test"] },
                                    "calls": { "type": "array", "items": { "type": "string" } },
                                    "called_by": { "type": "array", "items": { "type": "string" } },
                                    "contained_in": { "type": ["string", "null"] }
                                },
                                "required": [
                                    "symbol_name",
                                    "file_path",
                                    "kind",
                                    "span_start_line",
                                    "span_end_line",
                                    "source_span",
                                    "score",
                                    "qualified_name",
                                    "role"
                                ]
                            }
                        }
                    },
                    "required": ["file_path", "role", "score", "units"]
                }
            },
            "related_tests": envelope_schema(affected_test_item_schema()),
            "coverage_gap": { "type": ["string", "null"] },
            "shown": { "type": "integer", "minimum": 0 },
            "hidden": { "type": "integer", "minimum": 0 },
            "total": { "type": "integer", "minimum": 0 },
            "truncated": { "type": "boolean" },
            "tokens_used": { "type": "integer", "minimum": 0 },
            "resolution": { "type": ["string", "object"] },
            "walk_incomplete": { "type": ["string", "null"] },
            "scope": { "type": ["object", "null"] }
        }),
        &[
            "source_freshness",
            "files",
            "related_tests",
            "shown",
            "hidden",
            "total",
            "truncated",
            "tokens_used",
            "resolution",
        ],
    )
}

/// Tool definitions for the DevMap-parity surface, each requiring `repo_path`.
pub fn tool_definitions() -> Vec<Value> {
    vec![
        tool(
            "devmap_status",
            "DevMap status",
            "Index health for a repository: generation, node/edge counts, freshness. Call first when another DevMap tool returns an empty or surprising answer.",
            StatusArgs::properties(),
            &StatusArgs::required(),
            status_output_schema(),
        ),
        tool(
            "devmap_search",
            "DevMap search",
            "Find symbols by name across the indexed repository.",
            SearchArgs::properties(),
            &SearchArgs::required(),
            search_output_schema(),
        ),
        tool(
            "devmap_dependencies",
            "DevMap dependencies",
            "Outgoing edges from a file in the code graph. These are the file's direct edges, so there is no depth to bound.",
            DependenciesArgs::properties(),
            &DependenciesArgs::required(),
            envelope_schema(edge_schema()),
        ),
        tool(
            "devmap_impact",
            "DevMap impact",
            "Downstream blast radius / affected callers for a symbol or file.",
            ImpactArgs::properties(),
            &ImpactArgs::required(),
            impact_output_schema(),
        ),
        tool(
            "devmap_trace",
            "DevMap trace",
            "Shortest edge path between two symbols (or outbound reach from one symbol) in the code graph.",
            TraceArgs::properties(),
            &TraceArgs::required(),
            envelope_schema(edge_schema()),
        ),
        tool(
            "devmap_neighbors",
            "DevMap neighbors",
            "Callers and callees for up to 16 targets in one exchange.",
            NeighborsArgs::properties(),
            &NeighborsArgs::required(),
            neighbors_output_schema(),
        ),
        tool(
            "devmap_dead_symbols",
            "DevMap dead symbols",
            "Unreferenced symbols. Unavailable is reported; an empty list never means the check did not run.",
            DeadSymbolsArgs::properties(),
            &DeadSymbolsArgs::required(),
            dead_symbols_output_schema(),
        ),
        tool(
            "devmap_clones",
            "DevMap clones",
            "Duplicate and structurally similar code groups.",
            ClonesArgs::properties(),
            &ClonesArgs::required(),
            clones_output_schema(),
        ),
        tool(
            "devmap_preview",
            "DevMap preview",
            "Speculative edit preview: proxies to `devmap preview --json` in a repository a person approved when `devmap` is available on PATH, and otherwise answers `available: false` with the reason (the binary is missing, or the repository is readable without an approval but running devmap in it needs one).",
            PreviewArgs::properties(),
            &PreviewArgs::required(),
            preview_output_schema(),
        ),
        tool(
            "devmap_explore",
            "DevMap explore",
            "Definitions matching a query plus callers, callees, and layered blast radius.",
            ExploreArgs::properties(),
            &ExploreArgs::required(),
            explore_output_schema(),
        ),
        tool(
            "devmap_affected_tests",
            "DevMap affected tests",
            "Test files reachable through the inbound blast radius of the given targets.",
            AffectedTestsArgs::properties(),
            &AffectedTestsArgs::required(),
            affected_tests_output_schema(),
        ),
        tool(
            "devmap_ask_evidence",
            "DevMap ask evidence",
            "Plain-language behaviour query returning ranked files with verbatim source, call relations between hits, and reachable test files.",
            AskEvidenceArgs::properties(),
            &AskEvidenceArgs::required(),
            ask_evidence_output_schema(),
        ),
    ]
}

/// `depth` and `min_confidence` as the caller sent them. A number out of range
/// is refused by [`WalkBounds`], so neither is silently replaced by a default.
fn bounds(depth: Option<usize>, min_confidence: Option<f32>) -> WalkBounds {
    WalkBounds {
        max_depth: depth,
        min_confidence,
    }
}

/// Dispatch one DevMap-parity tool through the in-process codeintel layer.
pub fn handle(name: &str, arguments: &Value) -> Result<Value, CommandError> {
    match name {
        "devmap_status" => {
            let parsed: StatusArgs = parse(name, arguments)?;
            let (repo_path, _args) = parsed.into_contract();
            Ok(crate::codeintel::devmap_status_payload(&repo_path))
        }
        "devmap_search" => {
            let parsed: SearchArgs = parse(name, arguments)?;
            let (repo_path, a) = parsed.into_contract();
            let options = name_query_options(
                a.paths,
                a.path,
                a.languages,
                a.language,
                a.kinds,
                a.kind,
                false,
            );
            Ok(json!(crate::codeintel::search_with_mode(
                &repo_path,
                &a.query,
                Some(a.budget),
                a.semantic,
                &options
            )))
        }
        "devmap_dependencies" => {
            let parsed: DependenciesArgs = parse(name, arguments)?;
            let (repo_path, a) = parsed.into_contract();
            Ok(json!(crate::codeintel::dependencies_at_rung(
                &repo_path,
                &a.target,
                Some(a.budget),
                a.min_rung.as_deref(),
                bounds(None, Some(a.min_confidence)),
                None
            )))
        }
        "devmap_impact" => {
            let parsed: ImpactArgs = parse(name, arguments)?;
            let (repo_path, a) = parsed.into_contract();
            devmap_mcp_contract::validate_impact_args(a.layers, a.min_rung.as_deref())
                .map_err(CommandError::from)?;
            if a.layers {
                let layered = crate::codeintel::impact_layered_with_depth(
                    &repo_path,
                    &a.target,
                    Some(a.budget),
                    Some(a.depth),
                    None,
                );
                let mut value = json!(layered.edges);
                if let Some(obj) = value.as_object_mut() {
                    obj.insert("blast_radius".into(), json!(layered.blast_radius));
                }
                Ok(value)
            } else {
                Ok(json!(crate::codeintel::impact_at_rung(
                    &repo_path,
                    &a.target,
                    Some(a.budget),
                    a.min_rung.as_deref(),
                    bounds(Some(a.depth), None),
                    None
                )))
            }
        }
        "devmap_trace" => {
            let parsed: TraceArgs = parse(name, arguments)?;
            let (repo_path, a) = parsed.into_contract();
            Ok(json!(crate::codeintel::trace_at_rung(
                &repo_path,
                &a.from,
                a.to.as_deref(),
                Some(a.budget),
                a.min_rung.as_deref(),
                bounds(Some(a.depth), None),
                None
            )))
        }
        "devmap_neighbors" => {
            let parsed: NeighborsArgs = parse(name, arguments)?;
            let (repo_path, a) = parsed.into_contract();
            Ok(json!(crate::codeintel::neighbors_envelope(
                crate::codeintel::neighbors(
                    &repo_path,
                    &a.targets,
                    Some(a.budget),
                    a.min_rung.as_deref(),
                    bounds(Some(a.depth), Some(a.min_confidence))
                )
            )))
        }
        "devmap_dead_symbols" => {
            let parsed: DeadSymbolsArgs = parse(name, arguments)?;
            let (repo_path, a) = parsed.into_contract();
            Ok(json!(crate::codeintel::dead_symbols(
                &repo_path,
                Some(a.budget)
            )))
        }
        "devmap_clones" => {
            let parsed: ClonesArgs = parse(name, arguments)?;
            let (repo_path, a) = parsed.into_contract();
            Ok(json!(crate::codeintel::clones_with(
                &repo_path,
                Some(a.budget),
                a.kind.as_deref(),
                u32::try_from(a.min_nodes.unwrap_or(0)).unwrap_or(u32::MAX),
                a.path.as_deref(),
            )))
        }
        "devmap_preview" => {
            let parsed: PreviewArgs = parse(name, arguments)?;
            let explicit_budget = parsed.budget;
            let explicit_min_confidence = parsed.min_confidence;
            let (repo_path, a) = parsed.into_contract();
            Ok(proxy_devmap_preview(
                &repo_path,
                &a.file,
                &a.content,
                explicit_budget,
                explicit_min_confidence,
            ))
        }
        "devmap_explore" => {
            let parsed: ExploreArgs = parse(name, arguments)?;
            let (repo_path, a) = parsed.into_contract();
            let options = name_query_options(
                a.paths,
                a.path,
                a.languages,
                a.language,
                a.kinds,
                a.kind,
                true,
            );
            Ok(json!(crate::codeintel::explore_with(
                &repo_path,
                &a.query,
                Some(a.budget),
                Some(u32::try_from(a.limit).unwrap_or(u32::MAX)),
                bounds(Some(a.depth), Some(a.min_confidence)),
                &options
            )))
        }
        "devmap_affected_tests" => {
            let parsed: AffectedTestsArgs = parse(name, arguments)?;
            let (repo_path, a) = parsed.into_contract();
            Ok(json!(crate::codeintel::affected_tests(
                &repo_path,
                &a.targets,
                Some(a.budget),
                bounds(Some(a.depth), Some(a.min_confidence))
            )))
        }
        "devmap_ask_evidence" => {
            let parsed: AskEvidenceArgs = parse(name, arguments)?;
            let (repo_path, a) = parsed.into_contract();
            Ok(json!(crate::codeintel::ask_evidence_with(
                &repo_path,
                &a.query,
                Some(a.budget),
                Some(a.min_confidence),
                &a.paths,
                &a.languages,
                true,
            )))
        }
        _ => Err(format!("Unknown tool: {name}").into()),
    }
}

fn preview_unavailable(file: &str, reason: impl Into<String>) -> Value {
    json!({
        "available": false,
        "reason": reason.into(),
        "file_path": file,
        "delta_available": false,
    })
}

fn proxy_devmap_preview(
    repo_path: &str,
    file: &str,
    content: &str,
    budget: Option<u32>,
    min_confidence: Option<f32>,
) -> Value {
    // Trust is decided before anything else, so the answer for a repository
    // does not depend on whether `devmap` happens to be on this host's PATH.
    // A repository that names a program is refused, as every other devmap_*
    // read refuses it.
    let repo = match crate::engine::git_cli::validate_repo_git_safe(repo_path) {
        Ok(repo) => repo,
        Err(e) => return preview_unavailable(file, e.into_message()),
    };
    // An inert repository is readable without an approval, but the preview runs
    // the `devmap` program in it, which only an approval allows.
    if crate::repository_trust::require(&repo).is_err() {
        return preview_unavailable(
            file,
            format!(
                "devmap_preview runs the devmap program, which Waylode starts only in a repository a person approved; \
                 this one is readable without an approval, so the other devmap_* reads answer here. Approve it in Waylode \
                 or with {}, or run `devmap preview` yourself",
                crate::repository_trust::trust_command(&repo)
            ),
        );
    }
    let binary = match crate::devmap::cli::resolve_binary() {
        Ok(b) => b,
        Err(_) => {
            return json!(crate::codeintel::preview(repo_path, file, content, budget));
        }
    };
    proxy_devmap_preview_with(
        &binary.path,
        repo_path,
        file,
        content,
        budget,
        min_confidence,
        |bin, repo, args, stdin| {
            let cmd = crate::engine::process::build_capture_command(
                bin,
                args,
                Some(repo),
                &[],
                None,
                None,
            );
            crate::engine::process::run_bounded_capped(
                cmd,
                "devmap",
                crate::devmap::cli::PREVIEW_DEADLINE,
                Some(stdin),
                crate::devmap::cli::STDOUT_CAP,
            )?
            .require_complete("devmap")
            .map(|run| (run.success, run.status_code, run.stdout, run.stderr))
        },
    )
}

fn proxy_devmap_preview_with<F>(
    binary_path: &str,
    repo_path: &str,
    file: &str,
    content: &str,
    budget: Option<u32>,
    min_confidence: Option<f32>,
    runner: F,
) -> Value
where
    F: FnOnce(
        &str,
        &std::path::Path,
        &[&str],
        &[u8],
    ) -> Result<(bool, i32, Vec<u8>, Vec<u8>), CommandError>,
{
    if file.trim().is_empty() {
        return preview_unavailable(file, "file must not be blank");
    }
    let repo = match crate::engine::git_cli::validate_repo(repo_path) {
        Ok(repo) => repo,
        Err(e) => return preview_unavailable(file, e.into_message()),
    };
    let repo_str = repo.to_string_lossy().into_owned();
    let budget_str = budget.map(|b| b.to_string());
    let min_conf_str = min_confidence.map(|c| c.to_string());
    let mut args: Vec<&str> = vec![
        "preview",
        "--file",
        file,
        "--content",
        "-",
        "--root",
        &repo_str,
        "--json",
        "--progress",
        "never",
    ];
    if let Some(b) = budget_str.as_deref() {
        args.push("--budget");
        args.push(b);
    }
    if let Some(c) = min_conf_str.as_deref() {
        args.push("--min-confidence");
        args.push(c);
    }
    let (success, status_code, stdout, stderr) =
        match runner(binary_path, &repo, &args, content.as_bytes()) {
            Ok(out) => out,
            Err(e) => return preview_unavailable(file, e.into_message()),
        };
    let stdout_str = String::from_utf8_lossy(&stdout);
    let stderr_str = String::from_utf8_lossy(&stderr);
    if !success {
        let msg = stderr_str.trim();
        let detail = if msg.is_empty() {
            stdout_str.trim()
        } else {
            msg
        };
        let reason = if detail.is_empty() {
            format!("devmap preview exited {status_code}")
        } else {
            detail.chars().take(512).collect()
        };
        return preview_unavailable(file, reason);
    }
    let Ok(Value::Object(mut obj)) = serde_json::from_str::<Value>(stdout_str.trim()) else {
        return preview_unavailable(file, "devmap preview returned non-JSON stdout");
    };
    if let Some(err) = obj.get("error").and_then(Value::as_str) {
        return preview_unavailable(file, err);
    }
    obj.insert("available".into(), json!(true));
    obj.insert("reason".into(), Value::Null);
    obj.entry("file_path").or_insert_with(|| json!(file));
    obj.entry("delta_available").or_insert_with(|| json!(false));
    Value::Object(obj)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Checks only that `tool_definitions()` advertises exactly this module's
    // `TOOL_NAMES`, in order, and that there are 12. It cannot see upstream's
    // list; that comparison is in `scripts/check-schema-parity.mjs`.
    #[test]
    fn advertised_names_match_upstream_tool_names() {
        let definitions = tool_definitions();
        let advertised: Vec<&str> = definitions
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(advertised, TOOL_NAMES);
        assert_eq!(TOOL_NAMES.len(), 12);
    }

    /// A two-hop chain behind one indexed generation: `probe_caller` calls
    /// `probe_callee` (confidence 0.9), which calls `probe_island` (0.3).
    fn two_hop_repo() -> (tempfile::TempDir, String) {
        let dir = crate::codeintel::tests::repo_with_one_generation();
        let root = dir.path().to_string_lossy().into_owned();
        let conn = rusqlite::Connection::open(crate::codeintel::devmap_db_path(&root))
            .expect("open fixture db");
        conn.execute(
            "INSERT INTO edge_rows
               (edge_id, source_file_id, target_file_id,
                source_symbol, target_symbol, edge_kind, confidence,
                valid_from, valid_to)
             VALUES (1, 2, 3, 'probe_callee', 'probe_island', 'Calls', 0.3, 1, NULL)",
            [],
        )
        .expect("insert second hop");
        conn.execute(
            "INSERT INTO payload_nodes
               (payload_id, ord_in_file, name, qualified_name, kind,
                span_start, span_end, is_exported)
             VALUES (3, 0, 'probe_island', 'probe_island', 'Function', 0, 20, 1)",
            [],
        )
        .expect("insert island node");
        let fts_rowid = 3i64 << 24;
        conn.execute(
            "INSERT INTO nodes_fts (rowid, name, qualified_name, path)
             VALUES (?1, 'probe_island', 'probe_island', 'src/island.rs')",
            [fts_rowid],
        )
        .expect("insert island fts row");
        conn.close().expect("close fixture db");
        (dir, root)
    }

    fn callee_symbols(entry: &Value) -> Vec<String> {
        entry["callees"]["items"]
            .as_array()
            .expect("callees.items")
            .iter()
            .map(|e| e["target_symbol"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn neighbors_answers_an_object_in_the_codeintel_envelope() {
        let (_dir, root) = two_hop_repo();
        let out = handle(
            "devmap_neighbors",
            &json!({ "repo_path": root, "targets": ["probe_caller"] }),
        )
        .expect("neighbors answers");
        assert!(
            out.is_object(),
            "an array fails the declared outputSchema: {out}"
        );
        for key in [
            "source_freshness",
            "available",
            "total",
            "shown",
            "truncated",
        ] {
            assert!(out.get(key).is_some(), "envelope lacks {key}: {out}");
        }
        assert_eq!(out["available"], true, "{out}");
        assert_eq!(out["items"][0]["target"], "probe_caller", "{out}");
    }

    #[test]
    fn neighbors_honours_depth() {
        let (_dir, root) = two_hop_repo();
        let walk = |depth: u64| {
            let out = handle(
                "devmap_neighbors",
                &json!({ "repo_path": root, "targets": ["probe_caller"], "depth": depth }),
            )
            .expect("neighbors answers");
            callee_symbols(&out["items"][0])
        };
        assert_eq!(
            walk(1),
            ["probe_callee"],
            "depth 1 must not reach the second hop"
        );
        assert!(
            walk(2).contains(&"probe_island".to_string()),
            "depth 2 reaches the second hop"
        );
    }

    #[test]
    fn neighbors_honours_min_confidence() {
        let (_dir, root) = two_hop_repo();
        let out = handle(
            "devmap_neighbors",
            &json!({ "repo_path": root, "targets": ["probe_caller"], "depth": 2, "min_confidence": 0.5 }),
        )
        .expect("neighbors answers");
        assert_eq!(
            callee_symbols(&out["items"][0]),
            ["probe_callee"],
            "the 0.3 edge is below min_confidence: {out}"
        );
    }

    fn edge_symbols(out: &Value) -> Vec<(String, String)> {
        out["items"]
            .as_array()
            .unwrap_or_else(|| panic!("no items: {out}"))
            .iter()
            .map(|e| {
                (
                    e["source_symbol"].as_str().unwrap().to_string(),
                    e["target_symbol"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    fn ask(name: &str, arguments: Value) -> Value {
        handle(name, &arguments).unwrap_or_else(|e| panic!("{name} errored: {e}", e = e.message()))
    }

    #[test]
    fn impact_honours_depth_and_min_rung() {
        let (_dir, root) = two_hop_repo();
        let at = |extra: Value| {
            let mut args = json!({ "repo_path": root, "target": "probe_island" });
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            edge_symbols(&ask("devmap_impact", args))
        };
        let callee_hop = ("probe_callee".to_string(), "probe_island".to_string());
        let caller_hop = ("probe_caller".to_string(), "probe_callee".to_string());
        assert_eq!(
            at(json!({ "depth": 1 })),
            std::slice::from_ref(&callee_hop),
            "depth 1 stops at the direct caller"
        );
        assert!(
            at(json!({ "depth": 2 })).contains(&caller_hop),
            "depth 2 reaches the second caller"
        );
        assert!(
            !at(json!({ "depth": 2, "min_rung": "high" })).contains(&callee_hop),
            "the 0.3 edge is below min_rung high"
        );
        // min_confidence is not part of the upstream devmap_impact contract.
        assert!(handle(
            "devmap_impact",
            &json!({ "repo_path": root, "target": "probe_island", "min_confidence": 0.5 })
        )
        .is_err());
    }

    #[test]
    fn dependencies_honour_min_confidence() {
        let (_dir, root) = two_hop_repo();
        let edges = |min_confidence: f64| {
            edge_symbols(&ask(
                "devmap_dependencies",
                json!({ "repo_path": root, "target": "src/caller.rs", "min_confidence": min_confidence }),
            ))
        };
        assert_eq!(
            edges(0.5),
            [("probe_caller".to_string(), "probe_callee".to_string())]
        );
        assert!(
            edges(0.95).is_empty(),
            "the 0.9 edge is below min_confidence"
        );
        let refused = ask(
            "devmap_dependencies",
            json!({ "repo_path": root, "target": "src/caller.rs", "min_confidence": 2 }),
        );
        assert_eq!(refused["available"], false, "{refused}");
    }

    #[test]
    fn trace_honours_depth_and_min_rung() {
        let (_dir, root) = two_hop_repo();
        let trace = |extra: Value| {
            let mut args =
                json!({ "repo_path": root, "from": "probe_caller", "to": "probe_island" });
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            edge_symbols(&ask("devmap_trace", args)).len()
        };
        assert_eq!(trace(json!({ "depth": 1 })), 0, "no path within one hop");
        assert_eq!(
            trace(json!({ "depth": 2 })),
            2,
            "a two-edge path within two hops"
        );
        assert_eq!(
            trace(json!({ "depth": 2, "min_rung": "high" })),
            0,
            "the path needs the 0.3 edge"
        );
        // min_confidence is not part of the upstream devmap_trace contract.
        assert!(handle(
            "devmap_trace",
            &json!({ "repo_path": root, "from": "probe_caller", "to": "probe_island", "min_confidence": 0.5 })
        )
        .is_err());
    }

    #[test]
    fn explore_honours_depth_and_min_confidence() {
        let (_dir, root) = two_hop_repo();
        let reach = |extra: Value| {
            let mut args = json!({ "repo_path": root, "query": "probe_island" });
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            ask("devmap_explore", args)["blast_radius"]["layers"]["items"]
                .as_array()
                .expect("layers")
                .iter()
                .map(|l| l["depth"].as_u64().unwrap())
                .max()
                .unwrap_or(0)
        };
        assert_eq!(
            reach(json!({ "depth": 1 })),
            1,
            "depth 1 yields no depth-2 layer"
        );
        assert_eq!(
            reach(json!({ "depth": 2 })),
            2,
            "depth 2 yields the second layer"
        );
        assert_eq!(
            reach(json!({ "depth": 2, "min_confidence": 0.5 })),
            0,
            "the only edge into probe_island is 0.3"
        );
    }

    #[test]
    fn out_of_range_bounds_are_refused_not_clamped() {
        let (_dir, root) = two_hop_repo();
        for (name, base) in [
            ("devmap_impact", json!({ "target": "probe_island" })),
            ("devmap_dependencies", json!({ "target": "src/caller.rs" })),
            (
                "devmap_trace",
                json!({ "from": "probe_caller", "to": "probe_island" }),
            ),
            ("devmap_explore", json!({ "query": "probe_island" })),
            (
                "devmap_affected_tests",
                json!({ "targets": ["probe_island"] }),
            ),
            ("devmap_neighbors", json!({ "targets": ["probe_island"] })),
        ] {
            for bad in [
                json!({ "depth": 0 }),
                json!({ "depth": 65 }),
                json!({ "min_confidence": 1.5 }),
                json!({ "min_confidence": -0.1 }),
            ] {
                let key = bad.as_object().unwrap().keys().next().unwrap();
                let declared = tool_definitions().into_iter().any(|t| {
                    t["name"] == name && t["inputSchema"]["properties"][key.as_str()].is_object()
                });
                if !declared {
                    continue;
                }
                let mut args = json!({ "repo_path": root });
                args.as_object_mut()
                    .unwrap()
                    .extend(base.as_object().unwrap().clone());
                args.as_object_mut()
                    .unwrap()
                    .extend(bad.as_object().unwrap().clone());
                let out = ask(name, args);
                assert_eq!(
                    out["available"], false,
                    "{name} {bad} must be refused: {out}"
                );
            }
        }
    }

    #[test]
    fn neighbors_reports_a_failed_walk_as_unavailable_not_an_error() {
        let out = handle(
            "devmap_neighbors",
            &json!({ "repo_path": "/no/such/repo", "targets": ["x"] }),
        )
        .expect("an unavailable envelope, not a protocol error");
        assert_eq!(out["available"], false, "{out}");
        assert!(out["reason"].is_string(), "{out}");
    }

    /// Drops every `source_freshness.verified_age_ms`: the milliseconds since
    /// the store's cached walk, which grow between two otherwise identical
    /// asks (1 then 2 when a millisecond boundary falls between them), so two
    /// answers are compared on what the arguments decide.
    fn without_verification_age(value: &mut Value) {
        match value {
            Value::Object(object) => {
                object.remove("verified_age_ms");
                object.values_mut().for_each(without_verification_age);
            }
            Value::Array(items) => items.iter_mut().for_each(without_verification_age),
            _ => {}
        }
    }

    /// The validator calls `5.0` an integer, so the handler has to answer it as
    /// 5 rather than refuse it or read it as absent.
    #[test]
    fn devmap_depth_5_0_matches_depth_5() {
        let (_dir, root) = two_hop_repo();
        for (name, base) in [
            ("devmap_impact", json!({ "target": "probe_island" })),
            (
                "devmap_trace",
                json!({ "from": "probe_caller", "to": "probe_island" }),
            ),
            ("devmap_explore", json!({ "query": "probe_island" })),
            (
                "devmap_affected_tests",
                json!({ "targets": ["probe_island"] }),
            ),
            ("devmap_neighbors", json!({ "targets": ["probe_caller"] })),
        ] {
            let answer = |depth: Value| {
                let mut args = json!({ "repo_path": root, "depth": depth, "budget": 5000 });
                args.as_object_mut()
                    .unwrap()
                    .extend(base.as_object().unwrap().clone());
                let mut out = ask(name, args);
                without_verification_age(&mut out);
                out
            };
            assert_eq!(answer(json!(5.0)), answer(json!(5)), "{name}");
            assert_eq!(answer(json!(1.0)), answer(json!(1)), "{name}");
        }
    }

    /// `chain_4 -> chain_3 -> chain_2 -> chain_1 -> chain_0`, so the callers of
    /// `chain_0` sit one to four hops away. Each hop is a deterministic edge.
    fn caller_chain_repo() -> (tempfile::TempDir, String) {
        let dir = crate::codeintel::tests::repo_with_one_generation();
        let root = dir.path().to_string_lossy().into_owned();
        let conn = rusqlite::Connection::open(crate::codeintel::devmap_db_path(&root))
            .expect("open fixture db");
        // `generation_nodes` and `nodes_fts_map` are views over `file_rows` +
        // `payload_nodes`, so the chain lives in `src/island.rs`'s payload (3)
        // and its FTS rowid is `payload_id << 24 | ord_in_file`.
        for k in 0i64..=4 {
            let name = format!("chain_{k}");
            conn.execute(
                "INSERT INTO payload_nodes
                   (payload_id, ord_in_file, name, qualified_name, kind,
                    span_start, span_end, is_exported)
                 VALUES (3, ?1, ?2, ?2, 'Function', 0, 20, 1)",
                (k, &name),
            )
            .expect("insert chain node");
            let fts_rowid = (3i64 << 24) | k;
            conn.execute(
                "INSERT INTO nodes_fts (rowid, name, qualified_name, path)
                 VALUES (?1, ?2, ?2, 'src/island.rs')",
                (fts_rowid, &name),
            )
            .expect("insert chain fts row");
            if k > 0 {
                conn.execute(
                    "INSERT INTO edge_rows
                       (edge_id, source_file_id, target_file_id,
                        source_symbol, target_symbol, edge_kind, confidence,
                        valid_from, valid_to)
                     VALUES (?1, 3, 3, ?2, ?3, 'Calls', 0.9, 1, NULL)",
                    (20 + k, &name, format!("chain_{}", k - 1)),
                )
                .expect("insert chain edge");
            }
        }
        conn.close().expect("close fixture db");
        (dir, root)
    }

    /// The schema says "default 3", and so does the standalone `devmap mcp`. A
    /// call that names no depth has to walk that far, not the app's own cap of 10.
    #[test]
    fn the_default_depth_is_the_advertised_one() {
        let (_dir, root) = caller_chain_repo();
        for definition in tool_definitions() {
            let depth = &definition["inputSchema"]["properties"]["depth"];
            if depth.is_object() {
                let expected = crate::codeintel::MCP_DEFAULT_WALK_DEPTH as u64;
                assert!(
                    depth["default"].as_u64() == Some(expected)
                        || depth["description"]
                            .as_str()
                            .unwrap_or("")
                            .contains(&format!("default {expected}")),
                    "{}: {depth}",
                    definition["name"]
                );
            }
        }
        let reached = |extra: Value| {
            let mut args = json!({ "repo_path": root, "target": "chain_0" });
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let out = ask("devmap_impact", args);
            (edge_symbols(&out).len(), out["walk_incomplete"].is_string())
        };
        assert_eq!(
            reached(json!({})),
            reached(json!({ "depth": 3 })),
            "no depth must mean the advertised depth"
        );
        assert_eq!(reached(json!({})).0, 3, "three hops of a four-hop chain");
        assert!(reached(json!({})).1, "the cut is disclosed");
        assert_eq!(reached(json!({ "depth": 10 })), (4, false));
    }

    /// `explore` and `neighbors` take the same default through the same
    /// `bounds()`; `affected_tests` does too, but refuses a fixture whose source
    /// tree differs from the index, so it cannot be driven from this one.
    #[test]
    fn the_default_depth_bounds_explore_and_neighbors() {
        let (_dir, root) = caller_chain_repo();
        let explored = ask(
            "devmap_explore",
            json!({ "repo_path": root, "query": "chain_0", "budget": 20000 }),
        );
        let deepest = explored["blast_radius"]["layers"]["items"]
            .as_array()
            .expect("layers")
            .iter()
            .map(|l| l["depth"].as_u64().unwrap())
            .max();
        assert_eq!(deepest, Some(3), "{explored}");
        let neighbors = ask(
            "devmap_neighbors",
            json!({ "repo_path": root, "targets": ["chain_0"], "budget": 20000 }),
        );
        let callers = neighbors["items"][0]["callers"]["items"]
            .as_array()
            .expect("callers");
        assert_eq!(callers.len(), 3, "{neighbors}");
    }

    #[test]
    fn explore_carries_source_callers_and_callees() {
        let (_dir, root) = two_hop_repo();
        let out = ask(
            "devmap_explore",
            json!({ "repo_path": root, "query": "probe_caller" }),
        );
        let definition = &out["definitions"]["items"][0];
        assert_eq!(definition["symbol_name"], "probe_caller", "{out}");
        assert_eq!(
            definition["source_span"], "fn probe_caller() { probe_callee(); }\n",
            "{definition}"
        );
        let callees = definition["callees"]["items"]
            .as_array()
            .unwrap_or_else(|| panic!("explore carries no callees: {definition}"));
        assert_eq!(callees.len(), 1, "{definition}");
        assert_eq!(callees[0]["target_symbol"], "probe_callee");
        let callers = ask(
            "devmap_explore",
            json!({ "repo_path": root, "query": "probe_callee" }),
        );
        let callers = callers["definitions"]["items"][0]["callers"]["items"]
            .as_array()
            .expect("explore carries callers");
        assert_eq!(callers.len(), 1);
        assert_eq!(callers[0]["source_symbol"], "probe_caller");
    }

    #[test]
    fn explore_output_schema_declares_what_it_returns() {
        let definitions = tool_definitions();
        let explore = definitions
            .iter()
            .find(|t| t["name"] == "devmap_explore")
            .unwrap();
        let item =
            &explore["outputSchema"]["properties"]["definitions"]["properties"]["items"]["items"];
        for key in ["source_span", "callers", "callees"] {
            assert!(item["properties"][key].is_object(), "{key}: {item}");
            assert!(
                item["required"].as_array().unwrap().contains(&json!(key)),
                "{key} is always present on this surface: {item}"
            );
        }
    }

    #[test]
    fn search_filters_by_kind_path_and_language() {
        let (_dir, root) = two_hop_repo();
        let names = |extra: Value| {
            let mut args = json!({ "repo_path": root, "query": "probe" });
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let out = ask("devmap_search", args);
            assert_eq!(out["available"], true, "{out}");
            let mut names: Vec<String> = out["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|h| h["symbol_name"].as_str().unwrap().to_string())
                .collect();
            names.sort();
            (names, out)
        };
        assert_eq!(names(json!({})).0.len(), 3, "unfiltered baseline");
        let (by_path, out) = names(json!({ "paths": ["src/caller.rs"] }));
        assert_eq!(by_path, ["probe_caller"], "{out}");
        assert_eq!(out["total"], 1, "total counts only what passes: {out}");
        assert!(out["scope"].is_object(), "the filter is echoed: {out}");
        let (by_singular, _) = names(json!({ "path": "src/island.rs" }));
        assert_eq!(by_singular, ["probe_island"]);
        assert_eq!(names(json!({ "language": "rust" })).0.len(), 3);
        assert_eq!(names(json!({ "kind": "Function" })).0.len(), 3);
        let refused = ask(
            "devmap_search",
            json!({ "repo_path": root, "query": "probe", "kinds": ["no-such-kind"] }),
        );
        assert_eq!(refused["available"], false, "{refused}");
        assert!(
            refused["reason"].as_str().unwrap().contains("no-such-kind"),
            "{refused}"
        );
        let missing = ask(
            "devmap_search",
            json!({ "repo_path": root, "query": "probe", "paths": ["nowhere/"] }),
        );
        assert_eq!(
            missing["available"], false,
            "a prefix that names nothing is refused, not answered empty: {missing}"
        );
    }

    #[test]
    fn explore_filters_by_path() {
        let (_dir, root) = two_hop_repo();
        let out = ask(
            "devmap_explore",
            json!({ "repo_path": root, "query": "probe", "paths": ["src/callee.rs"] }),
        );
        let names: Vec<&str> = out["definitions"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["symbol_name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["probe_callee"], "{out}");
        assert!(out["definitions"]["scope"].is_object(), "{out}");
    }

    /// `source_freshness.fresh` is a verified boolean when the tree matches the
    /// index, and the answer says why when it cannot be.
    #[test]
    fn search_and_explore_verify_whole_tree_freshness() {
        let repo = crate::codeintel::tests::freshness_audit_matching_source_fixture();
        let root = repo.path().to_string_lossy().into_owned();
        // The fixture's payloads carry stamps no current analyzer wrote. The
        // tree matches the stored hashes, but the index is not the one this
        // build would write (a resolver-stale base), so the walk certifies
        // nothing and says why rather than answering `true`.
        let obsolete = ask(
            "devmap_search",
            json!({ "repo_path": root, "query": "probe_caller" }),
        );
        assert_eq!(
            obsolete["source_freshness"]["fresh"],
            Value::Null,
            "{obsolete}"
        );
        assert!(
            obsolete["source_freshness"]["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("resolver-stale base")),
            "{obsolete}"
        );
        // Restamped as the current analyzer and resolver wrote it, the same
        // matching tree is verified fresh.
        crate::codeintel::tests::stamp_current_payload_identity(repo.path());
        let search = ask(
            "devmap_search",
            json!({ "repo_path": root, "query": "probe_caller" }),
        );
        assert_eq!(search["source_freshness"]["fresh"], true, "{search}");
        let explore = ask(
            "devmap_explore",
            json!({ "repo_path": root, "query": "probe_caller" }),
        );
        let definitions = &explore["definitions"];
        assert_eq!(definitions["source_freshness"]["fresh"], true, "{explore}");
        let first = &definitions["items"][0];
        assert_eq!(first["callees"]["source_freshness"]["fresh"], true);
        assert_eq!(
            explore["blast_radius"]["layers"]["source_freshness"]["fresh"], true,
            "{explore}"
        );

        std::fs::write(repo.path().join("src/caller.rs"), "fn changed() {}\n").unwrap();
        let stale = ask(
            "devmap_search",
            json!({ "repo_path": root, "query": "probe_caller" }),
        );
        assert_eq!(stale["source_freshness"]["fresh"], false, "{stale}");
    }

    #[test]
    fn an_unrunnable_freshness_check_says_why_instead_of_passing() {
        let repo = crate::codeintel::tests::freshness_audit_matching_source_fixture();
        let root = repo.path().to_string_lossy().into_owned();
        let store = devmap_store::Store::open(crate::codeintel::devmap_db_path(&root)).unwrap();
        store
            .enqueue_pending_paths(&["src/caller.rs".to_string()])
            .unwrap();
        drop(store);
        let search = ask(
            "devmap_search",
            json!({ "repo_path": root, "query": "probe_caller" }),
        );
        assert!(search["source_freshness"]["fresh"].is_null(), "{search}");
        assert!(
            search["source_freshness"]["reason"]
                .as_str()
                .unwrap()
                .contains("queued"),
            "{search}"
        );
    }

    #[test]
    fn preview_proxies_to_devmap_cli_when_present_and_falls_back_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_support::git_in(dir.path(), &["init", "-q", "-b", "main"]);
        crate::test_support::trust_repo(dir.path());
        let repo = dir.path().to_string_lossy().into_owned();

        let ok = proxy_devmap_preview_with(
            "/fake/bin/devmap",
            &repo,
            "src/lib.rs",
            "pub fn f() {}",
            Some(500),
            Some(0.75),
            |bin, _, args, stdin| {
                assert_eq!(bin, "/fake/bin/devmap");
                assert!(args.contains(&"--json"));
                assert!(args.contains(&"preview"));
                assert!(args.windows(2).any(|w| w == ["--budget", "500"]));
                assert!(args.windows(2).any(|w| w == ["--min-confidence", "0.75"]));
                assert_eq!(stdin, b"pub fn f() {}");
                Ok((
                    true,
                    0,
                    br#"{"delta_available":true,"file_path":"src/lib.rs","broken_callers":{"items":[]}}"#.to_vec(),
                    Vec::new(),
                ))
            },
        );
        assert_eq!(ok["available"], true);
        assert_eq!(ok["reason"], Value::Null);
        assert_eq!(ok["delta_available"], true);
        assert_eq!(ok["file_path"], "src/lib.rs");
        assert!(ok["broken_callers"].is_object());

        let failed = proxy_devmap_preview_with(
            "/fake/bin/devmap",
            &repo,
            "src/lib.rs",
            "pub fn f() {}",
            None,
            None,
            |_, _, _, _| Ok((false, 1, Vec::new(), b"no devmap index".to_vec())),
        );
        assert_eq!(failed["available"], false);
        assert_eq!(failed["delta_available"], false);
        assert!(failed["reason"]
            .as_str()
            .unwrap()
            .contains("no devmap index"));

        // Missing binary fallback via codeintel::preview.
        let fallback = json!(crate::codeintel::preview(&repo, "src/lib.rs", "x", None));
        assert_eq!(fallback["available"], false);
        assert_eq!(fallback["delta_available"], false);
        assert!(fallback["reason"]
            .as_str()
            .unwrap()
            .contains("devmap preview"));

        // Untrusted repo is refused before spawning devmap.
        let untrusted = tempfile::tempdir().unwrap();
        let refused = proxy_devmap_preview_with(
            "/fake/bin/devmap",
            untrusted.path().to_str().unwrap(),
            "src/lib.rs",
            "x",
            None,
            None,
            |_, _, _, _| panic!("must not spawn devmap on untrusted repo"),
        );
        assert_eq!(refused["available"], false);
        assert_eq!(refused["delta_available"], false);
    }

    #[test]
    fn ask_evidence_schema_matches_upstream_required_fields() {
        let schema = AskEvidenceArgs::object_schema();
        assert_eq!(schema["required"], json!(["repo_path", "query"]));
        assert_eq!(schema["additionalProperties"], json!(false));
        assert!(schema["properties"]["paths"].is_object());
        assert!(schema["properties"]["languages"].is_object());
        assert_eq!(
            schema["properties"]["min_confidence"]["default"],
            json!(1.0)
        );
    }

    #[test]
    fn all_12_tool_schemas_match_devmap_mcp_contract_modulo_repo_path() {
        let defs = tool_definitions();
        assert_eq!(defs.len(), devmap_mcp_contract::SHARED_TOOL_NAMES.len());

        for (def, &expected_name) in defs.iter().zip(devmap_mcp_contract::SHARED_TOOL_NAMES) {
            assert_eq!(def["name"].as_str(), Some(expected_name));
            let contract = devmap_mcp_contract::tool_input_schema(expected_name)
                .unwrap_or_else(|| panic!("contract schema missing for {expected_name}"));
            let input = &def["inputSchema"];
            assert_eq!(
                input["additionalProperties"],
                json!(false),
                "{expected_name}"
            );

            // Required fields: Waylode's required == ["repo_path"] + contract.required.
            let mut waylode_req: Vec<&str> = input["required"]
                .as_array()
                .expect("required array")
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect();
            assert_eq!(waylode_req.remove(0), "repo_path", "{expected_name}");
            let contract_req: Vec<&str> = contract
                .get("required")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().map(|v| v.as_str().unwrap()).collect())
                .unwrap_or_default();
            assert_eq!(waylode_req, contract_req, "{expected_name} required fields");

            // Properties: Waylode's properties minus repo_path match contract structurally.
            let waylode_props = input["properties"].as_object().expect("properties");
            assert!(waylode_props.contains_key("repo_path"), "{expected_name}");
            let contract_props = contract["properties"].as_object().expect("contract props");
            assert_eq!(
                waylode_props.len(),
                contract_props.len() + 1,
                "{expected_name} property count"
            );
            for (k, c_prop) in contract_props {
                let w_prop = waylode_props
                    .get(k)
                    .unwrap_or_else(|| panic!("{expected_name} missing prop {k}"));
                for structural_key in [
                    "type",
                    "minimum",
                    "maximum",
                    "minLength",
                    "maxLength",
                    "minItems",
                    "maxItems",
                    "enum",
                    "default",
                    "items",
                ] {
                    assert_eq!(
                        w_prop.get(structural_key),
                        c_prop.get(structural_key),
                        "{expected_name}.{k}.{structural_key}"
                    );
                }
            }
        }
    }

    #[test]
    fn devmap_status_returns_canonical_15_field_upstream_payload_and_keeps_ui_status_intact() {
        let (_dir, root) = two_hop_repo();
        let out = ask("devmap_status", json!({ "repo_path": root }));
        let obj = out.as_object().expect("status object");
        let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
        keys.sort_unstable();
        let mut expected: Vec<&str> = devmap_mcp_contract::STATUS_KEYS.to_vec();
        expected.sort_unstable();
        assert_eq!(
            keys, expected,
            "devmap_status must emit the 15 upstream keys"
        );
        assert!(
            obj["generation_id"].is_u64(),
            "generation_id present: {out}"
        );
        assert!(obj["node_count"].is_u64(), "node_count present: {out}");
        assert!(obj["edge_count"].is_u64(), "edge_count present: {out}");
        assert!(
            obj["coverage_gaps"].is_object(),
            "coverage_gaps object: {out}"
        );
        assert!(
            !obj.contains_key("total_symbols"),
            "no legacy Waylode-only keys"
        );
        assert!(
            !obj.contains_key("total_edges"),
            "no legacy Waylode-only keys"
        );

        // Unavailable repo also emits all 15 canonical keys with is_fresh: false.
        let unavail = ask("devmap_status", json!({ "repo_path": "/no/such/repo" }));
        let uobj = unavail.as_object().expect("unavail status object");
        let mut ukeys: Vec<&str> = uobj.keys().map(String::as_str).collect();
        ukeys.sort_unstable();
        assert_eq!(
            ukeys, expected,
            "unavailable devmap_status keeps all 15 keys"
        );
        assert_eq!(uobj["is_fresh"], false);
        assert!(uobj["degraded_reason"].is_string());

        // Desktop UI CodeintelStatus remains intact.
        let ui = crate::codeintel::status(&root);
        assert!(ui.available);
        assert!(ui.total_symbols.is_some());
        assert!(ui.total_edges.is_some());
        assert!(!ui.db_path.is_empty());
    }

    #[test]
    fn devmap_search_supports_semantic_flag() {
        let (_dir, root) = two_hop_repo();
        let out = ask(
            "devmap_search",
            json!({ "repo_path": root, "query": "probe callee", "semantic": true }),
        );
        assert_eq!(out["available"], true, "{out}");
    }

    #[test]
    fn devmap_impact_supports_layers_and_rejects_layers_with_min_rung() {
        let (_dir, root) = two_hop_repo();
        let layered = ask(
            "devmap_impact",
            json!({ "repo_path": root, "target": "probe_island", "layers": true }),
        );
        assert_eq!(layered["available"], true, "{layered}");
        assert!(
            layered["blast_radius"].is_object(),
            "blast_radius present: {layered}"
        );
        assert!(
            layered["items"].is_array(),
            "edges flattened at top level: {layered}"
        );

        let err = handle(
            "devmap_impact",
            &json!({
                "repo_path": root,
                "target": "probe_island",
                "layers": true,
                "min_rung": "high"
            }),
        )
        .expect_err("layers + min_rung must be refused");
        assert!(
            err.message().contains("layers") && err.message().contains("min_rung"),
            "unexpected error: {}",
            err.message()
        );
    }

    #[test]
    fn devmap_trace_supports_optional_to() {
        let (_dir, root) = two_hop_repo();
        let out = ask(
            "devmap_trace",
            json!({ "repo_path": root, "from": "probe_caller" }),
        );
        assert_eq!(out["available"], true, "{out}");
        assert!(
            !edge_symbols(&out).is_empty(),
            "single-endpoint trace returns outbound reach: {out}"
        );
    }

    #[test]
    fn devmap_neighbors_supports_min_rung_and_validates_enum() {
        let (_dir, root) = two_hop_repo();
        let out = ask(
            "devmap_neighbors",
            json!({
                "repo_path": root,
                "targets": ["probe_caller"],
                "depth": 2,
                "min_rung": "high"
            }),
        );
        assert_eq!(out["available"], true, "{out}");
        let callees = callee_symbols(&out["items"][0]);
        assert!(callees.contains(&"probe_callee".to_string()), "{out}");
        assert!(
            !callees.contains(&"probe_island".to_string()),
            "0.3 edge filtered by min_rung=high: {out}"
        );

        // Invalid min_rung rejected by schema enum.
        assert!(handle(
            "devmap_neighbors",
            &json!({ "repo_path": root, "targets": ["probe_caller"], "min_rung": "bogus" })
        )
        .is_err());
    }

    #[test]
    fn devmap_clones_supports_kind_min_nodes_and_path() {
        let (_dir, root) = two_hop_repo();
        let out = ask(
            "devmap_clones",
            json!({
                "repo_path": root,
                "kind": "exact",
                "min_nodes": 5,
                "path": "src/"
            }),
        );
        assert_eq!(out["available"], true, "{out}");

        // Invalid kind rejected by schema enum.
        assert!(handle(
            "devmap_clones",
            &json!({ "repo_path": root, "kind": "fuzzy" })
        )
        .is_err());
    }

    #[test]
    fn devmap_ask_evidence_returns_file_grouped_evidence_on_indexed_fixture() {
        let (_sandbox, _anchor, lane, _c1, _c2, _devmap) =
            crate::codeintel::tests::stacked_regress_fixture();
        let root = lane.to_string_lossy().into_owned();
        let out = ask(
            "devmap_ask_evidence",
            json!({ "repo_path": root, "query": "delta_symptom", "min_confidence": 0.0 }),
        );
        assert_eq!(out["available"], true, "{out}");
        assert!(
            out["files"].as_array().is_some_and(|files| files
                .iter()
                .any(|f| f["file_path"] == "src/delta_caller.rs")),
            "expected delta_caller.rs in ask_evidence files: {out}"
        );
        assert!(out["related_tests"]["available"].is_boolean(), "{out}");
    }
}
