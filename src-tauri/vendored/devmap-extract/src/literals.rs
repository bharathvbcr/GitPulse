//! String literals, and the symbol that writes each one.
//!
//! A name query cannot see a string-keyed protocol. The coupling is the value
//! (`session.spawn`), not a call edge. This walk records each decoded literal
//! with the innermost symbol whose span contains it.
//!
//! A Rust module-level `const` or `static` is often not a symbol — private
//! items are not indexed — so the literal's own site would be unenclosed and
//! the method that *uses* the const would not show up. Those names are resolved
//! inside the file and each use is recorded as another site of the same value.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;
use std::time::Instant;

use tree_sitter::{Language, Node, TreeCursor};

use crate::model::{ExtractedLiteral, ExtractedSymbol, SymbolKind};

/// Precomputed `kind_id` values for string literal decoding and Rust const
/// propagation. Zero means the grammar has no such named node kind.
struct LiteralKinds {
    lang: LiteralLang,
    primary_string: u16,
    secondary_string: u16,
    interpolation: u16,
    const_item: u16,
    static_item: u16,
    identifier: u16,
    attribute_item: u16,
    inner_attribute_item: u16,
    line_comment: u16,
    block_comment: u16,
    module_level_stops: [u16; 7],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LiteralLang {
    Rust,
    Go,
    Python,
    Js,
}

impl LiteralKinds {
    fn build(lang: LiteralLang, language: &Language) -> Self {
        let id = |kind: &str| language.id_for_node_kind(kind, true);
        match lang {
            LiteralLang::Rust => Self {
                lang,
                primary_string: id("string_literal"),
                secondary_string: id("raw_string_literal"),
                interpolation: 0,
                const_item: id("const_item"),
                static_item: id("static_item"),
                identifier: id("identifier"),
                attribute_item: id("attribute_item"),
                inner_attribute_item: id("inner_attribute_item"),
                line_comment: id("line_comment"),
                block_comment: id("block_comment"),
                module_level_stops: [
                    id("function_item"),
                    id("impl_item"),
                    id("closure_expression"),
                    id("trait_item"),
                    id("function_signature_item"),
                    id("macro_invocation"),
                    id("block"),
                ],
            },
            LiteralLang::Go => Self {
                lang,
                primary_string: id("interpreted_string_literal"),
                secondary_string: id("raw_string_literal"),
                interpolation: 0,
                const_item: 0,
                static_item: 0,
                identifier: 0,
                attribute_item: 0,
                inner_attribute_item: 0,
                line_comment: 0,
                block_comment: 0,
                module_level_stops: [0; 7],
            },
            LiteralLang::Python => Self {
                lang,
                primary_string: id("string"),
                secondary_string: 0,
                interpolation: id("interpolation"),
                const_item: 0,
                static_item: 0,
                identifier: 0,
                attribute_item: 0,
                inner_attribute_item: 0,
                line_comment: 0,
                block_comment: 0,
                module_level_stops: [0; 7],
            },
            LiteralLang::Js => Self {
                lang,
                primary_string: id("string"),
                secondary_string: 0,
                interpolation: 0,
                const_item: 0,
                static_item: 0,
                identifier: 0,
                attribute_item: 0,
                inner_attribute_item: 0,
                line_comment: 0,
                block_comment: 0,
                module_level_stops: [0; 7],
            },
        }
    }

    #[inline]
    fn is_module_level_stop(&self, kind_id: u16) -> bool {
        kind_id != 0 && self.module_level_stops.contains(&kind_id)
    }
}

fn literal_kinds_for(lang: &str, language: &Language) -> Option<&'static LiteralKinds> {
    static RUST: OnceLock<LiteralKinds> = OnceLock::new();
    static GO: OnceLock<LiteralKinds> = OnceLock::new();
    static PYTHON: OnceLock<LiteralKinds> = OnceLock::new();
    static JS: OnceLock<LiteralKinds> = OnceLock::new();
    static TS: OnceLock<LiteralKinds> = OnceLock::new();
    static TSX: OnceLock<LiteralKinds> = OnceLock::new();

    let (cell, kind) = match lang {
        "rust" => (&RUST, LiteralLang::Rust),
        "go" => (&GO, LiteralLang::Go),
        "python" => (&PYTHON, LiteralLang::Python),
        "javascript" => (&JS, LiteralLang::Js),
        "typescript" => (&TS, LiteralLang::Js),
        "tsx" => (&TSX, LiteralLang::Js),
        _ => return None,
    };
    Some(cell.get_or_init(|| LiteralKinds::build(kind, language)))
}

