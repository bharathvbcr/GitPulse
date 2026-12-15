//! Backend pre-tokenization for unified PR diffs using `markdev-highlight` + `syntect`.
//!
//! Parses a unified diff into file sections and hunks, runs `crate::syntax::highlight`
//! once per file hunk block in Rust, and maps the resulting UTF-16 spans back onto each
//! diff line so `UnifiedPatchView.svelte` renders syntax-highlighted code in a single IPC
//! call with zero extra frontend round trips.
//!
//! Oversized files or unsupported languages set `highlight_skipped = true` and return
//! empty span lists so the UI falls back cleanly to plain text.

use crate::analyzer::LanguageDetector;
use crate::syntax::{highlight, SyntaxHighlightSpan};
use serde::{Deserialize, Serialize};

/// Per-file byte cap for backend diff syntax pre-tokenization (128 KiB).
pub const MAX_DIFF_HIGHLIGHT_FILE_BYTES: usize = 128 * 1024;
/// Maximum total files highlighted per PR diff response.
pub const MAX_DIFF_HIGHLIGHT_FILES: usize = 200;

/// Compact UTF-16 token span for a single diff line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffHighlightSpan {
    pub start: u32,
    pub end: u32,
    pub kind: String,
}

/// Pre-tokenized spans for one line inside a diff hunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HighlightedDiffLine {
    pub spans: Vec<DiffHighlightSpan>,
}

/// Pre-tokenized spans for one hunk in a diff file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HighlightedDiffHunk {
    pub header: String,
    pub lines: Vec<HighlightedDiffLine>,
}

/// Pre-tokenized syntax highlights for one file in a unified diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HighlightedDiffFile {
    pub path: String,
    pub language: String,
    pub hunks: Vec<HighlightedDiffHunk>,
    pub highlight_skipped: bool,
}

struct ParsedHunk {
    header: String,
    /// `(is_meta, text)` for each line in the hunk.
    lines: Vec<(bool, String)>,
}

struct ParsedFile {
    path: String,
    binary: bool,
    hunks: Vec<ParsedHunk>,
}

/// Parses a unified diff string and computes per-line UTF-16 syntax spans in Rust.
pub fn highlight_unified_patch(patch: &str) -> Vec<HighlightedDiffFile> {
    if patch.is_empty() {
        return Vec::new();
    }
    let parsed_files = parse_patch_for_highlight(patch);
    let mut out = Vec::with_capacity(parsed_files.len());

    for (idx, file) in parsed_files.into_iter().enumerate() {
        let lang = detect_highlight_language(&file.path);
        if idx >= MAX_DIFF_HIGHLIGHT_FILES
            || file.binary
            || file.hunks.is_empty()
            || lang.is_empty()
            || lang == "plaintext"
        {
            out.push(HighlightedDiffFile {
                path: file.path,
                language: lang,
                hunks: file
                    .hunks
                    .into_iter()
                    .map(|h| HighlightedDiffHunk {
                        header: h.header,
                        lines: h
                            .lines
                            .into_iter()
                            .map(|_| HighlightedDiffLine { spans: Vec::new() })
                            .collect(),
                    })
                    .collect(),
                highlight_skipped: idx >= MAX_DIFF_HIGHLIGHT_FILES || file.binary,
            });
            continue;
        }

        let total_code_bytes: usize = file
            .hunks
            .iter()
            .flat_map(|h| h.lines.iter())
            .filter(|(is_meta, _)| !*is_meta)
            .map(|(_, text)| text.len() + 1)
            .sum();

        if total_code_bytes > MAX_DIFF_HIGHLIGHT_FILE_BYTES {
            out.push(HighlightedDiffFile {
                path: file.path,
                language: lang,
                hunks: file
                    .hunks
                    .into_iter()
                    .map(|h| HighlightedDiffHunk {
                        header: h.header,
                        lines: h
                            .lines
                            .into_iter()
                            .map(|_| HighlightedDiffLine { spans: Vec::new() })
                            .collect(),
                    })
                    .collect(),
                highlight_skipped: true,
            });
            continue;
        }

        let mut hunks_out = Vec::with_capacity(file.hunks.len());
        let mut any_skipped = false;

        for hunk in file.hunks {
            let mut code = String::new();
            let mut code_line_indices = Vec::new();
            let mut code_line_utf16_lens = Vec::new();
            for (line_idx, (is_meta, text)) in hunk.lines.iter().enumerate() {
                if !*is_meta {
                    if !code_line_indices.is_empty() {
                        code.push('\n');
                    }
                    code.push_str(text);
                    code_line_indices.push(line_idx);
                    code_line_utf16_lens.push(text.encode_utf16().count() as u32);
                }
            }

            let mut line_spans: Vec<Vec<DiffHighlightSpan>> = vec![Vec::new(); hunk.lines.len()];
            if !code.is_empty() {
                match highlight(&lang, &code) {
                    Ok(doc_spans) => {
                        let per_code_line = slice_spans_per_line(&code_line_utf16_lens, &doc_spans);
                        for (pos, spans) in per_code_line.into_iter().enumerate() {
                            if let Some(&target_idx) = code_line_indices.get(pos) {
                                line_spans[target_idx] = spans;
                            }
                        }
                    }
                    Err(_) => {
                        any_skipped = true;
                    }
                }
            }

            hunks_out.push(HighlightedDiffHunk {
                header: hunk.header,
                lines: line_spans
                    .into_iter()
                    .map(|spans| HighlightedDiffLine { spans })
                    .collect(),
            });
        }

        out.push(HighlightedDiffFile {
            path: file.path,
            language: lang,
            hunks: hunks_out,
            highlight_skipped: any_skipped,
        });
    }

    out
}

