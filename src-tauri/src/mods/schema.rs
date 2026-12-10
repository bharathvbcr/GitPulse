use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;

pub const MOD_SCHEMA_ID: &str = "waylode-mod/1";
pub const MAX_MOD_MANIFEST_BYTES: usize = 256 * 1024;
pub const MAX_PALETTE_COMMANDS: usize = 32;
pub const MAX_SLOTS: usize = 24;
pub const MAX_SLOT_ID_CHARS: usize = 64;
pub const MAX_SLOT_LABEL_CHARS: usize = 64;
pub const MAX_SLOT_TITLE_CHARS: usize = 160;
pub const MAX_SLOT_ACTION_ID_CHARS: usize = 128;

/// Extension slots mounted by the frontend via `SlotHost`.
/// Must stay in exact parity with `VALID_SLOTS` in `src/lib/ui/slotRegistry.ts`.
pub const ALLOWED_SLOT_IDS: &[&str] = &[
    "statusbar:left",
    "statusbar:center",
    "statusbar:right",
    "titlebar:right",
    "sidebar:footer",
];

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

/// Visual tone for declarative slot primitives.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModSlotTone {
    Neutral,
    Accent,
    Ok,
    Warn,
    Danger,
}

/// Typed declarative UI node for `waylode-mod/1` slot contributions.
/// Button nodes serialize canonical `action_id` and accept legacy `actionId`
/// via serde alias on input so older manifests remain loadable.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ModSlotNode {
    Text {
        text: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        tone: Option<ModSlotTone>,
    },
    Badge {
        text: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        tone: Option<ModSlotTone>,
    },
    Button {
        label: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(alias = "actionId")]
        action_id: String,
        #[serde(default)]
        tone: Option<ModSlotTone>,
    },
    Divider,
    Progress {
        label: String,
        value: f64,
        #[serde(default)]
        max: Option<f64>,
    },
    Spacer,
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
    pub node: ModSlotNode,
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
    let mut seen_cmd_ids = std::collections::HashSet::new();
    for cmd in &manifest.palette_commands {
        let trimmed = cmd.id.trim();
        if trimmed.is_empty() {
            errors.push("Palette command id must not be empty".into());
        } else if !seen_cmd_ids.insert(trimmed) {
            errors.push(format!("Duplicate palette_commands id '{}'", cmd.id));
        }
    }
    if manifest.slots.len() > MAX_SLOTS {
        errors.push("Too many slot contributions".into());
    }
    validate_slots(&manifest.slots, &mut errors);

    if errors.is_empty() {
        Ok(manifest)
    } else {
        Err(errors)
    }
}

fn validate_slot_title(entry_id: &str, title: Option<&str>, errors: &mut Vec<String>) {
    if let Some(t) = title {
        if t.chars().count() > MAX_SLOT_TITLE_CHARS {
            errors.push(format!(
                "Slot contribution '{entry_id}' title exceeds {MAX_SLOT_TITLE_CHARS} characters"
            ));
        }
    }
}