/// Most literals one file publishes. A file past this keeps the first ones and
/// says the list is a prefix.
const MAX_LITERALS_PER_FILE: usize = 4096;
/// Values longer than this are not a protocol key. Skipped, not truncated:
/// a prefix of a blob is a different string.
const MAX_LITERAL_BYTES: usize = 1024;
/// How far a const may point at another const before the chain is dropped.
const MAX_CONST_HOPS: usize = 8;
/// Identifiers collected while resolving const uses. Past this the walk stops
/// adding uses and says so.
const MAX_IDENTIFIERS: usize = 8192;

/// Index the string literals of one parsed file.
///
/// When the deadline has already passed, the returned list is empty and the
/// diagnostic says the literals were not indexed. A partial list is not
/// published as a complete one. The cap, by contrast, keeps the literals it
/// did see and names the cut.
pub fn index_literals(
    root: Node,
    source: &str,
    lang: &str,
    symbols: &[ExtractedSymbol],
    deadline: Instant,
) -> (Vec<ExtractedLiteral>, Vec<String>) {
    if Instant::now() >= deadline {
        return exhausted();
    }
    let Some(kinds) = literal_kinds_for(lang, &root.language()) else {
        return (Vec::new(), Vec::new());
    };
    let lines = LineStarts::new(source);
    let mut sites = Vec::new();
    let mut notes = Vec::new();
    let mut cfg_test_spans: Vec<(usize, usize)> = Vec::new();
    let mut capped = false;
    let mut cursor = root.walk();
    let mut sub_cursor = root.walk();
    let mut steps = 0u32;
    loop {
        steps += 1;
        if steps >= 4_096 {
            steps = 0;
            if Instant::now() >= deadline {
                return exhausted();
            }
        }
        let node = cursor.node();
        if kinds.lang == LiteralLang::Rust {
            let kind_id = node.kind_id();
            if kind_id == kinds.attribute_item && is_cfg_test_attribute(node, source) {
                if let Some(target) = next_annotated_sibling(node, kinds) {
                    record_span(&mut cfg_test_spans, node.start_byte(), target.end_byte());
                }
            } else if kind_id == kinds.inner_attribute_item && is_cfg_test_attribute(node, source) {
                if let Some(parent) = node.parent() {
                    record_span(&mut cfg_test_spans, parent.start_byte(), parent.end_byte());
                }
            }
        }
        if let Some(value) = decode_string(kinds, node, source, &mut sub_cursor) {
            if accept_value(&value) {
                if sites.len() >= MAX_LITERALS_PER_FILE {
                    capped = true;
                    break;
                }
                let start = node.start_byte();
                let in_cfg_test = byte_in_spans(&cfg_test_spans, start);
                sites.push(site_at(&lines, symbols, start, value, in_cfg_test));
            }
        }
        if cursor.goto_first_child() {
            continue;
        }
        if !advance(&mut cursor, root) {
            break;
        }
    }
    if kinds.lang == LiteralLang::Rust && !capped {
        match propagate_rust_consts(
            root,
            source,
            kinds,
            &lines,
            symbols,
            &cfg_test_spans,
            deadline,
            &mut cursor,
            &mut sub_cursor,
            &mut sites,
        ) {
            Err(note) if note == "exhausted" => return exhausted(),
            Err(note) => notes.push(note),
            Ok(()) => {}
        }
    }
    if capped || sites.len() > MAX_LITERALS_PER_FILE {
        sites.truncate(MAX_LITERALS_PER_FILE);
        notes.push(format!(
            "string literals truncated at {MAX_LITERALS_PER_FILE} for this file"
        ));
    }
    dedup_sort(&mut sites);
    (sites, notes)
}

fn exhausted() -> (Vec<ExtractedLiteral>, Vec<String>) {
    (
        Vec::new(),
        vec!["string literals were not indexed: extraction budget exhausted".to_string()],
    )
}

fn advance(cursor: &mut TreeCursor<'_>, root: Node) -> bool {
    loop {
        if cursor.goto_next_sibling() {
            return true;
        }
        if !cursor.goto_parent() {
            return false;
        }
        if cursor.node().id() == root.id() {
            return false;
        }
    }
}

