//! Pure-Rust declaration scanners for build & CI files (`Makefile` and GitHub Actions workflows).
//!
//! Ungated so `--no-default-features` query builds can compile and test this
//! module alongside `crate::fallback` without linking tree-sitter grammars.

use std::collections::HashSet;

use crate::fallback::{FallbackScan, MAX_FALLBACK_SYMBOLS, MAX_LINE_BYTES};
use crate::model::{ExtractedSymbol, Span, SymbolKind};

const MAKE_DIRECTIVES: &[&str] = &[
    "ifeq", "ifneq", "ifdef", "ifndef", "else", "endif", "include", "-include", "sinclude",
    "override", "export", "unexport", "define", "endef", "vpath", "undefine", "private",
];

fn has_line_continuation(line: &str) -> bool {
    let trailing_backslashes = line.bytes().rev().take_while(|&b| b == b'\\').count();
    trailing_backslashes % 2 == 1
}

fn first_make_token(line: &str) -> &str {
    let end = line
        .find(|c: char| c.is_ascii_whitespace() || c == '(' || c == '#')
        .unwrap_or(line.len());
    &line[..end]
}

fn is_make_define_start(line: &str) -> bool {
    let first = first_make_token(line);
    if first == "define" {
        return true;
    }
    if matches!(first, "override" | "export" | "private") {
        let rest = line[first.len()..].trim_start_matches([' ', '\t']);
        return first_make_token(rest) == "define";
    }
    false
}

fn is_make_endef(line: &str) -> bool {
    let trimmed = line.trim_start_matches([' ', '\t']);
    first_make_token(trimmed) == "endef"
}

fn is_make_directive(line: &str) -> bool {
    MAKE_DIRECTIVES.contains(&first_make_token(line))
}

fn split_make_rule_lhs(line: &str) -> Option<&str> {
    let bytes = line.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'=' | b'#' => return None,
            b':' => {
                if bytes[i..].starts_with(b":::=")
                    || bytes[i..].starts_with(b"::=")
                    || bytes[i..].starts_with(b":=")
                {
                    return None;
                }
                return Some(&line[..i]);
            }
            _ => {}
        }
    }
    None
}

/// GNU Make built-in special targets that declare Make behavior rather than
/// user build targets.
const MAKE_SPECIAL_TARGETS: &[&str] = &[
    ".PHONY",
    ".SUFFIXES",
    ".DEFAULT",
    ".PRECIOUS",
    ".INTERMEDIATE",
    ".NOTINTERMEDIATE",
    ".SECONDARY",
    ".SECONDEXPANSION",
    ".DELETE_ON_ERROR",
    ".IGNORE",
    ".LOW_RESOLUTION_TIME",
    ".SILENT",
    ".EXPORT_ALL_VARIABLES",
    ".NOTPARALLEL",
    ".ONESHELL",
    ".POSIX",
    ".NOEXPORT",
    ".MAKE",
    ".WAIT",
    ".EXTRA_PREREQS",
    ".RECIPEPREFIX",
    ".SHELLFLAGS",
    ".FEATURES",
    ".INCLUDE_DIRS",
    ".VARIABLES",
];

fn is_valid_make_target(target: &str) -> bool {
    if target.is_empty() || target.len() > 128 || MAKE_SPECIAL_TARGETS.contains(&target) {
        return false;
    }
    let mut has_alnum = false;
    for b in target.bytes() {
        if b.is_ascii_alphanumeric() {
            has_alnum = true;
        } else if !matches!(b, b'-' | b'_' | b'.' | b'/' | b'+' | b'@') {
            return false;
        }
    }
    has_alnum
}

