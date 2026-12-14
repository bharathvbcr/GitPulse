//! Shared pure-Rust Mermaid preprocessor and line/comment frontend.
//!
//! All six diagram parsers consume lines produced by [`preprocess`]:
//! - Leading YAML frontmatter (`--- ... ---`) is stripped before header detection.
//! - Single-line and multiline `%%{init:...}%%` directive blocks are validated
//!   against disallowed active/remote directives and then stripped.
//! - `%%` line comments are stripped outside quoted strings while preserving
//!   `%%` sequences inside `"..."` and `'...'` labels.
//! - Disallowed `click` callbacks are rejected uniformly across all diagram kinds.

use super::MermaidError;

/// Result of preprocessing raw Mermaid source before diagram-specific parsing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreprocessedSource {
    /// Non-empty, comment-stripped, trimmed logical lines (frontmatter and
    /// `%%{...}%%` directives removed).
    pub lines: Vec<String>,
}

/// Preprocesses raw Mermaid source: validates disallowed directives, strips
/// leading YAML frontmatter, removes single-line and multiline `%%{...}%%`
/// directive blocks, and strips `%%` comments outside quoted strings.
pub fn preprocess(source: &str) -> Result<PreprocessedSource, MermaidError> {
    let without_frontmatter = strip_yaml_frontmatter(source);
    let without_directives = strip_and_validate_directives(without_frontmatter)?;

    let mut lines = Vec::new();
    for raw_line in without_directives.lines() {
        let code = strip_comment_preserving_quotes(raw_line).trim();
        if code.is_empty() {
            continue;
        }
        let lower = code.to_ascii_lowercase();
        if lower.starts_with("click ") || lower == "click" {
            return Err(MermaidError::UnsupportedDirective(
                "`click` callbacks and links are not permitted in static SVG export".into(),
            ));
        }
        lines.push(code.to_owned());
    }

    Ok(PreprocessedSource { lines })
}

/// Strips a leading YAML frontmatter block delimited by `---` lines if present.
///
/// If a leading `---` has no closing `---`, returns the input unchanged so the
/// parser reports a clear syntax/header error rather than silently emptying it.
pub fn strip_yaml_frontmatter(source: &str) -> &str {
    // Skip leading UTF-8 BOM and blank lines before checking for `---`.
    let trimmed_bom = source.strip_prefix('\u{feff}').unwrap_or(source);
    let mut offset = 0usize;
    let mut found_open = false;
    let mut after_open = 0usize;

    for line in trimmed_bom.split_inclusive('\n') {
        let content = line.trim();
        if !found_open {
            if content.is_empty() {
                offset += line.len();
                continue;
            }
            if content == "---" {
                found_open = true;
                offset += line.len();
                after_open = offset;
                continue;
            }
            return trimmed_bom;
        } else {
            offset += line.len();
            if content == "---" {
                return &trimmed_bom[offset..];
            }
        }
    }

    // Unclosed frontmatter: leave intact so header detection fails cleanly.
    let _ = after_open;
    trimmed_bom
}

/// Validates and removes single-line and multiline `%%{...}%%` directive blocks
/// outside quoted strings.
fn strip_and_validate_directives(input: &str) -> Result<String, MermaidError> {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0usize;
    let mut in_double = false;
    let mut in_single = false;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            // Reset unclosed quote tracking at line boundaries so a stray
            // apostrophe in prose (e.g. `Don't`) never swallows later directives.
            in_double = false;
            in_single = false;
            out.push('\n');
            i += 1;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
            out.push('"');
            i += 1;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
            out.push('\'');
            i += 1;
            continue;
        }

        if !in_double && !in_single && input[i..].starts_with("%%{") {
            let directive_start = i;
            let rest = &input[i + 3..];
            let Some(rel_end) = rest.find("}%%") else {
                // Check the unclosed directive body for disallowed tokens too.
                validate_directive_body(&input[directive_start..])?;
                return Err(MermaidError::Parse(
                    "unclosed `%%{...}%%` directive block".into(),
                ));
            };
            let directive_end = i + 3 + rel_end + 3;
            let directive_text = &input[directive_start..directive_end];
            validate_directive_body(directive_text)?;
            // Preserve a newline if the directive spanned lines so adjacent
            // statements never fuse onto one line.
            if directive_text.contains('\n') {
                out.push('\n');
            }
            i = directive_end;
            continue;
        }

        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    Ok(out)
}

fn validate_directive_body(directive: &str) -> Result<(), MermaidError> {
    let lower = directive.to_ascii_lowercase();
    if lower.contains("http://")
        || lower.contains("https://")
        || lower.contains("url(")
        || lower.contains("themeurl")
        || lower.contains("javascript:")
        || lower.contains("icon")
    {
        return Err(MermaidError::UnsupportedDirective(
            "remote themes, external icons, and active init directives are not permitted".into(),
        ));
    }
    Ok(())
}

/// Strips a trailing `%% ...` comment from a single line while preserving any
/// `%%` occurring inside `"..."` or `'...'` quoted strings.
pub fn strip_comment_preserving_quotes(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_double = false;
    let mut in_single = false;
    let mut i = 0usize;

    while i < bytes.len() {
        match bytes[i] {
            b'"' if !in_single => {
                in_double = !in_double;
                i += 1;
            }
            b'\'' if !in_double => {
                in_single = !in_single;
                i += 1;
            }
            b'%' if !in_double && !in_single && bytes.get(i + 1) == Some(&b'%') => {
                return &line[..i];
            }
            _ => {
                i += 1;
            }
        }
    }
    line
}

/// Case-insensitive ASCII prefix strip.
pub fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_yaml_frontmatter_before_header() {
        let src =
            "---\ntitle: Architecture\nconfig:\n  theme: neutral\n---\nflowchart TD\n  A --> B";
        let pre = preprocess(src).expect("should preprocess frontmatter");
        assert_eq!(pre.lines, vec!["flowchart TD", "A --> B"]);
    }

    #[test]
    fn strips_multiline_init_directives_and_rejects_disallowed_ones() {
        let safe = "%%{\n  init: {\n    'theme': 'base'\n  }\n}%%\nflowchart LR\n  A --> B";
        let pre = preprocess(safe).expect("safe multiline init should pass");
        assert_eq!(pre.lines, vec!["flowchart LR", "A --> B"]);

        let unsafe_multiline =
            "%%{\n  init: {\n    'themeURL': 'https://evil.example/a.css'\n  }\n}%%\nflowchart LR\n  A --> B";
        assert!(matches!(
            preprocess(unsafe_multiline),
            Err(MermaidError::UnsupportedDirective(_))
        ));
    }

    #[test]
    fn preserves_percent_comment_tokens_inside_quoted_labels() {
        let src = "flowchart TD\n  A[\"100%% ready\"] --> B[\"50%% done\"] %% trailing comment";
        let pre = preprocess(src).expect("quoted %% should survive");
        assert_eq!(
            pre.lines,
            vec!["flowchart TD", "A[\"100%% ready\"] --> B[\"50%% done\"]"]
        );
    }

    #[test]
    fn rejects_click_directives() {
        let src = "flowchart TD\n  A --> B\n  click A \"https://example.com\"";
        assert!(matches!(
            preprocess(src),
            Err(MermaidError::UnsupportedDirective(_))
        ));
    }
}