fn site_at(
    lines: &LineStarts<'_>,
    symbols: &[ExtractedSymbol],
    start: usize,
    value: String,
    in_cfg_test: bool,
) -> ExtractedLiteral {
    let (qualified, name) = enclosing(symbols, start);
    ExtractedLiteral {
        value,
        start_byte: start,
        line: lines.line_of(start),
        enclosing_qualified_name: qualified,
        enclosing_name: name,
        in_cfg_test,
    }
}

fn next_annotated_sibling<'tree>(node: Node<'tree>, kinds: &LiteralKinds) -> Option<Node<'tree>> {
    let mut sibling = node.next_sibling();
    while let Some(candidate) = sibling {
        let kind_id = candidate.kind_id();
        if kind_id == kinds.attribute_item
            || kind_id == kinds.line_comment
            || kind_id == kinds.block_comment
        {
            sibling = candidate.next_sibling();
            continue;
        }
        return Some(candidate);
    }
    None
}

fn record_span(spans: &mut Vec<(usize, usize)>, start: usize, end: usize) {
    if start >= end {
        return;
    }
    if let Some(last) = spans.last_mut() {
        if start >= last.0 {
            if start <= last.1 {
                last.1 = last.1.max(end);
            } else {
                spans.push((start, end));
            }
            return;
        }
    }
    let idx = spans.partition_point(|&(s, _)| s < start);
    spans.insert(idx, (start, end));
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(spans.len());
    for &(s, e) in spans.iter() {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 {
                last.1 = last.1.max(e);
                continue;
            }
        }
        merged.push((s, e));
    }
    *spans = merged;
}

fn byte_in_spans(spans: &[(usize, usize)], byte: usize) -> bool {
    if spans.is_empty() {
        return false;
    }
    let idx = spans.partition_point(|&(start, _)| start <= byte);
    idx > 0 && byte < spans[idx - 1].1
}

/// Returns true when a Rust `attribute_item` or `inner_attribute_item` is a
/// `#[cfg(...)]` / `#![cfg(...)]` predicate that only compiles under `test`
/// (e.g. `#[cfg(test)]`, `#[cfg(all(test, feature = "parse"))]`).
fn is_cfg_test_attribute(node: Node, source: &str) -> bool {
    let Ok(text) = node.utf8_text(source.as_bytes()) else {
        return false;
    };
    let trimmed = text.trim();
    let body = trimmed
        .strip_prefix("#![")
        .or_else(|| trimmed.strip_prefix("#["))
        .and_then(|rest| rest.strip_suffix(']'))
        .map(str::trim);
    let Some(body) = body else {
        return false;
    };
    let Some(after_cfg) = body.strip_prefix("cfg") else {
        return false;
    };
    let after_cfg = after_cfg.trim();
    let Some(inner) = strip_outer_parens(after_cfg) else {
        return false;
    };
    cfg_expr_implies_test(inner)
}

