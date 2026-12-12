//! Redaction and sanitization rules for browser DOM inspection outputs.
//!
//! Mirrors the exact token, JWT, data/blob URL, sensitive query-parameter, and
//! password-input redaction rules enforced by the in-page inspector script in
//! `browser/mod.rs` (`sanitizeUrl`, `sanitizeFreeText`, `isSensitiveInput`),
//! layered with `crate::ledger::redact::text` for credential scrubbing.

use std::sync::OnceLock;

use regex::Regex;

use super::{cap, BrowserElementAttr, MAX_URL_CHARS};

/// Maximum length of a sanitized text preview.
pub const MAX_TEXT_CHARS: usize = 200;
/// Maximum length of an HTML snippet returned by inspection.
pub const MAX_HTML_SNIPPET_CHARS: usize = 1024;
/// Maximum number of attributes surfaced on an inspected element.
pub const MAX_ATTRS: usize = 24;
/// Maximum length of a single sanitized attribute value.
pub const MAX_ATTR_VALUE_CHARS: usize = 256;

/// Safe HTML attributes surfaced in `BrowserElementPick::attributes`.
const SAFE_INSPECT_ATTRS: &[&str] = &[
    "id",
    "class",
    "role",
    "type",
    "name",
    "href",
    "src",
    "alt",
    "title",
    "placeholder",
    "aria-label",
    "aria-labelledby",
    "aria-describedby",
    "aria-expanded",
    "aria-selected",
    "aria-checked",
    "aria-disabled",
    "aria-hidden",
    "aria-current",
    "aria-controls",
    "aria-haspopup",
    "aria-live",
    "data-testid",
    "data-test-id",
    "data-cy",
    "data-test",
    "data-state",
    "data-slot",
    "for",
    "disabled",
    "checked",
    "selected",
    "readonly",
    "required",
    "tabindex",
    "target",
    "rel",
    "autocomplete",
];

fn data_or_blob_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^(data|blob):").expect("valid regex"))
}

fn jwt_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}").expect("valid regex")
    })
}

fn inline_jwt_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}(?:\.[A-Za-z0-9_-]+)?")
            .expect("valid regex")
    })
}

fn sensitive_query_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)([?&](?:token|secret|key|auth|password|sig|signature|access_token|api_key)=)[^&#]*",
        )
        .expect("valid regex")
    })
}

/// The ledger redactor, run after this module's own passes.
///
/// It reads the `[redacted` those passes leave after `token=` as a credential
/// value and rewrites it, which leaves `<redacted>]`. Fold that back to the
/// one marker this module emits. The order stays as it is because the ledger
/// pass run first also swallows a URL fragment after the value.
fn ledger_pass(text: &str) -> String {
    crate::ledger::redact::text(text).replace("<redacted>]", "[redacted]")
}

fn sensitive_input_name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)password|secret|token|cc-").expect("valid regex"))
}

/// Normalizes runs of ASCII/Unicode whitespace to a single space, trims, and
/// caps to `max_chars` characters.
pub fn clean_str(raw: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_chars));
    let mut prev_space = true;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    let trimmed = out.trim();
    cap(trimmed, max_chars)
}

/// Sanitizes a URL string (`location.href`, `href`, `src`, frame URLs) using
/// the same rules as `browser/mod.rs:L429-L438`.
pub fn sanitize_url(raw: &str) -> String {
    let val = clean_str(raw, MAX_URL_CHARS);
    if val.is_empty() {
        return String::new();
    }
    if data_or_blob_re().is_match(&val) || jwt_re().is_match(&val) {
        return "[redacted]".to_string();
    }
    let redacted_query = sensitive_query_re().replace_all(&val, "${1}[redacted]");
    let redacted_jwt = inline_jwt_re().replace_all(&redacted_query, "[redacted]");
    let redacted_ledger = ledger_pass(&redacted_jwt);
    cap(&redacted_ledger, MAX_URL_CHARS)
}

/// Sanitizes free text (DOM innerText, accessible name, attribute values) using
/// the same rules as `browser/mod.rs:L439-L444` plus ledger credential redaction.
pub fn sanitize_free_text(raw: &str, max_chars: usize) -> String {
    let val = clean_str(raw, max_chars.saturating_mul(2).max(256));
    if val.is_empty() {
        return String::new();
    }
    if data_or_blob_re().is_match(&val) || jwt_re().is_match(&val) {
        return "[redacted]".to_string();
    }
    let redacted_query = sensitive_query_re().replace_all(&val, "${1}[redacted]");
    let redacted_jwt = inline_jwt_re().replace_all(&redacted_query, "[redacted]");
    let redacted_ledger = ledger_pass(&redacted_jwt);
    cap(&redacted_ledger, max_chars)
}

/// Returns `true` if the element is a sensitive input (`<input type="password">`,
/// or an `<input>`/`<textarea>` whose `name` or `autocomplete` suggests a
/// password, secret, token, or payment card). Mirrors `browser/mod.rs:L445-L454`.
pub fn is_sensitive_input(
    tag: &str,
    type_attr: Option<&str>,
    name_attr: Option<&str>,
    autocomplete_attr: Option<&str>,
) -> bool {
    let t = tag.trim().to_ascii_lowercase();
    if t != "input" && t != "textarea" {
        return false;
    }
    if let Some(itype) = type_attr {
        if clean_str(itype, 24).eq_ignore_ascii_case("password") {
            return true;
        }
    }
    if let Some(nm) = name_attr {
        if sensitive_input_name_re().is_match(&clean_str(nm, 64)) {
            return true;
        }
    }
    if let Some(ac) = autocomplete_attr {
        if sensitive_input_name_re().is_match(&clean_str(ac, 64)) {
            return true;
        }
    }
    false
}

