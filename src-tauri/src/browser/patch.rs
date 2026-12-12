//! Declarative DOM and CSS patch validation for `waylode_browser_patch`.
//!
//! `waylode_browser_patch` never executes arbitrary JavaScript (`Runtime.evaluate`).
//! Every mutation is restricted to validated declarative CSS properties, class
//! list toggles, plain-text content updates, and an explicit allowlist of safe
//! HTML attributes.

use serde::{Deserialize, Serialize};

use super::policy;

pub const MAX_PATCH_STYLES: usize = 32;
pub const MAX_PATCH_CLASSES: usize = 32;
pub const MAX_PATCH_ATTRS: usize = 24;
pub const MAX_PATCH_TEXT_BYTES: usize = 4096;
pub const MAX_CSS_PROP_LEN: usize = 64;
pub const MAX_CSS_VAL_LEN: usize = 256;
pub const MAX_CLASS_LEN: usize = 64;
pub const MAX_ATTR_NAME_LEN: usize = 64;
pub const MAX_ATTR_VAL_LEN: usize = 512;

/// Declarative patch operations validated before touching any DOM node.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserPatchOps {
    #[serde(default)]
    pub styles: Vec<(String, String)>,
    #[serde(default)]
    pub add_classes: Vec<String>,
    #[serde(default)]
    pub remove_classes: Vec<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub set_attributes: Vec<(String, String)>,
    #[serde(default)]
    pub remove_attributes: Vec<String>,
}

impl BrowserPatchOps {
    pub fn is_empty(&self) -> bool {
        self.styles.is_empty()
            && self.add_classes.is_empty()
            && self.remove_classes.is_empty()
            && self.text.is_none()
            && self.set_attributes.is_empty()
            && self.remove_attributes.is_empty()
    }
}

/// Safe non-executable HTML attributes that may be set or removed via
/// `waylode_browser_patch`. Event handlers (`on*`), `style`, `srcdoc`,
/// `formaction`, and `xlink:href` are always refused.
const SAFE_PATCH_ATTRS: &[&str] = &[
    "role",
    "title",
    "alt",
    "placeholder",
    "tabindex",
    "disabled",
    "hidden",
    "value",
    "name",
    "id",
    "dir",
    "lang",
    "for",
    "readonly",
    "required",
    "checked",
    "selected",
    "href",
    "src",
];

/// Validates a single CSS property name (`[a-zA-Z0-9-]+`, including custom
/// properties `--foo-bar`).
pub fn validate_css_property(name: &str) -> Result<String, String> {
    let prop = name.trim();
    if prop.is_empty() || prop.len() > MAX_CSS_PROP_LEN {
        return Err(format!(
            "CSS property name must be 1..={MAX_CSS_PROP_LEN} bytes"
        ));
    }
    if !prop.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(format!("invalid CSS property name {prop:?}"));
    }
    let lower = prop.to_ascii_lowercase();
    if matches!(lower.as_str(), "behavior" | "-moz-binding") {
        return Err(format!("CSS property {prop:?} is not allowed"));
    }
    Ok(lower)
}

/// Validates a CSS property value, rejecting remote `url(...)`, `expression(`,
/// `@import`, `javascript:`, and injection characters (`;`, `{`, `}`).
pub fn validate_css_value(value: &str) -> Result<String, String> {
    let val = value.trim();
    if val.len() > MAX_CSS_VAL_LEN {
        return Err(format!("CSS value exceeds {MAX_CSS_VAL_LEN} bytes"));
    }
    if val.contains(';')
        || val.contains('{')
        || val.contains('}')
        || val.contains('\n')
        || val.contains('\r')
    {
        return Err(format!(
            "CSS value {val:?} must be a single declarative value without ';', '{{', '}}', or newlines"
        ));
    }
    let lower = val.to_ascii_lowercase();
    for forbidden in ["expression(", "@import", "javascript:", "vbscript:", "url("] {
        if lower.contains(forbidden) {
            return Err(format!(
                "CSS value {val:?} contains disallowed construct {forbidden:?}"
            ));
        }
    }
    Ok(val.to_string())
}