fn strip_outer_parens(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    let inner = trimmed.strip_prefix('(')?.strip_suffix(')')?;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for ch in inner.chars() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '(' => depth += 1,
            ')' => {
                if depth == 0 {
                    return None;
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    (depth == 0 && !in_string).then_some(inner)
}

fn cfg_expr_implies_test(expr: &str) -> bool {
    let expr = expr.trim();
    if expr == "test" {
        return true;
    }
    if let Some(rest) = expr.strip_prefix("all") {
        let rest = rest.trim();
        if let Some(inner) = strip_outer_parens(rest) {
            return split_cfg_args(inner).into_iter().any(cfg_expr_implies_test);
        }
    }
    if let Some(rest) = expr.strip_prefix("any") {
        let rest = rest.trim();
        if let Some(inner) = strip_outer_parens(rest) {
            let args = split_cfg_args(inner);
            return !args.is_empty() && args.into_iter().all(cfg_expr_implies_test);
        }
    }
    false
}

fn split_cfg_args(input: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut start = 0usize;
    for (idx, ch) in input.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                let piece = input[start..idx].trim();
                if !piece.is_empty() {
                    parts.push(piece);
                }
                start = idx + 1;
            }
            _ => {}
        }
    }
    let tail = input[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

#[cfg(test)]
thread_local! {
    /// Bytes of source read to answer line numbers, for the bound test.
    static LINE_BYTES_READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Line numbers for byte offsets in one file.
///
/// The newline offsets are found once, on the first lookup, and each lookup is
/// a binary search. Counting newlines from the start of the file for every site
/// cost (sites x file size): about 0.45 s of extraction for 4,096 literals at
/// the end of a 1 MB file (release build). Sites arrive out of order (const
/// uses are recorded after the walk), so a running count would not do.
struct LineStarts<'a> {
    source: &'a str,
    newlines: OnceCell<Vec<usize>>,
}

impl<'a> LineStarts<'a> {
    fn new(source: &'a str) -> Self {
        Self {
            source,
            newlines: OnceCell::new(),
        }
    }

    /// One more than the newlines before `start`; an offset past the end counts
    /// every newline in the file.
    fn line_of(&self, start: usize) -> u32 {
        let newlines = self.newlines.get_or_init(|| {
            #[cfg(test)]
            LINE_BYTES_READ.with(|read| read.set(read.get() + self.source.len()));
            self.source
                .bytes()
                .enumerate()
                .filter_map(|(at, byte)| (byte == b'\n').then_some(at))
                .collect()
        });
        let end = start.min(self.source.len());
        let before = newlines.partition_point(|&at| at < end);
        u32::try_from(before + 1).unwrap_or(u32::MAX)
    }
}

/// Innermost non-file, non-module symbol containing `byte`. A tie keeps the
/// one that starts later.
fn enclosing(symbols: &[ExtractedSymbol], byte: usize) -> (String, String) {
    let mut best: Option<&ExtractedSymbol> = None;
    for symbol in symbols {
        if matches!(symbol.kind, SymbolKind::File | SymbolKind::Module) {
            continue;
        }
        if byte < symbol.span.start_byte || byte >= symbol.span.end_byte {
            continue;
        }
        let replace = match best {
            None => true,
            Some(current) => {
                let span = symbol.span.end_byte - symbol.span.start_byte;
                let current_span = current.span.end_byte - current.span.start_byte;
                span < current_span
                    || (span == current_span && symbol.span.start_byte >= current.span.start_byte)
            }
        };
        if replace {
            best = Some(symbol);
        }
    }
    match best {
        Some(symbol) => (symbol.qualified_name.clone(), symbol.name.clone()),
        None => (String::new(), String::new()),
    }
}

fn accept_value(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_LITERAL_BYTES && !value.as_bytes().contains(&0)
}

struct ConstBinding {
    direct: Vec<String>,
    aliases: Vec<String>,
    name_start: usize,
    in_cfg_test: bool,
}

#[allow(clippy::too_many_arguments)]
fn propagate_rust_consts<'tree>(
    root: Node<'tree>,
    source: &str,
    kinds: &LiteralKinds,
    lines: &LineStarts<'_>,
    symbols: &[ExtractedSymbol],
    cfg_test_spans: &[(usize, usize)],
    deadline: Instant,
    cursor: &mut TreeCursor<'tree>,
    sub_cursor: &mut TreeCursor<'tree>,
    sites: &mut Vec<ExtractedLiteral>,
) -> Result<(), String> {
    let mut bindings: BTreeMap<String, ConstBinding> = BTreeMap::new();
    cursor.reset(root);
    let mut steps = 0u32;
    loop {
        steps += 1;
        if steps >= 4_096 {
            steps = 0;
            if Instant::now() >= deadline {
                return Err("exhausted".to_string());
            }
        }
        let node = cursor.node();
        let kind_id = node.kind_id();
        if (kind_id == kinds.const_item || kind_id == kinds.static_item)
            && module_level(node, kinds)
        {
            if let Some(name_node) = node.child_by_field_name("name") {
                let name = name_node
                    .utf8_text(source.as_bytes())
                    .unwrap_or("")
                    .to_string();
                if !name.is_empty() {
                    let mut direct = Vec::new();
                    let mut aliases = Vec::new();
                    if let Some(value) = node.child_by_field_name("value") {
                        collect_value(value, source, kinds, sub_cursor, &mut direct, &mut aliases);
                    }
                    bindings.insert(
                        name,
                        ConstBinding {
                            direct,
                            aliases,
                            name_start: name_node.start_byte(),
                            in_cfg_test: byte_in_spans(cfg_test_spans, node.start_byte()),
                        },
                    );
                }
            }
        }
        if cursor.goto_first_child() {
            continue;
        }
        if !advance(cursor, root) {
            break;
        }
    }
    if bindings.is_empty() {
        return Ok(());
    }
    let mut seen_idents = 0usize;
    cursor.reset(root);
    steps = 0;
    loop {
        steps += 1;
        if steps >= 4_096 {
            steps = 0;
            if Instant::now() >= deadline {
                return Err("exhausted".to_string());
            }
        }
        let node = cursor.node();
        if node.kind_id() == kinds.identifier {
            seen_idents += 1;
            if seen_idents > MAX_IDENTIFIERS {
                return Err(format!(
                    "const-use indexing stopped after {MAX_IDENTIFIERS} identifiers"
                ));
            }
            if let Ok(name) = node.utf8_text(source.as_bytes()) {
                let Some(binding) = bindings.get(name) else {
                    if cursor.goto_first_child() {
                        continue;
                    }
                    if !advance(cursor, root) {
                        break;
                    }
                    continue;
                };
                let defined_here = binding.name_start == node.start_byte();
                let use_in_cfg_test = byte_in_spans(cfg_test_spans, node.start_byte());
                if !defined_here && (!binding.in_cfg_test || use_in_cfg_test) {
                    let values = resolve_const(name, &bindings, 0, &mut BTreeSet::new());
                    for value in values {
                        if !accept_value(&value) {
                            continue;
                        }
                        if sites.len() >= MAX_LITERALS_PER_FILE {
                            return Ok(());
                        }
                        sites.push(site_at(
                            lines,
                            symbols,
                            node.start_byte(),
                            value,
                            use_in_cfg_test,
                        ));
                    }
                }
            }
        }
        if cursor.goto_first_child() {
            continue;
        }
        if !advance(cursor, root) {
            break;
        }
    }
    Ok(())
}

