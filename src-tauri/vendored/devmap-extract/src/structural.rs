//! Structural object-shape extraction for JS/TS/TSX/Svelte.
//!
//! Collects four kinds of structural facts in a single bounded AST pass:
//! 1. Module-level factory return shapes (`function makeStore() { ... return { store, graph }; }`)
//!    along with unmodified `const` local initializer bindings inside the factory block.
//! 2. TypeScript structural object type aliases (`type Auth = { user: string; signOut: () => void }`).
//! 3. `createContext<T>(...)` context-to-type bindings.
//! 4. JSX `<Context.Provider value={...}>` provider-value bindings.
//!
//! Sound abstention: any mutated, reassigned, non-`const`, duplicate, or
//! conditionally bound factory local is recorded as `StructuralValueExpr::Opaque`,
//! and any factory with multiple or conditional return statements is skipped.

use crate::model::{
    FactoryLocalInit, StructuralProperty, StructuralShapeFact, StructuralValueExpr,
};
use crate::syntax::Node;
use crate::treesitter::{is_module_level, push_named_children, walk_deadline_passed};
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// Maximum object-literal nesting depth extracted into `StructuralProperty::Nested`.
const MAX_NESTING: usize = 4;
/// Nodes between walk-deadline checks.
const DEADLINE_STRIDE: usize = 4096;

pub(crate) fn collect(root: Node, source: &str) -> Vec<StructuralShapeFact> {
    let mut facts = Vec::new();
    let mut cursor = root.walk();
    let mut worklist = vec![root];
    let mut visited = 0usize;

    while let Some(node) = worklist.pop() {
        visited += 1;
        if visited.is_multiple_of(DEADLINE_STRIDE) && walk_deadline_passed() {
            return Vec::new();
        }
        match node.kind() {
            "function_declaration" | "generator_function_declaration" => {
                if let Some(fact) = function_factory_fact(node, source) {
                    facts.push(fact);
                }
            }
            "variable_declarator" => {
                if let Some(fact) = const_factory_fact(node, source) {
                    facts.push(fact);
                } else if let Some(fact) = create_context_fact(node, source) {
                    facts.push(fact);
                }
            }
            "type_alias_declaration" => {
                if let Some(fact) = type_alias_fact(node, source) {
                    facts.push(fact);
                }
            }
            "jsx_opening_element" | "jsx_self_closing_element" => {
                if let Some(fact) = jsx_context_provider_fact(node, source) {
                    facts.push(fact);
                }
            }
            _ => {}
        }
        let mark = worklist.len();
        push_named_children(node, &mut cursor, &mut worklist);
        worklist[mark..].reverse();
    }

    facts.sort_by_key(|f| f.start_byte());
    facts
}

fn text<'a>(node: Node, source: &'a str) -> &'a str {
    source.get(node.start_byte()..node.end_byte()).unwrap_or("")
}

fn is_wrapper(kind: &str) -> bool {
    matches!(
        kind,
        "as_expression"
            | "satisfies_expression"
            | "parenthesized_expression"
            | "non_null_expression"
            | "type_assertion"
            | "await_expression"
    )
}

fn unwrap(mut node: Node) -> Node {
    while is_wrapper(node.kind()) {
        let inner = if node.kind() == "type_assertion" {
            u32::try_from(node.named_child_count().saturating_sub(1))
                .ok()
                .and_then(|idx| node.named_child(idx))
        } else {
            node.named_child(0)
        };
        match inner {
            Some(inner) => node = inner,
            None => break,
        }
    }
    node
}

fn key_text(key: Node, source: &str) -> Option<String> {
    match key.kind() {
        "property_identifier" | "number" => Some(text(key, source).to_string()),
        "string" => {
            let raw = text(key, source);
            let inner = raw.get(1..raw.len().checked_sub(1)?)?;
            (!inner.contains('\\')).then(|| inner.to_string())
        }
        _ => None,
    }
}