/// Recover rule targets from a `Makefile` (or `.mk` / `.mak` include).
pub fn scan_makefile(file_path: &str, source: &str) -> FallbackScan {
    let mut symbols: Vec<ExtractedSymbol> = Vec::new();
    let mut truncated = 0usize;
    let mut skipped_long_lines = 0usize;
    let mut seen: HashSet<(String, usize)> = HashSet::new();

    struct ActiveRule {
        first_sym_idx: usize,
        sym_count: usize,
        end_byte: usize,
    }

    let mut active_rule: Option<ActiveRule> = None;
    let mut in_define = false;
    let mut in_header_continuation = false;
    let mut in_recipe_continuation = false;
    let mut in_skipped_continuation = false;

    let close_active_rule = |active: &mut Option<ActiveRule>, symbols: &mut [ExtractedSymbol]| {
        if let Some(rule) = active.take() {
            for sym in &mut symbols[rule.first_sym_idx..rule.first_sym_idx + rule.sym_count] {
                sym.span.end_byte = rule.end_byte;
            }
        }
    };

    let mut offset = 0usize;
    for raw_line in source.split_inclusive('\n') {
        let line_start = offset;
        offset += raw_line.len();
        let line = raw_line.trim_end_matches(['\n', '\r']);
        let line_end = line_start + line.len();

        if line.len() > MAX_LINE_BYTES {
            skipped_long_lines += 1;
            let cont = has_line_continuation(line);
            if in_define {
                // Skip overly long lines inside define blocks.
            } else if in_header_continuation {
                if let Some(rule) = active_rule.as_mut() {
                    rule.end_byte = line_end;
                }
                in_header_continuation = cont;
            } else if in_recipe_continuation || line.starts_with('\t') {
                if let Some(rule) = active_rule.as_mut() {
                    rule.end_byte = line_end;
                }
                in_recipe_continuation = cont;
            } else {
                close_active_rule(&mut active_rule, &mut symbols);
                in_skipped_continuation = cont;
            }
            continue;
        }

        if in_define {
            if is_make_endef(line) {
                in_define = false;
            }
            continue;
        }

        if in_header_continuation {
            if let Some(rule) = active_rule.as_mut() {
                if !line.trim().is_empty() && !line.trim_start().starts_with('#') {
                    rule.end_byte = line_end;
                }
            }
            in_header_continuation = has_line_continuation(line);
            continue;
        }

        if in_recipe_continuation {
            if let Some(rule) = active_rule.as_mut() {
                rule.end_byte = line_end;
            }
            in_recipe_continuation = has_line_continuation(line);
            continue;
        }

        if in_skipped_continuation {
            in_skipped_continuation = has_line_continuation(line);
            continue;
        }

        if line.starts_with('\t') {
            if let Some(rule) = active_rule.as_mut() {
                rule.end_byte = line_end;
            }
            in_recipe_continuation = has_line_continuation(line);
            continue;
        }

        let trimmed_ws = line.trim_start_matches([' ', '\t']);
        if trimmed_ws.is_empty() || trimmed_ws.starts_with('#') {
            // Blank or comment lines stay transparent inside a recipe without
            // extending the rule span past the last real recipe line.
            if trimmed_ws.starts_with('#') {
                in_skipped_continuation = has_line_continuation(line);
            }
            continue;
        }

        // Non-tab, non-comment, non-blank line: close any previous rule first,
        // then parse directives and rule headers after any leading spaces.
        close_active_rule(&mut active_rule, &mut symbols);

        if is_make_define_start(trimmed_ws) {
            in_define = true;
            continue;
        }

        if is_make_directive(trimmed_ws) {
            in_skipped_continuation = has_line_continuation(line);
            continue;
        }

        let Some(lhs) = split_make_rule_lhs(trimmed_ws) else {
            in_skipped_continuation = has_line_continuation(line);
            continue;
        };

        let first_sym_idx = symbols.len();
        let signature = line.trim().to_string();
        for target in lhs.split_ascii_whitespace() {
            if !is_valid_make_target(target) {
                continue;
            }
            if !seen.insert((target.to_string(), line_start)) {
                continue;
            }
            if symbols.len() >= MAX_FALLBACK_SYMBOLS {
                truncated += 1;
                continue;
            }
            symbols.push(ExtractedSymbol {
                name: target.to_string(),
                qualified_name: format!("{file_path}::{target}"),
                kind: SymbolKind::Function,
                span: Span {
                    start_byte: line_start,
                    end_byte: line_end,
                },
                is_exported: false,
                docstring: None,
                signature: Some(signature.clone()),
                parent_symbol: None,
                body_signature: None,
                declaration_hash: None,
                return_type: None,
                php_namespace: None,
                is_test_scoped: false,
            });
        }

        let sym_count = symbols.len() - first_sym_idx;
        if sym_count > 0 {
            active_rule = Some(ActiveRule {
                first_sym_idx,
                sym_count,
                end_byte: line_end,
            });
            in_header_continuation = has_line_continuation(line);
        } else {
            in_skipped_continuation = has_line_continuation(line);
        }
    }

    close_active_rule(&mut active_rule, &mut symbols);

    FallbackScan {
        symbols,
        references: Vec::new(),
        truncated,
        skipped_long_lines,
        unread_bytes: 0,
        calls: Vec::new(),
        truncated_calls: 0,
    }
}

fn is_yaml_doc_marker(trimmed: &str) -> bool {
    let check = |marker: &str| -> bool {
        let Some(rest) = trimmed.strip_prefix(marker) else {
            return false;
        };
        let rest = rest.trim_start_matches([' ', '\t']);
        rest.is_empty() || rest.starts_with('#')
    };
    check("---") || check("...")
}

fn strip_yaml_sequence_prefixes(mut s: &str) -> &str {
    loop {
        if let Some(rest) = s.strip_prefix("- ") {
            s = rest.trim_start_matches([' ', '\t']);
        } else if let Some(rest) = s.strip_prefix("-\t") {
            s = rest.trim_start_matches([' ', '\t']);
        } else {
            return s;
        }
    }
}