fn module_level(node: Node, kinds: &LiteralKinds) -> bool {
    let mut current = node.parent();
    while let Some(ancestor) = current {
        if kinds.is_module_level_stop(ancestor.kind_id()) {
            return false;
        }
        current = ancestor.parent();
    }
    true
}

fn collect_value<'tree>(
    value: Node<'tree>,
    source: &str,
    kinds: &LiteralKinds,
    cursor: &mut TreeCursor<'tree>,
    direct: &mut Vec<String>,
    aliases: &mut Vec<String>,
) {
    if let Some(text) = decode_rust_node(value, source, kinds) {
        if accept_value(&text) && !direct.contains(&text) {
            direct.push(text);
        }
        return;
    }
    cursor.reset(value);
    if !cursor.goto_first_child() {
        return;
    }
    loop {
        let node = cursor.node();
        if let Some(text) = decode_rust_node(node, source, kinds) {
            if accept_value(&text) && !direct.contains(&text) {
                direct.push(text);
            }
        } else if node.kind_id() == kinds.identifier {
            if let Ok(name) = node.utf8_text(source.as_bytes()) {
                if !name.is_empty() && !aliases.iter().any(|have| have == name) {
                    aliases.push(name.to_string());
                }
            }
        }
        if cursor.goto_first_child() {
            continue;
        }
        if !advance(cursor, value) {
            break;
        }
    }
}

fn resolve_const(
    name: &str,
    bindings: &BTreeMap<String, ConstBinding>,
    depth: usize,
    stack: &mut BTreeSet<String>,
) -> Vec<String> {
    if depth > MAX_CONST_HOPS || !stack.insert(name.to_string()) {
        return Vec::new();
    }
    let Some(binding) = bindings.get(name) else {
        stack.remove(name);
        return Vec::new();
    };
    let direct = binding.direct.clone();
    let aliases = binding.aliases.clone();
    let mut values = direct;
    for alias in &aliases {
        for value in resolve_const(alias, bindings, depth + 1, stack) {
            if !values.contains(&value) {
                values.push(value);
            }
        }
    }
    stack.remove(name);
    values
}

pub(crate) fn dedup_sort(sites: &mut Vec<ExtractedLiteral>) {
    sites.sort_by(|left, right| {
        left.start_byte
            .cmp(&right.start_byte)
            .then(left.value.cmp(&right.value))
            .then(
                left.enclosing_qualified_name
                    .cmp(&right.enclosing_qualified_name),
            )
    });
    sites.dedup_by(|left, right| {
        left.start_byte == right.start_byte
            && left.value == right.value
            && left.enclosing_qualified_name == right.enclosing_qualified_name
    });
}

fn decode_string<'tree>(
    kinds: &LiteralKinds,
    node: Node<'tree>,
    source: &str,
    sub_cursor: &mut TreeCursor<'tree>,
) -> Option<String> {
    match kinds.lang {
        LiteralLang::Rust => decode_rust_node(node, source, kinds),
        LiteralLang::Go => decode_go_node(node, source, kinds),
        LiteralLang::Python => decode_python_node(node, source, kinds, sub_cursor),
        LiteralLang::Js => decode_js_node(node, source, kinds),
    }
}

