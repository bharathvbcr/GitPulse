//! Worktree-scoped Source Map v3 resolver (pure-Rust Base64 VLQ decoder) and
//! live unified Source Diff generator.
//!
//! # Security invariants
//!
//! - All remote source-map fetches are validated through [`super::policy::check_loopback`]
//!   so Design Studio never contacts non-loopback hosts.
//! - Every resolved source file path is canonicalized and verified to stay
//!   strictly inside the user-authorized repository worktree root.
//! - Writing diffs to source files requires explicit `confirmed == true` AND
//!   repository trust (`crate::repository_trust::require`).

use super::journal::JournalEntry;
use super::policy;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// A worktree-relative source location resolved from a dev-server source map or
/// component source attribute.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceLocation {
    /// Worktree-relative POSIX path (e.g. `src/components/Button.svelte`).
    pub file: String,
    /// 1-based line number in the source file.
    pub line: u32,
    /// 1-based column number in the source file.
    pub column: u32,
    /// Original URL or source-map entry before worktree resolution.
    pub source_url: String,
}

/// Preview of a pending source-file change derived from the mutation journal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceFileDiff {
    /// Worktree-relative POSIX path.
    pub file: String,
    /// Number of active journal mutations mapped to this file.
    pub mutation_count: usize,
    /// Unified diff preview (or planned patch summary when exact line replacement
    /// could not be matched automatically).
    pub unified_diff: String,
    /// Updated full file content ready to write upon explicit confirmation.
    #[serde(skip_serializing)]
    pub proposed_content: Option<String>,
    /// Whether this diff can be cleanly applied to disk.
    pub appliable: bool,
}

/// Parsed Source Map v3 document.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceMapV3 {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub source_root: Option<String>,
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default)]
    pub mappings: String,
}

#[derive(Clone, Copy, Debug)]
struct Segment {
    gen_col: i64,
    source_idx: usize,
    orig_line: i64,
    orig_col: i64,
}

impl SourceMapV3 {
    /// Parses a Source Map v3 JSON string.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let map: Self =
            serde_json::from_str(raw).map_err(|e| format!("invalid source map JSON: {e}"))?;
        if map.version != 3 {
            return Err(format!("unsupported source map version: {}", map.version));
        }
        Ok(map)
    }

    /// Resolves a 0-based `(generated_line, generated_column)` to
    /// `(source_path, 1_based_line, 1_based_col)`.
    pub fn resolve(&self, gen_line: u32, gen_col: u32) -> Option<(String, u32, u32)> {
        let mut source_idx: i64 = 0;
        let mut orig_line: i64 = 0;
        let mut orig_col: i64 = 0;

        for (line_idx, line_str) in self.mappings.split(';').enumerate() {
            let mut cur_gen_col: i64 = 0;
            let mut best: Option<Segment> = None;

            for seg in line_str.split(',') {
                if seg.is_empty() {
                    continue;
                }
                let fields = decode_vlq_segment(seg)?;
                if fields.is_empty() {
                    continue;
                }
                cur_gen_col += fields[0];
                if fields.len() >= 4 {
                    source_idx += fields[1];
                    orig_line += fields[2];
                    orig_col += fields[3];
                    if line_idx == gen_line as usize {
                        let s_idx = usize::try_from(source_idx).ok()?;
                        if cur_gen_col <= gen_col as i64 || best.is_none() {
                            best = Some(Segment {
                                gen_col: cur_gen_col,
                                source_idx: s_idx,
                                orig_line,
                                orig_col,
                            });
                        }
                    }
                }
            }

            if line_idx == gen_line as usize {
                let seg = best?;
                let raw_source = self.sources.get(seg.source_idx)?;
                let joined = match self.source_root.as_deref() {
                    Some(root) if !root.is_empty() => {
                        format!("{}/{}", root.trim_end_matches('/'), raw_source.trim_start_matches('/'))
                    }
                    _ => raw_source.clone(),
                };
                let _ = seg.gen_col;
                let line_1 = u32::try_from(seg.orig_line.max(0)).unwrap_or(0) + 1;
                let col_1 = u32::try_from(seg.orig_col.max(0)).unwrap_or(0) + 1;
                return Some((joined, line_1, col_1));
            }
        }
        None
    }
}