fn parse_yaml_mapping_entry(trimmed: &str) -> Option<(&str, &str)> {
    if let Some(after_open) = trimmed.strip_prefix('\'') {
        let mut idx = 0usize;
        let bytes = after_open.as_bytes();
        while idx < bytes.len() {
            if bytes[idx] == b'\'' {
                if bytes.get(idx + 1) == Some(&b'\'') {
                    idx += 2;
                    continue;
                }
                let key = &after_open[..idx];
                let after_quote = after_open[idx + 1..].trim_start_matches([' ', '\t']);
                let after_colon = after_quote.strip_prefix(':')?;
                if after_colon.is_empty()
                    || after_colon.starts_with(|c: char| c.is_ascii_whitespace() || c == '#')
                {
                    return Some((key, after_colon));
                }
                return None;
            }
            idx += 1;
        }
        return None;
    }

    if let Some(after_open) = trimmed.strip_prefix('"') {
        let mut idx = 0usize;
        let bytes = after_open.as_bytes();
        while idx < bytes.len() {
            if bytes[idx] == b'\\' {
                idx += 2;
                continue;
            }
            if bytes[idx] == b'"' {
                let key = &after_open[..idx];
                let after_quote = after_open[idx + 1..].trim_start_matches([' ', '\t']);
                let after_colon = after_quote.strip_prefix(':')?;
                if after_colon.is_empty()
                    || after_colon.starts_with(|c: char| c.is_ascii_whitespace() || c == '#')
                {
                    return Some((key, after_colon));
                }
                return None;
            }
            idx += 1;
        }
        return None;
    }

    // Unquoted mapping key: `key:` followed by whitespace, `#`, or end of line.
    let bytes = trimmed.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'#' {
            return None;
        }
        if b == b':' {
            let after_colon = &trimmed[i + 1..];
            if after_colon.is_empty()
                || after_colon.starts_with(|c: char| c.is_ascii_whitespace() || c == '#')
            {
                let key = trimmed[..i].trim_end_matches([' ', '\t']);
                return Some((key, after_colon));
            }
        }
    }
    None
}

fn is_valid_job_id(key: &str) -> bool {
    let mut bytes = key.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_block_scalar_indicator(token: &str) -> bool {
    let mut chars = token.chars();
    let Some(style) = chars.next() else {
        return false;
    };
    if !matches!(style, '|' | '>') {
        return false;
    }
    let mut seen_chomp = false;
    let mut seen_indent = false;
    for ch in chars {
        match ch {
            '+' | '-' if !seen_chomp => seen_chomp = true,
            '1'..='9' if !seen_indent => seen_indent = true,
            _ => return false,
        }
    }
    true
}

fn opens_block_scalar(trimmed: &str) -> bool {
    let candidate = strip_yaml_sequence_prefixes(trimmed);
    let Some((_, after_colon)) = parse_yaml_mapping_entry(candidate) else {
        return false;
    };
    let val = after_colon.trim_start_matches([' ', '\t']);
    if val.is_empty() || val.starts_with('#') {
        return false;
    }
    let token_end = val
        .find(|c: char| c.is_ascii_whitespace() || c == '#')
        .unwrap_or(val.len());
    let token = &val[..token_end];
    if !is_block_scalar_indicator(token) {
        return false;
    }
    let trailing = val[token_end..].trim_start_matches([' ', '\t']);
    trailing.is_empty() || trailing.starts_with('#')
}

fn parse_yaml_scalar_value(raw: &str) -> Option<String> {
    let val = raw.trim_start_matches([' ', '\t']);
    if val.is_empty() || val.starts_with('#') {
        return None;
    }
    if let Some(after_open) = val.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = after_open.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                if let Some(escaped) = chars.next() {
                    out.push(escaped);
                }
                continue;
            }
            if ch == '"' {
                let trimmed = out.trim();
                return (!trimmed.is_empty()).then(|| trimmed.to_string());
            }
            out.push(ch);
        }
        return None;
    }
    if let Some(after_open) = val.strip_prefix('\'') {
        let mut out = String::new();
        let mut chars = after_open.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\'' {
                if chars.peek() == Some(&'\'') {
                    chars.next();
                    out.push('\'');
                    continue;
                }
                let trimmed = out.trim();
                return (!trimmed.is_empty()).then(|| trimmed.to_string());
            }
            out.push(ch);
        }
        return None;
    }
    // Unquoted scalar: strip trailing `# comment` preceded by whitespace.
    let mut cut = val.len();
    for (idx, ch) in val.char_indices() {
        if ch == '#' && idx > 0 && val[..idx].ends_with(|c: char| c.is_ascii_whitespace()) {
            cut = idx;
            break;
        }
    }
    let cleaned = val[..cut].trim();
    if cleaned.is_empty() || is_block_scalar_indicator(cleaned) {
        return None;
    }
    Some(cleaned.to_string())
}

