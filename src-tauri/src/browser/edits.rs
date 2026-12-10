//! Bounded, sanitized staged DOM edits for macOS browser panes.
//!
//! All edit scripts are built here as self-contained one-shot IIFEs meant to
//! run exclusively inside `WKContentWorld.defaultClientWorld` (never in the
//! page's main world and never exposing `window.ipc`). Before any script is
//! generated, each edit is validated against strict CSS property and HTML
//! attribute allowlists, rejecting script-bearing attributes, `javascript:` /
//! `vbscript:` / `data:text/html` URLs, and sensitive/password inputs (checked
//! both statically here and dynamically on the resolved DOM node).
//!
//! Saved JSON edit manifests and edit-refreshed PNG snapshots are scoped to
//! `<validated_repo>/.gitpulse/browser-edits/` with owner-only (`0700`/`0600`)
//! permissions so local coding agents can read `@<manifest_path>` without
//! modifying repository source files directly.

use super::{cap, sanitize_inspect_option, MAX_URL_CHARS};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Maximum number of staged edits applied in a single batch.
pub const MAX_EDIT_BATCH: usize = 64;

/// Maximum serialized size of a saved edit manifest JSON payload (512 KiB).
pub const MAX_MANIFEST_BYTES: usize = 512 * 1024;

const WORKTREE_EDITS_REL_DIR: &str = ".gitpulse/browser-edits";
const RETENTION: Duration = Duration::from_secs(24 * 60 * 60);
static NEXT_MANIFEST_SEQ: AtomicU64 = AtomicU64::new(1);

/// Kind of bounded DOM mutation supported by the element picker live editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserDomEditKind {
    /// Replaces an element's text content (or non-sensitive input value).
    Text,
    /// Replaces an element's space-separated class list.
    Classes,
    /// Sets or clears a single allowlisted inline CSS property.
    Style,
    /// Sets or removes a single allowlisted non-script HTML attribute.
    Attribute,
}

/// A single staged DOM edit targeting an inspected element.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct BrowserDomEdit {
    pub id: String,
    pub selector: String,
    #[serde(default)]
    pub frame_url: Option<String>,
    #[serde(default)]
    pub shadow_host: Option<String>,
    pub kind: BrowserDomEditKind,
    /// CSS property name (for `Style`) or HTML attribute name (for `Attribute`).
    #[serde(default)]
    pub property: Option<String>,
    /// New value to apply (empty clears inline style / removes non-boolean attribute / clears text).
    pub value: String,
    /// Original value captured prior to the edit, for UI pills and manifest export.
    #[serde(default)]
    pub original_value: Option<String>,
}

/// Reason a staged edit was rejected during static validation or runtime evaluation.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct BrowserEditRejection {
    pub id: String,
    pub reason: String,
}

/// Outcome of applying a staged edit batch plus the refreshed viewport snapshot.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BrowserEditBatchResult {
    pub applied_count: u32,
    pub rejected: Vec<BrowserEditRejection>,
    pub snapshot: super::BrowserSnapshotPreview,
}

/// Target element metadata persisted inside a worktree-scoped edit manifest.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct BrowserEditManifestTarget {
    pub selector: String,
    #[serde(default)]
    pub short_selector: Option<String>,
    pub tag: String,
    #[serde(default)]
    pub test_id: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub frame_url: Option<String>,
    #[serde(default)]
    pub shadow_host: Option<String>,
}

/// Worktree-scoped JSON manifest handed off to a coding agent via `@<path>`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct BrowserEditManifest {
    pub version: u32,
    pub page_url: String,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub snapshot_path: Option<String>,
    pub targets: Vec<BrowserEditManifestTarget>,
    pub edits: Vec<BrowserDomEdit>,
}

