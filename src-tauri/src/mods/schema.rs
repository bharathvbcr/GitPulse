// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;

pub const MOD_SCHEMA_ID: &str = "waylode-mod/1";
pub const MAX_MOD_MANIFEST_BYTES: usize = 256 * 1024;
pub const MAX_PALETTE_COMMANDS: usize = 32;
pub const MAX_SLOTS: usize = 24;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub struct ModPaletteCommand {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
    pub action_id: String,
    #[serde(default)]
    pub shortcut: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub struct ModSlotContribution {
    pub id: String,
    pub slot: String,
    #[serde(default)]
    pub priority: Option<i32>,
    #[serde(default)]
    pub requires_feature: Option<String>,
    pub node: Value,
}

/// Manifest keys that older drafts of the schema carried and nothing reads or
/// runs. A manifest naming one is refused, because ignoring it would let a mod
/// claim a surface that does not exist: a sandboxed panel, an executable,
/// disabling features, terminal recipes (no recipe can ever run, so none is
/// accepted, validated or consented to), keybindings (a mod must not rebind
/// the person's keys), themes and saved queries.
const UNSUPPORTED_MANIFEST_KEYS: &[&str] = &[
    "sandboxed_panel",
    "executable",
    "disables_features",
    "recipes",
    "keybindings",
    "themes",
    "saved_queries",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub struct ModManifest {
    pub schema: String,
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub author: String,
    #[serde(default = "default_tier")]
    pub tier: u8,
    #[serde(default)]
    pub requires_features: Vec<String>,
    #[serde(default)]
    pub css_file: Option<String>,
    #[serde(default)]
    pub palette_commands: Vec<ModPaletteCommand>,
    #[serde(default)]
    pub slots: Vec<ModSlotContribution>,
}

fn default_tier() -> u8 {
    1
}

pub fn is_valid_mod_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_')
}

/// A mod-relative file name that cannot leave the directory it is joined to.
/// `:` is refused outright: `C:/x` and `C:x` are drive-qualified, and on
/// Windows `Path::join` discards the base for them (and `a:b` names an NTFS
/// alternate data stream). The components pass mirrors `sandbox_join`, so a
/// prefix or root the string checks missed is refused on the host that reads
/// it that way, not only on the one the test runs on.
pub fn is_safe_relative_path(rel: &str) -> bool {
    if rel.is_empty() || rel.len() > 256 || rel.starts_with('/') || rel.starts_with('\\') {
        return false;
    }
    if rel.contains('\0') || rel.contains('\\') || rel.contains(':') {
        return false;
    }
    if rel
        .split('/')
        .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return false;
    }
    std::path::Path::new(rel)
        .components()
        .all(|c| matches!(c, std::path::Component::Normal(_)))
}

fn inspect_forbidden_content(val: &Value, path: &str, errors: &mut Vec<String>) {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let child_path = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                let kl = k.to_ascii_lowercase();
                if matches!(
                    kl.as_str(),
                    "script" | "scripts" | "css" | "inline_css" | "html" | "eval" | "js"
                ) {
                    errors.push(format!("Forbidden code/style field at '{child_path}'"));
                }
                inspect_forbidden_content(v, &child_path, errors);
            }
        }
        Value::Array(arr) => {
            for (idx, item) in arr.iter().enumerate() {
                let child_path = format!("{path}[{idx}]");
                inspect_forbidden_content(item, &child_path, errors);
            }
        }
        Value::String(s) => {
            let lower = s.to_ascii_lowercase();
            if lower.contains("url(")
                || lower.contains("javascript:")
                || lower.contains("data:text/html")
                || lower.contains("<script")
            {
                errors.push(format!("Forbidden executable/url content at '{path}'"));
            }
        }
        _ => {}
    }
}

/// What is wrong with a slot's `node`, or `None` when the app can draw it. The
/// kinds and the fields each needs are those `SlotContributionNode`
/// (`src/lib/ui/slotRegistry.ts`) draws; a button names its action `actionId`.
fn slot_node_error(node: &Value) -> Option<String> {
    let Some(kind) = node.get("kind").and_then(Value::as_str) else {
        return Some("node must be an object with a 'kind'".into());
    };
    let texts: &[&str] = match kind {
        "text" | "badge" => &["text"],
        "button" => &["label", "actionId"],
        "progress" => &["label"],
        "divider" | "spacer" => &[],
        _ => return Some(format!("unknown node kind '{kind}'")),
    };
    if let Some(missing) = texts
        .iter()
        .find(|key| !node.get(**key).is_some_and(Value::is_string))
    {
        return Some(format!("a {kind} node needs '{missing}' as text"));
    }
    if kind == "progress" && !node.get("value").is_some_and(Value::is_number) {
        return Some("a progress node needs 'value' as a number".into());
    }
    None
}

