use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;

pub const MOD_SCHEMA_ID: &str = "waylode-mod/1";
pub const MAX_MOD_MANIFEST_BYTES: usize = 256 * 1024;
pub const MAX_PALETTE_COMMANDS: usize = 32;
pub const MAX_SLOTS: usize = 24;

/// Named UI extension slots that mods are allowed to target.
pub const VALID_SLOTS: &[&str] = &[
    "statusbar:left",
    "statusbar:center",
    "statusbar:right",
    "titlebar:right",
    "sidebar:footer",
];

/// Returns true when `slot` names one of the host's mounted UI extension slots.
pub fn is_valid_slot_id(slot: &str) -> bool {
    VALID_SLOTS.contains(&slot)
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SlotTone {
    Neutral,
    Accent,
    Ok,
    Warn,
    Danger,
}

/// Declarative UI primitive rendered by `SlotHost.svelte`.
/// Typed in Rust so malformed nodes are rejected at manifest validation time
/// rather than reaching the webview.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SlotNode {
    Text {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tone: Option<SlotTone>,
    },
    Badge {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tone: Option<SlotTone>,
    },
    Button {
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(alias = "actionId")]
        action_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tone: Option<SlotTone>,
    },
    Divider,
    Progress {
        label: String,
        value: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max: Option<f64>,
    },
    Spacer,
}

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
    pub node: SlotNode,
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
    let mut seen_slot_ids = HashSet::new();
    for (idx, entry) in manifest.slots.iter().enumerate() {
        validate_slot_contribution(entry, idx, &mut seen_slot_ids, &mut errors);
    }

    if errors.is_empty() {
        Ok(manifest)
    } else {
        Err(errors)
    }
}