/// Allowlisted inline CSS properties editable from the Styles and Box tabs.
pub const ALLOWED_STYLE_PROPERTIES: &[&str] = &[
    "color",
    "background-color",
    "font-family",
    "font-size",
    "font-weight",
    "line-height",
    "letter-spacing",
    "text-align",
    "text-decoration",
    "display",
    "position",
    "flex-direction",
    "justify-content",
    "align-items",
    "gap",
    "grid-template-columns",
    "padding",
    "padding-top",
    "padding-right",
    "padding-bottom",
    "padding-left",
    "margin",
    "margin-top",
    "margin-right",
    "margin-bottom",
    "margin-left",
    "border",
    "border-width",
    "border-style",
    "border-color",
    "border-radius",
    "width",
    "height",
    "max-width",
    "min-height",
    "overflow",
    "z-index",
    "opacity",
];

/// Allowlisted non-script HTML attributes editable from the Info and HTML tabs.
pub const ALLOWED_EDIT_ATTRIBUTES: &[&str] = &[
    "alt",
    "title",
    "placeholder",
    "aria-label",
    "aria-expanded",
    "aria-selected",
    "aria-checked",
    "aria-disabled",
    "aria-current",
    "role",
    "href",
    "data-testid",
    "data-slot",
    "data-state",
    "disabled",
    "readonly",
];

/// Returns whether `prop` (normalized to lowercase kebab-case) is an allowlisted CSS property.
pub fn is_allowed_style_property(prop: &str) -> bool {
    let lower = prop.trim().to_ascii_lowercase();
    ALLOWED_STYLE_PROPERTIES.contains(&lower.as_str())
}

/// Returns whether `attr` (normalized to lowercase) is an allowlisted non-script HTML attribute.
pub fn is_allowed_edit_attribute(attr: &str) -> bool {
    let lower = attr.trim().to_ascii_lowercase();
    if lower.starts_with("on") || lower == "style" || lower == "srcdoc" || lower == "src" {
        return false;
    }
    ALLOWED_EDIT_ATTRIBUTES.contains(&lower.as_str())
}