/// The first id that `ids` holds twice. The app keys what it draws by these.
fn repeated_id<'a>(mut ids: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let mut seen = HashSet::new();
    ids.find(|id| !seen.insert(*id))
}

pub fn validate_manifest_json(raw: &str) -> Result<ModManifest, Vec<String>> {
    if raw.len() > MAX_MOD_MANIFEST_BYTES {
        return Err(vec![format!(
            "Manifest exceeds {} byte maximum ({} bytes)",
            MAX_MOD_MANIFEST_BYTES,
            raw.len()
        )]);
    }
    let val: Value = serde_json::from_str(raw).map_err(|e| vec![format!("Invalid JSON: {e}")])?;
    validate_manifest_value(&val)
}

pub fn validate_manifest_value(val: &Value) -> Result<ModManifest, Vec<String>> {
    let mut errors = Vec::new();
    inspect_forbidden_content(val, "", &mut errors);
    for key in UNSUPPORTED_MANIFEST_KEYS {
        if val.get(key).is_some() {
            errors.push(format!("'{key}' is not supported"));
        }
    }

    let manifest: ModManifest = match serde_json::from_value(val.clone()) {
        Ok(m) => m,
        Err(e) => {
            errors.push(format!("Schema mismatch: {e}"));
            return Err(errors);
        }
    };

    if manifest.schema != MOD_SCHEMA_ID {
        errors.push(format!(
            "Unsupported schema '{}'; expected '{}'",
            manifest.schema, MOD_SCHEMA_ID
        ));
    }
    if !is_valid_mod_id(&manifest.id) {
        errors.push("Invalid mod id (expected lowercase [a-z0-9_-], max 64 chars)".into());
    }
    if manifest.name.trim().is_empty() || manifest.name.chars().count() > 80 {
        errors.push("Mod name must be 1..80 characters".into());
    }
    if manifest.version.trim().is_empty() || manifest.version.chars().count() > 32 {
        errors.push("Mod version must be 1..32 characters".into());
    }
    if !matches!(manifest.tier, 1..=3) {
        errors.push(format!(
            "Mod tier must be 1, 2, or 3 (got {})",
            manifest.tier
        ));
    }
    if let Some(css) = &manifest.css_file {
        if !is_safe_relative_path(css) || !css.ends_with(".css") {
            errors.push(format!("Invalid css_file path '{css}'"));
        }
    }
    if manifest.palette_commands.len() > MAX_PALETTE_COMMANDS {
        errors.push("Too many palette_commands".into());
    }
    if manifest.slots.len() > MAX_SLOTS {
        errors.push("Too many slot contributions".into());
    }
    if let Some(id) = repeated_id(manifest.palette_commands.iter().map(|c| c.id.as_str())) {
        errors.push(format!("Two palette commands share the id '{id}'"));
    }
    if let Some(id) = repeated_id(manifest.slots.iter().map(|s| s.id.as_str())) {
        errors.push(format!("Two slot contributions share the id '{id}'"));
    }
    for slot in &manifest.slots {
        if let Some(error) = slot_node_error(&slot.node) {
            errors.push(format!("Slot contribution '{}': {error}", slot.id));
        }
    }

    if errors.is_empty() {
        Ok(manifest)
    } else {
        Err(errors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_relative_path_refuses_drive_prefixes_streams_and_non_normal_components() {
        // Host-independent: on macOS `join` would not escape, but on Windows a
        // drive-qualified name replaces the base directory outright.
        for bad in [
            "C:/x",
            "C:x",
            "c:\\x",
            "a/b:c",
            "theme.css:stream",
            "\\\\?\\C:\\x",
            "//server/share/x",
            "/etc/passwd",
            "../x",
            "a/../x",
            "a//b",
            "./a",
            "",
        ] {
            assert!(!is_safe_relative_path(bad), "{bad:?} must be refused");
        }
        for good in ["theme.css", "assets/theme.css", "a/b/c.d-e_f.css"] {
            assert!(is_safe_relative_path(good), "{good:?} must be accepted");
        }
    }

    #[test]
    fn rejects_forbidden_script_css_and_url_fields() {
        let json = serde_json::json!({
            "schema": MOD_SCHEMA_ID,
            "id": "bad-mod",
            "name": "Bad Mod",
            "version": "1.0.0",
            "script": "alert(1)",
            "css": "body { display: none; }",
            "description": "background: url(https://evil.example/x)"
        });
        let errs = validate_manifest_value(&json).unwrap_err();
        let joined = errs.join("\n");
        assert!(joined.contains("script"));
        assert!(joined.contains("css"));
        assert!(joined.contains("description"));
    }

    #[test]
    fn rejects_path_traversal_on_css_file_and_unsupported_surfaces() {
        let json = serde_json::json!({
            "schema": MOD_SCHEMA_ID,
            "id": "bad-paths",
            "name": "Bad Paths",
            "version": "1.0.0",
            "tier": 1,
            "css_file": "../escape.css",
            "executable": { "entrypoint": "bin/mod" },
            "sandboxed_panel": { "title": "x", "entry_html": "panel.html" },
            "disables_features": ["view:mavi"],
            "recipes": [{ "id": "dev", "label": "Dev", "launcher": "shell", "argv": ["echo"] }],
            "keybindings": { "view.work": "a" },
            "themes": [],
            "saved_queries": []
        });
        let errs = validate_manifest_value(&json).unwrap_err();
        let joined = errs.join("\n");
        assert!(joined.contains("css_file"));
        assert!(joined.contains("'executable' is not supported"));
        assert!(joined.contains("'sandboxed_panel' is not supported"));
        assert!(joined.contains("'disables_features' is not supported"));
        for key in ["recipes", "keybindings", "themes", "saved_queries"] {
            assert!(
                joined.contains(&format!("'{key}' is not supported")),
                "{key}"
            );
        }
    }

    fn with_slots(slots: Value) -> Result<ModManifest, Vec<String>> {
        validate_manifest_value(&serde_json::json!({
            "schema": MOD_SCHEMA_ID, "id": "bar", "name": "Bar", "version": "1.0.0",
            "slots": slots
        }))
    }

    #[test]
    fn a_slot_node_the_app_cannot_draw_is_refused_and_named() {
        for (node, expected) in [
            (Value::Null, "'kind'"),
            (serde_json::json!("text"), "'kind'"),
            (serde_json::json!({ "text": "hi" }), "'kind'"),
            (serde_json::json!({ "kind": "video" }), "'video'"),
            (serde_json::json!({ "kind": "text" }), "'text'"),
            (serde_json::json!({ "kind": "badge", "text": 3 }), "'text'"),
            (
                serde_json::json!({ "kind": "button", "label": "Go" }),
                "'actionId'",
            ),
            (
                serde_json::json!({ "kind": "progress", "label": "x", "value": "9" }),
                "'value'",
            ),
        ] {
            let shown = node.to_string();
            let errors = with_slots(serde_json::json!([
                { "id": "mine", "slot": "sidebar:footer", "node": node }
            ]))
            .unwrap_err()
            .join("; ");
            assert!(
                errors.contains("'mine'") && errors.contains(expected),
                "{shown}: {errors}"
            );
        }
    }

    #[test]
    fn every_slot_node_the_app_draws_is_accepted_as_written() {
        let nodes = [
            serde_json::json!({ "kind": "text", "text": "hi", "tone": "ok" }),
            serde_json::json!({ "kind": "badge", "text": "3", "title": "three" }),
            serde_json::json!({ "kind": "button", "label": "Go", "actionId": "view.code" }),
            serde_json::json!({ "kind": "divider" }),
            serde_json::json!({ "kind": "progress", "label": "x", "value": 9, "max": 10 }),
            serde_json::json!({ "kind": "spacer" }),
        ];
        let slots: Vec<Value> = nodes
            .iter()
            .enumerate()
            .map(|(i, node)| serde_json::json!({ "id": format!("s{i}"), "slot": "statusbar:left", "node": node }))
            .collect();
        let parsed = with_slots(Value::Array(slots)).unwrap();
        let kept: Vec<&Value> = parsed.slots.iter().map(|s| &s.node).collect();
        assert_eq!(kept, nodes.iter().collect::<Vec<_>>());
    }

    #[test]
    fn two_contributions_with_one_id_are_refused() {
        let slot = serde_json::json!({ "id": "twin", "slot": "statusbar:left", "node": { "kind": "divider" } });
        let errors = with_slots(serde_json::json!([slot, slot])).unwrap_err();
        assert!(errors.join("; ").contains("'twin'"), "{errors:?}");

        let command = serde_json::json!({ "id": "go", "label": "Go", "action_id": "view.code" });
        let errors = validate_manifest_value(&serde_json::json!({
            "schema": MOD_SCHEMA_ID, "id": "bar", "name": "Bar", "version": "1.0.0",
            "palette_commands": [command, command]
        }))
        .unwrap_err();
        assert!(errors.join("; ").contains("'go'"), "{errors:?}");
    }

    #[test]
    fn accepts_valid_declarative_manifest() {
        let json = serde_json::json!({
            "schema": MOD_SCHEMA_ID,
            "id": "nord-clean",
            "name": "Nord Clean",
            "version": "1.0.0",
            "tier": 1,
            "css_file": "theme.css",
            "requires_features": ["view:mavi"]
        });
        let parsed = validate_manifest_value(&json).unwrap();
        assert_eq!(parsed.id, "nord-clean");
        assert_eq!(parsed.css_file.as_deref(), Some("theme.css"));
    }
}