/// Parses `"property: value"` entries into validated `(property, value)` pairs.
pub fn parse_css_declarations(entries: &[String]) -> Result<Vec<(String, String)>, String> {
    if entries.len() > MAX_PATCH_STYLES {
        return Err(format!(
            "at most {MAX_PATCH_STYLES} CSS style declarations may be patched at once"
        ));
    }
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        let (raw_prop, raw_val) = entry.split_once(':').ok_or_else(|| {
            format!("style entry {entry:?} must be formatted as 'property: value'")
        })?;
        let prop = validate_css_property(raw_prop)?;
        let val = validate_css_value(raw_val)?;
        out.push((prop, val));
    }
    Ok(out)
}

/// Validates a single CSS class token.
pub fn validate_class_name(raw: &str) -> Result<String, String> {
    let cls = raw.trim();
    if cls.is_empty() || cls.len() > MAX_CLASS_LEN {
        return Err(format!("class name must be 1..={MAX_CLASS_LEN} bytes"));
    }
    if !cls
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(format!(
            "invalid class name {cls:?}: only letters, digits, '-' and '_' are allowed"
        ));
    }
    Ok(cls.to_string())
}

/// Validates a safe HTML attribute name for `set_attributes` / `remove_attributes`.
pub fn validate_safe_attr_name(raw: &str) -> Result<String, String> {
    let name = raw.trim().to_ascii_lowercase();
    if name.is_empty() || name.len() > MAX_ATTR_NAME_LEN {
        return Err(format!(
            "attribute name must be 1..={MAX_ATTR_NAME_LEN} bytes"
        ));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(format!("invalid HTML attribute name {name:?}"));
    }
    if name.starts_with("on") || name == "style" || name == "srcdoc" || name == "formaction" {
        return Err(format!(
            "attribute {name:?} is not allowed in waylode_browser_patch"
        ));
    }
    let allowed = SAFE_PATCH_ATTRS.contains(&name.as_str())
        || name.starts_with("aria-")
        || name.starts_with("data-");
    if !allowed {
        return Err(format!(
            "attribute {name:?} is not in the safe attribute allowlist (aria-*, data-*, or standard safe attributes)"
        ));
    }
    Ok(name)
}

/// Returns `true` if `s` starts with an RFC 3986 / WHATWG URL scheme
/// (`ALPHA *( ALPHA / DIGIT / "+" / "-" / "." ) ":"`).
fn has_url_scheme(s: &str) -> bool {
    let bytes = s.as_bytes();
    let Some((&first, rest)) = bytes.split_first() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    for &b in rest {
        if b == b':' {
            return true;
        }
        if !(b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || b == b'.') {
            return false;
        }
    }
    false
}

/// Validates a safe HTML attribute value, enforcing loopback-only policy on
/// `href` and `src` when an absolute URL is provided.
pub fn validate_safe_attr_value(name: &str, raw: &str) -> Result<String, String> {
    if raw.len() > MAX_ATTR_VAL_LEN {
        return Err(format!(
            "attribute {name:?} value exceeds {MAX_ATTR_VAL_LEN} bytes"
        ));
    }
    // Strip ASCII control characters (including \t, \n, \r, and C0 controls)
    // and trim spaces just as the WHATWG URL parser does, so split schemes
    // like `java\nscript:` or `ht\ttp:` cannot bypass checks.
    let stripped: String = raw
        .chars()
        .filter(|c| !c.is_ascii_control())
        .collect::<String>()
        .trim()
        .to_string();
    let lower = stripped.to_ascii_lowercase();
    if lower.starts_with("javascript:")
        || lower.starts_with("vbscript:")
        || lower.starts_with("data:")
    {
        return Err(format!(
            "attribute {name:?} refuses executable or data: scheme values"
        ));
    }
    if matches!(name, "href" | "src") {
        // Browsers treat `\` as `/` in http/https URLs; normalize before
        // checking protocol-relative prefixes (`//`, `\\`, `/\`, `\/`).
        let normalized = stripped.replace('\\', "/");
        if normalized.starts_with("//") {
            return Err(format!("attribute {name:?} refuses protocol-relative URLs"));
        }
        if has_url_scheme(&normalized) {
            policy::check_loopback(&normalized)?;
        }
    }
    Ok(raw.to_string())
}