/// Strips ASCII control characters and whitespace to detect obfuscated URL schemes
/// like `java\tscript:` or `  javascript:`.
fn compact_scheme_probe(raw: &str) -> String {
    raw.chars()
        .filter(|ch| !ch.is_ascii_control() && !ch.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase()
}

/// Returns true when a value contains an unsafe script-bearing URL scheme.
pub fn contains_unsafe_url_scheme(raw: &str) -> bool {
    let probe = compact_scheme_probe(raw);
    probe.starts_with("javascript:")
        || probe.starts_with("vbscript:")
        || probe.starts_with("data:text/html")
        || probe.contains("javascript:")
        || probe.contains("vbscript:")
}

/// Validates and normalizes an inline CSS value, rejecting expression/url/import/injection tokens.
pub fn sanitize_style_value(raw: &str) -> Result<String, String> {
    let cleaned: String = raw
        .chars()
        .filter(|ch| *ch != '\0' && *ch != '\r' && *ch != '\n')
        .collect();
    let trimmed = cap(cleaned.trim(), 256);
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let lower = trimmed.to_ascii_lowercase();
    if trimmed.contains(';')
        || trimmed.contains('{')
        || trimmed.contains('}')
        || lower.contains("expression(")
        || lower.contains("url(")
        || lower.contains("@import")
        || contains_unsafe_url_scheme(&trimmed)
    {
        return Err("CSS value contains disallowed tokens or URL schemes".into());
    }
    Ok(trimmed)
}

/// Validates and normalizes an allowlisted attribute value, stripping/rejecting script-bearing URLs.
pub fn sanitize_edit_attribute_value(attr_name: &str, raw: &str) -> Result<String, String> {
    let cleaned: String = raw
        .chars()
        .filter(|ch| *ch != '\0' && *ch != '\r' && *ch != '\n')
        .collect();
    let trimmed = cap(cleaned.trim(), 512);
    if contains_unsafe_url_scheme(&trimmed) {
        return Err(format!(
            "attribute '{attr_name}' rejected: javascript:/vbscript:/HTML data URLs are not allowed"
        ));
    }
    Ok(trimmed)
}

/// Validates and normalizes a space-separated list of CSS class tokens.
pub fn sanitize_edit_classes(raw: &str) -> Result<String, String> {
    let mut tokens = Vec::new();
    for tok in raw.split_whitespace() {
        if tokens.len() >= 32 {
            break;
        }
        if tok.contains(['<', '>', '"', '\'', '`', '\0']) {
            return Err(format!("invalid class token '{tok}'"));
        }
        let capped = cap(tok, 64);
        if !capped.is_empty() {
            tokens.push(capped);
        }
    }
    Ok(tokens.join(" "))
}

/// Checks if a selector explicitly targets a password input.
fn selector_targets_password(selector: &str) -> bool {
    let compact = compact_scheme_probe(selector);
    compact.contains("type=\"password\"")
        || compact.contains("type='password'")
        || compact.contains("type=password")
}

/// Validates a batch of staged DOM edits, returning `(valid_edits, rejections)`.
pub fn validate_edit_batch(
    edits: &[BrowserDomEdit],
) -> Result<(Vec<BrowserDomEdit>, Vec<BrowserEditRejection>), String> {
    if edits.len() > MAX_EDIT_BATCH {
        return Err(format!(
            "edit batch has {} edits, exceeding the maximum of {MAX_EDIT_BATCH}",
            edits.len()
        ));
    }
    let mut valid = Vec::with_capacity(edits.len());
    let mut rejected = Vec::new();

    for (idx, edit) in edits.iter().enumerate() {
        let id = {
            let trimmed = cap(edit.id.trim(), 64);
            if trimmed.is_empty() {
                format!("edit-{idx}")
            } else {
                trimmed
            }
        };
        let selector = cap(edit.selector.trim(), 512);
        if selector.is_empty() {
            rejected.push(BrowserEditRejection {
                id,
                reason: "missing target selector".into(),
            });
            continue;
        }
        if selector_targets_password(&selector) {
            rejected.push(BrowserEditRejection {
                id,
                reason: "editing password inputs is not allowed".into(),
            });
            continue;
        }

        let frame_url = sanitize_inspect_option(edit.frame_url.clone(), MAX_URL_CHARS);
        let shadow_host = sanitize_inspect_option(edit.shadow_host.clone(), 256);
        let original_value = edit
            .original_value
            .as_deref()
            .map(|v| cap(&v.replace('\0', ""), 1024));

        match edit.kind {
            BrowserDomEditKind::Text => {
                let value = cap(&edit.value.replace('\0', ""), 2048);
                valid.push(BrowserDomEdit {
                    id,
                    selector,
                    frame_url,
                    shadow_host,
                    kind: BrowserDomEditKind::Text,
                    property: None,
                    value,
                    original_value,
                });
            }
            BrowserDomEditKind::Classes => match sanitize_edit_classes(&edit.value) {
                Ok(value) => valid.push(BrowserDomEdit {
                    id,
                    selector,
                    frame_url,
                    shadow_host,
                    kind: BrowserDomEditKind::Classes,
                    property: None,
                    value,
                    original_value,
                }),
                Err(reason) => rejected.push(BrowserEditRejection { id, reason }),
            },
            BrowserDomEditKind::Style => {
                let prop = edit
                    .property
                    .as_deref()
                    .map(|p| p.trim().to_ascii_lowercase())
                    .unwrap_or_default();
                if !is_allowed_style_property(&prop) {
                    rejected.push(BrowserEditRejection {
                        id,
                        reason: format!("CSS property '{prop}' is not allowlisted"),
                    });
                    continue;
                }
                match sanitize_style_value(&edit.value) {
                    Ok(value) => valid.push(BrowserDomEdit {
                        id,
                        selector,
                        frame_url,
                        shadow_host,
                        kind: BrowserDomEditKind::Style,
                        property: Some(prop),
                        value,
                        original_value,
                    }),
                    Err(reason) => rejected.push(BrowserEditRejection { id, reason }),
                }
            }
            BrowserDomEditKind::Attribute => {
                let attr = edit
                    .property
                    .as_deref()
                    .map(|p| p.trim().to_ascii_lowercase())
                    .unwrap_or_default();
                if !is_allowed_edit_attribute(&attr) {
                    rejected.push(BrowserEditRejection {
                        id,
                        reason: format!("attribute '{attr}' is not allowlisted for editing"),
                    });
                    continue;
                }
                match sanitize_edit_attribute_value(&attr, &edit.value) {
                    Ok(value) => valid.push(BrowserDomEdit {
                        id,
                        selector,
                        frame_url,
                        shadow_host,
                        kind: BrowserDomEditKind::Attribute,
                        property: Some(attr),
                        value,
                        original_value,
                    }),
                    Err(reason) => rejected.push(BrowserEditRejection { id, reason }),
                }
            }
        }
    }

    Ok((valid, rejected))
}

/// Shared JS helpers for restoring baselines and locating elements across same-origin
/// iframes and open shadow roots inside `WKContentWorld.defaultClientWorld`.
const CLIENT_WORLD_RESTORE_HELPER: &str = r##"
  const STATE_KEY = "__waylodeStagedEditBaselines";
  const restoreAll = () => {
    const store = globalThis[STATE_KEY];
    if (!store || !Array.isArray(store.entries)) return 0;
    let restored = 0;
    for (let i = store.entries.length - 1; i >= 0; i--) {
      const rec = store.entries[i];
      const node = rec && rec.node;
      if (!node || !node.isConnected) continue;
      try {
        if (rec.hasText) {
          if (rec.isInputValue) node.value = rec.origText;
          else node.textContent = rec.origText;
        }
        if (rec.hasClasses) {
          if (rec.origClassAttr === null) node.removeAttribute("class");
          else node.setAttribute("class", rec.origClassAttr);
        }
        if (rec.styles) {
          for (const [prop, prev] of rec.styles.entries()) {
            if (prev.value) node.style.setProperty(prop, prev.value, prev.priority || "");
            else node.style.removeProperty(prop);
          }
        }
        if (rec.attrs) {
          for (const [attr, prev] of rec.attrs.entries()) {
            if (prev === null) node.removeAttribute(attr);
            else node.setAttribute(attr, prev);
          }
        }
        restored++;
      } catch (_) {}
    }
    globalThis[STATE_KEY] = { map: new WeakMap(), entries: [] };
    return restored;
  };
"##;

/// Builds a self-contained one-shot JS IIFE for `WKContentWorld.defaultClientWorld`
/// that restores prior baselines and replays `edits` cleanly, rejecting password
/// and sensitive inputs at runtime.
pub fn apply_edit_batch_script(edits: &[BrowserDomEdit]) -> String {
    let edits_json = serde_json::to_string(edits).unwrap_or_else(|_| "[]".into());
    format!(
        r##"(() => {{
{CLIENT_WORLD_RESTORE_HELPER}
  restoreAll();
  const store = globalThis[STATE_KEY] || (globalThis[STATE_KEY] = {{ map: new WeakMap(), entries: [] }});
  const edits = {edits_json};
  const safeTag = (node) => (node && node.tagName ? String(node.tagName).toLowerCase() : "");
  const safeAttr = (node, name) => (node && typeof node.getAttribute === "function") ? (node.getAttribute(name) ?? "") : "";
  const isSensitiveInput = (node) => {{
    if (!node || node.nodeType !== 1) return false;
    const t = safeTag(node);
    if (t !== "input" && t !== "textarea") return false;
    const itype = safeAttr(node, "type").trim().toLowerCase();
    if (itype === "password") return true;
    const nm = safeAttr(node, "name");
    const ac = safeAttr(node, "autocomplete");
    return /password|secret|token|cc-/i.test(nm) || /password|secret|token|cc-/i.test(ac);
  }};
  const getRecord = (node) => {{
    let rec = store.map.get(node);
    if (!rec) {{
      rec = {{
        node,
        hasText: false,
        isInputValue: false,
        origText: "",
        hasClasses: false,
        origClassAttr: null,
        styles: new Map(),
        attrs: new Map(),
      }};
      store.map.set(node, rec);
      store.entries.push(rec);
    }}
    return rec;
  }};
  const collectFrames = () => {{
    const out = [{{ doc: document, url: String(location.href || "") }}];
    const seen = new Set([document]);
    const walk = (doc, depth) => {{
      if (depth >= 4 || out.length >= 16) return;
      let iframes = [];
      try {{ iframes = Array.from(doc.querySelectorAll("iframe")); }} catch (_) {{}}
      for (const fr of iframes) {{
        if (out.length >= 16) break;
        try {{
          const childDoc = fr.contentDocument;
          if (!childDoc || seen.has(childDoc)) continue;
          seen.add(childDoc);
          const url = String((fr.contentWindow && fr.contentWindow.location && fr.contentWindow.location.href) || safeAttr(fr, "src") || "");
          out.push({{ doc: childDoc, url }});
          walk(childDoc, depth + 1);
        }} catch (_) {{}}
      }}
    }};
    walk(document, 0);
    return out;
  }};
  const collectRoots = (doc) => {{
    const roots = [{{ root: doc, shadowHost: "" }}];
    const queue = [doc];
    while (queue.length > 0 && roots.length < 128) {{
      const cur = queue.shift();
      let els = [];
      try {{ els = Array.from(cur.querySelectorAll("*")); }} catch (_) {{}}
      for (const el of els) {{
        if (el.shadowRoot && roots.length < 128) {{
          const hostTag = safeTag(el) + (safeAttr(el, "id") ? "#" + safeAttr(el, "id") : "");
          roots.push({{ root: el.shadowRoot, shadowHost: hostTag }});
          queue.push(el.shadowRoot);
        }}
      }}
    }}
    return roots;
  }};
  const resolveTarget = (edit) => {{
    const frames = collectFrames();
    for (const frame of frames) {{
      if (edit.frame_url && frame.url && !frame.url.includes(edit.frame_url)) continue;
      const roots = collectRoots(frame.doc);
      for (const ctx of roots) {{
        if (edit.shadow_host && ctx.shadowHost && !ctx.shadowHost.includes(edit.shadow_host)) continue;
        try {{
          const hit = ctx.root.querySelector(edit.selector);
          if (hit && hit.nodeType === 1) return hit;
        }} catch (_) {{}}
      }}
    }}
    return null;
  }};
  const BOOL_ATTRS = new Set(["disabled", "readonly"]);
  let appliedCount = 0;
  const rejected = [];
  for (const edit of edits) {{
    const el = resolveTarget(edit);
    if (!el) {{
      rejected.push({{ id: String(edit.id || ""), reason: "target element not found for selector" }});
      continue;
    }}
    if (isSensitiveInput(el)) {{
      rejected.push({{ id: String(edit.id || ""), reason: "editing password or sensitive inputs is not allowed" }});
      continue;
    }}
    const tag = safeTag(el);
    if (tag === "script" || tag === "style" || tag === "iframe") {{
      rejected.push({{ id: String(edit.id || ""), reason: "editing script, style, or iframe elements is not allowed" }});
      continue;
    }}
    const rec = getRecord(el);
    try {{
      if (edit.kind === "text") {{
        const isInputValue = (tag === "input" || tag === "textarea");
        if (!rec.hasText) {{
          rec.hasText = true;
          rec.isInputValue = isInputValue;
          rec.origText = isInputValue ? String(el.value ?? "") : String(el.textContent ?? "");
        }}
        if (isInputValue) el.value = String(edit.value ?? "");
        else el.textContent = String(edit.value ?? "");
        appliedCount++;
      }} else if (edit.kind === "classes") {{
        if (!rec.hasClasses) {{
          rec.hasClasses = true;
          rec.origClassAttr = el.hasAttribute("class") ? el.getAttribute("class") : null;
        }}
        const nextCls = String(edit.value ?? "").trim();
        if (nextCls) el.setAttribute("class", nextCls);
        else el.removeAttribute("class");
        appliedCount++;
      }} else if (edit.kind === "style") {{
        const prop = String(edit.property || "").trim().toLowerCase();
        if (!rec.styles.has(prop)) {{
          rec.styles.set(prop, {{
            value: el.style.getPropertyValue(prop),
            priority: el.style.getPropertyPriority(prop),
          }});
        }}
        const nextVal = String(edit.value ?? "").trim();
        if (nextVal) el.style.setProperty(prop, nextVal);
        else el.style.removeProperty(prop);
        appliedCount++;
      }} else if (edit.kind === "attribute") {{
        const attr = String(edit.property || "").trim().toLowerCase();
        if (!rec.attrs.has(attr)) {{
          rec.attrs.set(attr, el.hasAttribute(attr) ? el.getAttribute(attr) : null);
        }}
        const nextVal = String(edit.value ?? "").trim();
        if (BOOL_ATTRS.has(attr)) {{
          if (nextVal === "true" || nextVal === attr || nextVal === "1") el.setAttribute(attr, "");
          else el.removeAttribute(attr);
        }} else if (nextVal) {{
          el.setAttribute(attr, nextVal);
        }} else {{
          el.removeAttribute(attr);
        }}
        appliedCount++;
      }}
    }} catch (err) {{
      rejected.push({{ id: String(edit.id || ""), reason: String((err && err.message) || err || "edit failed") }});
    }}
  }}
  // Force synchronous style/layout flush before taking the native WKWebView snapshot.
  try {{ void (document.body && document.body.offsetHeight); }} catch (_) {{}}
  return JSON.stringify({{ applied_count: appliedCount, rejected }});
}})()"##
    )
}

