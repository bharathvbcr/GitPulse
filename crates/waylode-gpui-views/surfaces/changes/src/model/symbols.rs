// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Names in code, and which definition one means. Ported from
//! `src/lib/codeintel/inlineNavigation.ts`, and the parts of `rungFilter.ts`
//! and `codeMap.ts` the diff viewer uses.

use crate::wire::{CodeintelRungHistogram, CodeintelSymbolHit};

const KEYWORDS: &[&str] = &[
    "if",
    "else",
    "for",
    "while",
    "do",
    "switch",
    "case",
    "break",
    "continue",
    "return",
    "const",
    "let",
    "var",
    "function",
    "async",
    "await",
    "import",
    "export",
    "from",
    "default",
    "type",
    "interface",
    "class",
    "extends",
    "implements",
    "new",
    "true",
    "false",
    "null",
    "undefined",
    "void",
    "fn",
    "pub",
    "mut",
    "impl",
    "struct",
    "enum",
    "match",
    "use",
    "mod",
    "crate",
    "self",
    "super",
    "func",
    "package",
    "defer",
    "go",
    "def",
    "elif",
    "pass",
    "with",
    "as",
    "in",
    "not",
    "and",
    "or",
];

fn in_name(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'$'
}

fn is_name(name: &str) -> bool {
    name.len() >= 2 && !name.as_bytes()[0].is_ascii_digit() && !KEYWORDS.contains(&name)
}

/// The name at a byte of a line, or just before it.
pub fn identifier_at(line: &str, at: usize) -> Option<&str> {
    let bytes = line.as_bytes();
    let mut at = at.min(bytes.len().checked_sub(1)?);
    if !in_name(bytes[at]) {
        at = at.checked_sub(1).filter(|at| in_name(bytes[*at]))?;
    }
    let start = bytes[..at].iter().rposition(|c| !in_name(*c));
    let end = bytes[at..].iter().position(|c| !in_name(*c));
    let name = &line[start.map_or(0, |at| at + 1)..end.map_or(bytes.len(), |by| at + by)];
    is_name(name).then_some(name)
}

/// The first name on a line.
pub fn first_identifier(line: &str) -> Option<&str> {
    line.split(|c: char| !c.is_ascii() || !in_name(c as u8))
        .map(|word| word.trim_start_matches(|c: char| c.is_ascii_digit()))
        .find(|word| !word.is_empty() && is_name(word))
}

fn tail(name: &str) -> &str {
    name.rsplit(['.', ':']).next().unwrap_or(name)
}

/// The best definition of a name: the exact one first, and of equals the one
/// in this file.
pub fn best_definition<'a>(
    hits: &'a [CodeintelSymbolHit],
    name: &str,
    current_path: &str,
) -> Option<&'a CodeintelSymbolHit> {
    let score = |hit: &CodeintelSymbolHit| {
        let named = if hit.symbol_name == name {
            100
        } else if tail(&hit.symbol_name) == name {
            70
        } else if hit.symbol_name.to_lowercase() == name.to_lowercase() {
            40
        } else {
            return None;
        };
        Some(named + if hit.file_path == current_path { 20 } else { 0 })
    };
    let mut best: Option<(i32, &CodeintelSymbolHit)> = None;
    for hit in hits {
        if let Some(score) = score(hit) {
            if best.is_none_or(|(so_far, _)| score > so_far) {
                best = Some((score, hit));
            }
        }
    }
    best.map(|(_, hit)| hit)
}

/// Whether two names end in the same one, as `a::b` and `b` do.
pub fn same_tail(a: &str, b: &str) -> bool {
    tail(a) == tail(b)
}

/// A node of the code map as its symbol and its file name.
pub fn node_label(node: &str) -> (&str, Option<&str>) {
    match node.split_once("::") {
        Some((path, symbol)) if path.contains(['/', '.']) && !symbol.is_empty() => {
            (symbol, path.rsplit('/').next())
        }
        _ => (node.rsplit('/').next().unwrap_or(node), None),
    }
}

/// How sure a link of the code map has to be to count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Rung {
    #[default]
    All,
    Speculative,
    High,
    Deterministic,
}

impl Rung {
    pub const EACH: [Self; 4] = [
        Self::All,
        Self::Speculative,
        Self::High,
        Self::Deterministic,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All confidence levels",
            Self::Speculative => "Speculative+",
            Self::High => "High+",
            Self::Deterministic => "Deterministic only",
        }
    }

    pub fn param(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            Self::Speculative => Some("speculative"),
            Self::High => Some("high"),
            Self::Deterministic => Some("deterministic"),
        }
    }
}

pub fn rung_line(rungs: &CodeintelRungHistogram) -> String {
    let mut line = format!(
        "What you did not necessarily see: {} deterministic · {} high · {} speculative",
        rungs.deterministic, rungs.high, rungs.speculative
    );
    if rungs.filtered_out > 0 {
        line += &format!(" · {} hidden by the confidence filter", rungs.filtered_out);
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_found_where_it_was_pressed() {
        let line = "  let total = sumOf(items, 42);";
        assert_eq!(identifier_at(line, 7), Some("total"));
        assert_eq!(identifier_at(line, 11), Some("total"), "just after it");
        assert_eq!(identifier_at(line, 15), Some("sumOf"));
        assert_eq!(identifier_at(line, 3), None, "a keyword");
        assert_eq!(identifier_at(line, 27), None, "a number");
        assert_eq!(identifier_at(line, 999), None);
        assert_eq!(identifier_at("", 0), None);
        assert_eq!(identifier_at("é name", 1), None);
        assert_eq!(first_identifier("return x1 ?? total;"), Some("x1"));
        assert_eq!(first_identifier("  } else { é"), None);
        assert_eq!(first_identifier("a b cd"), Some("cd"));
    }

    #[test]
    fn the_closest_definition_wins() {
        let hit = |name: &str, path: &str| CodeintelSymbolHit {
            symbol_name: name.into(),
            file_path: path.into(),
            ..CodeintelSymbolHit::default()
        };
        let hits = [
            hit("PARSE", "here.rs"),
            hit("Doc::parse", "here.rs"),
            hit("parse", "there.rs"),
            hit("parse", "here.rs"),
            hit("parser", "here.rs"),
        ];
        let best = |hits: &[CodeintelSymbolHit]| {
            best_definition(hits, "parse", "here.rs")
                .map(|hit| hit.symbol_name.clone() + "@" + &hit.file_path)
        };
        assert_eq!(best(&hits).as_deref(), Some("parse@here.rs"));
        assert_eq!(best(&hits[..3]).as_deref(), Some("parse@there.rs"));
        assert_eq!(best(&hits[..2]).as_deref(), Some("Doc::parse@here.rs"));
        assert_eq!(best(&hits[4..]), None);
    }

    #[test]
    fn a_node_is_named_by_its_symbol() {
        assert_eq!(
            node_label("src/a/b.rs::Doc::parse"),
            ("Doc::parse", Some("b.rs"))
        );
        assert_eq!(node_label("Doc::parse"), ("Doc::parse", None));
        assert_eq!(node_label("src/a/b.rs"), ("b.rs", None));
    }
}