fn decode_rust_node(node: Node, source: &str, kinds: &LiteralKinds) -> Option<String> {
    let kind_id = node.kind_id();
    if kind_id == kinds.secondary_string {
        let text = node.utf8_text(source.as_bytes()).ok()?;
        decode_rust_raw(text)
    } else if kind_id == kinds.primary_string {
        let text = node.utf8_text(source.as_bytes()).ok()?;
        decode_quoted(text, '"', Escape::Rust)
    } else {
        None
    }
}

fn decode_go_node(node: Node, source: &str, kinds: &LiteralKinds) -> Option<String> {
    let kind_id = node.kind_id();
    if kind_id == kinds.secondary_string {
        let text = node.utf8_text(source.as_bytes()).ok()?;
        let inner = text.strip_prefix('`')?.strip_suffix('`')?;
        Some(inner.to_string())
    } else if kind_id == kinds.primary_string {
        let text = node.utf8_text(source.as_bytes()).ok()?;
        decode_quoted(text, '"', Escape::Go)
    } else {
        None
    }
}

fn decode_python_node<'tree>(
    node: Node<'tree>,
    source: &str,
    kinds: &LiteralKinds,
    cursor: &mut TreeCursor<'tree>,
) -> Option<String> {
    if node.kind_id() != kinds.primary_string {
        return None;
    }
    cursor.reset(node);
    if cursor.goto_first_child() {
        loop {
            if cursor.node().kind_id() == kinds.interpolation {
                return None;
            }
            if !cursor.goto_next_sibling() {
                break;
            }
        }
    }
    let text = node.utf8_text(source.as_bytes()).ok()?;
    let (quote, body_at) = python_quotes(text)?;
    let inner = text.get(body_at..text.len() - quote.len())?;
    let prefix = text[..body_at].to_ascii_lowercase();
    if prefix.contains('f') {
        return None;
    }
    if prefix.contains('r') {
        return Some(inner.to_string());
    }
    decode_escapes(inner, Escape::Python)
}

fn decode_js_node(node: Node, source: &str, kinds: &LiteralKinds) -> Option<String> {
    if node.kind_id() != kinds.primary_string {
        return None;
    }
    let text = node.utf8_text(source.as_bytes()).ok()?;
    let quote = text.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    decode_quoted(text, quote, Escape::Js)
}

fn python_quotes(text: &str) -> Option<(&str, usize)> {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() && bytes[index].is_ascii_alphabetic() {
        index += 1;
    }
    let rest = text.get(index..)?;
    if rest.starts_with("\"\"\"") && rest.ends_with("\"\"\"") && rest.len() >= 6 {
        return Some(("\"\"\"", index + 3));
    }
    if rest.starts_with("'''") && rest.ends_with("'''") && rest.len() >= 6 {
        return Some(("'''", index + 3));
    }
    if rest.starts_with('"') && rest.ends_with('"') && rest.len() >= 2 {
        return Some(("\"", index + 1));
    }
    if rest.starts_with('\'') && rest.ends_with('\'') && rest.len() >= 2 {
        return Some(("'", index + 1));
    }
    None
}

fn decode_rust_raw(text: &str) -> Option<String> {
    let rest = text.strip_prefix('r')?;
    let hashes = rest.bytes().take_while(|byte| *byte == b'#').count();
    let rest = rest.get(hashes..)?;
    let inner = rest.strip_prefix('"')?;
    if hashes == 0 {
        return Some(inner.strip_suffix('"')?.to_string());
    }
    let close = format!("\"{}", "#".repeat(hashes));
    Some(inner.strip_suffix(&close)?.to_string())
}

fn decode_quoted(text: &str, quote: char, escape: Escape) -> Option<String> {
    let inner = text.strip_prefix(quote)?.strip_suffix(quote)?;
    decode_escapes(inner, escape)
}

#[derive(Clone, Copy)]
enum Escape {
    Rust,
    Go,
    Python,
    Js,
}