/// Builds a self-contained one-shot JS IIFE for `WKContentWorld.defaultClientWorld`
/// that restores all previously staged DOM edits back to their original baselines.
pub fn reset_edits_script() -> String {
    format!(
        r##"(() => {{
{CLIENT_WORLD_RESTORE_HELPER}
  const restored = restoreAll();
  try {{ void (document.body && document.body.offsetHeight); }} catch (_) {{}}
  return JSON.stringify({{ restored }});
}})()"##
    )
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawEditEvalOutcome {
    applied_count: u32,
    rejected: Vec<BrowserEditRejection>,
}

/// Parses the JSON outcome returned by [`apply_edit_batch_script`].
pub fn parse_edit_batch_eval_result(raw: &str) -> Result<(u32, Vec<BrowserEditRejection>), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("edit script returned empty output".into());
    }
    let parsed: RawEditEvalOutcome = serde_json::from_str(trimmed)
        .map_err(|e| format!("could not parse edit script result: {e}"))?;
    let rejected = parsed
        .rejected
        .into_iter()
        .take(MAX_EDIT_BATCH)
        .map(|r| BrowserEditRejection {
            id: cap(r.id.trim(), 64),
            reason: cap(r.reason.trim(), 256),
        })
        .collect();
    Ok((parsed.applied_count, rejected))
}

