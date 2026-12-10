//! Bidirectional browser orchestration protocol (`desktop::instance::Request::BrowserOrchestrate`)
//! and allowlisted declarative DOM patch engine for `waylode_browser_*` MCP tools.
//!
//! Security boundaries enforced here:
//! - Every call carries an absolute `repo_path` that is re-verified through
//!   [`crate::repository_trust::require`] and [`crate::engine::git_cli::find_git_root`]
//!   on the desktop owner.
//! - Every pane operation checks worktree ownership (`pane.repo_path == canonical_repo_path`)
//!   and returns a uniform not-found error for both missing and foreign-worktree panes,
//!   preventing any cross-worktree existence oracle.
//! - URLs pass [`super::policy::check_loopback`] at both the MCP boundary and the desktop owner.
//! - Declarative patches (`BrowserPatchSpec`) only accept allowlisted inline CSS properties,
//!   validated CSS class tokens, plain `textContent`, and allowlisted non-event HTML attributes.
//!   Arbitrary JavaScript strings, `innerHTML` payloads, `on*` event attributes, and sensitive
//!   input mutations are unconditionally refused.

use super::{
    cap, parse_evaluated_element_pick, policy, sanitize_inspect_option, validate_id,
    BrowserElementPick, InspectPointOptions, MAX_URL_CHARS,
};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

/// Maximum length of a repository path on the wire (`PATH_MAX`).
const MAX_REPO_PATH_BYTES: usize = 1024;
/// Maximum number of inline CSS style declarations in a single patch.
pub const MAX_PATCH_STYLES: usize = 32;
/// Maximum number of CSS classes added or removed in a single patch.
pub const MAX_PATCH_CLASSES: usize = 16;
/// Maximum number of HTML attribute edits in a single patch.
pub const MAX_PATCH_ATTRS: usize = 16;
/// Maximum byte length of a CSS property value in a patch.
pub const MAX_PATCH_STYLE_VALUE_BYTES: usize = 256;
/// Maximum byte length of a CSS class token in a patch.
pub const MAX_PATCH_CLASS_BYTES: usize = 64;
/// Maximum byte length of a plain `textContent` patch.
pub const MAX_PATCH_TEXT_BYTES: usize = 1024;
/// Maximum byte length of an HTML attribute value in a patch.
pub const MAX_PATCH_ATTR_VALUE_BYTES: usize = 256;
/// Maximum byte length of a CSS selector in inspect/patch calls.
pub const MAX_SELECTOR_BYTES: usize = 512;
/// Maximum byte length of a query string in inspect calls.
pub const MAX_QUERY_BYTES: usize = 256;
/// Maximum byte length of a shadow host filter.
pub const MAX_SHADOW_HOST_BYTES: usize = 256;
/// Maximum byte length of a revert handle.
pub const MAX_REVERT_HANDLE_BYTES: usize = 64;
/// Parts-per-million denominator for fixed-point normalized viewport coordinates.
pub const NORM_PPM_SCALE: u32 = 1_000_000;

/// Allowlisted inline CSS properties permitted in [`BrowserPatchSpec`].
/// Every property is ASCII lowercase kebab-case and limited to layout, spacing,
/// typography, color, and visual styling (no `behavior`, `-moz-binding`, or
/// script-capable CSS properties).
pub const ALLOWED_PATCH_CSS_PROPERTIES: &[&str] = &[
    // Spacing & sizing
    "margin",
    "margin-top",
    "margin-right",
    "margin-bottom",
    "margin-left",
    "padding",
    "padding-top",
    "padding-right",
    "padding-bottom",
    "padding-left",
    "width",
    "height",
    "min-width",
    "min-height",
    "max-width",
    "max-height",
    "box-sizing",
    "gap",
    "row-gap",
    "column-gap",
    // Layout & positioning
    "display",
    "position",
    "top",
    "right",
    "bottom",
    "left",
    "z-index",
    "overflow",
    "overflow-x",
    "overflow-y",
    "flex",
    "flex-direction",
    "flex-wrap",
    "flex-grow",
    "flex-shrink",
    "flex-basis",
    "justify-content",
    "align-items",
    "align-self",
    "align-content",
    "grid-template-columns",
    "grid-template-rows",
    "grid-column",
    "grid-row",
    "place-items",
    "place-content",
    // Color & visual
    "color",
    "background-color",
    "background",
    "opacity",
    "visibility",
    "border",
    "border-width",
    "border-style",
    "border-color",
    "border-top",
    "border-right",
    "border-bottom",
    "border-left",
    "border-radius",
    "outline",
    "outline-offset",
    "box-shadow",
    "cursor",
    // Typography
    "font-family",
    "font-size",
    "font-weight",
    "font-style",
    "line-height",
    "letter-spacing",
    "text-align",
    "text-decoration",
    "text-transform",
    "white-space",
    "word-break",
];

/// Allowlisted non-event HTML attributes permitted in [`BrowserPatchSpec`].
/// Strictly excludes `on*` event handlers, `style`, `srcdoc`, `src`, `href`,
/// `action`, `formaction`, `value`, `type`, `name`, `id`, and `autocomplete`.
pub const ALLOWED_PATCH_ATTRS: &[&str] = &[
    "aria-label",
    "aria-labelledby",
    "aria-describedby",
    "aria-expanded",
    "aria-selected",
    "aria-checked",
    "aria-disabled",
    "aria-current",
    "aria-controls",
    "aria-hidden",
    "aria-live",
    "role",
    "title",
    "placeholder",
    "alt",
    "disabled",
    "readonly",
    "hidden",
    "tabindex",
    "data-testid",
    "data-test-id",
    "data-slot",
    "data-state",
    "data-component",
    "data-variant",
    "data-size",
];

/// Uniform refusal returned for both missing pane IDs and panes owned by a
/// different repository/worktree, so callers cannot probe foreign worktrees.
pub const PANE_NOT_FOUND_REFUSAL: &str = "browser pane not found in this repository";

/// Metadata for an open browser pane owned by a repository worktree.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserPaneInfo {
    pub pane_id: String,
    pub repo_path: String,
    pub url: String,
    pub title: String,
}

/// One inline CSS property assignment (`value: ""` clears the inline property).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserPatchStyle {
    pub property: String,
    pub value: String,
}

/// One allowlisted HTML attribute edit (`value: None` removes the attribute).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserPatchAttr {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

/// Declarative, allowlisted DOM patch targeting one element inside a browser pane.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserPatchSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow_host: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub styles: Vec<BrowserPatchStyle>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add_classes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove_classes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attributes: Vec<BrowserPatchAttr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revert_handle: Option<String>,
}