fn decode_escapes(inner: &str, escape: Escape) -> Option<String> {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let next = chars.next()?;
        let decoded = match next {
            '\\' => '\\',
            '\'' => '\'',
            '"' => '"',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            '0' => '\0',
            'a' if matches!(escape, Escape::Go | Escape::Python) => '\u{0007}',
            'b' if matches!(escape, Escape::Go | Escape::Python) => '\u{0008}',
            'f' if matches!(escape, Escape::Go | Escape::Python) => '\u{000c}',
            'v' if matches!(escape, Escape::Go | Escape::Python) => '\u{000b}',
            'x' => {
                let hex = take_hex(&mut chars, 2)?;
                char::from_u32(hex)?
            }
            'u' => decode_unicode(&mut chars, escape)?,
            'U' if matches!(escape, Escape::Go) => {
                let hex = take_hex(&mut chars, 8)?;
                char::from_u32(hex)?
            }
            '\n' if matches!(escape, Escape::Rust) => {
                while matches!(chars.peek(), Some(' ' | '\t' | '\n' | '\r')) {
                    chars.next();
                }
                continue;
            }
            '\r' if matches!(escape, Escape::Rust) && chars.peek() == Some(&'\n') => {
                chars.next();
                while matches!(chars.peek(), Some(' ' | '\t' | '\n' | '\r')) {
                    chars.next();
                }
                continue;
            }
            '\n' if matches!(escape, Escape::Python) => continue,
            '\r' if matches!(escape, Escape::Python) && chars.peek() == Some(&'\n') => {
                chars.next();
                continue;
            }
            _ => return None,
        };
        out.push(decoded);
    }
    Some(out)
}

fn decode_unicode(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    escape: Escape,
) -> Option<char> {
    match escape {
        Escape::Rust => {
            if chars.next() != Some('{') {
                return None;
            }
            let mut hex = String::new();
            for _ in 0..6 {
                match chars.peek() {
                    Some(ch) if ch.is_ascii_hexdigit() => hex.push(chars.next()?),
                    _ => break,
                }
            }
            if hex.is_empty() || chars.next() != Some('}') {
                return None;
            }
            char::from_u32(u32::from_str_radix(&hex, 16).ok()?)
        }
        Escape::Js | Escape::Go | Escape::Python => {
            if matches!(escape, Escape::Js) && chars.peek() == Some(&'{') {
                chars.next();
                let mut hex = String::new();
                for _ in 0..6 {
                    match chars.peek() {
                        Some(ch) if ch.is_ascii_hexdigit() => hex.push(chars.next()?),
                        _ => break,
                    }
                }
                if hex.is_empty() || chars.next() != Some('}') {
                    return None;
                }
                return char::from_u32(u32::from_str_radix(&hex, 16).ok()?);
            }
            let hex = take_hex(chars, 4)?;
            char::from_u32(hex)
        }
    }
}

fn take_hex(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, n: usize) -> Option<u32> {
    let mut hex = String::with_capacity(n);
    for _ in 0..n {
        let ch = chars.next()?;
        if !ch.is_ascii_hexdigit() {
            return None;
        }
        hex.push(ch);
    }
    u32::from_str_radix(&hex, 16).ok()
}

#[cfg(test)]
mod line_starts_tests {
    use super::*;
    use std::time::Duration;

    /// The per-site count this module used before `LineStarts`, kept as the
    /// oracle.
    fn counted_line(source: &str, start: usize) -> u32 {
        let end = start.min(source.len());
        let newlines = source.as_bytes()[..end]
            .iter()
            .filter(|byte| **byte == b'\n')
            .count();
        u32::try_from(newlines + 1).unwrap_or(u32::MAX)
    }

    #[test]
    fn every_offset_gets_the_line_the_per_site_count_gave() {
        for source in [
            "",
            "\n",
            "\n\n\n",
            "no newline at all",
            "a\nb\r\nc\n",
            "trailing\n",
            "\nleading",
            "é\nü\n€ multi-byte\n",
        ] {
            let lines = LineStarts::new(source);
            // Every offset, the end, and offsets past the end.
            for start in 0..=source.len() + 3 {
                assert_eq!(
                    lines.line_of(start),
                    counted_line(source, start),
                    "offset {start} of {source:?}"
                );
            }
        }
    }

    /// 4,096 literals after ~900 KB of filler, where counting newlines from
    /// byte 0 for every site read about 3.9 GB. The bound is on bytes read for
    /// line numbers, not on time: the file is read once, however many sites
    /// it has.
    #[test]
    fn many_literals_late_in_a_large_file_read_it_once_for_line_numbers() {
        let filler: String = (0..12_000)
            .map(|n| {
                format!("// filler line {n} ....................................................\n")
            })
            .collect();
        let literals: String = (0..MAX_LITERALS_PER_FILE)
            .map(|n| format!("        \"literal-value-{n}\",\n"))
            .collect();
        let source = format!(
            "{filler}pub fn many() -> Vec<&'static str> {{\n    vec![\n{literals}    ]\n}}\n"
        );
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_rust::LANGUAGE.into())
            .unwrap();
        let tree = parser.parse(&source, None).unwrap();