fn sanitize_filename_token(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_')
        .take(48)
        .collect();
    if cleaned.is_empty() {
        fallback.to_owned()
    } else {
        cleaned
    }
}

/// Returns the worktree-scoped scratch directory (`<repo_dir>/.gitpulse/browser-edits`).
pub fn worktree_edits_dir(repo_dir: &Path) -> PathBuf {
    repo_dir.join(WORKTREE_EDITS_REL_DIR)
}

/// Lazily removes expired `.json` and `.png` files in `dir` older than `max_age`.
fn prune_expired_edits_in(dir: &Path, now: SystemTime, max_age: Duration) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() {
            continue;
        }
        let path = entry.path();
        let ext = path.extension().and_then(|e| e.to_str());
        if ext != Some("json") && ext != Some("png") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        let Ok(age) = now.duration_since(modified) else {
            continue;
        };
        if age >= max_age {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Writes a scratch PNG snapshot into `<repo_dir>/.gitpulse/browser-edits` when
/// `repo_dir` is provided, otherwise falls back to the default scratch media directory.
pub fn write_browser_snapshot_png(
    repo_dir: Option<&Path>,
    prefix: &str,
    tab_id: &str,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    if let Some(repo) = repo_dir {
        let dir = worktree_edits_dir(repo);
        crate::terminal::scratch_media::write_scratch_png_in(&dir, prefix, tab_id, bytes)
    } else {
        crate::terminal::scratch_media::write_scratch_png(prefix, tab_id, bytes)
    }
}

/// Validates and writes a worktree-scoped JSON edit manifest into
/// `<repo_dir>/.gitpulse/browser-edits/` with owner-only (`0700`/`0600`) permissions.
pub fn write_worktree_edit_manifest(
    repo_dir: &Path,
    tab_id: &str,
    manifest: &BrowserEditManifest,
) -> Result<PathBuf, String> {
    let (valid_edits, _) = validate_edit_batch(&manifest.edits)?;
    let sanitized = BrowserEditManifest {
        version: manifest.version.max(1),
        page_url: cap(manifest.page_url.trim(), MAX_URL_CHARS),
        note: manifest.note.as_deref().map(|n| cap(n.trim(), 1000)),
        snapshot_path: manifest
            .snapshot_path
            .as_deref()
            .map(|p| cap(p.trim(), 1024)),
        targets: manifest
            .targets
            .iter()
            .take(32)
            .map(|t| BrowserEditManifestTarget {
                selector: cap(t.selector.trim(), 512),
                short_selector: t.short_selector.as_deref().map(|s| cap(s.trim(), 128)),
                tag: cap(&t.tag.trim().to_ascii_lowercase(), 48),
                test_id: t.test_id.as_deref().map(|s| cap(s.trim(), 128)),
                role: t.role.as_deref().map(|s| cap(s.trim(), 48)),
                frame_url: sanitize_inspect_option(t.frame_url.clone(), MAX_URL_CHARS),
                shadow_host: sanitize_inspect_option(t.shadow_host.clone(), 256),
            })
            .collect(),
        edits: valid_edits,
    };

    let bytes = serde_json::to_vec_pretty(&sanitized)
        .map_err(|e| format!("could not serialize edit manifest: {e}"))?;
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(format!(
            "edit manifest ({} bytes) exceeds the {} KiB limit",
            bytes.len(),
            MAX_MANIFEST_BYTES / 1024
        ));
    }

    let dir = worktree_edits_dir(repo_dir);
    crate::fs_entry::ensure_private_dir(&dir)
        .map_err(|e| format!("worktree browser-edits directory: {e}"))?;

    let now = SystemTime::now();
    prune_expired_edits_in(&dir, now, RETENTION);

    let safe_tab = sanitize_filename_token(tab_id, "pane");
    let millis = now
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let seq = NEXT_MANIFEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!("edit-manifest-{safe_tab}-{millis}-{seq}.json"));

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }

    let mut file = options
        .open(&path)
        .map_err(|e| format!("could not create edit manifest: {e}"))?;
    if let Err(err) = file.write_all(&bytes).and_then(|()| file.flush()) {
        let _ = fs::remove_file(&path);
        return Err(format!("could not write edit manifest: {err}"));
    }
    Ok(path)
}
