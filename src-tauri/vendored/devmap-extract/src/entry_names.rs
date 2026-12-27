//! String literals that name something a runtime looks up by name.
//!
//! A host program names a GPU kernel with a string — Rust
//! `rt.pipeline("mlp_silu")`, Swift `library.makeFunction(name: "mlp_silu")`,
//! Objective-C `[library newFunctionWithName:@"mlp_silu"]`, metal-cpp
//! `NS::String::string("mlp_silu", …)`, PyObjC
//! `library.newFunctionWithName_("mlp_silu")` — and just as often hands it to a
//! wrapper (`pipeline(rt, "x", WHAT)`), keeps it in a dispatch table
//! (`("encoder_attn_rows_h256_r16_g32", 16, 32)`) or in a constant. So the
//! literal is recorded wherever it is, as a [`ReferenceKind::EntryName`]; which
//! literals name a kernel is the resolver's question, answered from the
//! entry points the index holds.
//!
//! Only a literal whose whole text is an identifier qualifies — the only shape a
//! lookup by name accepts. An escape sequence, an interpolation, whitespace or
//! punctuation makes it a message, a path or a format, never a name.
//!
//! **Nothing here walks upward.** The owner of a literal and the constant it
//! initializes are carried down the descent, recomputed only on entering a
//! callable. Asking each literal for its ancestors instead is quadratic in
//! nesting depth: a 10,000-segment `Path(...) / "d0" / "d1" / …` chain is
//! 10,000 literals each 10,000 levels deep, and took 107 s that way.

use std::sync::{Arc, OnceLock};

use crate::syntax::{Node, TreeCursor};
use tree_sitter::Language;

use crate::model::{ExtractedReference, ReferenceKind};

/// Longest literal read as a name. No entry point in any corpus measured comes
/// near it; past it the text is data.
const MAX_ENTRY_NAME_BYTES: usize = 128;

/// Most syntax-tree nodes one file's pass visits before it stops.
const MAX_NODES: usize = 2_000_000;

const FLAG_LITERAL: u8 = 1 << 0;
const FLAG_CONTENT: u8 = 1 << 1;
const FLAG_OPENS_CALLABLE: u8 = 1 << 2;
const FLAG_DELIMITER: u8 = 1 << 3;
const FLAG_STRING_START: u8 = 1 << 4;
const FLAG_BOUND_NODE: u8 = 1 << 5;
const FLAG_BOUND_IDENT: u8 = 1 << 6;

const OPENS_CALLABLE_KINDS: &[&str] = &[
    "function_item",
    "closure_expression",
    "function_definition",
    "function_declaration",
    "method_definition",
    "method_declaration",
    "lambda",
    "lambda_expression",
    "lambda_literal",
    "init_declaration",
    "deinit_declaration",
    "computed_property",
    "subscript_declaration",
    "block_literal",
];

/// Precomputed per-language `kind_id` classification table for [`collect`].
struct EntryKinds {
    flags: Box<[u8]>,
}

impl EntryKinds {
    fn build(lang: &str, language: &Language) -> Self {
        let mut flags = vec![0u8; language.node_kind_count()];
        let mut set = |kind: &str, bit: u8| {
            let id = language.id_for_node_kind(kind, true);
            if id != 0 {
                if let Some(slot) = flags.get_mut(id as usize) {
                    *slot |= bit;
                }
            }
        };

        if let Some((literals, contents)) = literal_shape(lang) {
            for &k in literals {
                set(k, FLAG_LITERAL);
            }
            for &k in contents {
                set(k, FLAG_CONTENT);
            }
        }
        for &k in OPENS_CALLABLE_KINDS {
            set(k, FLAG_OPENS_CALLABLE);
        }
        set("string_start", FLAG_DELIMITER | FLAG_STRING_START);
        set("string_end", FLAG_DELIMITER);

        match lang {
            "rust" => {
                set("const_item", FLAG_BOUND_NODE);
                set("static_item", FLAG_BOUND_NODE);
            }
            "python" => {
                set("assignment", FLAG_BOUND_NODE);
                set("identifier", FLAG_BOUND_IDENT);
            }
            "swift" => {
                set("property_declaration", FLAG_BOUND_NODE);
                set("simple_identifier", FLAG_BOUND_IDENT);
            }
            "c" | "cpp" | "objc" | "cuda" => {
                set("init_declarator", FLAG_BOUND_NODE);
                set("identifier", FLAG_BOUND_IDENT);
                set("field_identifier", FLAG_BOUND_IDENT);
            }
            _ => {}
        }

        Self {
            flags: flags.into_boxed_slice(),
        }
    }