        LINE_BYTES_READ.with(|read| read.set(0));
        let deadline = Instant::now() + Duration::from_secs(600);
        let (sites, notes) = index_literals(tree.root_node(), &source, "rust", &[], deadline);

        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(sites.len(), MAX_LITERALS_PER_FILE);
        // The oracle in one pass: the line each byte starts on, counted
        // forward. Calling `counted_line` per site here is the very cost under
        // test, and took ~20 s in a debug build.
        let mut by_start: Vec<_> = sites.iter().collect();
        by_start.sort_by_key(|site| site.start_byte);
        let (mut line, mut at) = (1u32, 0usize);
        for site in by_start {
            line += u32::try_from(
                source.as_bytes()[at..site.start_byte]
                    .iter()
                    .filter(|byte| **byte == b'\n')
                    .count(),
            )
            .unwrap();
            at = site.start_byte;
            assert_eq!(site.line, line, "{}", site.value);
        }
        let read = LINE_BYTES_READ.with(|read| read.get());
        assert!(
            read <= source.len(),
            "line numbers read {read} bytes of a {}-byte file",
            source.len()
        );
    }

    #[test]
    fn rust_cfg_test_literals_are_marked_but_still_indexed() {
        let source = r#"
const PROD_PATH: &str = "protocols/prod/v1.json";

#[cfg(not(test))]
const NOT_TEST_PATH: &str = "protocols/not-test/v1.json";

#[cfg(any(test, feature = "bench"))]
const ANY_PATH: &str = "protocols/any/v1.json";

#[cfg_attr(test, allow(dead_code))]
const CFG_ATTR_PATH: &str = "protocols/cfg-attr/v1.json";

pub fn prod() -> &'static str {
    PROD_PATH
}

#[cfg(test)]
#[allow(dead_code)]
mod tests {
    const FIXTURE: &str = include_str!("../../../protocols/test-paths/v1.json");

    #[test]
    fn uses_fixture() {
        let _ = FIXTURE;
    }
}

#[cfg(all(test, feature = "parse"))]
fn gated_test_helper() -> &'static str {
    "protocols/gated-test/v1.json"
}
"#;
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_rust::LANGUAGE.into())
            .unwrap();
        let tree = parser.parse(source, None).unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        let (sites, notes) = index_literals(tree.root_node(), source, "rust", &[], deadline);
        assert!(notes.is_empty(), "{notes:?}");

        let flags_for = |needle: &str| -> Vec<bool> {
            sites
                .iter()
                .filter(|site| site.value == needle)
                .map(|site| site.in_cfg_test)
                .collect()
        };

        assert_eq!(flags_for("protocols/prod/v1.json"), vec![false, false]);
        assert_eq!(flags_for("protocols/not-test/v1.json"), vec![false]);
        assert_eq!(flags_for("protocols/any/v1.json"), vec![false]);
        assert_eq!(flags_for("protocols/cfg-attr/v1.json"), vec![false]);
        // Both the include_str! site and the propagated FIXTURE use are indexed and marked in_cfg_test.
        assert_eq!(
            flags_for("../../../protocols/test-paths/v1.json"),
            vec![true, true]
        );
        assert_eq!(flags_for("protocols/gated-test/v1.json"), vec![true]);
    }

    #[test]
    fn rust_inner_cfg_test_attribute_marks_module_literals() {
        let source = r#"
mod inner {
    #![cfg(test)]
    const INNER_FIXTURE: &str = "protocols/inner-test/v1.json";
}
const OUTSIDE: &str = "protocols/outside/v1.json";
"#;
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_rust::LANGUAGE.into())
            .unwrap();
        let tree = parser.parse(source, None).unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        let (sites, notes) = index_literals(tree.root_node(), source, "rust", &[], deadline);
        assert!(notes.is_empty(), "{notes:?}");

        let inner = sites
            .iter()
            .find(|site| site.value == "protocols/inner-test/v1.json")
            .expect("inner fixture literal must still be indexed");
        assert!(inner.in_cfg_test);

        let outside = sites
            .iter()
            .find(|site| site.value == "protocols/outside/v1.json")
            .expect("outside literal must be indexed");
        assert!(!outside.in_cfg_test);
    }
}