fn vlq_digit(ch: u8) -> Option<i64> {
    match ch {
        b'A'..=b'Z' => Some((ch - b'A') as i64),
        b'a'..=b'z' => Some((ch - b'a') as i64 + 26),
        b'0'..=b'9' => Some((ch - b'0') as i64 + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn decode_vlq_segment(segment: &str) -> Option<Vec<i64>> {
    let mut out = Vec::with_capacity(5);
    let bytes = segment.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() {
        let mut result: i64 = 0;
        let mut shift: u32 = 0;
        loop {
            let b = *bytes.get(idx)?;
            idx += 1;
            let digit = vlq_digit(b)?;
            let continuation = (digit & 32) != 0;
            let value = digit & 31;
            if shift > 55 {
                return None;
            }
            result += value << shift;
            shift += 5;
            if !continuation {
                break;
            }
        }
        let negative = (result & 1) == 1;
        let magnitude = result >> 1;
        out.push(if negative { -magnitude } else { magnitude });
    }
    Some(out)
}

/// Extracts `sourceMappingURL=...` from CSS or JS text.
pub fn extract_source_mapping_url(text: &str) -> Option<String> {
    for line in text.lines().rev().take(12) {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("/*# sourceMappingURL=")
            .or_else(|| trimmed.strip_prefix("/*@ sourceMappingURL="))
        {
            let url = rest.trim_end_matches("*/").trim();
            if !url.is_empty() {
                return Some(url.to_owned());
            }
        }
        if let Some(rest) = trimmed
            .strip_prefix("//# sourceMappingURL=")
            .or_else(|| trimmed.strip_prefix("//@ sourceMappingURL="))
        {
            let url = rest.trim();
            if !url.is_empty() {
                return Some(url.to_owned());
            }
        }
    }
    None
}

/// Loads a Source Map v3 either from an inline `data:application/json;base64,...`
/// URL or from a loopback dev-server URL (strictly validated with `policy::check_loopback`).
pub async fn load_source_map(
    base_url: Option<&str>,
    source_map_url: &str,
) -> Result<SourceMapV3, String> {
    let trimmed = source_map_url.trim();
    if let Some(b64_part) = trimmed
        .strip_prefix("data:application/json;base64,")
        .or_else(|| trimmed.strip_prefix("data:application/json;charset=utf-8;base64,"))
    {
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(b64_part.trim())
            .map_err(|e| format!("invalid base64 inline source map: {e}"))?;
        let text = String::from_utf8(decoded)
            .map_err(|e| format!("inline source map is not UTF-8: {e}"))?;
        return SourceMapV3::parse(&text);
    }

    let resolved = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_owned()
    } else if let Some(base) = base_url {
        let base_parsed = policy::check_loopback(base)?;
        base_parsed
            .join(trimmed)
            .map_err(|e| format!("could not resolve source map URL {trimmed:?}: {e}"))?
            .to_string()
    } else {
        return Err(format!("cannot resolve relative source map URL {trimmed:?} without base URL"));
    };

    // Fail closed: never fetch source maps from non-loopback hosts.
    policy::check_loopback(&resolved)?;

    let tls = crate::remote::tunnel::relay_tls_client_config()
        .map_err(|e| format!("could not configure loopback TLS client: {e}"))?;
    let client = reqwest::Client::builder()
        .use_preconfigured_tls(rustls::ClientConfig::clone(&tls))
        .timeout(Duration::from_secs(3))
        .no_proxy()
        .build()
        .map_err(|e| format!("could not build loopback HTTP client: {e}"))?;

    let resp = client
        .get(&resolved)
        .send()
        .await
        .map_err(|e| format!("source map fetch failed ({resolved}): {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "source map fetch returned HTTP {} ({resolved})",
            resp.status()
        ));
    }
    let body = resp
        .text()
        .await
        .map_err(|e| format!("could not read source map body: {e}"))?;
    SourceMapV3::parse(&body)
}

/// Resolves a dev-server source URL or path (such as `/src/App.css`,
/// `webpack:///./src/App.css`, `file:///repo/src/App.css`, or
/// `http://localhost:5173/src/App.css?t=123`) to a canonicalized
/// worktree-relative POSIX path strictly contained inside `worktree_root`.
pub fn resolve_worktree_path(worktree_root: &Path, raw_source: &str) -> Option<String> {
    let canonical_root = std::fs::canonicalize(worktree_root).ok()?;
    let trimmed = raw_source.trim();
    if trimmed.is_empty() {
        return None;
    }

    // Strip query string and fragment (Vite adds `?t=...` / `?direct`).
    let without_query = trimmed
        .split(['?', '#'])
        .next()
        .unwrap_or(trimmed)
        .trim();

    let candidate_rel_or_abs = if let Some(rest) = without_query.strip_prefix("file://") {
        PathBuf::from(rest)
    } else if without_query.starts_with("http://") || without_query.starts_with("https://") {
        let parsed = url::Url::parse(without_query).ok()?;
        let rel = parsed.path().trim_start_matches('/');
        if rel.is_empty() {
            return None;
        }
        canonical_root.join(rel)
    } else if let Some(rest) = without_query
        .strip_prefix("webpack:///")
        .or_else(|| without_query.strip_prefix("vite:///"))
    {
        let rel = rest.trim_start_matches("./").trim_start_matches('/');
        canonical_root.join(rel)
    } else {
        let p = Path::new(without_query);
        if p.is_absolute() {
            // Dev servers like Vite often report `/src/App.css` as web-root relative.
            if p.starts_with(&canonical_root) {
                p.to_path_buf()
            } else {
                let rel = without_query.trim_start_matches('/');
                canonical_root.join(rel)
            }
        } else {
            canonical_root.join(without_query.trim_start_matches("./"))
        }
    };

    let canonical_target = std::fs::canonicalize(&candidate_rel_or_abs).ok()?;
    if !canonical_target.starts_with(&canonical_root) || !canonical_target.is_file() {
        return None;
    }
    let rel = canonical_target.strip_prefix(&canonical_root).ok()?;
    let posix = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/");
    if posix.is_empty() {
        None
    } else {
        Some(posix)
    }
}

/// Builds live unified diff previews for active (non-undone) journal entries
/// that map to files inside `worktree_root`.
pub fn build_source_diffs(worktree_root: &Path, entries: &[JournalEntry]) -> Vec<SourceFileDiff> {
    use std::collections::BTreeMap;

    let mut grouped: BTreeMap<String, Vec<&JournalEntry>> = BTreeMap::new();
    for entry in entries.iter().filter(|e| !e.undone) {
        if let Some(file) = entry.source_file.as_deref() {
            if let Some(valid_rel) = resolve_worktree_path(worktree_root, file) {
                grouped.entry(valid_rel).or_default().push(entry);
            }
        }
    }

    let mut diffs = Vec::new();
    for (rel_path, file_entries) in grouped {
        let full_path = worktree_root.join(&rel_path);
        let Ok(original) = std::fs::read_to_string(&full_path) else {
            continue;
        };
        let mut updated = original.clone();
        let mut applied_any = false;
        let mut fallback_notes = Vec::new();

        for entry in &file_entries {
            match &entry.mutation {
                super::journal::DomMutation::SetCssRuleProperty {
                    property, value, ..
                }
                | super::journal::DomMutation::SetInlineStyle {
                    property, value, ..
                } => {
                    let target_line = entry.source_line.unwrap_or(1).saturating_sub(1) as usize;
                    if let Some(next) =
                        replace_css_property_near_line(&updated, target_line, property, value)
                    {
                        updated = next;
                        applied_any = true;
                    } else {
                        fallback_notes.push(format!(
                            "+ /* {rel_path}:{} */ {property}: {value};",
                            entry.source_line.unwrap_or(1)
                        ));
                    }
                }
                super::journal::DomMutation::SetText { text, .. } => {
                    if let Some(before) = entry.before_value.as_deref() {
                        if !before.is_empty() && updated.contains(before) {
                            updated = updated.replacen(before, text, 1);
                            applied_any = true;
                            continue;
                        }
                    }
                    fallback_notes.push(format!("+ /* text edit */ {text}"));
                }
                super::journal::DomMutation::SetAttribute { name, value, .. } => {
                    if let Some(before) = entry.before_value.as_deref() {
                        let old_attr = format!("{name}=\"{before}\"");
                        let new_attr = match value {
                            Some(v) => format!("{name}=\"{v}\""),
                            None => String::new(),
                        };
                        if updated.contains(&old_attr) {
                            updated = updated.replacen(&old_attr, &new_attr, 1);
                            applied_any = true;
                            continue;
                        }
                    }
                    let val_display = value.as_deref().unwrap_or("<removed>");
                    fallback_notes.push(format!("+ /* attr {name} */ {val_display}"));
                }
            }
        }

        let unified_diff = if applied_any && updated != original {
            format_simple_unified_diff(&rel_path, &original, &updated)
        } else {
            let mut lines = vec![format!("--- a/{rel_path}"), format!("+++ b/{rel_path}")];
            lines.extend(fallback_notes);
            lines.join("\n")
        };

        let appliable = applied_any && updated != original;
        diffs.push(SourceFileDiff {
            file: rel_path,
            mutation_count: file_entries.len(),
            unified_diff,
            proposed_content: if appliable { Some(updated) } else { None },
            appliable,
        });
    }

    diffs
}

/// Replaces `property: ...;` near `hint_line` (0-based) or inserts it into the
/// rule block starting at `hint_line`.
fn replace_css_property_near_line(
    content: &str,
    hint_line: usize,
    property: &str,
    value: &str,
) -> Option<String> {
    let mut lines: Vec<String> = content.lines().map(str::to_owned).collect();
    if lines.is_empty() {
        return None;
    }
    let start = hint_line.min(lines.len().saturating_sub(1));
    let end = (start + 25).min(lines.len());
    let prop_lower = property.trim().to_ascii_lowercase();

    for line in lines.iter_mut().take(end).skip(start) {
        let trimmed = line.trim();
        if let Some((lhs, _)) = trimmed.split_once(':') {
            if lhs.trim().to_ascii_lowercase() == prop_lower {
                let indent: String = line.chars().take_while(|c| c.is_whitespace()).collect();
                *line = format!("{indent}{property}: {value};");
                let mut joined = lines.join("\n");
                if content.ends_with('\n') {
                    joined.push('\n');
                }
                return Some(joined);
            }
        }
        if trimmed.contains('}') {
            break;
        }
    }

    // If not found in the rule block, insert before the closing `}` near `start`.
    for idx in start..end {
        if lines[idx].trim().starts_with('}') {
            let indent = if idx > 0 {
                let prev_ws: String = lines[idx - 1]
                    .chars()
                    .take_while(|c| c.is_whitespace())
                    .collect();
                if prev_ws.is_empty() {
                    "  ".to_owned()
                } else {
                    prev_ws
                }
            } else {
                "  ".to_owned()
            };
            lines.insert(idx, format!("{indent}{property}: {value};"));
            let mut joined = lines.join("\n");
            if content.ends_with('\n') {
                joined.push('\n');
            }
            return Some(joined);
        }
    }

    None
}

fn format_simple_unified_diff(rel_path: &str, original: &str, updated: &str) -> String {
    let old_lines: Vec<&str> = original.lines().collect();
    let new_lines: Vec<&str> = updated.lines().collect();
    let mut out = vec![format!("--- a/{rel_path}"), format!("+++ b/{rel_path}")];

    let max_len = old_lines.len().max(new_lines.len());
    let mut i = 0;
    while i < max_len {
        let o = old_lines.get(i).copied();
        let n = new_lines.get(i).copied();
        if o == n {
            i += 1;
            continue;
        }
        let ctx_start = i.saturating_sub(2);
        let mut hunk_end = i + 1;
        while hunk_end < max_len && old_lines.get(hunk_end) != new_lines.get(hunk_end) {
            hunk_end += 1;
        }
        let ctx_end = (hunk_end + 2).min(max_len);
        out.push(format!(
            "@@ -{},{} +{},{} @@",
            ctx_start + 1,
            ctx_end.saturating_sub(ctx_start),
            ctx_start + 1,
            ctx_end.saturating_sub(ctx_start)
        ));
        for idx in ctx_start..ctx_end {
            let ol = old_lines.get(idx).copied();
            let nl = new_lines.get(idx).copied();
            if ol == nl {
                if let Some(line) = ol {
                    out.push(format!(" {line}"));
                }
            } else {
                if let Some(line) = ol {
                    out.push(format!("-{line}"));
                }
                if let Some(line) = nl {
                    out.push(format!("+{line}"));
                }
            }
        }
        i = ctx_end;
    }
    out.join("\n")
}

/// Applies pending source diffs to disk strictly inside `worktree_root`.
/// Fails closed unless `confirmed == true` AND the repository is trusted.
pub fn apply_source_diffs(
    worktree_root: &Path,
    entries: &[JournalEntry],
    confirmed: bool,
) -> Result<Vec<String>, String> {
    if !confirmed {
        return Err(
            "Applying Design Studio diffs to source files requires explicit user confirmation"
                .into(),
        );
    }
    crate::repository_trust::require(worktree_root)
        .map_err(crate::ipc_error::CommandError::into_message)?;
    let canonical_root = std::fs::canonicalize(worktree_root)
        .map_err(|e| format!("invalid worktree root: {e}"))?;

    let diffs = build_source_diffs(&canonical_root, entries);
    let mut written = Vec::new();
    for diff in diffs {
        let Some(content) = diff.proposed_content else {
            continue;
        };
        let Some(safe_rel) = resolve_worktree_path(&canonical_root, &diff.file) else {
            return Err(format!(
                "refused to write outside authorized worktree: {}",
                diff.file
            ));
        };
        let target = canonical_root.join(&safe_rel);
        std::fs::write(&target, content)
            .map_err(|e| format!("failed to write {safe_rel}: {e}"))?;
        written.push(safe_rel);
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_vlq_and_resolves_source_map_v3() {
        // Generated line 0, col 0 -> source 0, line 2, col 4 (0-based: +0, +0, +2, +4 => AAEI)
        // Generated line 1, col 2 -> source 0, line 5, col 2 (+2, +0, +3, -2 => EAGF)
        let raw = r#"{
            "version": 3,
            "sources": ["src/styles/button.css"],
            "mappings": "AAEI;EAGF"
        }"#;
        let map = SourceMapV3::parse(raw).unwrap();
        assert_eq!(
            map.resolve(0, 0),
            Some(("src/styles/button.css".into(), 3, 5))
        );
        assert_eq!(
            map.resolve(1, 2),
            Some(("src/styles/button.css".into(), 6, 3))
        );
    }

    #[test]
    fn resolves_paths_strictly_inside_worktree_and_rejects_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let src_dir = dir.path().join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        let css_file = src_dir.join("app.css");
        std::fs::write(&css_file, ".btn { color: red; }\n").unwrap();

        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().join("secret.css");
        std::fs::write(&outside_file, "body {}").unwrap();

        assert_eq!(
            resolve_worktree_path(dir.path(), "http://localhost:5173/src/app.css?t=123"),
            Some("src/app.css".into())
        );
        assert_eq!(
            resolve_worktree_path(dir.path(), "webpack:///./src/app.css"),
            Some("src/app.css".into())
        );
        assert_eq!(
            resolve_worktree_path(dir.path(), "/src/app.css"),
            Some("src/app.css".into())
        );
        assert_eq!(
            resolve_worktree_path(dir.path(), &outside_file.to_string_lossy()),
            None
        );
        assert_eq!(
            resolve_worktree_path(dir.path(), "../secret.css"),
            None
        );
    }

    #[test]
    fn apply_source_diffs_requires_explicit_confirmation() {
        let dir = tempfile::tempdir().unwrap();
        let err = apply_source_diffs(dir.path(), &[], false).unwrap_err();
        assert!(err.contains("confirmation"), "{err}");
    }
}
