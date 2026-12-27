//! C# `using` directives and `namespace` scopes (`ft-b9d21ab4` C# slice).
//!
//! Extracts all four C# `using_directive` forms:
//! - `using Foo.Bar;` (namespace directive)
//! - `using Alias = Foo.Bar;` / `using Alias = Foo.Bar.Target;` (alias directive)
//! - `using static Foo.Bar.Util;` (static type directive)
//! - `global using ...;` (compilation-wide global directive)
//!
//! Also collects lexical `namespace_declaration` and
//! `file_scoped_namespace_declaration` spans so `devmap-resolve`'s
//! `csharp_using.rs` can resolve same-namespace, `using Namespace;`,
//! `using Alias = ...;`, and `using static` lookups accurately while failing
//! closed on `global using` and pre-extraction payloads.

use crate::model::{
    CSharpNamespaceScope, CSharpUsingFact, CSharpUsingKind, ExtractedImport, TextRange,
    MAX_CSHARP_NAMESPACE_SCOPES_PER_FILE, MAX_CSHARP_USINGS_PER_FILE,
};
use crate::syntax::Node;
use crate::treesitter::{bounded_parent, get_child_text, get_node_text, node_span};

#[derive(Debug, Default)]
pub(crate) struct CSharpUsingExtraction {
    pub(crate) usings: Vec<CSharpUsingFact>,
    pub(crate) namespace_scopes: Vec<CSharpNamespaceScope>,
    pub(crate) capped: bool,
    pub(crate) diagnostics: Vec<String>,
}

struct ParsedUsing {
    kind: CSharpUsingKind,
    target: String,
    alias: Option<String>,
    is_global: bool,
}

/// Normalize a C# namespace or type target written in a `using` directive or
/// `namespace` declaration: strips whitespace, leading `global::`, and generic
/// type argument lists (`List<int>` -> `List`).
pub(crate) fn normalize_csharp_target(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    let mut angle_depth: usize = 0;
    for ch in raw.chars() {
        match ch {
            '<' => angle_depth += 1,
            '>' => angle_depth = angle_depth.saturating_sub(1),
            c if angle_depth == 0 && !c.is_whitespace() => cleaned.push(c),
            _ => {}
        }
    }
    let stripped = cleaned
        .strip_prefix("global::")
        .unwrap_or(&cleaned)
        .replace("::", ".");
    stripped.trim_matches('.').to_string()
}

fn parse_using_directive(node: Node, source: &str) -> Option<ParsedUsing> {
    if node.kind() != "using_directive" {
        return None;
    }
    let mut cursor = node.walk();
    let mut is_global = false;
    let mut is_static = false;
    for child in node.children(&mut cursor) {
        match child.kind() {
            "global" => is_global = true,
            "static" => is_static = true,
            _ => {}
        }
    }

    let alias_node = node.child_by_field_name("name");
    let alias = alias_node
        .map(|n| get_node_text(n, source).trim().to_string())
        .filter(|s| !s.is_empty());

    let alias_id = alias_node.map(|n| n.id());
    let mut named_cursor = node.walk();
    let target_node = node.named_children(&mut named_cursor).find(|child| {
        if Some(child.id()) == alias_id {
            return false;
        }
        !matches!(child.kind(), "comment" | "ERROR")
    })?;
    let target = normalize_csharp_target(&get_node_text(target_node, source));
    if target.is_empty() {
        return None;
    }

    let kind = if alias.is_some() {
        CSharpUsingKind::Alias
    } else if is_static {
        CSharpUsingKind::Static
    } else {
        CSharpUsingKind::Namespace
    };

    Some(ParsedUsing {
        kind,
        target,
        alias,
        is_global,
    })
}

/// Extract one C# `using_directive` into [`ExtractedImport`].
pub(crate) fn extract_using(node: Node, source: &str, imports: &mut Vec<ExtractedImport>) {
    let Some(parsed) = parse_using_directive(node, source) else {
        return;
    };
    let imported_names = if parsed.kind == CSharpUsingKind::Static {
        vec!["*".to_string()]
    } else {
        Vec::new()
    };
    let local_names = parsed.alias.iter().cloned().collect();
    imports.push(ExtractedImport {
        raw_import: get_node_text(node, source),
        module_specifier: parsed.target,
        imported_names,
        local_names,
        alias: parsed.alias,
        span: node_span(node),
        path_load: None,
    });
}