/// Parses `"name=value"` entries into validated `(name, value)` pairs.
pub fn parse_safe_attributes(entries: &[String]) -> Result<Vec<(String, String)>, String> {
    if entries.len() > MAX_PATCH_ATTRS {
        return Err(format!(
            "at most {MAX_PATCH_ATTRS} attributes may be patched at once"
        ));
    }
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        let (raw_name, raw_val) = entry.split_once('=').ok_or_else(|| {
            format!("attribute entry {entry:?} must be formatted as 'name=value'")
        })?;
        let name = validate_safe_attr_name(raw_name)?;
        let val = validate_safe_attr_value(&name, raw_val)?;
        out.push((name, val));
    }
    Ok(out)
}

/// Builds and validates a complete [`BrowserPatchOps`] payload from raw MCP inputs.
pub fn build_patch_ops(
    styles: Option<&[String]>,
    add_classes: Option<&[String]>,
    remove_classes: Option<&[String]>,
    text: Option<&str>,
    set_attributes: Option<&[String]>,
    remove_attributes: Option<&[String]>,
) -> Result<BrowserPatchOps, String> {
    let styles = match styles {
        Some(entries) => parse_css_declarations(entries)?,
        None => Vec::new(),
    };
    let add_classes = match add_classes {
        Some(entries) => {
            if entries.len() > MAX_PATCH_CLASSES {
                return Err(format!(
                    "at most {MAX_PATCH_CLASSES} classes may be added at once"
                ));
            }
            entries
                .iter()
                .map(|c| validate_class_name(c))
                .collect::<Result<Vec<_>, _>>()?
        }
        None => Vec::new(),
    };
    let remove_classes = match remove_classes {
        Some(entries) => {
            if entries.len() > MAX_PATCH_CLASSES {
                return Err(format!(
                    "at most {MAX_PATCH_CLASSES} classes may be removed at once"
                ));
            }
            entries
                .iter()
                .map(|c| validate_class_name(c))
                .collect::<Result<Vec<_>, _>>()?
        }
        None => Vec::new(),
    };
    let text = match text {
        Some(t) => {
            if t.len() > MAX_PATCH_TEXT_BYTES {
                return Err(format!("text exceeds {MAX_PATCH_TEXT_BYTES} bytes"));
            }
            Some(t.to_string())
        }
        None => None,
    };
    let set_attributes = match set_attributes {
        Some(entries) => parse_safe_attributes(entries)?,
        None => Vec::new(),
    };
    let remove_attributes = match remove_attributes {
        Some(entries) => {
            if entries.len() > MAX_PATCH_ATTRS {
                return Err(format!(
                    "at most {MAX_PATCH_ATTRS} attributes may be removed at once"
                ));
            }
            entries
                .iter()
                .map(|a| validate_safe_attr_name(a))
                .collect::<Result<Vec<_>, _>>()?
        }
        None => Vec::new(),
    };

    let ops = BrowserPatchOps {
        styles,
        add_classes,
        remove_classes,
        text,
        set_attributes,
        remove_attributes,
    };
    if ops.is_empty() {
        return Err(
            "waylode_browser_patch requires at least one of styles, add_classes, remove_classes, text, set_attributes, or remove_attributes"
                .to_string(),
        );
    }
    Ok(ops)
}