fn detect_highlight_language(file_path: &str) -> String {
    let info = LanguageDetector::detect_from_path(file_path);
    let name = info.name.trim().to_ascii_lowercase();
    if !name.is_empty() && name != "plaintext" && name != "text" && name != "unknown" {
        return name;
    }
    file_path
        .rsplit('.')
        .next()
        .filter(|ext| *ext != file_path && ext.len() <= 16)
        .map(|ext| ext.to_ascii_lowercase())
        .unwrap_or_else(|| "plaintext".to_string())
}

fn slice_spans_per_line(
    line_utf16_lens: &[u32],
    spans: &[SyntaxHighlightSpan],
) -> Vec<Vec<DiffHighlightSpan>> {
    let mut per_line: Vec<Vec<DiffHighlightSpan>> = vec![Vec::new(); line_utf16_lens.len()];
    if line_utf16_lens.is_empty() || spans.is_empty() {
        return per_line;
    }

    // Compute (start, end) UTF-16 offset for each line in the `\n`-joined block.
    let mut bounds = Vec::with_capacity(line_utf16_lens.len());
    let mut cursor: u32 = 0;
    for (idx, &len) in line_utf16_lens.iter().enumerate() {
        let end = cursor.saturating_add(len);
        bounds.push((cursor, end));
        cursor = end.saturating_add(if idx + 1 < line_utf16_lens.len() {
            1
        } else {
            0
        });
    }

    for span in spans {
        if span.end <= span.start {
            continue;
        }
        // Binary search for the first line whose end > span.start
        let mut line_idx = bounds.partition_point(|&(_, end)| end <= span.start);
        let mut cur_start = span.start;
        while line_idx < bounds.len() && cur_start < span.end {
            let (line_start, line_end) = bounds[line_idx];
            if cur_start < line_start {
                cur_start = line_start;
            }
            if cur_start < line_end {
                let seg_end = span.end.min(line_end);
                if seg_end > cur_start {
                    per_line[line_idx].push(DiffHighlightSpan {
                        start: cur_start - line_start,
                        end: seg_end - line_start,
                        kind: span.kind.clone(),
                    });
                }
            }
            cur_start = line_end.saturating_add(1);
            line_idx += 1;
        }
    }

    per_line
}

fn strip_prefix_path(raw: &str, prefix: &str) -> String {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed == "/dev/null" {
        return trimmed.to_string();
    }
    trimmed.strip_prefix(prefix).unwrap_or(trimmed).to_string()
}

fn parse_diff_git_path(line: &str) -> Option<String> {
    let rest = line.strip_prefix("diff --git ")?.trim();
    if let Some(b_pos) = rest.find(" b/") {
        return Some(strip_prefix_path(&rest[b_pos + 1..], "b/"));
    }
    let mut parts = rest.split_whitespace();
    let first = parts.next()?;
    let second = parts.next().unwrap_or(first);
    Some(strip_prefix_path(second, "b/"))
}