/// Stored undo record allowing a previously applied declarative patch to be reverted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserPatchRevertSpec {
    pub selector: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow_host: Option<String>,
    #[serde(default)]
    pub styles: Vec<BrowserPatchStyle>,
    #[serde(default)]
    pub added_classes: Vec<String>,
    #[serde(default)]
    pub removed_classes: Vec<String>,
    #[serde(default)]
    pub had_text: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_text: Option<String>,
    #[serde(default)]
    pub attributes: Vec<BrowserPatchAttr>,
}

/// Parsed output of evaluating a declarative patch or revert script in `WKContentWorld`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BrowserPatchEvalOutcome {
    pub before: BrowserElementPick,
    pub after: BrowserElementPick,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revert: Option<BrowserPatchRevertSpec>,
}

/// Bidirectional browser mailbox call carried inside `Request::BrowserOrchestrate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum BrowserOrchestrateCall {
    /// Open or reuse a loopback browser pane bound to `repo_path`.
    Open { repo_path: String, url: String },
    /// List open browser panes owned by `repo_path`.
    List { repo_path: String },
    /// Inspect an element by normalized coordinates, selector, or query.
    Inspect {
        repo_path: String,
        pane_id: String,
        /// Normalized X in `[0, NORM_PPM_SCALE]` (fixed-point so `Request` derives `Eq`).
        norm_x_ppm: u32,
        /// Normalized Y in `[0, NORM_PPM_SCALE]`.
        norm_y_ppm: u32,
        #[serde(default)]
        stack_index: u32,
        #[serde(default)]
        ancestor_depth: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selector: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        query: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shadow_host: Option<String>,
    },
    /// Capture a `0600` scratch PNG viewport snapshot for a pane owned by `repo_path`.
    Snapshot { repo_path: String, pane_id: String },
    /// Apply or revert an allowlisted declarative DOM patch inside `WKContentWorld.defaultClientWorld`.
    Patch {
        repo_path: String,
        pane_id: String,
        patch: BrowserPatchSpec,
    },
    /// Close a browser pane owned by `repo_path`.
    Close { repo_path: String, pane_id: String },
}

fn validate_repo_path(repo_path: &str) -> Result<(), String> {
    if repo_path.is_empty()
        || repo_path.len() > MAX_REPO_PATH_BYTES
        || repo_path.contains('\0')
        || !Path::new(repo_path).is_absolute()
    {
        return Err("browser repository path must be a non-empty absolute path".into());
    }
    Ok(())
}

/// Validates a CSS property name and value against the declarative patch allowlist.
pub fn validate_patch_style(style: &BrowserPatchStyle) -> Result<(), String> {
    let prop = style.property.trim();
    if !ALLOWED_PATCH_CSS_PROPERTIES.contains(&prop) {
        return Err(format!(
            "CSS property {prop:?} is not in the declarative patch allowlist"
        ));
    }
    let val = style.value.trim();
    if val.len() > MAX_PATCH_STYLE_VALUE_BYTES {
        return Err(format!(
            "CSS value for {prop:?} exceeds {MAX_PATCH_STYLE_VALUE_BYTES} bytes"
        ));
    }
    if val.chars().any(char::is_control) {
        return Err(format!(
            "CSS value for {prop:?} contains control characters"
        ));
    }
    let lower = val.to_ascii_lowercase();
    for forbidden in [
        ";",
        "{",
        "}",
        "/*",
        "*/",
        "\\",
        "url(",
        "expression(",
        "@import",
        "javascript:",
        "vbscript:",
        "behavior:",
        "-moz-binding",
    ] {
        if lower.contains(forbidden) {
            return Err(format!(
                "CSS value for {prop:?} contains disallowed token {forbidden:?}"
            ));
        }
    }
    Ok(())
}

/// Validates a single CSS class token for `add_classes` / `remove_classes`.
pub fn validate_patch_class(class_name: &str) -> Result<(), String> {
    let trimmed = class_name.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_PATCH_CLASS_BYTES {
        return Err(format!(
            "CSS class name must be 1..={MAX_PATCH_CLASS_BYTES} bytes"
        ));
    }
    let valid = trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':'));
    if !valid {
        return Err(format!(
            "CSS class name {trimmed:?} contains disallowed characters; only ASCII letters, digits, '-', '_', and ':' are permitted"
        ));
    }
    Ok(())
}

/// Validates an HTML attribute name and optional value against the non-event allowlist.
pub fn validate_patch_attr(attr: &BrowserPatchAttr) -> Result<(), String> {
    let name = attr.name.trim();
    let lower_name = name.to_ascii_lowercase();
    if lower_name.starts_with("on") {
        return Err(format!(
            "event handler attribute {name:?} is strictly forbidden in browser patches"
        ));
    }
    if matches!(
        lower_name.as_str(),
        "style" | "srcdoc" | "src" | "href" | "action" | "formaction" | "value" | "innerhtml"
    ) {
        return Err(format!(
            "attribute {name:?} is forbidden in declarative browser patches"
        ));
    }
    if !ALLOWED_PATCH_ATTRS.contains(&lower_name.as_str()) {
        return Err(format!(
            "attribute {name:?} is not in the declarative patch allowlist"
        ));
    }
    if let Some(val) = attr.value.as_deref() {
        if val.len() > MAX_PATCH_ATTR_VALUE_BYTES {
            return Err(format!(
                "attribute {name:?} value exceeds {MAX_PATCH_ATTR_VALUE_BYTES} bytes"
            ));
        }
        if val.chars().any(char::is_control) {
            return Err(format!(
                "attribute {name:?} value contains control characters"
            ));
        }
        let lower_val = val.trim().to_ascii_lowercase();
        if lower_val.starts_with("javascript:")
            || lower_val.starts_with("data:")
            || lower_val.starts_with("blob:")
            || lower_val.starts_with("vbscript:")
        {
            return Err(format!(
                "attribute {name:?} value uses a disallowed URI scheme"
            ));
        }
    }
    Ok(())
}

