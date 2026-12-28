//! Java-only semantic side tables collected during tree-sitter extraction
//! (`docs/devmap/design/cstyle-import-using-lookup-rules.md`, §10.2–§10.3).
//!
//! Runs once per Java file in `treesitter/entry.rs` after `walk_tree`. The
//! presence of `Some(JavaFacts)` on [`Extraction::java_facts`] is also the
//! capability marker distinguishing fresh extractions from pre-`TypeQualifier`
//! cached payloads.

use super::{
    bounded_parent, get_node_text, in_charged_region, walk_deadline_passed, walk_overran,
    DEADLINE_CHECK_STRIDE,
};
use crate::model::{
    ExtractedSymbol, JavaAnonymousSubclass, JavaCtorTypeSpan, JavaFacts, JavaQualifiedType,
    JavaTypeParam, MAX_JAVA_FACTS_PER_FILE,
};
use crate::syntax::Node;
use std::collections::{HashMap, HashSet};

const MAX_QUALIFIER_SEGMENTS: usize = 64;

/// Collect all Java-specific side tables for a single parsed Java AST.
pub(super) fn collect_java_facts(
    root: Node,
    source: &str,
    symbols: &[ExtractedSymbol],
) -> JavaFacts {
    let mut facts = JavaFacts::default();
    let mut private_spans: Vec<(usize, usize)> = Vec::new();
    let mut interface_static_spans: HashSet<(usize, usize)> = HashSet::new();
    let mut worklist = vec![root];
    let mut since_check = 0u32;

    while let Some(node) = worklist.pop() {
        since_check += 1;
        if since_check >= DEADLINE_CHECK_STRIDE {
            since_check = 0;
            if walk_deadline_passed() {
                break;
            }
        }
        if walk_overran() {
            break;
        }
        if in_charged_region(node) {
            continue;
        }

        match node.kind() {
            "scoped_type_identifier" if !is_nested_inside_scoped_type(node) => {
                collect_qualified_type_segments(node, source, &mut facts.qualified_types);
            }
            "type_parameters" => {
                collect_scoped_type_parameters(node, source, &mut facts.type_parameters);
            }
            "object_creation_expression" => {
                collect_ctor_and_anonymous_subclass(
                    node,
                    source,
                    &mut facts.constructor_type_spans,
                    &mut facts.anonymous_subclasses,
                );
            }
            "method_declaration" => {
                if has_modifier(node, "private") {
                    private_spans.push((node.start_byte(), node.end_byte()));
                }
                if has_modifier(node, "static")
                    && bounded_parent(node).is_some_and(|parent| parent.kind() == "interface_body")
                {
                    interface_static_spans.insert((node.start_byte(), node.end_byte()));
                }
            }
            "class_declaration"
            | "interface_declaration"
            | "enum_declaration"
            | "record_declaration" => {
                if has_modifier(node, "private") {
                    private_spans.push((node.start_byte(), node.end_byte()));
                }
            }
            "field_access" | "method_invocation" => {
                if let Some(object) = node.child_by_field_name("object") {
                    if object.kind() == "identifier" {
                        facts.static_receiver_sites.push(object.start_byte());
                    }
                }
            }
            "method_reference" => {
                if let Some(target) = node.named_child(0) {
                    let is_ctor_ref = node
                        .child_count()
                        .checked_sub(1)
                        .and_then(|idx| u32::try_from(idx).ok())
                        .and_then(|idx| node.child(idx))
                        .is_some_and(|last| last.kind() == "new");
                    if is_ctor_ref {
                        if target.kind() != "array_type" {
                            let mut segments = Vec::new();
                            type_segments(target, source, &mut segments);
                            let (type_start, type_end) = segments
                                .last()
                                .map(|&(start, end, _)| (start, end))
                                .unwrap_or((target.start_byte(), target.end_byte()));
                            facts.constructor_type_spans.push(JavaCtorTypeSpan {
                                call_start: node.start_byte(),
                                call_end: node.end_byte(),
                                type_start,
                                type_end,
                            });
                        }
                    } else if target.kind() == "identifier" {
                        facts.static_receiver_sites.push(target.start_byte());
                    }
                }
            }
            _ => {}
        }

        let mut cursor = node.walk();
        let children: Vec<Node> = node.named_children(&mut cursor).collect();
        for child in children.into_iter().rev() {
            worklist.push(child);
        }
    }

    if !private_spans.is_empty() {
        let by_span: HashMap<(usize, usize), &str> = symbols
            .iter()
            .map(|sym| {
                (
                    (sym.span.start_byte, sym.span.end_byte),
                    sym.qualified_name.as_str(),
                )
            })
            .collect();
        for span in private_spans {
            if let Some(&qname) = by_span.get(&span) {
                facts.private_members.push(qname.to_string());
            }
        }
    }

    if !interface_static_spans.is_empty() {
        // Record a qualified name as interface-static only when every method
        // symbol sharing that qualified name in the file is an interface static
        // method (so a mixed `static m()` + `default m(int)` overload set stays
        // inheritable).
        let mut counts: HashMap<&str, (usize, usize)> = HashMap::new();
        for sym in symbols {
            let entry = counts.entry(sym.qualified_name.as_str()).or_insert((0, 0));
            entry.0 += 1;
            if interface_static_spans.contains(&(sym.span.start_byte, sym.span.end_byte)) {
                entry.1 += 1;
            }
        }
        for (qname, (total, static_count)) in counts {
            if static_count > 0 && static_count == total {
                facts.interface_static_methods.push(qname.to_string());
            }
        }
    }

    facts.qualified_types.sort();
    facts.qualified_types.dedup();
    facts.qualified_types.truncate(MAX_JAVA_FACTS_PER_FILE);

    facts.type_parameters.sort();
    facts.type_parameters.dedup();
    facts.type_parameters.truncate(MAX_JAVA_FACTS_PER_FILE);

    facts.constructor_type_spans.sort();
    facts.constructor_type_spans.dedup();
    facts
        .constructor_type_spans
        .truncate(MAX_JAVA_FACTS_PER_FILE);

    facts.anonymous_subclasses.sort();
    facts.anonymous_subclasses.dedup();
    facts.anonymous_subclasses.truncate(MAX_JAVA_FACTS_PER_FILE);

    facts.private_members.sort();
    facts.private_members.dedup();
    facts.private_members.truncate(MAX_JAVA_FACTS_PER_FILE);

    facts.interface_static_methods.sort();
    facts.interface_static_methods.dedup();
    facts
        .interface_static_methods
        .truncate(MAX_JAVA_FACTS_PER_FILE);

    facts.static_receiver_sites.sort_unstable();
    facts.static_receiver_sites.dedup();
    facts
        .static_receiver_sites
        .truncate(MAX_JAVA_FACTS_PER_FILE);

    facts
}