fn parse_patch_for_highlight(patch: &str) -> Vec<ParsedFile> {
    let mut files: Vec<ParsedFile> = Vec::new();
    let mut current: Option<ParsedFile> = None;
    let mut old_remaining: usize = 0;
    let mut new_remaining: usize = 0;
    let mut in_hunk = false;

    for raw_line in patch.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.starts_with("diff --git ") {
            if let Some(file) = current.take() {
                files.push(file);
            }
            let path = parse_diff_git_path(line).unwrap_or_else(|| "patch".to_string());
            current = Some(ParsedFile {
                path,
                binary: false,
                hunks: Vec::new(),
            });
            in_hunk = false;
            old_remaining = 0;
            new_remaining = 0;
            continue;
        }

        if let Some((old_count, new_count)) = parse_hunk_counts(line) {
            let file = current.get_or_insert_with(|| ParsedFile {
                path: "patch".to_string(),
                binary: false,
                hunks: Vec::new(),
            });
            file.hunks.push(ParsedHunk {
                header: line.to_string(),
                lines: Vec::new(),
            });
            old_remaining = old_count;
            new_remaining = new_count;
            in_hunk = true;
            continue;
        }

        if !in_hunk {
            if let Some(file) = current.as_mut() {
                if line.starts_with("Binary files ") || line == "GIT binary patch" {
                    file.binary = true;
                } else if let Some(to) = line.strip_prefix("rename to ") {
                    file.path = to.trim().to_string();
                } else if let Some(plus_path) = line.strip_prefix("+++ ") {
                    let p = strip_prefix_path(plus_path, "b/");
                    if p != "/dev/null" {
                        file.path = p;
                    }
                }
            } else if let Some(plus_path) = line.strip_prefix("+++ ") {
                let p = strip_prefix_path(plus_path, "b/");
                current = Some(ParsedFile {
                    path: if p == "/dev/null" {
                        "patch".to_string()
                    } else {
                        p
                    },
                    binary: false,
                    hunks: Vec::new(),
                });
            }
            continue;
        }

        if let Some(file) = current.as_mut() {
            if let Some(hunk) = file.hunks.last_mut() {
                if let Some(rest) = line.strip_prefix('+') {
                    hunk.lines.push((false, rest.to_string()));
                    new_remaining = new_remaining.saturating_sub(1);
                } else if let Some(rest) = line.strip_prefix('-') {
                    hunk.lines.push((false, rest.to_string()));
                    old_remaining = old_remaining.saturating_sub(1);
                } else if let Some(rest) = line.strip_prefix(' ') {
                    hunk.lines.push((false, rest.to_string()));
                    old_remaining = old_remaining.saturating_sub(1);
                    new_remaining = new_remaining.saturating_sub(1);
                } else if line.starts_with('\\') {
                    hunk.lines.push((true, line.to_string()));
                } else if line.is_empty() && (old_remaining > 0 || new_remaining > 0) {
                    hunk.lines.push((false, String::new()));
                    old_remaining = old_remaining.saturating_sub(1);
                    new_remaining = new_remaining.saturating_sub(1);
                } else {
                    in_hunk = false;
                }
            }
        }
    }

    if let Some(file) = current.take() {
        files.push(file);
    }

    files
}

fn parse_hunk_counts(line: &str) -> Option<(usize, usize)> {
    let rest = line.strip_prefix("@@ -")?;
    let end = rest.find(" @@")?;
    let spec = &rest[..end];
    let (old_part, new_part) = spec.split_once(" +")?;
    let old_count = old_part
        .split_once(',')
        .map(|(_, c)| c.parse::<usize>().ok())
        .unwrap_or(Some(1))?;
    let new_count = new_part
        .split_once(',')
        .map(|(_, c)| c.parse::<usize>().ok())
        .unwrap_or(Some(1))?;
    Some((old_count, new_count))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_rust_and_yaml_hunks_with_tree_sitter_and_syntect() {
        let patch = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,2 +1,3 @@
 pub fn greet() -> &'static str {
-    \"old\"
+    \"hello\"
 }
diff --git a/config.yml b/config.yml
--- a/config.yml
+++ b/config.yml
@@ -1,1 +1,2 @@
 name: waylode
+enabled: true
";
        let files = highlight_unified_patch(patch);
        assert_eq!(files.len(), 2);

        // Rust file uses MarkDev Tree-sitter fast path
        assert_eq!(files[0].path, "src/lib.rs");
        assert!(!files[0].highlight_skipped);
        assert_eq!(files[0].hunks.len(), 1);
        assert_eq!(files[0].hunks[0].lines.len(), 4);
        assert!(
            !files[0].hunks[0].lines[0].spans.is_empty(),
            "expected Tree-sitter highlight spans for Rust fn line"
        );
        assert!(
            files[0].hunks[0].lines[2]
                .spans
                .iter()
                .any(|s| s.kind == "string"),
            "expected string span on added line"
        );

        // YAML file uses syntect fallback
        assert_eq!(files[1].path, "config.yml");
        assert!(!files[1].highlight_skipped);
        assert_eq!(files[1].hunks[0].lines.len(), 2);
        assert!(
            !files[1].hunks[0].lines[1].spans.is_empty(),
            "expected syntect highlight spans for YAML line"
        );
    }

    #[test]
    fn skips_oversized_file_cleanly_without_error() {
        let big_line = "let x = 1; ".repeat(20_000); // > 128 KiB
        let patch = format!(
            "diff --git a/huge.rs b/huge.rs\n--- a/huge.rs\n+++ b/huge.rs\n@@ -1,1 +1,1 @@\n+{big_line}\n"
        );
        let files = highlight_unified_patch(&patch);
        assert_eq!(files.len(), 1);
        assert!(files[0].highlight_skipped);
        assert!(files[0].hunks[0].lines[0].spans.is_empty());
    }
}