/// Validates a full [`BrowserPatchSpec`] (either an apply patch or a revert request).
pub fn validate_patch_spec(patch: &BrowserPatchSpec) -> Result<(), String> {
    if let Some(handle) = patch.revert_handle.as_deref() {
        let trimmed = handle.trim();
        if trimmed.is_empty()
            || trimmed.len() > MAX_REVERT_HANDLE_BYTES
            || !trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err("revert_handle must be 1..=64 ASCII letters, digits, '-' or '_'".into());
        }
        if !patch.styles.is_empty()
            || !patch.add_classes.is_empty()
            || !patch.remove_classes.is_empty()
            || patch.text.is_some()
            || !patch.attributes.is_empty()
        {
            return Err(
                "revert_handle cannot be combined with new patch mutations in the same call".into(),
            );
        }
        return Ok(());
    }

    let selector = patch
        .selector
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("selector is required when applying a browser patch")?;
    if selector.len() > MAX_SELECTOR_BYTES || selector.chars().any(char::is_control) {
        return Err(format!(
            "selector must be printable and at most {MAX_SELECTOR_BYTES} bytes"
        ));
    }
    if let Some(frame_url) = patch.frame_url.as_deref() {
        if frame_url.len() > MAX_URL_CHARS || frame_url.chars().any(char::is_control) {
            return Err("frame_url is too long or contains control characters".into());
        }
    }
    if let Some(shadow_host) = patch.shadow_host.as_deref() {
        if shadow_host.len() > MAX_SHADOW_HOST_BYTES || shadow_host.chars().any(char::is_control) {
            return Err("shadow_host is too long or contains control characters".into());
        }
    }

    if patch.styles.is_empty()
        && patch.add_classes.is_empty()
        && patch.remove_classes.is_empty()
        && patch.text.is_none()
        && patch.attributes.is_empty()
    {
        return Err(
            "browser patch must specify at least one of styles, add_classes, remove_classes, text, attributes, or revert_handle"
                .into(),
        );
    }

    if patch.styles.len() > MAX_PATCH_STYLES {
        return Err(format!(
            "browser patch supports at most {MAX_PATCH_STYLES} inline style properties"
        ));
    }
    for style in &patch.styles {
        validate_patch_style(style)?;
    }

    if patch.add_classes.len() > MAX_PATCH_CLASSES {
        return Err(format!(
            "browser patch supports at most {MAX_PATCH_CLASSES} added classes"
        ));
    }
    for cls in &patch.add_classes {
        validate_patch_class(cls)?;
    }

    if patch.remove_classes.len() > MAX_PATCH_CLASSES {
        return Err(format!(
            "browser patch supports at most {MAX_PATCH_CLASSES} removed classes"
        ));
    }
    for cls in &patch.remove_classes {
        validate_patch_class(cls)?;
    }

    if let Some(text) = patch.text.as_deref() {
        if text.len() > MAX_PATCH_TEXT_BYTES {
            return Err(format!(
                "browser patch text exceeds {MAX_PATCH_TEXT_BYTES} bytes"
            ));
        }
        if text.contains('\0') {
            return Err("browser patch text must not contain NUL bytes".into());
        }
    }

    if patch.attributes.len() > MAX_PATCH_ATTRS {
        return Err(format!(
            "browser patch supports at most {MAX_PATCH_ATTRS} attributes"
        ));
    }
    for attr in &patch.attributes {
        validate_patch_attr(attr)?;
    }

    Ok(())
}

impl BrowserOrchestrateCall {
    /// Whether this call is read-only (safe to abandon if the asker hangs up).
    pub fn is_read_only(&self) -> bool {
        matches!(
            self,
            Self::List { .. } | Self::Inspect { .. } | Self::Snapshot { .. }
        )
    }

    /// Bounded end-to-end reply deadline the caller waits on the mailbox socket.
    pub fn reply_deadline(&self) -> Duration {
        match self {
            Self::Snapshot { .. } => Duration::from_secs(12),
            Self::Open { .. } | Self::Inspect { .. } | Self::Patch { .. } => Duration::from_secs(8),
            Self::List { .. } | Self::Close { .. } => Duration::from_secs(4),
        }
    }

    /// Validates all wire fields before the request is sent or acted on.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::Open { repo_path, url } => {
                validate_repo_path(repo_path)?;
                if url.len() > MAX_URL_CHARS {
                    return Err("browser URL is too long".into());
                }
                policy::check_loopback(url)
                    .map(|_| ())
                    .map_err(|why| format!("browser URL refused: {why}"))
            }
            Self::List { repo_path } => validate_repo_path(repo_path),
            Self::Inspect {
                repo_path,
                pane_id,
                norm_x_ppm,
                norm_y_ppm,
                stack_index,
                ancestor_depth,
                selector,
                query,
                frame_url,
                shadow_host,
            } => {
                validate_repo_path(repo_path)?;
                validate_id(pane_id)?;
                if *norm_x_ppm > NORM_PPM_SCALE || *norm_y_ppm > NORM_PPM_SCALE {
                    return Err("normalized inspect coordinates must be within [0, 1]".into());
                }
                if *stack_index > 32 || *ancestor_depth > 32 {
                    return Err("stack_index and ancestor_depth must be <= 32".into());
                }
                if let Some(sel) = selector.as_deref() {
                    if sel.len() > MAX_SELECTOR_BYTES || sel.chars().any(char::is_control) {
                        return Err("selector is too long or contains control characters".into());
                    }
                }
                if let Some(q) = query.as_deref() {
                    if q.len() > MAX_QUERY_BYTES || q.chars().any(char::is_control) {
                        return Err("query is too long or contains control characters".into());
                    }
                }
                if let Some(fu) = frame_url.as_deref() {
                    if fu.len() > MAX_URL_CHARS || fu.chars().any(char::is_control) {
                        return Err("frame_url is too long or contains control characters".into());
                    }
                }
                if let Some(sh) = shadow_host.as_deref() {
                    if sh.len() > MAX_SHADOW_HOST_BYTES || sh.chars().any(char::is_control) {
                        return Err("shadow_host is too long or contains control characters".into());
                    }
                }
                Ok(())
            }
            Self::Snapshot { repo_path, pane_id } | Self::Close { repo_path, pane_id } => {
                validate_repo_path(repo_path)?;
                validate_id(pane_id)
            }
            Self::Patch {
                repo_path,
                pane_id,
                patch,
            } => {
                validate_repo_path(repo_path)?;
                validate_id(pane_id)?;
                validate_patch_spec(patch)
            }
        }
    }
}

/// Converts a normalized `[0.0, 1.0]` coordinate to fixed-point PPM.
pub fn norm_to_ppm(norm: f64) -> u32 {
    if !norm.is_finite() {
        return NORM_PPM_SCALE / 2;
    }
    (norm.clamp(0.0, 1.0) * f64::from(NORM_PPM_SCALE)).round() as u32
}