    #[inline]
    fn flags_of(&self, node: Node) -> u8 {
        self.flags
            .get(node.kind_id() as usize)
            .copied()
            .unwrap_or(0)
    }

    #[inline]
    fn has(&self, node: Node, bit: u8) -> bool {
        (self.flags_of(node) & bit) != 0
    }
}

fn entry_kinds_for(lang: &str, language: &Language) -> Option<&'static EntryKinds> {
    static RUST: OnceLock<EntryKinds> = OnceLock::new();
    static SWIFT: OnceLock<EntryKinds> = OnceLock::new();
    static C: OnceLock<EntryKinds> = OnceLock::new();
    static CPP: OnceLock<EntryKinds> = OnceLock::new();
    static OBJC: OnceLock<EntryKinds> = OnceLock::new();
    static CUDA: OnceLock<EntryKinds> = OnceLock::new();
    static PYTHON: OnceLock<EntryKinds> = OnceLock::new();

    let cell = match lang {
        "rust" => &RUST,
        "swift" => &SWIFT,
        "c" => &C,
        "cpp" => &CPP,
        "objc" => &OBJC,
        "cuda" => &CUDA,
        "python" => &PYTHON,
        _ => return None,
    };
    Some(cell.get_or_init(|| EntryKinds::build(lang, language)))
}

/// How each host grammar spells a plain string literal: the literal's node
/// kinds, and the one content node a literal with no escape or interpolation
/// holds. A grammar absent here is not a host language this pass reads.
fn literal_shape(lang: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    Some(match lang {
        "rust" => (
            &["string_literal", "raw_string_literal"],
            &["string_content"],
        ),
        "swift" => (&["line_string_literal"], &["line_str_text"]),
        "c" | "cpp" | "objc" | "cuda" => (
            &["string_literal", "raw_string_literal"],
            &["string_content", "raw_string_content"],
        ),
        "python" => (&["string"], &["string_content"]),
        _ => return None,
    })
}

/// What a node's descendants inherit: the callable that owns them, and — only
/// outside every callable — the top-level constant whose initializer they sit
/// in.
#[derive(Clone)]
struct Context {
    owner: Option<Arc<str>>,
    binding: Option<Arc<str>>,
}

/// Every identifier-shaped string literal in `root`, as an `EntryName`
/// reference owned by its enclosing callable — or, at the top level, carrying
/// the constant it initializes as `assigned_to` so the resolver can hand the
/// edge to whatever reads that constant.
///
/// Returns `false` when the walk ran out of its node budget or the extraction
/// deadline, so the caller can refuse the file rather than publish a partial
/// read as a complete one.
pub(crate) fn collect(
    root: Node,
    source: &str,
    lang: &str,
    file_symbol_name: &str,
    references: &mut Vec<ExtractedReference>,
    deadline: std::time::Instant,
) -> bool {
    let Some(kinds) = entry_kinds_for(lang, &root.language()) else {
        return true;
    };
    let mut stack = vec![(
        root,
        Context {
            owner: None,
            binding: None,
        },
    )];
    let mut cursor = root.walk();
    let mut visited = 0usize;
    while let Some((node, context)) = stack.pop() {
        visited += 1;
        if visited > MAX_NODES
            || (visited.is_multiple_of(4_096) && crate::treesitter::extraction_overran(deadline))
        {
            return false;
        }
        let flags = kinds.flags_of(node);
        if (flags & FLAG_LITERAL) != 0 {
            if let Some(name) = identifier_text(node, source, kinds, &mut cursor) {
                references.push(ExtractedReference {
                    name,
                    kind: ReferenceKind::EntryName,
                    span: crate::treesitter::node_span(node),
                    enclosing_symbol: context.owner.as_deref().map(str::to_string),
                    assigned_to: context.binding.as_deref().map(str::to_string),
                    receiver_expr: None,
                    access_mode: None,
                });
            }
            continue;
        }
        let inner = if (flags & FLAG_OPENS_CALLABLE) != 0 {
            let probe = node.child_by_field_name("body").unwrap_or(node);
            Context {
                owner: crate::treesitter::enclosing_callable_qualified(
                    probe,
                    source,
                    file_symbol_name,
                )
                .map(Arc::from)
                .or_else(|| context.owner.clone()),
                binding: None,
            }
        } else if context.owner.is_none() && (flags & FLAG_BOUND_NODE) != 0 {
            match bound_name(node, source, lang, kinds, &mut cursor) {
                Some(name) => Context {
                    owner: None,
                    binding: Some(Arc::from(name)),
                },
                None => context,
            }
        } else {
            context
        };
        cursor.reset(node);
        if cursor.goto_first_child() {
            loop {
                let child = cursor.node();
                if child.is_named() {
                    stack.push((child, inner.clone()));
                }
                if !cursor.goto_next_sibling() {
                    break;
                }
            }
        }
    }
    true
}