/// Dotted identifier path (`foo`, `ns.foo`, `a.b.c`), rejecting computed or call segments.
fn dotted_path(node: Node, source: &str) -> Option<String> {
    let node = unwrap(node);
    match node.kind() {
        "identifier" | "property_identifier" => {
            let t = text(node, source);
            (!t.is_empty()).then(|| t.to_string())
        }
        "member_expression" => {
            let obj = dotted_path(node.child_by_field_name("object")?, source)?;
            let prop = node
                .child_by_field_name("property")
                .filter(|p| p.kind() == "property_identifier")?;
            Some(format!("{obj}.{}", text(prop, source)))
        }
        _ => None,
    }
}

/// Extract a single bare nominal/alias type name from a TS type annotation,
/// unwrapping `Promise<T>`, `Readonly<T>`, `T | null | undefined`, and parentheses.
fn extract_bare_type_name(node: Node, source: &str) -> Option<String> {
    let mut current = node;
    for _ in 0..8 {
        match current.kind() {
            "type_annotation" | "parenthesized_type" | "readonly_type" => {
                current = current.named_child(0)?;
            }
            "type_identifier" | "identifier" => {
                let name = text(current, source).trim();
                return (!name.is_empty()).then(|| name.to_string());
            }
            "nested_type_identifier" => {
                // `ns.Auth` -> `Auth`
                let idx = u32::try_from(current.named_child_count().checked_sub(1)?).ok()?;
                let last = current.named_child(idx)?;
                let name = text(last, source).trim();
                return (!name.is_empty()).then(|| name.to_string());
            }
            "generic_type" => {
                let base = current
                    .child_by_field_name("name")
                    .map(|n| text(n, source))
                    .unwrap_or("");
                if matches!(base, "Promise" | "Readonly" | "Partial" | "Required") {
                    let args = current.child_by_field_name("type_arguments")?;
                    current = args.named_child(0)?;
                } else {
                    return (!base.is_empty()).then(|| base.to_string());
                }
            }
            "union_type" => {
                let mut cursor = current.walk();
                let non_nullish: Vec<Node> = current
                    .named_children(&mut cursor)
                    .filter(|child| {
                        let t = text(*child, source).trim();
                        !matches!(t, "null" | "undefined" | "void")
                    })
                    .collect();
                if non_nullish.len() == 1 {
                    current = non_nullish[0];
                } else {
                    return None;
                }
            }
            _ => return None,
        }
    }
    None
}

fn is_nested_callable_or_class(kind: &str) -> bool {
    matches!(
        kind,
        "function_declaration"
            | "generator_function_declaration"
            | "function_expression"
            | "generator_function"
            | "arrow_function"
            | "method_definition"
            | "class_declaration"
            | "abstract_class_declaration"
            | "class"
    )
}

fn is_conditional_container(kind: &str) -> bool {
    matches!(
        kind,
        "if_statement"
            | "else_clause"
            | "ternary_expression"
            | "for_statement"
            | "for_in_statement"
            | "while_statement"
            | "do_statement"
            | "switch_case"
            | "switch_default"
            | "try_statement"
            | "catch_clause"
            | "finally_clause"
    )
}

fn function_factory_fact(function: Node, source: &str) -> Option<StructuralShapeFact> {
    if !is_module_level(function) {
        return None;
    }
    let name_node = function
        .child_by_field_name("name")
        .filter(|n| n.kind() == "identifier")?;
    let name = text(name_node, source).to_string();
    let return_type = function
        .child_by_field_name("return_type")
        .and_then(|rt| extract_bare_type_name(rt, source));
    let body = function.child_by_field_name("body")?;
    let (properties, local_inits) = extract_factory_body(body, source)?;
    Some(StructuralShapeFact::Factory {
        name,
        start_byte: function.start_byte(),
        return_type,
        properties,
        local_inits,
    })
}