/// Whether `node` is the left/qualifier part of an enclosing
/// `scoped_type_identifier` (possibly wrapped in `generic_type` or
/// `annotated_type`), so we emit each full qualifier chain once from its
/// outermost `scoped_type_identifier`.
fn is_nested_inside_scoped_type(node: Node) -> bool {
    let mut current = node;
    while let Some(parent) = bounded_parent(current) {
        match parent.kind() {
            "scoped_type_identifier" => return true,
            "generic_type" => {
                if parent
                    .named_child(0)
                    .is_some_and(|first| first.id() == current.id())
                {
                    current = parent;
                } else {
                    return false;
                }
            }
            "annotated_type" if !matches!(current.kind(), "annotation" | "marker_annotation") => {
                current = parent;
            }
            _ => return false,
        }
    }
    false
}

/// Extract ordered `(leaf_start, leaf_end, name)` segments from a Java type
/// node (`scoped_type_identifier`, `generic_type`, `annotated_type`, or
/// `type_identifier`), stripping generic arguments and type-use annotations.
fn type_segments(node: Node, source: &str, out: &mut Vec<(usize, usize, String)>) {
    let mut stack = vec![node];
    while let Some(current) = stack.pop() {
        if out.len() >= MAX_QUALIFIER_SEGMENTS {
            break;
        }
        match current.kind() {
            "type_identifier" => {
                let text = get_node_text(current, source);
                if !text.is_empty() {
                    out.push((current.start_byte(), current.end_byte(), text));
                }
            }
            "generic_type" => {
                if let Some(base) = current.named_child(0) {
                    stack.push(base);
                }
            }
            "annotated_type" => {
                let mut cursor = current.walk();
                let inner = current.named_children(&mut cursor).find(|child| {
                    !matches!(
                        child.kind(),
                        "annotation"
                            | "marker_annotation"
                            | "comment"
                            | "line_comment"
                            | "block_comment"
                    )
                });
                if let Some(inner) = inner {
                    stack.push(inner);
                }
            }
            "scoped_type_identifier" => {
                let mut cursor = current.walk();
                let parts: Vec<Node> = current
                    .named_children(&mut cursor)
                    .filter(|child| {
                        !matches!(
                            child.kind(),
                            "annotation"
                                | "marker_annotation"
                                | "comment"
                                | "line_comment"
                                | "block_comment"
                        )
                    })
                    .collect();
                for part in parts.into_iter().rev() {
                    stack.push(part);
                }
            }
            _ => {}
        }
    }
}