fn enclosing_namespace_path(node: Node, source: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut ancestor = bounded_parent(node);
    while let Some(parent) = ancestor {
        if matches!(
            parent.kind(),
            "namespace_declaration" | "file_scoped_namespace_declaration"
        ) {
            if let Some(name) = get_child_text(parent, "name", source) {
                let norm = normalize_csharp_target(&name);
                if !norm.is_empty() {
                    parts.push(norm);
                }
            }
        }
        ancestor = bounded_parent(parent);
    }
    parts.reverse();
    parts
}

fn using_scope_span(node: Node, root: Node, is_global: bool) -> TextRange {
    if is_global {
        return TextRange {
            start_byte: 0,
            end_byte: root.end_byte(),
        };
    }
    let mut ancestor = bounded_parent(node);
    while let Some(parent) = ancestor {
        if parent.kind() == "namespace_declaration" {
            let body = parent.child_by_field_name("body").unwrap_or(parent);
            return TextRange {
                start_byte: body.start_byte(),
                end_byte: body.end_byte(),
            };
        }
        ancestor = bounded_parent(parent);
    }
    TextRange {
        start_byte: 0,
        end_byte: root.end_byte(),
    }
}

/// Collect all C# `using_directive` facts and `namespace` scopes from a parsed
/// C# syntax tree.
pub(crate) fn collect_csharp_usings_and_namespaces(
    root: Node,
    source: &str,
) -> CSharpUsingExtraction {
    let mut out = CSharpUsingExtraction::default();
    let mut stack = vec![root];
    let mut cursor = root.walk();
    while let Some(node) = stack.pop() {
        match node.kind() {
            "namespace_declaration" => {
                if let Some(name) = get_child_text(node, "name", source) {
                    let norm = normalize_csharp_target(&name);
                    if !norm.is_empty() {
                        let mut parts = enclosing_namespace_path(node, source);
                        parts.push(norm);
                        let path = parts.join(".");
                        let body = node.child_by_field_name("body").unwrap_or(node);
                        let span = TextRange {
                            start_byte: body.start_byte(),
                            end_byte: body.end_byte(),
                        };
                        if out.namespace_scopes.len() < MAX_CSHARP_NAMESPACE_SCOPES_PER_FILE {
                            out.namespace_scopes
                                .push(CSharpNamespaceScope { span, path });
                        } else if !out.capped {
                            out.capped = true;
                            out.diagnostics.push(format!(
                                "C# namespace scope cap ({MAX_CSHARP_NAMESPACE_SCOPES_PER_FILE}) reached"
                            ));
                        }
                    }
                }
            }
            "file_scoped_namespace_declaration" => {
                if let Some(name) = get_child_text(node, "name", source) {
                    let path = normalize_csharp_target(&name);
                    if !path.is_empty() {
                        let span = TextRange {
                            start_byte: node.start_byte(),
                            end_byte: root.end_byte(),
                        };
                        if out.namespace_scopes.len() < MAX_CSHARP_NAMESPACE_SCOPES_PER_FILE {
                            out.namespace_scopes
                                .push(CSharpNamespaceScope { span, path });
                        } else if !out.capped {
                            out.capped = true;
                            out.diagnostics.push(format!(
                                "C# namespace scope cap ({MAX_CSHARP_NAMESPACE_SCOPES_PER_FILE}) reached"
                            ));
                        }
                    }
                }
            }
            "using_directive" => {
                if let Some(parsed) = parse_using_directive(node, source) {
                    let scope_span = using_scope_span(node, root, parsed.is_global);
                    if out.usings.len() < MAX_CSHARP_USINGS_PER_FILE {
                        out.usings.push(CSharpUsingFact {
                            kind: parsed.kind,
                            scope_span,
                            target: parsed.target,
                            alias: parsed.alias,
                            is_global: parsed.is_global,
                        });
                    } else if !out.capped {
                        out.capped = true;
                        out.diagnostics.push(format!(
                            "C# using directive cap ({MAX_CSHARP_USINGS_PER_FILE}) reached"
                        ));
                    }
                }
            }
            _ => {}
        }

        cursor.reset(node);
        let start_len = stack.len();
        if cursor.goto_first_child() {
            loop {
                stack.push(cursor.node());
                if !cursor.goto_next_sibling() {
                    break;
                }
            }
            stack[start_len..].reverse();
        }
    }
    out.usings.sort();
    out.usings.dedup();
    out.namespace_scopes.sort();
    out.namespace_scopes.dedup();
    out
}