fn validate_slots(slots: &[ModSlotContribution], errors: &mut Vec<String>) {
    let mut seen_ids: HashSet<&str> = HashSet::with_capacity(slots.len());
    for (idx, entry) in slots.iter().enumerate() {
        let label_id = if entry.id.trim().is_empty() {
            format!("#{idx}")
        } else {
            entry.id.clone()
        };

        if entry.id.trim().is_empty() || entry.id.chars().count() > MAX_SLOT_ID_CHARS {
            errors.push(format!(
                "Slot contribution '{label_id}' id must be 1..{MAX_SLOT_ID_CHARS} characters"
            ));
        } else if !seen_ids.insert(entry.id.as_str()) {
            errors.push(format!("Duplicate slot contribution id '{}'", entry.id));
        }

        if !ALLOWED_SLOT_IDS.contains(&entry.slot.as_str()) {
            errors.push(format!(
                "Slot contribution '{label_id}' targets unknown slot '{}'",
                entry.slot
            ));
        }

        match &entry.node {
            ModSlotNode::Text { text, title, .. } | ModSlotNode::Badge { text, title, .. } => {
                if text.trim().is_empty() || text.chars().count() > MAX_SLOT_LABEL_CHARS {
                    errors.push(format!(
                        "Slot contribution '{label_id}' text must be 1..{MAX_SLOT_LABEL_CHARS} characters"
                    ));
                }
                validate_slot_title(&label_id, title.as_deref(), errors);
            }
            ModSlotNode::Button {
                label,
                title,
                action_id,
                ..
            } => {
                if label.trim().is_empty() || label.chars().count() > MAX_SLOT_LABEL_CHARS {
                    errors.push(format!(
                        "Slot contribution '{label_id}' button label must be 1..{MAX_SLOT_LABEL_CHARS} characters"
                    ));
                }
                if action_id.trim().is_empty()
                    || action_id.chars().count() > MAX_SLOT_ACTION_ID_CHARS
                {
                    errors.push(format!(
                        "Slot contribution '{label_id}' button action_id must be 1..{MAX_SLOT_ACTION_ID_CHARS} characters"
                    ));
                }
                validate_slot_title(&label_id, title.as_deref(), errors);
            }
            ModSlotNode::Progress { label, value, max } => {
                if label.trim().is_empty() || label.chars().count() > MAX_SLOT_LABEL_CHARS {
                    errors.push(format!(
                        "Slot contribution '{label_id}' progress label must be 1..{MAX_SLOT_LABEL_CHARS} characters"
                    ));
                }
                if !value.is_finite() || *value < 0.0 {
                    errors.push(format!(
                        "Slot contribution '{label_id}' progress value must be finite and >= 0"
                    ));
                }
                if let Some(m) = max {
                    if !m.is_finite() || *m <= 0.0 {
                        errors.push(format!(
                            "Slot contribution '{label_id}' progress max must be finite and > 0"
                        ));
                    }
                }
                let effective_max = max.unwrap_or(100.0);
                if value.is_finite()
                    && effective_max.is_finite()
                    && effective_max > 0.0
                    && *value > effective_max
                {
                    errors.push(format!(
                        "Slot contribution '{label_id}' progress value exceeds max ({effective_max})"
                    ));
                }
            }
            ModSlotNode::Divider | ModSlotNode::Spacer => {}
        }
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

    fn base_manifest_with_slots(slots: Value) -> Value {
        serde_json::json!({
            "schema": MOD_SCHEMA_ID,
            "id": "slot-mod",
            "name": "Slot Mod",
            "version": "1.0.0",
            "slots": slots
        })
    }

    #[test]
    fn accepts_all_six_typed_slot_primitives_including_sidebar_footer() {
        let json = base_manifest_with_slots(serde_json::json!([
            { "id": "s-text", "slot": "statusbar:left", "node": { "kind": "text", "text": "Ready", "tone": "ok" } },
            { "id": "s-badge", "slot": "statusbar:center", "node": { "kind": "badge", "text": "Beta", "title": "Beta channel", "tone": "accent" } },
            { "id": "s-btn", "slot": "sidebar:footer", "node": { "kind": "button", "label": "Sync", "action_id": "repo.fetch", "tone": "neutral" } },
            { "id": "s-div", "slot": "statusbar:right", "node": { "kind": "divider" } },
            { "id": "s-prog", "slot": "titlebar:right", "node": { "kind": "progress", "label": "Index", "value": 42, "max": 100 } },
            { "id": "s-space", "slot": "sidebar:footer", "node": { "kind": "spacer" } }
        ]));
        let parsed = validate_manifest_value(&json).unwrap();
        assert_eq!(parsed.slots.len(), 6);
        assert_eq!(parsed.slots[2].slot, "sidebar:footer");
    }

    #[test]
    fn button_accepts_action_id_and_legacy_action_id_alias_and_serializes_canonical_snake_case() {
        let snake = base_manifest_with_slots(serde_json::json!([
            {
                "id": "btn-snake",
                "slot": "sidebar:footer",
                "node": { "kind": "button", "label": "Go", "action_id": "view.code" }
            }
        ]));
        let camel = base_manifest_with_slots(serde_json::json!([
            {
                "id": "btn-camel",
                "slot": "sidebar:footer",
                "node": { "kind": "button", "label": "Go", "actionId": "view.code" }
            }
        ]));

        let parsed_snake = validate_manifest_value(&snake).unwrap();
        let parsed_camel = validate_manifest_value(&camel).unwrap();

        for parsed in [parsed_snake, parsed_camel] {
            match &parsed.slots[0].node {
                ModSlotNode::Button { action_id, .. } => assert_eq!(action_id, "view.code"),
                other => panic!("expected button node, got {other:?}"),
            }
            let serialized = serde_json::to_value(&parsed.slots[0].node).unwrap();
            assert_eq!(
                serialized.get("action_id").and_then(Value::as_str),
                Some("view.code")
            );
            assert!(
                serialized.get("actionId").is_none(),
                "wire format must serialize canonical snake_case action_id"
            );
        }
    }

    #[test]
    fn rejects_unknown_slot_ids_and_duplicate_contribution_ids() {
        let json = base_manifest_with_slots(serde_json::json!([
            { "id": "dup", "slot": "statusbar:left", "node": { "kind": "divider" } },
            { "id": "dup", "slot": "modal:secret", "node": { "kind": "spacer" } }
        ]));
        let errs = validate_manifest_value(&json).unwrap_err();
        let joined = errs.join("\n");
        assert!(
            joined.contains("Duplicate slot contribution id 'dup'"),
            "{joined}"
        );
        assert!(joined.contains("unknown slot 'modal:secret'"), "{joined}");
    }

    #[test]
    fn rejects_invalid_node_kind_invalid_tone_and_missing_action_id() {
        let bad_kind = base_manifest_with_slots(serde_json::json!([
            { "id": "x", "slot": "statusbar:left", "node": { "kind": "iframe", "src": "https://example.com" } }
        ]));
        assert!(validate_manifest_value(&bad_kind).is_err());

        let bad_tone = base_manifest_with_slots(serde_json::json!([
            { "id": "x", "slot": "statusbar:left", "node": { "kind": "badge", "text": "Hi", "tone": "neon" } }
        ]));
        assert!(validate_manifest_value(&bad_tone).is_err());

        let missing_action = base_manifest_with_slots(serde_json::json!([
            { "id": "x", "slot": "sidebar:footer", "node": { "kind": "button", "label": "Run" } }
        ]));
        let errs = validate_manifest_value(&missing_action).unwrap_err();
        assert!(errs.join("\n").contains("action_id"));

        let blank_action = base_manifest_with_slots(serde_json::json!([
            { "id": "blank-btn", "slot": "sidebar:footer", "node": { "kind": "button", "label": "Run", "action_id": "   " } }
        ]));
        let errs = validate_manifest_value(&blank_action).unwrap_err();
        let joined = errs.join("\n");
        assert!(
            joined.contains("blank-btn") && joined.contains("action_id"),
            "{joined}"
        );
    }

    #[test]
    fn rejects_overlong_slot_text_and_invalid_progress_bounds() {
        let huge = "a".repeat(10_000);
        let json = base_manifest_with_slots(serde_json::json!([
            { "id": "huge-badge", "slot": "statusbar:left", "node": { "kind": "badge", "text": huge } },
            { "id": "bad-prog-neg", "slot": "statusbar:right", "node": { "kind": "progress", "label": "Sync", "value": -1 } },
            { "id": "bad-prog-max", "slot": "statusbar:right", "node": { "kind": "progress", "label": "Sync", "value": 5, "max": 0 } },
            { "id": "bad-prog-over", "slot": "statusbar:right", "node": { "kind": "progress", "label": "Sync", "value": 150, "max": 100 } }
        ]));
        let errs = validate_manifest_value(&json).unwrap_err();
        let joined = errs.join("\n");
        assert!(joined.contains("huge-badge"), "{joined}");
        assert!(joined.contains("bad-prog-neg"), "{joined}");
        assert!(joined.contains("bad-prog-max"), "{joined}");
        assert!(joined.contains("bad-prog-over"), "{joined}");
    }

    #[test]
    fn rejects_empty_and_duplicate_palette_command_ids() {
        let dup_cmds = serde_json::json!({
            "schema": MOD_SCHEMA_ID,
            "id": "dup-cmds",
            "name": "Dup Commands",
            "version": "1.0.0",
            "palette_commands": [
                { "id": "go", "label": "Go 1", "action_id": "view.code" },
                { "id": "go", "label": "Go 2", "action_id": "view.work" },
                { "id": "   ", "label": "Blank", "action_id": "view.history" }
            ]
        });
        let errs = validate_manifest_value(&dup_cmds).unwrap_err();
        let joined = errs.join("\n");
        assert!(
            joined.contains("Duplicate palette_commands id 'go'"),
            "{joined}"
        );
        assert!(
            joined.contains("Palette command id must not be empty"),
            "{joined}"
        );
    }
}