/// Converts a fixed-point PPM coordinate back to normalized `[0.0, 1.0]`.
pub fn ppm_to_norm(ppm: u32) -> f64 {
    f64::from(ppm.min(NORM_PPM_SCALE)) / f64::from(NORM_PPM_SCALE)
}

/// Builds a self-contained one-shot JavaScript IIFE for `WKContentWorld.defaultClientWorld`
/// that applies an allowlisted declarative [`BrowserPatchSpec`] (or reverts a
/// [`BrowserPatchRevertSpec`]) without installing any globals, without touching `innerHTML`,
/// and while preserving `isSensitiveInput` redaction.
///
/// The returned JSON string has shape:
/// `{ "error": "..." }` on refusal, or
/// `{ "before": <BrowserElementPick>, "after": <BrowserElementPick>, "revert": <BrowserPatchRevertSpec> }`.
pub fn declarative_patch_script(mode: PatchScriptMode<'_>) -> Result<String, String> {
    let (selector, frame_url, shadow_host, payload_json, is_revert) = match mode {
        PatchScriptMode::Apply(spec) => {
            validate_patch_spec(spec)?;
            let sel = spec
                .selector
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("selector is required")?;
            let payload = serde_json::json!({
                "styles": spec.styles.iter().map(|s| serde_json::json!({
                    "property": s.property.trim(),
                    "value": s.value.trim(),
                })).collect::<Vec<_>>(),
                "add_classes": spec.add_classes.iter().map(|c| c.trim()).collect::<Vec<_>>(),
                "remove_classes": spec.remove_classes.iter().map(|c| c.trim()).collect::<Vec<_>>(),
                "text": spec.text,
                "attributes": spec.attributes.iter().map(|a| serde_json::json!({
                    "name": a.name.trim().to_ascii_lowercase(),
                    "value": a.value.as_deref().map(str::trim),
                })).collect::<Vec<_>>(),
            });
            (
                sel.to_owned(),
                sanitize_inspect_option(spec.frame_url.clone(), MAX_URL_CHARS),
                sanitize_inspect_option(spec.shadow_host.clone(), MAX_SHADOW_HOST_BYTES),
                serde_json::to_string(&payload).map_err(|e| e.to_string())?,
                false,
            )
        }
        PatchScriptMode::Revert(rev) => {
            let payload = serde_json::to_string(rev).map_err(|e| e.to_string())?;
            (
                rev.selector.clone(),
                rev.frame_url.clone(),
                rev.shadow_host.clone(),
                payload,
                true,
            )
        }
    };

    let sel_json = serde_json::to_string(&selector).map_err(|e| e.to_string())?;
    let frame_url_json = serde_json::to_string(&frame_url).map_err(|e| e.to_string())?;
    let shadow_host_json = serde_json::to_string(&shadow_host).map_err(|e| e.to_string())?;
    let allowed_props_json =
        serde_json::to_string(ALLOWED_PATCH_CSS_PROPERTIES).map_err(|e| e.to_string())?;
    let allowed_attrs_json =
        serde_json::to_string(ALLOWED_PATCH_ATTRS).map_err(|e| e.to_string())?;
    let is_revert_js = if is_revert { "true" } else { "false" };

    // Reuse the exact `inspect_point_script` logic to snapshot before/after picks
    // so redaction (`isSensitiveInput`, JWT/token scrubbing, bounds) is identical.
    let inspect_opts = InspectPointOptions {
        selector: Some(selector.clone()),
        frame_url: frame_url.clone(),
        shadow_host: shadow_host.clone(),
        ..Default::default()
    };
    let inspect_iife = super::inspect_point_script(0.5, 0.5, &inspect_opts);

    Ok(format!(
        r##"(() => {{
  const reqSelector = {sel_json};
  const reqFrameUrl = {frame_url_json};
  const reqShadowHost = {shadow_host_json};
  const payload = {payload_json};
  const isRevert = {is_revert_js};
  const ALLOWED_PROPS = new Set({allowed_props_json});
  const ALLOWED_ATTRS = new Set({allowed_attrs_json});
  const FORBIDDEN_TEXT_TAGS = new Set(["script", "style", "iframe", "object", "embed", "noscript"]);
  const topUrl = String(location.href || "").slice(0, 2048);

  const cleanStr = (s, max) => String(s || "").replace(/\s+/g, " ").trim().slice(0, max);
  const safeTag = (node) => cleanStr(node && node.tagName ? String(node.tagName).toLowerCase() : "element", 48) || "element";
  const safeAttr = (node, name) => (node && typeof node.getAttribute === "function") ? (node.getAttribute(name) ?? "") : "";
  const isSensitiveInput = (node) => {{
    if (!node || node.nodeType !== 1) return false;
    const t = safeTag(node);
    if (t !== "input" && t !== "textarea") return false;
    const itype = cleanStr(safeAttr(node, "type"), 24).toLowerCase();
    if (itype === "password") return true;
    const nm = cleanStr(safeAttr(node, "name"), 64);
    const ac = cleanStr(safeAttr(node, "autocomplete"), 64);
    return /password|secret|token|cc-/i.test(nm) || /password|secret|token|cc-/i.test(ac);
  }};
  const shortSel = (node) => {{
    const tag = safeTag(node);
    const id = cleanStr(safeAttr(node, "id"), 64);
    let s = tag;
    if (id) s += "#" + id.replace(/\s+/g, "");
    const list = node && node.classList;
    if (list) {{
      for (let i = 0; i < list.length && i < 2; i++) {{
        const c = cleanStr(list[i], 64).replace(/\s+/g, "");
        if (c) s += "." + c;
      }}
    }}
    return s.slice(0, 128);
  }};

  const topFrame = {{ doc: document, win: window, frameUrl: "" }};
  const collectAllFrames = () => {{
    const frames = [topFrame];
    const queue = [{{ frame: topFrame, depth: 0 }}];
    const seen = new Set([document]);
    while (queue.length > 0 && frames.length < 32) {{
      const item = queue.shift();
      if (item.depth >= 4) continue;
      let iframes = [];
      try {{ iframes = Array.from(item.frame.doc.querySelectorAll("iframe")); }} catch (_) {{}}
      for (const ifr of iframes) {{
        if (frames.length >= 32) break;
        try {{
          const cd = ifr.contentDocument;
          const cw = ifr.contentWindow;
          if (!cd || !cw || seen.has(cd) || typeof cw.location?.href !== "string") continue;
          seen.add(cd);
          const cf = {{ doc: cd, win: cw, frameUrl: String(cw.location.href || "").slice(0, 2048) }};
          frames.push(cf);
          queue.push({{ frame: cf, depth: item.depth + 1 }});
        }} catch (_) {{}}
      }}
    }}
    return frames;
  }};

  const collectRoots = (frame) => {{
    const out = [];
    const seen = new Set();
    const visit = (root, host) => {{
      if (!root || seen.has(root) || out.length >= 128) return;
      seen.add(root);
      out.push({{ root, shadowHost: host }});
      try {{
        const start = root.nodeType === 9 ? (root.body || root.documentElement) : root;
        if (!start) return;
        const walker = frame.doc.createTreeWalker(start, 1);
        let cur = start.nodeType === 1 ? start : walker.nextNode();
        let visited = 0;
        while (cur && visited < 1500 && out.length < 128) {{
          visited++;
          if (cur.shadowRoot) {{
            const nextHost = host ? (host + " >> " + shortSel(cur)) : shortSel(cur);
            visit(cur.shadowRoot, cleanStr(nextHost, 256));
          }}
          cur = walker.nextNode();
        }}
      }} catch (_) {{}}
    }};
    visit(frame.doc, "");
    return out;
  }};

  const findTarget = () => {{
    const frames = collectAllFrames();
    for (const frame of frames) {{
      if (reqFrameUrl) {{
        const match = frame === topFrame ? (reqFrameUrl === topUrl) : (frame.frameUrl === reqFrameUrl);
        if (!match) continue;
      }}
      for (const ctx of collectRoots(frame)) {{
        if (reqShadowHost && ctx.shadowHost !== reqShadowHost) continue;
        try {{
          const hit = ctx.root.querySelector(reqSelector);
          if (hit && hit.nodeType === 1) return hit;
        }} catch (_) {{}}
      }}
    }}
    return null;
  }};

  const takePick = () => {{
    const raw = {inspect_iife};
    return raw ? JSON.parse(raw) : null;
  }};

  const el = findTarget();
  if (!el) {{
    return JSON.stringify({{ error: "no DOM element matched selector" }});
  }}
  const tag = safeTag(el);
  if (FORBIDDEN_TEXT_TAGS.has(tag)) {{
    return JSON.stringify({{ error: "patching <" + tag + "> elements is not permitted" }});
  }}

  const before = takePick();
  if (!before) {{
    return JSON.stringify({{ error: "could not inspect target element before patch" }});
  }}

  if (isRevert) {{
    if (Array.isArray(payload.styles)) {{
      for (const s of payload.styles) {{
        if (!s || !ALLOWED_PROPS.has(s.property)) continue;
        if (s.value) el.style.setProperty(s.property, s.value);
        else el.style.removeProperty(s.property);
      }}
    }}
    if (Array.isArray(payload.added_classes)) {{
      for (const c of payload.added_classes) {{
        if (c && el.classList) el.classList.remove(c);
      }}
    }}
    if (Array.isArray(payload.removed_classes)) {{
      for (const c of payload.removed_classes) {{
        if (c && el.classList) el.classList.add(c);
      }}
    }}
    if (payload.had_text && !isSensitiveInput(el)) {{
      el.textContent = typeof payload.prev_text === "string" ? payload.prev_text : "";
    }}
    if (Array.isArray(payload.attributes)) {{
      for (const a of payload.attributes) {{
        if (!a || !ALLOWED_ATTRS.has(a.name)) continue;
        if (typeof a.value === "string") el.setAttribute(a.name, a.value);
        else el.removeAttribute(a.name);
      }}
    }}
    const after = takePick();
    return JSON.stringify({{ before, after, revert: null }});
  }}

  if (typeof payload.text === "string" && isSensitiveInput(el)) {{
    return JSON.stringify({{ error: "patching text on sensitive input elements is not permitted" }});
  }}

  const prevStyles = [];
  if (Array.isArray(payload.styles)) {{
    for (const s of payload.styles) {{
      if (!s || !ALLOWED_PROPS.has(s.property)) {{
        return JSON.stringify({{ error: "disallowed CSS property in patch" }});
      }}
      const prevVal = el.style.getPropertyValue(s.property) || "";
      prevStyles.push({{ property: s.property, value: prevVal }});
      if (s.value) el.style.setProperty(s.property, s.value);
      else el.style.removeProperty(s.property);
    }}
  }}

  const actuallyAdded = [];
  if (Array.isArray(payload.add_classes) && el.classList) {{
    for (const c of payload.add_classes) {{
      if (c && !el.classList.contains(c)) {{
        el.classList.add(c);
        actuallyAdded.push(c);
      }}
    }}
  }}
  const actuallyRemoved = [];
  if (Array.isArray(payload.remove_classes) && el.classList) {{
    for (const c of payload.remove_classes) {{
      if (c && el.classList.contains(c)) {{
        el.classList.remove(c);
        actuallyRemoved.push(c);
      }}
    }}
  }}

  let hadText = false;
  let prevText = null;
  if (typeof payload.text === "string") {{
    hadText = true;
    prevText = String(el.textContent || "").slice(0, 1024);
    el.textContent = payload.text;
  }}

  const prevAttrs = [];
  if (Array.isArray(payload.attributes)) {{
    for (const a of payload.attributes) {{
      if (!a || !ALLOWED_ATTRS.has(a.name)) {{
        return JSON.stringify({{ error: "disallowed HTML attribute in patch" }});
      }}
      const had = el.hasAttribute(a.name);
      const prevVal = had ? (el.getAttribute(a.name) ?? "") : null;
      prevAttrs.push({{ name: a.name, value: prevVal }});
      if (typeof a.value === "string") el.setAttribute(a.name, a.value);
      else el.removeAttribute(a.name);
    }}
  }}

  const after = takePick();
  if (!after) {{
    return JSON.stringify({{ error: "could not inspect target element after patch" }});
  }}
  return JSON.stringify({{
    before,
    after,
    revert: {{
      selector: reqSelector,
      frame_url: reqFrameUrl,
      shadow_host: reqShadowHost,
      styles: prevStyles,
      added_classes: actuallyAdded,
      removed_classes: actuallyRemoved,
      had_text: hadText,
      prev_text: prevText,
      attributes: prevAttrs
    }}
  }});
}})()"##
    ))
}