fn const_factory_fact(declarator: Node, source: &str) -> Option<StructuralShapeFact> {
    if !is_module_level(declarator) {
        return None;
    }
    let is_const = declarator
        .parent()
        .filter(|p| p.kind() == "lexical_declaration")
        .and_then(|p| p.child(0))
        .is_some_and(|kw| kw.kind() == "const");
    if !is_const {
        return None;
    }
    let name_node = declarator
        .child_by_field_name("name")
        .filter(|n| n.kind() == "identifier")?;
    let value = unwrap(declarator.child_by_field_name("value")?);
    if !matches!(
        value.kind(),
        "arrow_function" | "function_expression" | "generator_function"
    ) {
        return None;
    }
    let return_type = value
        .child_by_field_name("return_type")
        .and_then(|rt| extract_bare_type_name(rt, source));
    let body = value.child_by_field_name("body")?;
    let (properties, local_inits) = extract_factory_body(body, source)?;
    Some(StructuralShapeFact::Factory {
        name: text(name_node, source).to_string(),
        start_byte: declarator.start_byte(),
        return_type,
        properties,
        local_inits,
    })
}

fn extract_factory_body(
    body: Node,
    source: &str,
) -> Option<(Vec<StructuralProperty>, Vec<FactoryLocalInit>)> {
    let unwrapped = unwrap(body);
    if unwrapped.kind() == "object" {
        return Some((extract_object_properties(unwrapped, source, 0), Vec::new()));
    }
    if unwrapped.kind() != "statement_block" {
        return None;
    }

    // Collect every `return_statement` belonging directly to this factory.
    let mut returns = Vec::new();
    let mut cursor = unwrapped.walk();
    let mut stack = vec![unwrapped];
    while let Some(node) = stack.pop() {
        if node.id() != unwrapped.id() && is_nested_callable_or_class(node.kind()) {
            continue;
        }
        if node.kind() == "return_statement" {
            returns.push(node);
            continue;
        }
        push_named_children(node, &mut cursor, &mut stack);
    }
    let [ret_stmt] = returns.as_slice() else {
        return None;
    };
    // Reject conditional returns (`if (cond) return { ... }`).
    let mut anc = ret_stmt.parent();
    while let Some(parent) = anc {
        if parent.id() == unwrapped.id() {
            break;
        }
        if is_conditional_container(parent.kind()) {
            return None;
        }
        anc = parent.parent();
    }

    let ret_expr = unwrap(ret_stmt.named_child(0)?);
    let (properties, excluded_local) = if ret_expr.kind() == "object" {
        (extract_object_properties(ret_expr, source, 0), None)
    } else if ret_expr.kind() == "identifier" {
        let local_name = text(ret_expr, source);
        let obj_props =
            extract_returned_local_object(unwrapped, local_name, ret_stmt.start_byte(), source)?;
        (obj_props, Some(local_name.to_string()))
    } else {
        return None;
    };

    let local_inits = collect_factory_local_inits(
        unwrapped,
        ret_stmt.start_byte(),
        excluded_local.as_deref(),
        source,
    );
    Some((properties, local_inits))
}

fn extract_returned_local_object(
    block: Node,
    local_name: &str,
    before_byte: usize,
    source: &str,
) -> Option<Vec<StructuralProperty>> {
    let mut cursor = block.walk();
    let mut decls = Vec::new();
    let mut non_const = false;
    for stmt in block.named_children(&mut cursor) {
        if !matches!(stmt.kind(), "lexical_declaration" | "variable_declaration") {
            continue;
        }
        let is_const = stmt.kind() == "lexical_declaration"
            && stmt.child(0).is_some_and(|kw| kw.kind() == "const");
        let mut dcursor = stmt.walk();
        for child in stmt.named_children(&mut dcursor) {
            if child.kind() != "variable_declarator" {
                continue;
            }
            if child
                .child_by_field_name("name")
                .is_some_and(|n| n.kind() == "identifier" && text(n, source) == local_name)
            {
                if is_const {
                    decls.push(child);
                } else {
                    non_const = true;
                }
            }
        }
    }
    if non_const {
        return None;
    }
    let [decl] = decls.as_slice() else {
        return None;
    };
    if decl.start_byte() >= before_byte {
        return None;
    }
    let init = unwrap(decl.child_by_field_name("value")?);
    if init.kind() != "object" {
        return None;
    }
    let mut props = extract_object_properties(init, source, 0);
    // If `local_name` is mutated anywhere in `block`, mark `Unknown` so the
    // resolver abstains on any potentially overwritten key.
    let mut mutated_set = HashSet::new();
    let mut tracked = HashSet::new();
    tracked.insert(local_name.to_string());
    collect_mutated_locals(block, &tracked, &mut mutated_set, source);
    if mutated_set.contains(local_name) {
        props.clear();
        props.push(StructuralProperty::Unknown);
    }
    Some(props)
}