/// Merges inline CSS declarations (`existing_style`) with validated `updates`.
/// Setting a property to an empty value removes that declaration.
pub fn merge_inline_style(existing_style: &str, updates: &[(String, String)]) -> String {
    let mut decls: Vec<(String, String)> = Vec::new();
    for part in existing_style.split(';') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_string();
            if !key.is_empty() && !val.is_empty() {
                if let Some(slot) = decls.iter_mut().find(|(ek, _)| *ek == key) {
                    slot.1 = val;
                } else {
                    decls.push((key, val));
                }
            }
        }
    }
    for (k, v) in updates {
        let key = k.to_ascii_lowercase();
        if v.is_empty() {
            decls.retain(|(ek, _)| *ek != key);
        } else if let Some(slot) = decls.iter_mut().find(|(ek, _)| *ek == key) {
            slot.1 = v.clone();
        } else {
            decls.push((key, v.clone()));
        }
    }
    decls
        .into_iter()
        .map(|(k, v)| format!("{k}: {v}"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Applies `add_classes` and `remove_classes` to an existing `class` attribute.
pub fn merge_class_list(existing: &str, add: &[String], remove: &[String]) -> String {
    let mut classes: Vec<String> = existing.split_whitespace().map(ToOwned::to_owned).collect();
    classes.retain(|c| !remove.iter().any(|r| r == c));
    for c in add {
        if !classes.iter().any(|existing_c| existing_c == c) {
            classes.push(c.clone());
        }
    }
    classes.join(" ")
}

/// Escapes plain text for safe insertion into HTML element content.
pub fn escape_html_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_valid_declarative_patch_ops() {
        let ops = build_patch_ops(
            Some(&["color: rgb(255, 0, 0)".into(), "padding: 12px 16px".into()]),
            Some(&["active".into(), "btn-primary".into()]),
            Some(&["hidden".into()]),
            Some("Updated label"),
            Some(&[
                "aria-label=Submit order".into(),
                "data-state=ready".into(),
                "href=http://127.0.0.1:5173/next".into(),
            ]),
            Some(&["disabled".into()]),
        )
        .expect("valid patch ops");
        assert_eq!(ops.styles.len(), 2);
        assert_eq!(ops.add_classes, vec!["active", "btn-primary"]);
        assert_eq!(ops.remove_classes, vec!["hidden"]);
        assert_eq!(ops.text.as_deref(), Some("Updated label"));
        assert_eq!(ops.set_attributes.len(), 3);
        assert_eq!(ops.remove_attributes, vec!["disabled"]);
    }

    #[test]
    fn rejects_unsafe_css_and_event_handler_attributes() {
        assert!(
            parse_css_declarations(&["background: url(https://evil.com/x.png)".into()]).is_err()
        );
        assert!(parse_css_declarations(&["width: expression(alert(1))".into()]).is_err());
        assert!(parse_css_declarations(&["color: red; background: blue".into()]).is_err());
        assert!(parse_safe_attributes(&["onclick=alert(1)".into()]).is_err());
        assert!(parse_safe_attributes(&["onerror=fetch('https://evil.com')".into()]).is_err());
        assert!(parse_safe_attributes(&["srcdoc=<script>alert(1)</script>".into()]).is_err());
        assert!(parse_safe_attributes(&["style=color:red".into()]).is_err());
        assert!(parse_safe_attributes(&["href=javascript:alert(1)".into()]).is_err());
        assert!(parse_safe_attributes(&["href=java\nscript:alert(1)".into()]).is_err());
        assert!(parse_safe_attributes(&["src=java\tscript:alert(1)".into()]).is_err());
        assert!(parse_safe_attributes(&["href=https://example.com/phish".into()]).is_err());
        assert!(parse_safe_attributes(&["href=ht\ttp://example.com/phish".into()]).is_err());
        assert!(parse_safe_attributes(&["href=mailto:user@example.com".into()]).is_err());
        assert!(parse_safe_attributes(&["src=//evil.com/a.js".into()]).is_err());
        assert!(parse_safe_attributes(&["src=\\\\evil.com/a.js".into()]).is_err());
        assert!(parse_safe_attributes(&["href=/\\evil.com/phish".into()]).is_err());
        // Relative paths remain allowed.
        assert!(parse_safe_attributes(&["href=/dashboard?tab=1#top".into()]).is_ok());
        assert!(parse_safe_attributes(&["src=./assets/logo.png".into()]).is_ok());
    }

    #[test]
    fn merges_inline_styles_and_classes_cleanly() {
        let merged = merge_inline_style(
            "color: black; margin: 4px",
            &[
                ("color".into(), "green".into()),
                ("margin".into(), String::new()),
                ("padding".into(), "8px".into()),
            ],
        );
        assert_eq!(merged, "color: green; padding: 8px");

        let classes = merge_class_list(
            "btn old-class",
            &["btn".into(), "new-class".into()],
            &["old-class".into()],
        );
        assert_eq!(classes, "btn new-class");
    }
}