/// Whether [`declarative_patch_script`] is applying a new patch or reverting an existing one.
pub enum PatchScriptMode<'a> {
    Apply(&'a BrowserPatchSpec),
    Revert(&'a BrowserPatchRevertSpec),
}

/// Parses and bounds-caps the untrusted JSON returned by [`declarative_patch_script`].
pub fn parse_patch_eval_result(raw: &str) -> Result<BrowserPatchEvalOutcome, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "null" {
        return Err("browser patch returned no result".into());
    }
    let val: serde_json::Value =
        serde_json::from_str(trimmed).map_err(|e| format!("invalid browser patch payload: {e}"))?;
    let obj_val = match val {
        serde_json::Value::String(inner) => serde_json::from_str::<serde_json::Value>(&inner)
            .map_err(|e| format!("invalid nested browser patch payload: {e}"))?,
        other => other,
    };
    let obj = obj_val
        .as_object()
        .ok_or("browser patch payload is not an object")?;
    if let Some(err) = obj.get("error").and_then(serde_json::Value::as_str) {
        return Err(cap(err.trim(), 256));
    }
    let before_val = obj
        .get("before")
        .ok_or("browser patch payload missing 'before' element state")?;
    let after_val = obj
        .get("after")
        .ok_or("browser patch payload missing 'after' element state")?;
    let before = parse_evaluated_element_pick(&before_val.to_string())?;
    let after = parse_evaluated_element_pick(&after_val.to_string())?;
    let revert = match obj.get("revert") {
        Some(v) if !v.is_null() => Some(
            serde_json::from_value::<BrowserPatchRevertSpec>(v.clone())
                .map_err(|e| format!("invalid browser patch revert payload: {e}"))?,
        ),
        _ => None,
    };
    Ok(BrowserPatchEvalOutcome {
        before,
        after,
        revert,
    })
}