/// The literal's text when it is exactly one content node that is an
/// identifier, else `None`.
fn identifier_text<'tree>(
    node: Node<'tree>,
    source: &str,
    kinds: &EntryKinds,
    cursor: &mut TreeCursor<'tree>,
) -> Option<String> {
    cursor.reset(node);
    let mut content: Option<Node<'tree>> = None;
    if cursor.goto_first_child() {
        loop {
            let child = cursor.node();
            if child.is_named() && !kinds.has(child, FLAG_DELIMITER) {
                if content.is_some() {
                    return None;
                }
                content = Some(child);
            }
            if !cursor.goto_next_sibling() {
                break;
            }
        }
    }
    let content = content?;
    if !kinds.has(content, FLAG_CONTENT) {
        return None;
    }
    // A Python `b"…"` is bytes, not a name a lookup accepts as `str`.
    if node
        .named_child(0)
        .filter(|start| kinds.has(*start, FLAG_STRING_START))
        .and_then(|start| source.get(start.byte_range()))
        .is_some_and(|prefix| prefix.to_ascii_lowercase().contains('b'))
    {
        return None;
    }
    let text = source.get(content.byte_range())?;
    let identifier = text.len() >= 2
        && text.len() <= MAX_ENTRY_NAME_BYTES
        && text
            .bytes()
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
    identifier.then(|| text.to_string())
}

/// The constant `node` declares, when it is a top-level binding whose
/// initializer can hold a name string: a Rust `const`/`static`, a Python
/// assignment to one name, a Swift `let`/`var`, a C-family `init_declarator`.
fn bound_name<'tree>(
    node: Node<'tree>,
    source: &str,
    lang: &str,
    kinds: &EntryKinds,
    cursor: &mut TreeCursor<'tree>,
) -> Option<String> {
    let text = |node: Node| source.get(node.byte_range()).map(str::to_string);
    match lang {
        "rust" => node.child_by_field_name("name").and_then(text),
        "python" => {
            let left = node.child_by_field_name("left")?;
            kinds
                .has(left, FLAG_BOUND_IDENT)
                .then(|| text(left))
                .flatten()
        }
        "swift" => {
            let pattern = node.child_by_field_name("name")?;
            if kinds.has(pattern, FLAG_BOUND_IDENT) {
                return text(pattern);
            }
            cursor.reset(pattern);
            if cursor.goto_first_child() {
                loop {
                    let child = cursor.node();
                    if child.is_named() && kinds.has(child, FLAG_BOUND_IDENT) {
                        return text(child);
                    }
                    if !cursor.goto_next_sibling() {
                        break;
                    }
                }
            }
            None
        }
        "c" | "cpp" | "objc" | "cuda" => {
            let mut declarator = node.child_by_field_name("declarator")?;
            for _ in 0..8 {
                if kinds.has(declarator, FLAG_BOUND_IDENT) {
                    return text(declarator);
                }
                declarator = declarator.child_by_field_name("declarator")?;
            }
            None
        }
        _ => None,
    }
}