fn extract_object_properties(object: Node, source: &str, depth: usize) -> Vec<StructuralProperty> {
    let mut props = Vec::new();
    let mut cursor = object.walk();
    for member in object.named_children(&mut cursor) {
        match member.kind() {
            "comment" | "html_comment" => continue,
            "spread_element" => {
                let expr = member.named_child(0).map(unwrap);
                let spread = match expr {
                    Some(e) if e.kind() == "call_expression" => e
                        .child_by_field_name("function")
                        .and_then(|f| dotted_path(f, source))
                        .map(|callee| StructuralProperty::Spread {
                            expr: format!("{callee}()"),
                        })
                        .unwrap_or(StructuralProperty::Unknown),
                    Some(e) => dotted_path(e, source)
                        .map(|path| StructuralProperty::Spread { expr: path })
                        .unwrap_or(StructuralProperty::Unknown),
                    None => StructuralProperty::Unknown,
                };
                props.push(spread);
            }
            "shorthand_property_identifier" => {
                let name = text(member, source).to_string();
                props.push(StructuralProperty::Forward {
                    key: name.clone(),
                    value: name,
                });
            }
            "method_definition" => {
                let is_accessor = member
                    .children(&mut member.walk())
                    .any(|c| matches!(c.kind(), "get" | "set"));
                match member
                    .child_by_field_name("name")
                    .and_then(|k| key_text(k, source))
                {
                    Some(key) if is_accessor => props.push(StructuralProperty::Opaque { key }),
                    Some(key) if depth == 0 => props.push(StructuralProperty::Inline { key }),
                    Some(key) => props.push(StructuralProperty::Opaque { key }),
                    None => props.push(StructuralProperty::Unknown),
                }
            }
            "pair" => {
                let Some(key) = member
                    .child_by_field_name("key")
                    .and_then(|k| key_text(k, source))
                else {
                    props.push(StructuralProperty::Unknown);
                    continue;
                };
                if key == "__proto__" {
                    props.push(StructuralProperty::Unknown);
                    continue;
                }
                let value = member.child_by_field_name("value").map(unwrap);
                props.push(match value {
                    Some(v)
                        if matches!(
                            v.kind(),
                            "arrow_function"
                                | "function_expression"
                                | "function"
                                | "generator_function"
                        ) =>
                    {
                        if depth == 0 {
                            StructuralProperty::Inline { key }
                        } else {
                            StructuralProperty::Opaque { key }
                        }
                    }
                    Some(v) if v.kind() == "call_expression" => v
                        .child_by_field_name("function")
                        .and_then(|f| dotted_path(f, source))
                        .map(|callee| StructuralProperty::Call {
                            key: key.clone(),
                            callee,
                        })
                        .unwrap_or(StructuralProperty::Opaque { key }),
                    Some(v) if v.kind() == "identifier" => StructuralProperty::Forward {
                        key,
                        value: text(v, source).to_string(),
                    },
                    Some(v) if v.kind() == "member_expression" => {
                        let base = v
                            .child_by_field_name("object")
                            .and_then(|o| dotted_path(o, source));
                        let prop = v
                            .child_by_field_name("property")
                            .filter(|p| p.kind() == "property_identifier")
                            .map(|p| text(p, source).to_string());
                        match (base, prop) {
                            (Some(base), Some(member)) => {
                                StructuralProperty::Member { key, base, member }
                            }
                            _ => StructuralProperty::Opaque { key },
                        }
                    }
                    Some(v) if v.kind() == "object" && depth < MAX_NESTING => {
                        StructuralProperty::Nested {
                            key,
                            properties: extract_object_properties(v, source, depth + 1),
                        }
                    }
                    _ => StructuralProperty::Opaque { key },
                });
            }
            _ => props.push(StructuralProperty::Unknown),
        }
    }
    props
}