/// Sends a bidirectional [`BrowserOrchestrateCall`] to the running Waylode desktop
/// owner over its single-instance mailbox (`desktop::instance::Request::BrowserOrchestrate`).
pub fn ask_app_to_browser_orchestrate(
    dir: &Path,
    call: BrowserOrchestrateCall,
) -> Result<serde_json::Value, String> {
    call.validate()?;
    #[cfg(target_os = "macos")]
    {
        use crate::desktop::instance::reach_owner;
        let owner = reach_owner(dir, super::BROWSE_HELLO)
            .ok_or("Waylode is not running, so there is no window to orchestrate browser panes")?;
        let id = next_browser_request_id();
        owner.browser_orchestrate(&id, call).map_err(|why| {
            if crate::desktop::instance::is_busy_refusal(&why) {
                format!("Waylode browser orchestration is busy: {why}")
            } else {
                why
            }
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = dir;
        Err(super::UNSUPPORTED.to_owned())
    }
}

#[cfg(target_os = "macos")]
fn next_browser_request_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("browser-{}-{n}", std::process::id())
}

/// Executes one validated [`BrowserOrchestrateCall`] on the macOS desktop owner.
///
/// Re-enforces repository trust, canonical git root resolution, loopback URL policy,
/// and worktree pane ownership on every call before touching any `WKWebView`.
#[cfg(all(target_os = "macos", feature = "gui"))]
pub fn execute_on_app(
    app: &tauri::AppHandle,
    call: BrowserOrchestrateCall,
) -> Result<serde_json::Value, String> {
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tauri::{Emitter, Manager};

    call.validate()?;

    let raw_repo = match &call {
        BrowserOrchestrateCall::Open { repo_path, .. }
        | BrowserOrchestrateCall::List { repo_path }
        | BrowserOrchestrateCall::Inspect { repo_path, .. }
        | BrowserOrchestrateCall::Snapshot { repo_path, .. }
        | BrowserOrchestrateCall::Patch { repo_path, .. }
        | BrowserOrchestrateCall::Close { repo_path, .. } => repo_path.as_str(),
    };
    crate::repository_trust::require(Path::new(raw_repo)).map_err(|e| e.message().to_string())?;
    let root = crate::engine::git_cli::find_git_root(Path::new(raw_repo))
        .ok_or_else(|| format!("{raw_repo} is not inside a git repository"))?;
    let canonical_repo = root.to_string_lossy().into_owned();

    let run_main = |f: Box<
        dyn FnOnce(&tauri::AppHandle) -> Result<serde_json::Value, String> + Send,
    >|
     -> Result<serde_json::Value, String> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let handle = app.clone();
        app.run_on_main_thread(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&handle)))
                .unwrap_or_else(|_| Err("browser operation panicked on main thread".into()));
            let _ = tx.send(outcome);
        })
        .map_err(|e| format!("could not schedule browser operation on main thread: {e}"))?;
        rx.recv_timeout(Duration::from_secs(6))
            .map_err(|e| format!("browser operation timed out on main thread: {e}"))?
    };

    match call {
        BrowserOrchestrateCall::Open { url, .. } => {
            let normalized_url = policy::check_loopback(url.trim())?.to_string();
            let repo_for_open = canonical_repo.clone();
            let url_for_open = normalized_url.clone();
            run_main(Box::new(move |handle| {
                if let Some(existing) = super::find_for_repo_and_url(&repo_for_open, &url_for_open)
                    .map_err(|e| e.to_string())?
                {
                    let _ = crate::desktop::reveal_main(handle);
                    return Ok(json!({
                        "ok": true,
                        "requested": true,
                        "reused": true,
                        "pane_id": existing.pane_id,
                        "repo_path": repo_for_open,
                        "url": existing.url,
                    }));
                }

                static PANE_SEQ: AtomicU64 = AtomicU64::new(1);
                let pane_id = format!("mcp-pane-{}", PANE_SEQ.fetch_add(1, Ordering::Relaxed));
                let window = handle
                    .get_webview_window("main")
                    .ok_or("the main window is not open")?;
                let sink_app = handle.clone();
                let sink: super::EventSink = std::sync::Arc::new(move |event: super::PaneEvent| {
                    let _ = sink_app.emit(super::EVENT, event);
                });
                let default_bounds = super::Bounds {
                    x: 0.0,
                    y: 0.0,
                    width: 1280.0,
                    height: 800.0,
                };
                super::open_with_repo(
                    &window,
                    &pane_id,
                    &url_for_open,
                    default_bounds,
                    Some(sink),
                    Some(repo_for_open.clone()),
                )
                .map_err(|e| e.to_string())?;
                // Hide the off-dock MCP-opened webview by default until laid out,
                // while keeping it live for inspect/snapshot/patch calls.
                let _ = super::set_visible(&pane_id, false);
                Ok(json!({
                    "ok": true,
                    "requested": true,
                    "reused": false,
                    "pane_id": pane_id,
                    "repo_path": repo_for_open,
                    "url": url_for_open,
                }))
            }))
        }
        BrowserOrchestrateCall::List { .. } => {
            let repo_for_list = canonical_repo.clone();
            run_main(Box::new(move |_| {
                let panes = super::list_for_repo(&repo_for_list).map_err(|e| e.to_string())?;
                Ok(json!({
                    "ok": true,
                    "repo_path": repo_for_list,
                    "panes": panes,
                }))
            }))
        }
        BrowserOrchestrateCall::Inspect {
            pane_id,
            norm_x_ppm,
            norm_y_ppm,
            stack_index,
            ancestor_depth,
            selector,
            query,
            frame_url,
            shadow_host,
            ..
        } => {
            let (tx, rx) = std::sync::mpsc::sync_channel::<Result<String, String>>(1);
            let repo_check = canonical_repo.clone();
            let pane_check = pane_id.clone();
            let options = InspectPointOptions {
                stack_index: stack_index.min(32),
                ancestor_depth: ancestor_depth.min(32),
                selector: sanitize_inspect_option(selector, MAX_SELECTOR_BYTES),
                query: sanitize_inspect_option(query, MAX_QUERY_BYTES),
                frame_url: sanitize_inspect_option(frame_url, MAX_URL_CHARS),
                shadow_host: sanitize_inspect_option(shadow_host, MAX_SHADOW_HOST_BYTES),
            };
            let norm_x = ppm_to_norm(norm_x_ppm);
            let norm_y = ppm_to_norm(norm_y_ppm);
            run_main(Box::new(move |_| {
                super::verify_owner(&pane_check, &repo_check)
                    .map_err(|_| PANE_NOT_FOUND_REFUSAL.to_string())?;
                super::inspect_point(
                    &pane_check,
                    norm_x,
                    norm_y,
                    &options,
                    Box::new(move |outcome| {
                        let _ = tx.send(outcome);
                    }),
                )
                .map_err(|e| e.to_string())?;
                Ok(json!({ "dispatched": true }))
            }))?;
            let raw = rx
                .recv_timeout(Duration::from_secs(5))
                .map_err(|e| format!("browser element inspection timed out: {e}"))??;
            let element = parse_evaluated_element_pick(&raw)?;
            Ok(json!({
                "ok": true,
                "pane_id": pane_id,
                "repo_path": canonical_repo,
                "element": element,
            }))
        }
        BrowserOrchestrateCall::Snapshot { pane_id, .. } => {
            let (tx, rx) = std::sync::mpsc::sync_channel::<Result<Vec<u8>, String>>(1);
            let repo_check = canonical_repo.clone();
            let pane_check = pane_id.clone();
            run_main(Box::new(move |_| {
                super::verify_owner(&pane_check, &repo_check)
                    .map_err(|_| PANE_NOT_FOUND_REFUSAL.to_string())?;
                super::snapshot_png(
                    &pane_check,
                    Box::new(move |outcome| {
                        let _ = tx.send(outcome);
                    }),
                )
                .map_err(|e| e.to_string())?;
                Ok(json!({ "dispatched": true }))
            }))?;
            let bytes = rx
                .recv_timeout(Duration::from_secs(10))
                .map_err(|e| format!("browser snapshot timed out: {e}"))??;
            let path =
                crate::terminal::scratch_media::write_scratch_png("browser", &pane_id, &bytes)
                    .map_err(|e| e.message)?;
            Ok(json!({
                "ok": true,
                "pane_id": pane_id,
                "repo_path": canonical_repo,
                "path": path.to_string_lossy().into_owned(),
            }))
        }
        BrowserOrchestrateCall::Patch { pane_id, patch, .. } => {
            let (tx, rx) = std::sync::mpsc::sync_channel::<Result<String, String>>(1);
            let repo_check = canonical_repo.clone();
            let pane_check = pane_id.clone();
            let is_revert = patch.revert_handle.is_some();
            let revert_handle_req = patch.revert_handle.clone();
            let patch_for_main = patch.clone();
            run_main(Box::new(move |_| {
                super::verify_owner(&pane_check, &repo_check)
                    .map_err(|_| PANE_NOT_FOUND_REFUSAL.to_string())?;
                let script = if let Some(ref handle) = revert_handle_req {
                    let stored =
                        super::take_patch_revert(&pane_check, handle).ok_or_else(|| {
                            format!("unknown or already reverted patch handle {handle:?}")
                        })?;
                    declarative_patch_script(PatchScriptMode::Revert(&stored))?
                } else {
                    declarative_patch_script(PatchScriptMode::Apply(&patch_for_main))?
                };
                super::eval_client_world(
                    &pane_check,
                    &script,
                    Box::new(move |outcome| {
                        let _ = tx.send(outcome);
                    }),
                )
                .map_err(|e| e.to_string())?;
                Ok(json!({ "dispatched": true }))
            }))?;
            let raw = rx
                .recv_timeout(Duration::from_secs(5))
                .map_err(|e| format!("browser patch timed out: {e}"))??;
            let outcome = parse_patch_eval_result(&raw)?;
            let handle = if is_revert {
                patch.revert_handle.unwrap_or_default()
            } else {
                let revert_spec = outcome
                    .revert
                    .ok_or("browser patch did not return a revert handle")?;
                let pane_store = pane_id.clone();
                let repo_store = canonical_repo.clone();
                let val = run_main(Box::new(move |_| {
                    super::verify_owner(&pane_store, &repo_store)
                        .map_err(|_| PANE_NOT_FOUND_REFUSAL.to_string())?;
                    let h = super::store_patch_revert(&pane_store, revert_spec)
                        .map_err(|e| e.to_string())?;
                    Ok(json!(h))
                }))?;
                val.as_str().unwrap_or_default().to_owned()
            };
            Ok(json!({
                "ok": true,
                "pane_id": pane_id,
                "repo_path": canonical_repo,
                "reverted": is_revert,
                "revert_handle": handle,
                "before": outcome.before,
                "after": outcome.after,
            }))
        }
        BrowserOrchestrateCall::Close { pane_id, .. } => {
            let repo_check = canonical_repo.clone();
            let pane_check = pane_id.clone();
            run_main(Box::new(move |_| {
                super::verify_owner(&pane_check, &repo_check)
                    .map_err(|_| PANE_NOT_FOUND_REFUSAL.to_string())?;
                super::close(&pane_check).map_err(|e| e.to_string())?;
                Ok(json!({
                    "ok": true,
                    "pane_id": pane_check,
                    "repo_path": repo_check,
                    "closed": true,
                }))
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_validation_allows_declarative_styles_classes_text_and_safe_attrs() {
        let spec = BrowserPatchSpec {
            selector: Some("button.primary".into()),
            styles: vec![
                BrowserPatchStyle {
                    property: "padding".into(),
                    value: "8px 16px".into(),
                },
                BrowserPatchStyle {
                    property: "background-color".into(),
                    value: "#1d4ed8".into(),
                },
            ],
            add_classes: vec!["btn-lg".into(), "hover:shadow-md".into()],
            remove_classes: vec!["btn-sm".into()],
            text: Some("Save changes".into()),
            attributes: vec![
                BrowserPatchAttr {
                    name: "aria-label".into(),
                    value: Some("Save changes".into()),
                },
                BrowserPatchAttr {
                    name: "disabled".into(),
                    value: None,
                },
            ],
            ..Default::default()
        };
        assert!(validate_patch_spec(&spec).is_ok());
    }

    #[test]
    fn patch_validation_refuses_event_handlers_and_script_payloads() {
        for bad_attr in [
            "onclick",
            "ONLOAD",
            "onmouseover",
            "style",
            "srcdoc",
            "src",
            "href",
            "value",
            "innerHTML",
        ] {
            let err = validate_patch_attr(&BrowserPatchAttr {
                name: bad_attr.into(),
                value: Some("x".into()),
            })
            .unwrap_err();
            assert!(
                err.contains("forbidden") || err.contains("allowlist"),
                "{bad_attr}: {err}"
            );
        }

        for bad_val in [
            "javascript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "blob:http://localhost/abc",
        ] {
            assert!(
                validate_patch_attr(&BrowserPatchAttr {
                    name: "title".into(),
                    value: Some(bad_val.into()),
                })
                .is_err(),
                "{bad_val} should be refused"
            );
        }
    }

    #[test]
    fn patch_validation_refuses_css_injection_and_disallowed_properties() {
        assert!(validate_patch_style(&BrowserPatchStyle {
            property: "behavior".into(),
            value: "url(x.htc)".into(),
        })
        .is_err());

        for bad_val in [
            "red; background: url(http://evil.test/x)",
            "expression(alert(1))",
            "url(javascript:alert(1))",
            "10px} body { display: none",
            "@import url(x)",
        ] {
            assert!(
                validate_patch_style(&BrowserPatchStyle {
                    property: "color".into(),
                    value: bad_val.into(),
                })
                .is_err(),
                "CSS value {bad_val:?} should be refused"
            );
        }
    }

    #[test]
    fn patch_validation_refuses_invalid_classes_and_empty_patch() {
        assert!(validate_patch_class("valid-class_1").is_ok());
        assert!(validate_patch_class("has space").is_err());
        assert!(validate_patch_class("<script>").is_err());
        assert!(validate_patch_class("a\"b").is_err());

        let empty = BrowserPatchSpec {
            selector: Some("#btn".into()),
            ..Default::default()
        };
        assert!(validate_patch_spec(&empty).is_err());
    }

    #[test]
    fn patch_validation_allows_revert_handle_alone_and_rejects_mixed_mutations() {
        let revert_only = BrowserPatchSpec {
            revert_handle: Some("patch-1-abc".into()),
            ..Default::default()
        };
        assert!(validate_patch_spec(&revert_only).is_ok());

        let mixed = BrowserPatchSpec {
            revert_handle: Some("patch-1-abc".into()),
            text: Some("nope".into()),
            ..Default::default()
        };
        assert!(validate_patch_spec(&mixed).is_err());
    }

    #[test]
    fn orchestrate_call_validation_enforces_loopback_and_absolute_paths() {
        assert!(BrowserOrchestrateCall::Open {
            repo_path: "/tmp/repo".into(),
            url: "http://127.0.0.1:5173/".into(),
        }
        .validate()
        .is_ok());

        assert!(BrowserOrchestrateCall::Open {
            repo_path: "/tmp/repo".into(),
            url: "https://example.com/".into(),
        }
        .validate()
        .is_err());

        assert!(BrowserOrchestrateCall::List {
            repo_path: "relative/path".into(),
        }
        .validate()
        .is_err());

        assert!(BrowserOrchestrateCall::Inspect {
            repo_path: "/tmp/repo".into(),
            pane_id: "pane-1".into(),
            norm_x_ppm: NORM_PPM_SCALE + 1,
            norm_y_ppm: 500_000,
            stack_index: 0,
            ancestor_depth: 0,
            selector: None,
            query: None,
            frame_url: None,
            shadow_host: None,
        }
        .validate()
        .is_err());
    }

    #[test]
    fn declarative_patch_script_never_uses_inner_html_and_preserves_sensitive_input_guard() {
        let spec = BrowserPatchSpec {
            selector: Some("#save-btn".into()),
            styles: vec![BrowserPatchStyle {
                property: "padding".into(),
                value: "12px".into(),
            }],
            text: Some("Save".into()),
            ..Default::default()
        };
        let script = declarative_patch_script(PatchScriptMode::Apply(&spec)).unwrap();
        assert!(script.contains("isSensitiveInput"));
        assert!(script.contains("el.textContent ="));
        assert!(!script.contains("innerHTML"));
        assert!(!script.contains("outerHTML"));
        assert!(!script.contains("insertAdjacentHTML"));
    }

    #[test]
    fn parse_patch_eval_result_parses_before_after_and_revert() {
        let sample_pick = serde_json::json!({
            "selector": "#save",
            "short_selector": "button#save",
            "tag": "button",
            "id": "save",
            "classes": ["btn"],
            "test_id": "",
            "role": "button",
            "accessible_name": "Save",
            "text": "Save",
            "url": "http://localhost:5173/",
            "rect": { "x": 10.0, "y": 20.0, "width": 80.0, "height": 32.0 },
            "viewport_width": 1280.0,
            "viewport_height": 800.0
        });
        let raw = serde_json::json!({
            "before": sample_pick,
            "after": sample_pick,
            "revert": {
                "selector": "#save",
                "styles": [{ "property": "padding", "value": "" }],
                "added_classes": [],
                "removed_classes": [],
                "had_text": false,
                "attributes": []
            }
        })
        .to_string();
        let parsed = parse_patch_eval_result(&raw).unwrap();
        assert_eq!(parsed.before.selector, "#save");
        assert_eq!(parsed.after.selector, "#save");
        assert!(parsed.revert.is_some());

        let err = parse_patch_eval_result(
            r#"{"error":"patching text on sensitive input elements is not permitted"}"#,
        )
        .unwrap_err();
        assert!(err.contains("sensitive input"));
    }
}