/// Emit every prefix spelling of a `scoped_type_identifier`:
/// `p.Outer.Inner` -> `(p, "p")`, `(Outer, "p.Outer")`, `(Inner, "p.Outer.Inner")`.
/// `AAClass<String>.BBClass` -> `(AAClass, "AAClass")`, `(BBClass, "AAClass.BBClass")`.
/// `Range.@Nullable Spans` -> `(Range, "Range")`, `(Spans, "Range.Spans")`.
fn collect_qualified_type_segments(node: Node, source: &str, out: &mut Vec<JavaQualifiedType>) {
    let mut segments = Vec::new();
    type_segments(node, source, &mut segments);
    if segments.len() < 2 {
        return;
    }
    let mut prefix = String::new();
    for (index, (start_byte, end_byte, name)) in segments.into_iter().enumerate() {
        if index > 0 {
            prefix.push('.');
        }
        prefix.push_str(&name);
        out.push(JavaQualifiedType {
            start_byte,
            end_byte,
            spelling: prefix.clone(),
        });
    }
}

/// Collect every `type_parameter` name inside `type_parameters`, scoped to the
/// enclosing class/interface/record/enum/method/constructor declaration span.
fn collect_scoped_type_parameters(node: Node, source: &str, out: &mut Vec<JavaTypeParam>) {
    let Some(scope_node) = bounded_parent(node) else {
        return;
    };
    let scope_start = scope_node.start_byte();
    let scope_end = scope_node.end_byte();
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() != "type_parameter" {
            continue;
        }
        let mut inner = child.walk();
        let param_name = child
            .named_children(&mut inner)
            .find(|grand| grand.kind() == "type_identifier")
            .map(|grand| get_node_text(grand, source));
        if let Some(name) = param_name.filter(|name| !name.is_empty()) {
            out.push(JavaTypeParam {
                scope_start,
                scope_end,
                name,
            });
        }
    }
}

/// Record the constructed type's leaf segment span (strictly excluding type
/// arguments like `<a.Box>` and call arguments after `(`) for every
/// `object_creation_expression`, plus anonymous-subclass heritage when a
/// `class_body` child is present.
fn collect_ctor_and_anonymous_subclass(
    node: Node,
    source: &str,
    ctor_spans: &mut Vec<JavaCtorTypeSpan>,
    anon_subclasses: &mut Vec<JavaAnonymousSubclass>,
) {
    let Some(type_node) = node.child_by_field_name("type") else {
        return;
    };
    let mut segments = Vec::new();
    type_segments(type_node, source, &mut segments);
    let (type_start, type_end) = segments
        .last()
        .map(|&(start, end, _)| (start, end))
        .unwrap_or((type_node.start_byte(), type_node.end_byte()));
    ctor_spans.push(JavaCtorTypeSpan {
        call_start: node.start_byte(),
        call_end: node.end_byte(),
        type_start,
        type_end,
    });

    let mut cursor = node.walk();
    let Some(body) = node
        .named_children(&mut cursor)
        .find(|child| child.kind() == "class_body")
    else {
        return;
    };
    if segments.is_empty() {
        return;
    }
    let supertype = segments
        .iter()
        .map(|(_, _, seg)| seg.as_str())
        .collect::<Vec<_>>()
        .join(".");
    anon_subclasses.push(JavaAnonymousSubclass {
        body_start: body.start_byte(),
        body_end: body.end_byte(),
        supertype,
        type_start: type_node.start_byte(),
    });
}

/// Whether a Java declaration node carries an explicit modifier keyword
/// (`private`, `static`, etc.).
fn has_modifier(node: Node, keyword: &str) -> bool {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() != "modifiers" {
            continue;
        }
        let mut mod_cursor = child.walk();
        for tok in child.children(&mut mod_cursor) {
            if tok.kind() == keyword {
                return true;
            }
        }
    }
    false
}