fn extract_value_expr(expr: Node, source: &str, depth: usize) -> StructuralValueExpr {
    let v = unwrap(expr);
    match v.kind() {
        "call_expression" => v
            .child_by_field_name("function")
            .and_then(|f| dotted_path(f, source))
            .map(StructuralValueExpr::Call)
            .unwrap_or(StructuralValueExpr::Opaque),
        "identifier" => {
            let name = text(v, source);
            if name.is_empty() {
                StructuralValueExpr::Opaque
            } else {
                StructuralValueExpr::Ident(name.to_string())
            }
        }
        "member_expression" => {
            let base = v
                .child_by_field_name("object")
                .and_then(|o| dotted_path(o, source));
            let member = v
                .child_by_field_name("property")
                .filter(|p| p.kind() == "property_identifier")
                .map(|p| text(p, source).to_string());
            match (base, member) {
                (Some(base), Some(member)) => StructuralValueExpr::Member { base, member },
                _ => StructuralValueExpr::Opaque,
            }
        }
        "object" if depth < MAX_NESTING => {
            StructuralValueExpr::Object(extract_object_properties(v, source, depth))
        }
        _ => StructuralValueExpr::Opaque,
    }
}

fn collect_factory_local_inits(
    block: Node,
    before_byte: usize,
    excluded_local: Option<&str>,
    source: &str,
) -> Vec<FactoryLocalInit> {
    let mut inits: BTreeMap<String, StructuralValueExpr> = BTreeMap::new();
    let mut callable_consts: HashSet<String> = HashSet::new();
    fn record_init(
        inits: &mut BTreeMap<String, StructuralValueExpr>,
        callable_consts: &mut HashSet<String>,
        excluded_local: Option<&str>,
        name: String,
        expr: StructuralValueExpr,
    ) {
        if excluded_local == Some(name.as_str()) || name.is_empty() {
            return;
        }
        let was_callable = callable_consts.remove(&name);
        inits
            .entry(name)
            .and_modify(|existing| *existing = StructuralValueExpr::Opaque)
            .or_insert(if was_callable {
                StructuralValueExpr::Opaque
            } else {
                expr
            });
    }

    let mut cursor = block.walk();
    for stmt in block.named_children(&mut cursor) {
        if stmt.start_byte() >= before_byte {
            break;
        }
        if !matches!(stmt.kind(), "lexical_declaration" | "variable_declaration") {
            continue;
        }
        let is_const = stmt.kind() == "lexical_declaration"
            && stmt.child(0).is_some_and(|kw| kw.kind() == "const");
        let mut dcursor = stmt.walk();
        for decl in stmt.named_children(&mut dcursor) {
            if decl.kind() != "variable_declarator" {
                continue;
            }
            let Some(pattern) = decl.child_by_field_name("name") else {
                continue;
            };
            let value = decl.child_by_field_name("value").map(unwrap);
            match pattern.kind() {
                "identifier" => {
                    let name = text(pattern, source).to_string();
                    let is_callable_literal = is_const
                        && value.is_some_and(|v| {
                            matches!(
                                v.kind(),
                                "arrow_function" | "function_expression" | "generator_function"
                            )
                        });
                    if is_callable_literal
                        && excluded_local != Some(name.as_str())
                        && !name.is_empty()
                    {
                        // Inner callable `const goBack = () => 2;` is indexed in
                        // `scope_children` unless duplicated or mutated below.
                        if inits.contains_key(&name) || !callable_consts.insert(name.clone()) {
                            record_init(
                                &mut inits,
                                &mut callable_consts,
                                excluded_local,
                                name,
                                StructuralValueExpr::Opaque,
                            );
                        }
                    } else {
                        let expr = if !is_const {
                            StructuralValueExpr::Opaque
                        } else {
                            value
                                .map(|v| extract_value_expr(v, source, 0))
                                .unwrap_or(StructuralValueExpr::Opaque)
                        };
                        record_init(&mut inits, &mut callable_consts, excluded_local, name, expr);
                    }
                }
                "object_pattern" => {
                    let call_callee = is_const
                        .then_some(value)
                        .flatten()
                        .filter(|v| v.kind() == "call_expression")
                        .and_then(|v| v.child_by_field_name("function"))
                        .and_then(|f| dotted_path(f, source));
                    let mut pcursor = pattern.walk();
                    for prop in pattern.named_children(&mut pcursor) {
                        match prop.kind() {
                            "shorthand_property_identifier_pattern" => {
                                let local = text(prop, source).to_string();
                                let expr = match &call_callee {
                                    Some(callee) => StructuralValueExpr::DestructuredCall {
                                        callee: callee.clone(),
                                        member: local.clone(),
                                    },
                                    None => StructuralValueExpr::Opaque,
                                };
                                record_init(
                                    &mut inits,
                                    &mut callable_consts,
                                    excluded_local,
                                    local,
                                    expr,
                                );
                            }
                            "pair_pattern" => {
                                let key = prop
                                    .child_by_field_name("key")
                                    .filter(|k| k.kind() == "property_identifier")
                                    .map(|k| text(k, source).to_string());
                                let val = prop
                                    .child_by_field_name("value")
                                    .filter(|v| v.kind() == "identifier")
                                    .map(|v| text(v, source).to_string());
                                if let (Some(member), Some(local)) = (key, val) {
                                    let expr = match &call_callee {
                                        Some(callee) => StructuralValueExpr::DestructuredCall {
                                            callee: callee.clone(),
                                            member,
                                        },
                                        None => StructuralValueExpr::Opaque,
                                    };
                                    record_init(
                                        &mut inits,
                                        &mut callable_consts,
                                        excluded_local,
                                        local,
                                        expr,
                                    );
                                }
                            }
                            "object_assignment_pattern" => {
                                if let Some(left) = prop.child_by_field_name("left") {
                                    record_init(
                                        &mut inits,
                                        &mut callable_consts,
                                        excluded_local,
                                        text(left, source).to_string(),
                                        StructuralValueExpr::Opaque,
                                    );
                                }
                            }
                            "rest_pattern" => {
                                if let Some(inner) = prop.named_child(0) {
                                    record_init(
                                        &mut inits,
                                        &mut callable_consts,
                                        excluded_local,
                                        text(inner, source).to_string(),
                                        StructuralValueExpr::Opaque,
                                    );
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
    }

    // Mark any local that is reassigned or mutated anywhere in `block` as Opaque.
    if !inits.is_empty() || !callable_consts.is_empty() {
        let mut tracked: HashSet<String> = inits.keys().cloned().collect();
        tracked.extend(callable_consts.iter().cloned());
        let mut mutated = HashSet::new();
        collect_mutated_locals(block, &tracked, &mut mutated, source);
        for name in mutated {
            inits.insert(name, StructuralValueExpr::Opaque);
        }
    }

    inits
        .into_iter()
        .map(|(name, init)| FactoryLocalInit { name, init })
        .collect()
}

/// Detect reassignments (`x = ...`, `x += ...`), property writes (`x.k = ...`),
/// `delete x.k`, `Object.assign(x, ...)`, and `Object.defineProperty(x, ...)`
/// targeting any name in `tracked` inside `block`.
fn collect_mutated_locals(
    block: Node,
    tracked: &HashSet<String>,
    mutated: &mut HashSet<String>,
    source: &str,
) {
    let mut cursor = block.walk();
    let mut stack = vec![block];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "assignment_expression" | "augmented_assignment_expression" => {
                if let Some(left) = node.child_by_field_name("left").map(unwrap) {
                    mark_write_root(left, tracked, mutated, source);
                }
            }
            "update_expression" => {
                if let Some(arg) = node.child_by_field_name("argument").map(unwrap) {
                    mark_write_root(arg, tracked, mutated, source);
                }
            }
            "unary_expression" => {
                if node.child(0).is_some_and(|op| op.kind() == "delete") {
                    if let Some(arg) = node.child_by_field_name("argument").map(unwrap) {
                        mark_write_root(arg, tracked, mutated, source);
                    }
                }
            }
            "call_expression" => {
                if let Some(args) = node.child_by_field_name("arguments") {
                    let mut acursor = args.walk();
                    for arg in args.named_children(&mut acursor) {
                        let arg = unwrap(arg);
                        if arg.kind() == "identifier" {
                            let name = text(arg, source);
                            if tracked.contains(name) {
                                mutated.insert(name.to_string());
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        push_named_children(node, &mut cursor, &mut stack);
    }
}

fn mark_write_root(
    node: Node,
    tracked: &HashSet<String>,
    mutated: &mut HashSet<String>,
    source: &str,
) {
    match node.kind() {
        "identifier" => {
            let name = text(node, source);
            if tracked.contains(name) {
                mutated.insert(name.to_string());
            }
        }
        "member_expression" | "subscript_expression" => {
            if let Some(obj) = node.child_by_field_name("object").map(unwrap) {
                mark_write_root(obj, tracked, mutated, source);
            }
        }
        _ => {}
    }
}

fn type_alias_fact(node: Node, source: &str) -> Option<StructuralShapeFact> {
    if !is_module_level(node) {
        return None;
    }
    let name = text(node.child_by_field_name("name")?, source).to_string();
    if name.is_empty() {
        return None;
    }
    let mut value = node.child_by_field_name("value")?;
    while matches!(value.kind(), "parenthesized_type" | "readonly_type") {
        value = value.named_child(0)?;
    }
    if value.kind() != "object_type" {
        return None;
    }
    let mut members = BTreeSet::new();
    let mut cursor = value.walk();
    for child in value.named_children(&mut cursor) {
        if matches!(child.kind(), "property_signature" | "method_signature") {
            if let Some(key) = child
                .child_by_field_name("name")
                .and_then(|k| key_text(k, source))
            {
                members.insert(key);
            }
        }
    }
    Some(StructuralShapeFact::TypeAlias {
        name,
        start_byte: node.start_byte(),
        members: members.into_iter().collect(),
    })
}

fn create_context_fact(declarator: Node, source: &str) -> Option<StructuralShapeFact> {
    if !is_module_level(declarator) {
        return None;
    }
    let name_node = declarator
        .child_by_field_name("name")
        .filter(|n| n.kind() == "identifier")?;
    let init = unwrap(declarator.child_by_field_name("value")?);
    if init.kind() != "call_expression" {
        return None;
    }
    let callee = init
        .child_by_field_name("function")
        .and_then(|f| dotted_path(f, source))?;
    if callee != "createContext" && !callee.ends_with(".createContext") {
        return None;
    }
    let type_args = init.child_by_field_name("type_arguments")?;
    let first_arg = type_args.named_child(0)?;
    let type_name = extract_bare_type_name(first_arg, source)?;
    Some(StructuralShapeFact::ContextType {
        context_name: text(name_node, source).to_string(),
        start_byte: declarator.start_byte(),
        type_name,
    })
}

fn jsx_context_provider_fact(element: Node, source: &str) -> Option<StructuralShapeFact> {
    let name_node = element.child_by_field_name("name")?;
    let tag_name = text(name_node, source).trim();
    let context_name = tag_name
        .strip_suffix(".Provider")
        .or_else(|| tag_name.ends_with("Context").then_some(tag_name))?;
    if context_name.is_empty() {
        return None;
    }
    let mut cursor = element.walk();
    for attr in element.named_children(&mut cursor) {
        if attr.kind() != "jsx_attribute" {
            continue;
        }
        let attr_name = attr.named_child(0).map(|n| text(n, source)).unwrap_or("");
        if attr_name != "value" {
            continue;
        }
        let attr_val = attr.named_child(1)?;
        let value_expr = if attr_val.kind() == "jsx_expression" {
            attr_val
                .named_child(0)
                .map(|e| extract_value_expr(e, source, 0))
                .unwrap_or(StructuralValueExpr::Opaque)
        } else {
            StructuralValueExpr::Opaque
        };
        return Some(StructuralShapeFact::ContextProvider {
            context_name: context_name.to_string(),
            start_byte: element.start_byte(),
            value: value_expr,
        });
    }
    None
}