/// Returns `true` if `name` is an allowlisted attribute for inspection output.
pub fn is_inspect_attr_allowed(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if SAFE_INSPECT_ATTRS.contains(&lower.as_str()) {
        return true;
    }
    lower.starts_with("aria-") || lower.starts_with("data-")
}

/// Filters and redacts a raw list of `(name, value)` element attributes.
pub fn sanitize_attributes(tag: &str, raw_attrs: &[(String, String)]) -> Vec<BrowserElementAttr> {
    let find_attr = |target: &str| -> Option<&str> {
        raw_attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(target))
            .map(|(_, v)| v.as_str())
    };
    let sensitive = is_sensitive_input(
        tag,
        find_attr("type"),
        find_attr("name"),
        find_attr("autocomplete"),
    );

    let mut out = Vec::new();
    for (k, v) in raw_attrs {
        if out.len() >= MAX_ATTRS {
            break;
        }
        let key = clean_str(k, 64).to_ascii_lowercase();
        if key.is_empty() || !is_inspect_attr_allowed(&key) {
            continue;
        }
        let val = if sensitive && matches!(key.as_str(), "value" | "placeholder") {
            "[redacted]".to_string()
        } else if matches!(key.as_str(), "href" | "src" | "action") {
            cap(&sanitize_url(v), MAX_ATTR_VALUE_CHARS)
        } else {
            sanitize_free_text(v, MAX_ATTR_VALUE_CHARS)
        };
        out.push(BrowserElementAttr {
            name: key,
            value: val,
        });
    }
    out
}

/// Sanitizes an outerHTML snippet, redacting values on sensitive inputs,
/// embedded JWTs, data/blob URLs, and sensitive query parameters.
pub fn sanitize_html_snippet(raw: &str, sensitive: bool) -> String {
    if sensitive {
        return "[redacted sensitive input]".to_string();
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let redacted_query = sensitive_query_re().replace_all(trimmed, "${1}[redacted]");
    let redacted_jwt = inline_jwt_re().replace_all(&redacted_query, "[redacted]");
    let redacted_data = Regex::new(r#"(?i)(?:data|blob):[^\s"'<>]+"#)
        .expect("valid regex")
        .replace_all(&redacted_jwt, "[redacted]");
    let redacted_ledger = ledger_pass(&redacted_data);
    cap(&redacted_ledger, MAX_HTML_SNIPPET_CHARS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_data_blob_jwt_and_query_secrets_in_urls() {
        assert_eq!(
            sanitize_url("data:text/html,<script>1</script>"),
            "[redacted]"
        );
        assert_eq!(sanitize_url("blob:http://localhost:5173/abc"), "[redacted]");
        assert_eq!(
            sanitize_url("eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.abc"),
            "[redacted]"
        );
        assert_eq!(
            sanitize_url("http://localhost:5173/cb?code=1&access_token=secret123&api_key=k99#done"),
            "http://localhost:5173/cb?code=1&access_token=[redacted]&api_key=[redacted]#done"
        );
        assert_eq!(
            sanitize_url("http://localhost:5173/dashboard"),
            "http://localhost:5173/dashboard"
        );
    }

    #[test]
    fn detects_sensitive_inputs_and_redacts_attributes() {
        assert!(is_sensitive_input("input", Some("password"), None, None));
        assert!(is_sensitive_input(
            "input",
            Some("text"),
            Some("api_token"),
            None
        ));
        assert!(is_sensitive_input(
            "textarea",
            None,
            None,
            Some("cc-number")
        ));
        assert!(!is_sensitive_input(
            "input",
            Some("text"),
            Some("username"),
            Some("username")
        ));
        assert!(!is_sensitive_input("button", Some("password"), None, None));

        let attrs = sanitize_attributes(
            "input",
            &[
                ("type".into(), "password".into()),
                ("name".into(), "pass".into()),
                ("value".into(), "supersecret".into()),
                ("onclick".into(), "alert(1)".into()),
                ("data-testid".into(), "pw-field".into()),
            ],
        );
        assert!(attrs.iter().all(|a| a.name != "onclick"));
        assert!(attrs
            .iter()
            .any(|a| a.name == "data-testid" && a.value == "pw-field"));
        assert!(attrs.iter().all(|a| a.value != "supersecret"));
    }

    #[test]
    fn redacts_jwt_and_data_urls_in_free_text_and_html() {
        assert_eq!(
            sanitize_free_text("eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.sig", 200),
            "[redacted]"
        );
        assert_eq!(
            sanitize_free_text("data:image/png;base64,AAAA", 200),
            "[redacted]"
        );
        assert_eq!(
            sanitize_html_snippet("<input type=\"password\" value=\"s3cr3t\">", true),
            "[redacted sensitive input]"
        );
        let html = sanitize_html_snippet(
            "<a href=\"http://localhost:3000/?token=abc123\">hi</a>",
            false,
        );
        assert!(!html.contains("abc123"), "{html}");
        assert!(html.contains("[redacted]"), "{html}");
    }
}
