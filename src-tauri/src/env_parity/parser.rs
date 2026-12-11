//! Comment-preserving dotenv parser and serializer.
//!
//! Preserves comments, blank lines, `export ` prefixes, whitespace around `=`,
//! quoting style, inline comments, and original line endings when updating
//! values or appending missing template keys.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    Crlf,
}

impl LineEnding {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::Crlf => "\r\n",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuoteStyle {
    None,
    Single,
    Double,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DotenvEntry {
    pub line_number: u32,
    pub leading_ws: String,
    pub has_export: bool,
    pub key: String,
    pub around_eq: String,
    pub quote: QuoteStyle,
    /// Original raw line kept verbatim until this entry is modified.
    pub original_line: String,
    /// Decoded plaintext value (never serialized in scan reports).
    pub decoded_value: String,
    /// Optional trailing inline comment including its leading whitespace (e.g. ` # note`).
    pub inline_comment: Option<String>,
    /// True once `set_entry_value` has mutated this entry.
    pub dirty: bool,
}

impl DotenvEntry {
    pub fn is_empty(&self) -> bool {
        self.decoded_value.trim().is_empty()
    }

    pub fn render(&self) -> String {
        if !self.dirty {
            return self.original_line.clone();
        }
        let export_prefix = if self.has_export { "export " } else { "" };
        let formatted_val = format_value(&self.decoded_value, self.quote);
        let comment = self.inline_comment.as_deref().unwrap_or("");
        format!(
            "{}{}{}{}{}{}",
            self.leading_ws, export_prefix, self.key, self.around_eq, formatted_val, comment
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DotenvLine {
    Blank(String),
    Comment(String),
    Entry(DotenvEntry),
    Malformed {
        line_number: u32,
        raw: String,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DotenvDocument {
    pub lines: Vec<DotenvLine>,
    pub eol: LineEnding,
    pub trailing_newline: bool,
}

impl DotenvDocument {
    /// Parses dotenv content into a lossless, comment-preserving representation.
    pub fn parse(content: &str) -> Self {
        let eol = if content.contains("\r\n") {
            LineEnding::Crlf
        } else {
            LineEnding::Lf
        };
        let trailing_newline = content.ends_with('\n');
        let mut lines = Vec::new();

        if !content.is_empty() {
            // Strip a single trailing newline before splitting so we don't invent
            // an extra blank line at EOF.
            let body = if let Some(stripped) = content.strip_suffix("\r\n") {
                stripped
            } else if let Some(stripped) = content.strip_suffix('\n') {
                stripped
            } else {
                content
            };

            for (idx, raw_line) in body.split('\n').enumerate() {
                let line_number = (idx + 1) as u32;
                let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
                lines.push(parse_line(line, line_number));
            }
        }

        Self {
            lines,
            eol,
            trailing_newline,
        }
    }

    /// Returns an ordered list of unique keys (in first-seen order), with each
    /// key mapped to its last occurrence's `(line_number, is_empty)`.
    pub fn summary_keys(&self) -> Vec<(String, u32, bool)> {
        let mut order: Vec<String> = Vec::new();
        let mut latest: std::collections::HashMap<String, (u32, bool)> =
            std::collections::HashMap::new();

        for line in &self.lines {
            if let DotenvLine::Entry(entry) = line {
                if !latest.contains_key(&entry.key) {
                    order.push(entry.key.clone());
                }
                latest.insert(entry.key.clone(), (entry.line_number, entry.is_empty()));
            }
        }

        order
            .into_iter()
            .map(|k| {
                let (line_no, empty) = latest[&k];
                (k, line_no, empty)
            })
            .collect()
    }

    /// Returns malformed line numbers and reasons (never raw line contents).
    pub fn malformed_lines(&self) -> Vec<(u32, String)> {
        self.lines
            .iter()
            .filter_map(|line| match line {
                DotenvLine::Malformed {
                    line_number,
                    reason,
                    ..
                } => Some((*line_number, reason.clone())),
                _ => None,
            })
            .collect()
    }

    /// Looks up the decoded value of the last occurrence of `key`.
    pub fn get_value(&self, key: &str) -> Option<(u32, &str)> {
        self.lines.iter().rev().find_map(|line| match line {
            DotenvLine::Entry(entry) if entry.key == key => {
                Some((entry.line_number, entry.decoded_value.as_str()))
            }
            _ => None,
        })
    }

    /// Updates the last occurrence of `key` in place, or appends a new entry if
    /// `key` is not present. Returns `true` if an existing entry was updated,
    /// `false` if a new entry was appended.
    pub fn upsert_value(&mut self, key: &str, new_value: &str) -> bool {
        for line in self.lines.iter_mut().rev() {
            if let DotenvLine::Entry(entry) = line {
                if entry.key == key {
                    entry.decoded_value = new_value.to_string();
                    entry.dirty = true;
                    return true;
                }
            }
        }

        let line_number = (self.lines.len() + 1) as u32;
        let quote = choose_quote_style(new_value, QuoteStyle::None);
        let entry = DotenvEntry {
            line_number,
            leading_ws: String::new(),
            has_export: false,
            key: key.to_string(),
            around_eq: "=".to_string(),
            quote,
            original_line: String::new(),
            decoded_value: new_value.to_string(),
            inline_comment: None,
            dirty: true,
        };
        self.lines.push(DotenvLine::Entry(entry));
        self.trailing_newline = true;
        false
    }

    /// Appends empty `KEY=` placeholders for any keys in `keys` not already
    /// defined in the document. Returns the list of keys actually appended.
    pub fn append_missing_keys(&mut self, keys: &[String]) -> Vec<String> {
        let existing: std::collections::HashSet<&str> = self
            .lines
            .iter()
            .filter_map(|line| match line {
                DotenvLine::Entry(entry) => Some(entry.key.as_str()),
                _ => None,
            })
            .collect();

        let mut to_add: Vec<String> = Vec::new();
        let mut seen_new: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for key in keys {
            if is_valid_key(key)
                && !existing.contains(key.as_str())
                && seen_new.insert(key.as_str())
            {
                to_add.push(key.clone());
            }
        }

        for key in &to_add {
            let line_number = (self.lines.len() + 1) as u32;
            self.lines.push(DotenvLine::Entry(DotenvEntry {
                line_number,
                leading_ws: String::new(),
                has_export: false,
                key: key.clone(),
                around_eq: "=".to_string(),
                quote: QuoteStyle::None,
                original_line: format!("{key}="),
                decoded_value: String::new(),
                inline_comment: None,
                dirty: false,
            }));
        }

        if !to_add.is_empty() {
            self.trailing_newline = true;
        }
        to_add
    }

    /// Serializes the document back to text while preserving untouched lines,
    /// comments, blank lines, and line endings.
    pub fn serialize(&self) -> String {
        if self.lines.is_empty() {
            return String::new();
        }
        let rendered: Vec<String> = self
            .lines
            .iter()
            .map(|line| match line {
                DotenvLine::Blank(raw) | DotenvLine::Comment(raw) => raw.clone(),
                DotenvLine::Malformed { raw, .. } => raw.clone(),
                DotenvLine::Entry(entry) => entry.render(),
            })
            .collect();
        let mut out = rendered.join(self.eol.as_str());
        if self.trailing_newline {
            out.push_str(self.eol.as_str());
        }
        out
    }
}

pub fn is_valid_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
}

fn parse_line(line: &str, line_number: u32) -> DotenvLine {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return DotenvLine::Blank(line.to_string());
    }
    if trimmed.starts_with('#') {
        return DotenvLine::Comment(line.to_string());
    }

    let leading_len = line.len() - line.trim_start().len();
    let leading_ws = line[..leading_len].to_string();
    let rest = &line[leading_len..];

    let (has_export, after_export) = if let Some(stripped) = rest.strip_prefix("export") {
        if stripped.starts_with(char::is_whitespace) {
            (true, stripped.trim_start())
        } else {
            (false, rest)
        }
    } else {
        (false, rest)
    };

    let Some(eq_idx) = after_export.find('=') else {
        return DotenvLine::Malformed {
            line_number,
            raw: line.to_string(),
            reason: "Missing '=' separator".to_string(),
        };
    };

    let raw_key_part = &after_export[..eq_idx];
    let key = raw_key_part.trim_end();
    if key.is_empty() || !is_valid_key(key) {
        return DotenvLine::Malformed {
            line_number,
            raw: line.to_string(),
            reason: "Invalid environment variable name".to_string(),
        };
    }

    let ws_before_eq = &raw_key_part[key.len()..];
    let after_eq = &after_export[eq_idx + 1..];
    let ws_after_eq_len = after_eq.len() - after_eq.trim_start().len();
    let ws_after_eq = &after_eq[..ws_after_eq_len];
    let around_eq = format!("{ws_before_eq}={ws_after_eq}");
    let val_and_comment = &after_eq[ws_after_eq_len..];

    let (quote, decoded_value, inline_comment) = match parse_value(val_and_comment) {
        Ok(parsed) => parsed,
        Err(reason) => {
            return DotenvLine::Malformed {
                line_number,
                raw: line.to_string(),
                reason,
            };
        }
    };

    DotenvLine::Entry(DotenvEntry {
        line_number,
        leading_ws,
        has_export,
        key: key.to_string(),
        around_eq,
        quote,
        original_line: line.to_string(),
        decoded_value,
        inline_comment,
        dirty: false,
    })
}

fn parse_value(input: &str) -> Result<(QuoteStyle, String, Option<String>), String> {
    if input.is_empty() {
        return Ok((QuoteStyle::None, String::new(), None));
    }

    if let Some(rest) = input.strip_prefix('"') {
        let mut decoded = String::new();
        let mut chars = rest.char_indices().peekable();
        let mut closed_at = None;
        while let Some((idx, ch)) = chars.next() {
            match ch {
                '\\' => {
                    if let Some((_, esc)) = chars.next() {
                        match esc {
                            'n' => decoded.push('\n'),
                            'r' => decoded.push('\r'),
                            't' => decoded.push('\t'),
                            '"' => decoded.push('"'),
                            '\\' => decoded.push('\\'),
                            other => {
                                decoded.push('\\');
                                decoded.push(other);
                            }
                        }
                    } else {
                        return Err("Unterminated escape sequence in double-quoted value".into());
                    }
                }
                '"' => {
                    closed_at = Some(idx + 1);
                    break;
                }
                _ => decoded.push(ch),
            }
        }
        let Some(end) = closed_at else {
            return Err("Unterminated double-quoted value".into());
        };
        let trailing = &rest[end..];
        let comment = extract_trailing_comment(trailing)?;
        return Ok((QuoteStyle::Double, decoded, comment));
    }

    if let Some(rest) = input.strip_prefix('\'') {
        let Some(end) = rest.find('\'') else {
            return Err("Unterminated single-quoted value".into());
        };
        let decoded = rest[..end].to_string();
        let trailing = &rest[end + 1..];
        let comment = extract_trailing_comment(trailing)?;
        return Ok((QuoteStyle::Single, decoded, comment));
    }

    // Unquoted value: an inline comment starts at `#` preceded by whitespace (or at start).
    let mut comment_start = None;
    let bytes = input.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'#' && (idx == 0 || bytes[idx - 1].is_ascii_whitespace()) {
            // Walk back to include the whitespace before `#` in the inline comment.
            let mut ws_start = idx;
            while ws_start > 0 && bytes[ws_start - 1].is_ascii_whitespace() {
                ws_start -= 1;
            }
            comment_start = Some(ws_start);
            break;
        }
    }

    if let Some(at) = comment_start {
        let val = input[..at].trim_end().to_string();
        let comment = Some(input[at..].to_string());
        Ok((QuoteStyle::None, val, comment))
    } else {
        Ok((QuoteStyle::None, input.trim_end().to_string(), None))
    }
}

fn extract_trailing_comment(trailing: &str) -> Result<Option<String>, String> {
    let trimmed = trailing.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.starts_with('#') {
        return Ok(Some(trailing.to_string()));
    }
    Err("Unexpected trailing characters after quoted value".into())
}

fn choose_quote_style(value: &str, preferred: QuoteStyle) -> QuoteStyle {
    match preferred {
        QuoteStyle::Double => QuoteStyle::Double,
        QuoteStyle::Single => {
            if value.contains('\'') || value.contains('\n') || value.contains('\r') {
                QuoteStyle::Double
            } else {
                QuoteStyle::Single
            }
        }
        QuoteStyle::None => {
            if needs_quoting(value) {
                QuoteStyle::Double
            } else {
                QuoteStyle::None
            }
        }
    }
}

fn needs_quoting(value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    value.starts_with(char::is_whitespace)
        || value.ends_with(char::is_whitespace)
        || value.contains('#')
        || value.contains('\n')
        || value.contains('\r')
        || value.contains('"')
        || value.contains('\'')
        || value.chars().any(char::is_whitespace)
}

fn format_value(value: &str, preferred: QuoteStyle) -> String {
    match choose_quote_style(value, preferred) {
        QuoteStyle::None => value.to_string(),
        QuoteStyle::Single => format!("'{value}'"),
        QuoteStyle::Double => {
            let mut escaped = String::with_capacity(value.len() + 2);
            escaped.push('"');
            for ch in value.chars() {
                match ch {
                    '\\' => escaped.push_str("\\\\"),
                    '"' => escaped.push_str("\\\""),
                    '\n' => escaped.push_str("\\n"),
                    '\r' => escaped.push_str("\\r"),
                    '\t' => escaped.push_str("\\t"),
                    other => escaped.push(other),
                }
            }
            escaped.push('"');
            escaped
        }
    }
}