fn validate_slot_contribution<'a>(
    entry: &'a ModSlotContribution,
    idx: usize,
    seen_ids: &mut HashSet<&'a str>,
    errors: &mut Vec<String>,
) {
    let trimmed_id = entry.id.trim();
    if trimmed_id.is_empty() {
        errors.push(format!("slots[{idx}].id must not be empty"));
    } else if !seen_ids.insert(trimmed_id) {
        errors.push(format!("slots[{idx}].id '{trimmed_id}' is duplicated"));
    }
    if !is_valid_slot_id(&entry.slot) {
        errors.push(format!(
            "slots[{idx}].slot '{}' is not a supported slot",
            entry.slot
        ));
    }
    match &entry.node {
        SlotNode::Text { text, .. } | SlotNode::Badge { text, .. } => {
            if text.trim().is_empty() {
                errors.push(format!("slots[{idx}].node.text must not be empty"));
            }
        }
        SlotNode::Button {
            label, action_id, ..
        } => {
            if label.trim().is_empty() {
                errors.push(format!("slots[{idx}].node.label must not be empty"));
            }
            if action_id.trim().is_empty() {
                errors.push(format!("slots[{idx}].node.action_id must not be empty"));
            }
        }
        SlotNode::Progress { label, value, max } => {
            if label.trim().is_empty() {
                errors.push(format!("slots[{idx}].node.label must not be empty"));
            }
            if !value.is_finite() || *value < 0.0 {
                errors.push(format!(
                    "slots[{idx}].node.value must be a finite non-negative number"
                ));
            }
            if let Some(m) = max {
                if !m.is_finite() || *m <= 0.0 {
                    errors.push(format!(
                        "slots[{idx}].node.max must be a finite positive number"
                    ));
                }
            }
        }
        SlotNode::Divider | SlotNode::Spacer => {}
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

    #[test]
    fn accepts_valid_slot_nodes_including_sidebar_footer_and_both_button_action_keys() {
        let json = serde_json::json!({
            "schema": MOD_SCHEMA_ID,
            "id": "slot-mod",
            "name": "Slot Mod",
            "version": "1.0.0",
            "slots": [
                {
                    "id": "txt",
                    "slot": "sidebar:footer",
                    "node": { "kind": "text", "text": "Ready", "tone": "ok" }
                },
                {
                    "id": "bdg",
                    "slot": "statusbar:left",
                    "node": { "kind": "badge", "text": "v1", "title": "Version" }
                },
                {
                    "id": "btn-snake",
                    "slot": "titlebar:right",
                    "node": { "kind": "button", "label": "Refresh", "action_id": "repo.refresh", "tone": "accent" }
                },
                {
                    "id": "btn-camel",
                    "slot": "statusbar:right",
                    "node": { "kind": "button", "label": "Sync", "actionId": "repo.sync" }
                },
                {
                    "id": "div",
                    "slot": "statusbar:center",
                    "node": { "kind": "divider" }
                },
                {
                    "id": "prog",
                    "slot": "sidebar:footer",
                    "node": { "kind": "progress", "label": "Index", "value": 40, "max": 100 }
                },
                {
                    "id": "spc",
                    "slot": "sidebar:footer",
                    "node": { "kind": "spacer" }
                }
            ]
        });
        let parsed = validate_manifest_value(&json).unwrap();
        assert_eq!(parsed.slots.len(), 7);
        assert_eq!(
            parsed.slots[2].node,
            SlotNode::Button {
                label: "Refresh".into(),
                title: None,
                action_id: "repo.refresh".into(),
                tone: Some(SlotTone::Accent),
            }
        );
        assert_eq!(
            parsed.slots[3].node,
            SlotNode::Button {
                label: "Sync".into(),
                title: None,
                action_id: "repo.sync".into(),
                tone: None,
            }
        );
    }

    #[test]
    fn rejects_unknown_slots_empty_ids_and_empty_required_fields() {
        let json = serde_json::json!({
            "schema": MOD_SCHEMA_ID,
            "id": "bad-slots",
            "name": "Bad Slots",
            "version": "1.0.0",
            "slots": [
                {
                    "id": "   ",
                    "slot": "unknown:slot",
                    "node": { "kind": "text", "text": "  " }
                },
                {
                    "id": "btn",
                    "slot": "sidebar:footer",
                    "node": { "kind": "button", "label": "", "action_id": "  " }
                },
                {
                    "id": "prog",
                    "slot": "sidebar:footer",
                    "node": { "kind": "progress", "label": "", "value": -1, "max": 0 }
                }
            ]
        });
        let errs = validate_manifest_value(&json).unwrap_err();
        let joined = errs.join("\n");
        assert!(joined.contains("slots[0].id must not be empty"));
        assert!(joined.contains("slots[0].slot 'unknown:slot' is not a supported slot"));
        assert!(joined.contains("slots[0].node.text must not be empty"));
        assert!(joined.contains("slots[1].node.label must not be empty"));
        assert!(joined.contains("slots[1].node.action_id must not be empty"));
        assert!(joined.contains("slots[2].node.label must not be empty"));
        assert!(joined.contains("slots[2].node.value must be a finite non-negative number"));
        assert!(joined.contains("slots[2].node.max must be a finite positive number"));
    }

    #[test]
    fn rejects_missing_required_node_fields_at_deserialization() {
        let json = serde_json::json!({
            "schema": MOD_SCHEMA_ID,
            "id": "missing-field",
            "name": "Missing Field",
            "version": "1.0.0",
            "slots": [
                {
                    "id": "btn",
                    "slot": "sidebar:footer",
                    "node": { "kind": "button", "label": "No Action" }
                }
            ]
        });
        let errs = validate_manifest_value(&json).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("Schema mismatch")));
    }

    #[test]
    fn rejects_non_finite_progress_values() {
        let mut errors = Vec::new();
        let mut seen_ids = HashSet::new();
        let nan_entry = ModSlotContribution {
            id: "nan".into(),
            slot: "sidebar:footer".into(),
            priority: None,
            requires_feature: None,
            node: SlotNode::Progress {
                label: "Sync".into(),
                value: f64::NAN,
                max: Some(f64::INFINITY),
            },
        };
        validate_slot_contribution(&nan_entry, 0, &mut seen_ids, &mut errors);
        let joined = errors.join("\n");
        assert!(joined.contains("slots[0].node.value must be a finite non-negative number"));
        assert!(joined.contains("slots[0].node.max must be a finite positive number"));
    }

    #[test]
    fn rejects_duplicate_slot_ids_and_unknown_node_fields() {
        let dup_json = serde_json::json!({
            "schema": MOD_SCHEMA_ID,
            "id": "dup-slots",
            "name": "Dup Slots",
            "version": "1.0.0",
            "slots": [
                {
                    "id": "same",
                    "slot": "sidebar:footer",
                    "node": { "kind": "text", "text": "One" }
                },
                {
                    "id": "same",
                    "slot": "statusbar:left",
                    "node": { "kind": "text", "text": "Two" }
                }
            ]
        });
        let dup_errs = validate_manifest_value(&dup_json).unwrap_err();
        assert!(dup_errs
            .iter()
            .any(|e| e.contains("slots[1].id 'same' is duplicated")));

        let unknown_field_json = serde_json::json!({
            "schema": MOD_SCHEMA_ID,
            "id": "typo-slot",
            "name": "Typo Slot",
            "version": "1.0.0",
            "slots": [
                {
                    "id": "txt",
                    "slot": "sidebar:footer",
                    "node": { "kind": "text", "text": "Hi", "tnoe": "ok" }
                }
            ]
        });
        let typo_errs = validate_manifest_value(&unknown_field_json).unwrap_err();
        assert!(typo_errs.iter().any(|e| e.contains("Schema mismatch")));
    }
}
