//! Comment-preserving `.env` parser and formatter.
//!
//! Preserves comments, blank lines, `export ` prefixes, and original line
//! endings when reading, updating, or appending keys.

use std::collections::HashSet;

/// One parsed key-value assignment from a `.env` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedEnvEntry {
    pub key: String,
    pub value: String,
    /// 1-based line number in the file.
    pub line: usize,
    pub is_empty: bool,
}

/// Validates that an environment variable key name is safe to write to a
/// `.env` file without injecting new lines or syntax.
pub fn is_valid_env_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Splits a dotenv file into lines while remembering whether the file uses
/// `\r\n` and whether it ends with a trailing newline.
fn split_lines_preserving_style(content: &str) -> (Vec<&str>, &'static str, bool) {
    let eol = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    if content.is_empty() {
        return (Vec::new(), eol, false);
    }
    let has_trailing_newline = content.ends_with('\n');
    let trimmed = if has_trailing_newline {
        content
            .strip_suffix("\r\n")
            .or_else(|| content.strip_suffix('\n'))
            .unwrap_or(content)
    } else {
        content
    };
    let lines: Vec<&str> = trimmed
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    (lines, eol, has_trailing_newline)
}

/// Parses a single line into `(has_export, key, raw_value)` if it is a
/// key-value assignment. Returns `None` for comments, blank lines, or
/// malformed lines.
fn parse_assignment_line(line: &str) -> Option<(bool, &str, &str)> {
    let stripped = line.strip_prefix('\u{FEFF}').unwrap_or(line).trim_start();
    if stripped.is_empty() || stripped.starts_with('#') {
        return None;
    }
    let (has_export, rest) = if let Some(after) = stripped.strip_prefix("export") {
        if after.starts_with(|c: char| c.is_ascii_whitespace()) {
            (true, after.trim_start())
        } else {
            (false, stripped)
        }
    } else {
        (false, stripped)
    };

    let eq_idx = rest.find('=')?;
    let key = rest[..eq_idx].trim();
    if !is_valid_env_key(key) {
        return None;
    }
    let raw_val = &rest[eq_idx + 1..];
    Some((has_export, key, raw_val))
}

/// Decodes the raw right-hand side of `KEY=...` into its logical value.
fn decode_env_value(raw: &str) -> String {
    let trimmed = raw.trim_start();
    if trimmed.is_empty() {
        return String::new();
    }

    if let Some(after_open) = trimmed.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = after_open.chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                },
                '"' => break,
                other => out.push(other),
            }
        }
        return out;
    }

    if let Some(after_open) = trimmed.strip_prefix('\'') {
        if let Some(close_idx) = after_open.find('\'') {
            return after_open[..close_idx].to_string();
        }
        return after_open.to_string();
    }

    // Unquoted value: strip inline `# comment` when preceded by whitespace.
    let mut prev_ws = false;
    let mut end = trimmed.len();
    for (idx, c) in trimmed.char_indices() {
        if c == '#' && prev_ws {
            end = idx;
            break;
        }
        prev_ws = c.is_ascii_whitespace();
    }
    trimmed[..end].trim_end().to_string()
}

/// Formats a value safely for writing into a `.env` file.
pub fn format_env_value(value: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    let needs_quoting = value.starts_with(|c: char| c.is_ascii_whitespace())
        || value.ends_with(|c: char| c.is_ascii_whitespace())
        || value.contains('#')
        || value.contains('"')
        || value.contains('\'')
        || value.contains('\n')
        || value.contains('\r')
        || value.contains('\t')
        || value.contains(' ');

    if !needs_quoting {
        return value.to_string();
    }

    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Parses all key-value assignments in a `.env` file.
///
/// Duplicate keys are deduplicated with last-definition-wins semantics,
/// preserving the order of first appearance.
pub fn parse_dotenv(content: &str) -> Vec<ParsedEnvEntry> {
    let (lines, _, _) = split_lines_preserving_style(content);
    let mut entries: Vec<ParsedEnvEntry> = Vec::new();
    let mut index_by_key: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();

    for (idx, line) in lines.iter().enumerate() {
        let Some((_, key, raw_val)) = parse_assignment_line(line) else {
            continue;
        };
        let value = decode_env_value(raw_val);
        let is_empty = value.is_empty();
        let entry = ParsedEnvEntry {
            key: key.to_string(),
            value,
            line: idx + 1,
            is_empty,
        };
        if let Some(&existing_idx) = index_by_key.get(key) {
            entries[existing_idx] = entry;
        } else {
            index_by_key.insert(key.to_string(), entries.len());
            entries.push(entry);
        }
    }

    entries
}

/// Updates `key` in place if present (updating the last matching assignment
/// while preserving `export ` prefix, comments, and blank lines), or appends
/// `key=formatted_value` at the end of the file.
pub fn update_key_in_content(content: &str, key: &str, new_value: &str) -> String {
    let (lines, eol, has_trailing_newline) = split_lines_preserving_style(content);
    let mut owned: Vec<String> = lines.into_iter().map(String::from).collect();
    let formatted = format_env_value(new_value);

    // Find the last occurrence of `key` to match dotenv last-wins semantics.
    let mut target: Option<(usize, bool)> = None;
    for (idx, line) in owned.iter().enumerate() {
        if let Some((has_export, k, _)) = parse_assignment_line(line) {
            if k == key {
                target = Some((idx, has_export));
            }
        }
    }

    if let Some((idx, has_export)) = target {
        let prefix = if has_export { "export " } else { "" };
        owned[idx] = format!("{prefix}{key}={formatted}");
    } else {
        owned.push(format!("{key}={formatted}"));
    }

    let mut out = owned.join(eol);
    if has_trailing_newline || content.is_empty() {
        out.push_str(eol);
    }
    out
}

/// Appends empty placeholders (`KEY=`) for each key in `keys` that is not
/// already defined in `content`, preserving all existing lines, comments, and
/// formatting. Returns `(new_content, added_keys)`.
pub fn append_missing_keys(content: &str, keys: &[String]) -> (String, Vec<String>) {
    let (lines, eol, has_trailing_newline) = split_lines_preserving_style(content);
    let mut existing: HashSet<String> = HashSet::new();
    for line in &lines {
        if let Some((_, k, _)) = parse_assignment_line(line) {
            existing.insert(k.to_string());
        }
    }

    let mut owned: Vec<String> = lines.into_iter().map(String::from).collect();
    let mut added: Vec<String> = Vec::new();
    for key in keys {
        if is_valid_env_key(key) && existing.insert(key.clone()) {
            owned.push(format!("{key}="));
            added.push(key.clone());
        }
    }

    if added.is_empty() {
        return (content.to_string(), added);
    }

    let mut out = owned.join(eol);
    if has_trailing_newline || content.is_empty() {
        out.push_str(eol);
    }
    (out, added)
}