/// Advance past a quoted YAML scalar inside a flow collection, returning the
/// unquoted text and the byte index immediately after the closing quote.
fn parse_flow_quoted_token(s: &str, quote: u8) -> Option<(String, usize)> {
    let bytes = s.as_bytes();
    if bytes.first() != Some(&quote) {
        return None;
    }
    if quote == b'"' {
        let mut out = String::new();
        let mut chars = s[1..].char_indices();
        while let Some((rel, ch)) = chars.next() {
            if ch == '\\' {
                if let Some((_, escaped)) = chars.next() {
                    out.push(escaped);
                }
                continue;
            }
            if ch == '"' {
                return Some((out, 1 + rel + 1));
            }
            out.push(ch);
        }
        return None;
    }
    let mut out = String::new();
    let mut chars = s[1..].char_indices().peekable();
    while let Some((rel, ch)) = chars.next() {
        if ch == '\'' {
            if let Some(&(_, '\'')) = chars.peek() {
                chars.next();
                out.push('\'');
                continue;
            }
            return Some((out, 1 + rel + 1));
        }
        out.push(ch);
    }
    None
}

/// Skip whitespace and `# ...` line comments inside a YAML flow collection.
fn skip_flow_ws_and_comments(s: &str, mut pos: usize) -> usize {
    let bytes = s.as_bytes();
    while pos < bytes.len() {
        match bytes[pos] {
            b' ' | b'\t' | b'\r' | b'\n' => pos += 1,
            b'#' => {
                while pos < bytes.len() && bytes[pos] != b'\n' {
                    pos += 1;
                }
            }
            _ => break,
        }
    }
    pos
}

/// Extract an optional top-level `name:` scalar from a flow job value `{ ... }`.
fn extract_flow_job_display_name(value_slice: &str) -> Option<String> {
    let trimmed = value_slice.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let mut pos = 1usize;
    loop {
        pos = skip_flow_ws_and_comments(trimmed, pos);
        if pos >= bytes.len() || bytes[pos] == b'}' {
            return None;
        }
        let (key, next_pos) = if bytes[pos] == b'"' || bytes[pos] == b'\'' {
            let (k, consumed) = parse_flow_quoted_token(&trimmed[pos..], bytes[pos])?;
            (k, pos + consumed)
        } else {
            let start = pos;
            while pos < bytes.len()
                && !matches!(
                    bytes[pos],
                    b':' | b',' | b'}' | b'{' | b'[' | b']' | b'\n' | b'\r'
                )
            {
                pos += 1;
            }
            (trimmed[start..pos].trim().to_string(), pos)
        };
        pos = skip_flow_ws_and_comments(trimmed, next_pos);
        if pos >= bytes.len() || bytes[pos] != b':' {
            return None;
        }
        pos = skip_flow_ws_and_comments(trimmed, pos + 1);
        let val_start = pos;
        let mut depth = 0usize;
        while pos < bytes.len() {
            match bytes[pos] {
                b'"' | b'\'' => {
                    if let Some((_, consumed)) =
                        parse_flow_quoted_token(&trimmed[pos..], bytes[pos])
                    {
                        pos += consumed;
                    } else {
                        return None;
                    }
                }
                b'{' | b'[' => {
                    depth += 1;
                    pos += 1;
                }
                b'}' | b']' => {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                    pos += 1;
                }
                b',' if depth == 0 => break,
                b'#' if pos > val_start
                    && matches!(bytes[pos - 1], b' ' | b'\t' | b'\r' | b'\n') =>
                {
                    while pos < bytes.len() && bytes[pos] != b'\n' {
                        pos += 1;
                    }
                }
                _ => pos += 1,
            }
        }
        if key == "name" {
            let raw_val = trimmed[val_start..pos].trim();
            if let Some(name) = parse_yaml_scalar_value(raw_val) {
                return Some(name);
            }
        }
        if pos < bytes.len() && bytes[pos] == b',' {
            pos += 1;
        }
    }
}

/// Scan a YAML flow-style `jobs: { ... }` mapping starting at `open_brace_byte`
/// in `source`. Returns the byte offset immediately after the matching `}` (or
/// `source.len()` if unclosed) so the line loop can skip past it.
fn scan_flow_jobs(
    file_path: &str,
    source: &str,
    open_brace_byte: usize,
    symbols: &mut Vec<ExtractedSymbol>,
    seen: &mut HashSet<(String, usize)>,
    truncated: &mut usize,
) -> usize {
    let bytes = source.as_bytes();
    if bytes.get(open_brace_byte) != Some(&b'{') {
        return open_brace_byte;
    }
    let mut pos = open_brace_byte + 1;
    while pos < bytes.len() {
        pos = skip_flow_ws_and_comments(source, pos);
        if pos >= bytes.len() {
            return source.len();
        }
        if bytes[pos] == b'}' {
            return pos + 1;
        }
        if bytes[pos] == b',' {
            pos += 1;
            continue;
        }
        let key_start = pos;
        let (key, after_key) = if bytes[pos] == b'"' || bytes[pos] == b'\'' {
            let Some((k, consumed)) = parse_flow_quoted_token(&source[pos..], bytes[pos]) else {
                return source.len();
            };
            (k, pos + consumed)
        } else {
            let mut end = pos;
            while end < bytes.len()
                && !matches!(
                    bytes[end],
                    b':' | b',' | b'}' | b'{' | b'[' | b']' | b'\n' | b'\r'
                )
            {
                end += 1;
            }
            (source[pos..end].trim().to_string(), end)
        };
        pos = skip_flow_ws_and_comments(source, after_key);
        if pos >= bytes.len() || bytes[pos] != b':' {
            // Malformed entry; advance past closing brace or comma at depth 0.
            while pos < bytes.len() && !matches!(bytes[pos], b',' | b'}') {
                pos += 1;
            }
            continue;
        }
        pos = skip_flow_ws_and_comments(source, pos + 1);
        let val_start = pos;
        let mut depth = 0usize;
        while pos < bytes.len() {
            match bytes[pos] {
                b'"' | b'\'' => {
                    if let Some((_, consumed)) = parse_flow_quoted_token(&source[pos..], bytes[pos])
                    {
                        pos += consumed;
                    } else {
                        pos = source.len();
                        break;
                    }
                }
                b'{' | b'[' => {
                    depth += 1;
                    pos += 1;
                }
                b'}' | b']' => {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                    pos += 1;
                }
                b',' if depth == 0 => break,
                b'#' if pos > val_start
                    && matches!(bytes[pos - 1], b' ' | b'\t' | b'\r' | b'\n') =>
                {
                    while pos < bytes.len() && bytes[pos] != b'\n' {
                        pos += 1;
                    }
                }
                _ => pos += 1,
            }
        }
        let raw_val = &source[val_start..pos];
        let trimmed_end = val_start + raw_val.trim_end().len();
        if is_valid_job_id(&key) && seen.insert((key.clone(), key_start)) {
            if symbols.len() >= MAX_FALLBACK_SYMBOLS {
                *truncated += 1;
            } else {
                let display_name = extract_flow_job_display_name(raw_val);
                let signature = match display_name {
                    Some(name) => format!("job {key}: {name}"),
                    None => format!("job {key}"),
                };
                symbols.push(ExtractedSymbol {
                    name: key.clone(),
                    qualified_name: format!("{file_path}::{key}"),
                    kind: SymbolKind::Function,
                    span: Span {
                        start_byte: key_start,
                        end_byte: trimmed_end.max(after_key),
                    },
                    is_exported: false,
                    docstring: None,
                    signature: Some(signature),
                    parent_symbol: None,
                    body_signature: None,
                    declaration_hash: None,
                    return_type: None,
                    php_namespace: None,
                    is_test_scoped: false,
                });
            }
        }
        if pos < bytes.len() && bytes[pos] == b',' {
            pos += 1;
        }
    }
    source.len()
}

/// Recover job definitions from a `.github/workflows/*.yml` or `.yaml` file.
pub fn scan_github_workflow(file_path: &str, source: &str) -> FallbackScan {
    struct ActiveJob {
        id: String,
        start_byte: usize,
        end_byte: usize,
        display_name: Option<String>,
        field_indent: Option<usize>,
    }

    let mut symbols: Vec<ExtractedSymbol> = Vec::new();
    let mut truncated = 0usize;
    let mut skipped_long_lines = 0usize;
    let mut seen: HashSet<(String, usize)> = HashSet::new();

    let mut in_jobs = false;
    let mut job_indent: Option<usize> = None;
    let mut block_scalar_indent: Option<usize> = None;
    let mut active_job: Option<ActiveJob> = None;
    let mut skip_until_byte = 0usize;

    let flush_job = |active: &mut Option<ActiveJob>,
                     symbols: &mut Vec<ExtractedSymbol>,
                     seen: &mut HashSet<(String, usize)>,
                     truncated: &mut usize| {
        let Some(job) = active.take() else {
            return;
        };
        if !seen.insert((job.id.clone(), job.start_byte)) {
            return;
        }
        if symbols.len() >= MAX_FALLBACK_SYMBOLS {
            *truncated += 1;
            return;
        }
        let signature = match job.display_name {
            Some(name) => format!("job {}: {name}", job.id),
            None => format!("job {}", job.id),
        };
        symbols.push(ExtractedSymbol {
            name: job.id.clone(),
            qualified_name: format!("{file_path}::{}", job.id),
            kind: SymbolKind::Function,
            span: Span {
                start_byte: job.start_byte,
                end_byte: job.end_byte,
            },
            is_exported: false,
            docstring: None,
            signature: Some(signature),
            parent_symbol: None,
            body_signature: None,
            declaration_hash: None,
            return_type: None,
            php_namespace: None,
            is_test_scoped: false,
        });
    };

    let mut offset = 0usize;
    for raw_line in source.split_inclusive('\n') {
        let line_start = offset;
        offset += raw_line.len();
        if line_start < skip_until_byte {
            continue;
        }
        let line = raw_line.trim_end_matches(['\n', '\r']);
        let line_end = line_start + line.len();

        if line.len() > MAX_LINE_BYTES {
            skipped_long_lines += 1;
            continue;
        }

        let indent = line.bytes().take_while(|&b| b == b' ').count();
        let trimmed = &line[indent..];

        if let Some(scalar_indent) = block_scalar_indent {
            if trimmed.trim().is_empty() {
                continue;
            }
            if indent > scalar_indent {
                if in_jobs {
                    if let Some(job) = active_job.as_mut() {
                        job.end_byte = line_end;
                    }
                }
                continue;
            }
            block_scalar_indent = None;
        }

        if trimmed.trim().is_empty() || trimmed.starts_with('#') {
            continue;
        }

        if indent == 0 {
            if is_yaml_doc_marker(trimmed) {
                continue;
            }
            flush_job(&mut active_job, &mut symbols, &mut seen, &mut truncated);
            job_indent = None;
            if let Some((key, after_colon)) = parse_yaml_mapping_entry(trimmed) {
                if key == "jobs" {
                    let after_ws = after_colon.trim_start_matches([' ', '\t']);
                    if after_ws.starts_with('{') {
                        let brace_byte = after_ws.as_ptr() as usize - source.as_ptr() as usize;
                        skip_until_byte = scan_flow_jobs(
                            file_path,
                            source,
                            brace_byte,
                            &mut symbols,
                            &mut seen,
                            &mut truncated,
                        );
                        in_jobs = false;
                        continue;
                    }
                    in_jobs = true;
                } else {
                    in_jobs = false;
                }
            } else {
                in_jobs = false;
            }
            if opens_block_scalar(trimmed) {
                block_scalar_indent = Some(indent);
            }
            continue;
        }

        if !in_jobs {
            if opens_block_scalar(trimmed) {
                block_scalar_indent = Some(indent);
            }
            continue;
        }

        if job_indent.is_none() && trimmed.starts_with('{') {
            let brace_byte = line_start + indent;
            skip_until_byte = scan_flow_jobs(
                file_path,
                source,
                brace_byte,
                &mut symbols,
                &mut seen,
                &mut truncated,
            );
            in_jobs = false;
            continue;
        }

        let expected_indent = match job_indent {
            Some(i) => i,
            None => {
                job_indent = Some(indent);
                indent
            }
        };

        if indent == expected_indent {
            let is_sequence =
                trimmed == "-" || trimmed.starts_with("- ") || trimmed.starts_with("-\t");
            if is_sequence {
                if let Some(job) = active_job.as_mut() {
                    job.end_byte = line_end;
                }
                if opens_block_scalar(trimmed) {
                    block_scalar_indent = Some(indent);
                }
                continue;
            }
            if let Some((key, _)) = parse_yaml_mapping_entry(trimmed) {
                if is_valid_job_id(key) {
                    flush_job(&mut active_job, &mut symbols, &mut seen, &mut truncated);
                    active_job = Some(ActiveJob {
                        id: key.to_string(),
                        start_byte: line_start,
                        end_byte: line_end,
                        display_name: None,
                        field_indent: None,
                    });
                }
            }
            if opens_block_scalar(trimmed) {
                block_scalar_indent = Some(indent);
            }
            continue;
        }

        if indent > expected_indent {
            if let Some(job) = active_job.as_mut() {
                job.end_byte = line_end;
                let is_sequence =
                    trimmed == "-" || trimmed.starts_with("- ") || trimmed.starts_with("-\t");
                if !is_sequence {
                    let field_indent = match job.field_indent {
                        Some(fi) => fi,
                        None => {
                            job.field_indent = Some(indent);
                            indent
                        }
                    };
                    if indent == field_indent {
                        if let Some((key, after_colon)) = parse_yaml_mapping_entry(trimmed) {
                            if key == "name" && job.display_name.is_none() {
                                job.display_name = parse_yaml_scalar_value(after_colon);
                            }
                        }
                    }
                }
            }
            if opens_block_scalar(trimmed) {
                block_scalar_indent = Some(indent);
            }
            continue;
        }

        // indent < expected_indent while still > 0 (unexpected structure under `jobs:`)
        flush_job(&mut active_job, &mut symbols, &mut seen, &mut truncated);
        if opens_block_scalar(trimmed) {
            block_scalar_indent = Some(indent);
        }
    }

    flush_job(&mut active_job, &mut symbols, &mut seen, &mut truncated);

    FallbackScan {
        symbols,
        references: Vec::new(),
        truncated,
        skipped_long_lines,
        unread_bytes: 0,
        calls: Vec::new(),
        truncated_calls: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makefile_extracts_targets_and_multi_targets_with_recipe_spans() {
        let src = "\
.PHONY: all build test clean
CC := gcc
CFLAGS = -Wall:extra
FOO ?= a:b
BAR += c:d
BAZ != echo x:y
GARP ::= z:w
IMMEDIATE :::= q:r

ifeq ($(OS),Windows_NT)
  WIN_ONLY := 1
endif

define HELPER_MACRO
fake_target:
\techo not a target
endef

build: main.o
\t$(CC) $(CFLAGS) -o app main.o

\techo done

# comment before next rule
lint test: build
\t./run-tests.sh

bench-crossover:
\tcargo bench
";
        let scan = scan_makefile("Makefile", src);
        let names: Vec<&str> = scan.symbols.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["build", "lint", "test", "bench-crossover"]);

        let build = &scan.symbols[0];
        assert_eq!(build.kind, SymbolKind::Function);
        assert_eq!(build.qualified_name, "Makefile::build");
        assert!(!build.is_exported);
        assert_eq!(build.signature.as_deref(), Some("build: main.o"));
        let build_slice = &src[build.span.start_byte..build.span.end_byte];
        assert_eq!(
            build_slice,
            "build: main.o\n\t$(CC) $(CFLAGS) -o app main.o\n\n\techo done"
        );

        let lint = &scan.symbols[1];
        let test = &scan.symbols[2];
        assert_eq!(
            (lint.span.start_byte, lint.span.end_byte),
            (test.span.start_byte, test.span.end_byte)
        );
        assert_eq!(
            &src[lint.span.start_byte..lint.span.end_byte],
            "lint test: build\n\t./run-tests.sh"
        );
        assert_eq!(lint.signature.as_deref(), Some("lint test: build"));

        let bench = &scan.symbols[3];
        assert_eq!(bench.qualified_name, "Makefile::bench-crossover");
        assert_eq!(
            &src[bench.span.start_byte..bench.span.end_byte],
            "bench-crossover:\n\tcargo bench"
        );
    }

    #[test]
    fn makefile_skips_pattern_rules_variables_and_continuations() {
        let src = "\
SRCS = a.c \\
not_a_target: foo

%.o: %.c
\t$(CC) -c $< -o $@

$(BIN): $(OBJS)
\t$(CC) -o $@ $^

# comment \\
also_not_a_target: bar

---: nope

all: dep1 \\
  dep2
\techo ok
";
        let scan = scan_makefile("rules.mk", src);
        let names: Vec<&str> = scan.symbols.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["all"]);
        assert_eq!(
            &src[scan.symbols[0].span.start_byte..scan.symbols[0].span.end_byte],
            "all: dep1 \\\n  dep2\n\techo ok"
        );
    }

    #[test]
    fn makefile_respects_line_and_symbol_limits() {
        let long_line = format!("target: {}\n", "x".repeat(MAX_LINE_BYTES + 10));
        let scan_long = scan_makefile("Makefile", &long_line);
        assert!(scan_long.symbols.is_empty());
        assert_eq!(scan_long.skipped_long_lines, 1);

        let mut many = String::new();
        for i in 0..(MAX_FALLBACK_SYMBOLS + 15) {
            many.push_str(&format!("t{i}:\n"));
        }
        let scan_many = scan_makefile("Makefile", &many);
        assert_eq!(scan_many.symbols.len(), MAX_FALLBACK_SYMBOLS);
        assert_eq!(scan_many.truncated, 15);
    }

    #[test]
    fn workflow_extracts_jobs_and_ignores_block_scalars() {
        let src = "\
---
name: CI
on: [push]

jobs:
  walkthrough:
    name: \"Walkthrough Suite\"
    runs-on: ubuntu-latest
    steps:
      - name: Run script
        run: |2-
          echo \"jobs:\"
          fake_job:
            runs-on: ubuntu-latest
          cat <<'EOF'
          another_fake:
          EOF

  test-unit:
    needs: walkthrough
    runs-on: ubuntu-latest
    steps:
      - run: cargo test

# trailing comment
permissions: read-all
";
        let scan = scan_github_workflow(".github/workflows/ci.yml", src);
        let names: Vec<&str> = scan.symbols.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["walkthrough", "test-unit"]);

        let walk = &scan.symbols[0];
        assert_eq!(walk.kind, SymbolKind::Function);
        assert_eq!(walk.qualified_name, ".github/workflows/ci.yml::walkthrough");
        assert!(!walk.is_exported);
        assert_eq!(
            walk.signature.as_deref(),
            Some("job walkthrough: Walkthrough Suite")
        );
        let walk_slice = &src[walk.span.start_byte..walk.span.end_byte];
        assert!(walk_slice.starts_with("  walkthrough:"));
        assert!(walk_slice.ends_with("          EOF"));

        let test_unit = &scan.symbols[1];
        assert_eq!(test_unit.signature.as_deref(), Some("job test-unit"));
        assert_eq!(
            &src[test_unit.span.start_byte..test_unit.span.end_byte],
            "  test-unit:\n    needs: walkthrough\n    runs-on: ubuntu-latest\n    steps:\n      - run: cargo test"
        );
    }

    #[test]
    fn workflow_handles_quoted_job_keys_and_ignores_nested_names() {
        let src = "\
jobs:
  'build_1':
    container:
      name: container-name
    steps:
      - name: step-name
        run: echo hi
  \"deploy-prod\":
    name: 'Deploy Prod' # inline comment
    runs-on: ubuntu-latest
";
        let scan = scan_github_workflow(".github/workflows/deploy.yaml", src);
        assert_eq!(scan.symbols.len(), 2);
        assert_eq!(scan.symbols[0].name, "build_1");
        assert_eq!(scan.symbols[0].signature.as_deref(), Some("job build_1"));
        assert_eq!(scan.symbols[1].name, "deploy-prod");
        assert_eq!(
            scan.symbols[1].signature.as_deref(),
            Some("job deploy-prod: Deploy Prod")
        );
    }

    #[test]
    fn makefile_extracts_custom_dot_prefixed_and_space_indented_targets() {
        let src = "\
.PHONY: .venv .stamp
.DELETE_ON_ERROR:

.venv: requirements.txt
\tpython3 -m venv .venv

  ifeq ($(CI),1)
    .stamp indented-build: .venv
\t@touch .stamp
  endif
";
        let scan = scan_makefile("Makefile", src);
        let names: Vec<&str> = scan.symbols.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec![".venv", ".stamp", "indented-build"]);
        assert_eq!(
            &src[scan.symbols[0].span.start_byte..scan.symbols[0].span.end_byte],
            ".venv: requirements.txt\n\tpython3 -m venv .venv"
        );
        assert_eq!(
            &src[scan.symbols[1].span.start_byte..scan.symbols[1].span.end_byte],
            "    .stamp indented-build: .venv\n\t@touch .stamp"
        );
    }

    #[test]
    fn workflow_extracts_job_name_after_steps_and_flow_style_jobs() {
        let after_steps = "\
jobs:
  verify:
    runs-on: ubuntu-latest
    steps:
      - name: Checkout
        uses: actions/checkout@v4
    name: \"Verify After Steps\"
";
        let scan_after = scan_github_workflow(".github/workflows/after.yml", after_steps);
        assert_eq!(scan_after.symbols.len(), 1);
        assert_eq!(scan_after.symbols[0].name, "verify");
        assert_eq!(
            scan_after.symbols[0].signature.as_deref(),
            Some("job verify: Verify After Steps")
        );

        let inline_flow = "\
name: Flow CI
jobs: { build: { name: \"Build Flow\", runs-on: ubuntu-latest, steps: [{ run: \"echo a:b,c}\" }] }, 'lint-job': { runs-on: ubuntu-latest } }
";
        let scan_inline = scan_github_workflow(".github/workflows/flow.yml", inline_flow);
        let inline_names: Vec<&str> = scan_inline
            .symbols
            .iter()
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(inline_names, vec!["build", "lint-job"]);
        assert_eq!(
            scan_inline.symbols[0].signature.as_deref(),
            Some("job build: Build Flow")
        );
        assert_eq!(
            scan_inline.symbols[1].signature.as_deref(),
            Some("job lint-job")
        );

        let multiline_flow = "\
jobs:
  {
    # comment inside flow jobs
    alpha: {
      runs-on: ubuntu-latest,
      name: 'Alpha Job',
    },
    beta: { runs-on: ubuntu-latest }
  }
";
        let scan_multi = scan_github_workflow(".github/workflows/multi.yml", multiline_flow);
        let multi_names: Vec<&str> = scan_multi.symbols.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(multi_names, vec!["alpha", "beta"]);
        assert_eq!(
            scan_multi.symbols[0].signature.as_deref(),
            Some("job alpha: Alpha Job")
        );
    }
}
