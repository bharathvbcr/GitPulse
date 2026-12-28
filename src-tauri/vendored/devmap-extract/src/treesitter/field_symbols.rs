use super::*;

/// Dedicated per-language `SymbolKind::Field` extraction for Rust, Go,
/// TypeScript/TSX, and Python.
///
/// Runs independently of `langfields::extract_field_type`, which stays focused
/// strictly on emitting `ReferenceKind::Type` / `ReferenceKind::TypeQualifier`
/// for receiver typing. Separating symbol emission here lets untyped fields,
/// Go multi-name and embedded struct fields, TypeScript parameter properties
/// and interface properties, and Python `@dataclass` / `__slots__` / `self.x`
/// attributes emit concrete `SymbolKind::Field` nodes.
pub(super) fn extract_field_symbols(
    lang: &str,
    node: Node,
    source: &str,
    file_symbol_name: &str,
    symbols: &mut Vec<ExtractedSymbol>,
) {
    match lang {
        "rust" => {
            if node.kind() == "field_declaration" {
                extract_rust_field(node, source, file_symbol_name, symbols);
            }
        }
        "go" => {
            if node.kind() == "field_declaration" {
                extract_go_field(node, source, file_symbol_name, symbols);
            }
        }
        "typescript" | "tsx" => match node.kind() {
            "public_field_definition" => {
                extract_ts_class_field(node, source, file_symbol_name, symbols);
            }
            "property_signature" => {
                extract_ts_interface_property(node, source, file_symbol_name, symbols);
            }
            "required_parameter" | "optional_parameter" => {
                extract_ts_constructor_param_property(node, source, file_symbol_name, symbols);
            }
            _ => {}
        },
        "python" if node.kind() == "assignment" => {
            extract_python_field(node, source, file_symbol_name, symbols);
        }
        _ => {}
    }
}

fn push_field_symbol(
    file_symbol_name: &str,
    owner: &str,
    name: String,
    span: Span,
    is_exported: bool,
    signature: Option<&'static str>,
    symbols: &mut Vec<ExtractedSymbol>,
) {
    if owner.is_empty() || name.is_empty() {
        return;
    }
    let parent = format!("{file_symbol_name}::{owner}");
    let qualified_name = format!("{parent}.{name}");
    symbols.push(ExtractedSymbol {
        name,
        qualified_name,
        kind: SymbolKind::Field,
        span,
        is_exported,
        docstring: None,
        signature: signature.map(str::to_string),
        parent_symbol: Some(parent),
        body_signature: None,
        declaration_hash: None,
        return_type: None,
        php_namespace: None,
        is_test_scoped: false,
    });
}

fn extract_rust_field(
    node: Node,
    source: &str,
    file_symbol_name: &str,
    symbols: &mut Vec<ExtractedSymbol>,
) {
    let Some(name) = get_child_text(node, "name", source) else {
        return;
    };
    let mut ancestor = bounded_parent(node);
    let mut owner_node = None;
    while let Some(parent) = ancestor {
        match parent.kind() {
            "struct_item" | "enum_item" | "union_item" => {
                owner_node = Some(parent);
                break;
            }
            _ if is_callable_node(parent) => return,
            _ => ancestor = bounded_parent(parent),
        }
    }
    let Some(owner_node) = owner_node else {
        return;
    };
    let Some(owner_name) = get_child_text(owner_node, "name", source) else {
        return;
    };
    let is_exported = if owner_node.kind() == "enum_item" {
        rust_item_is_pub(owner_node, source)
    } else {
        rust_item_is_pub(node, source)
    };
    let owner_attrs = rust_attribute_paths(owner_node, source);
    let has_repr_c = rust_node_has_abi_repr(owner_node, source);
    let has_serde = owner_attrs.iter().any(|p| is_serde_attr_path(p))
        || rust_attribute_paths(node, source)
            .iter()
            .any(|p| is_serde_attr_path(p));
    let has_derive = owner_attrs
        .iter()
        .any(|path| path == "derive" || path.ends_with("::derive"));
    let signature = if has_repr_c {
        Some(crate::model::RUST_REPR_C_FIELD)
    } else if has_serde {
        Some(crate::model::RUST_SERDE_FIELD)
    } else if has_derive {
        Some(crate::model::RUST_DERIVED_FIELD)
    } else {
        None
    };
    push_field_symbol(
        file_symbol_name,
        &owner_name,
        name,
        node_span(node),
        is_exported,
        signature,
        symbols,
    );
}

fn is_serde_attr_path(path: &str) -> bool {
    path == "serde"
        || path == "serde_as"
        || path.ends_with("::serde")
        || path.ends_with("::serde_as")
        || path.starts_with("serde::")
}

/// Whether `owner_node` carries an ABI layout `#[repr(...)]` attribute
/// (`C`, `transparent`, `packed`) whose fields cannot be removed without
/// changing the memory layout.
fn rust_node_has_abi_repr(owner_node: Node, source: &str) -> bool {
    let mut sibling = owner_node.prev_sibling();
    while let Some(candidate) = sibling {
        match candidate.kind() {
            "line_comment" | "block_comment" => {}
            "attribute_item" => {
                let text = get_node_text(candidate, source);
                if let Some(inner) = text
                    .strip_prefix("#[")
                    .and_then(|s| s.strip_suffix(']'))
                    .map(str::trim)
                {
                    if let Some(args) = inner
                        .strip_prefix("repr")
                        .map(str::trim)
                        .and_then(|s| s.strip_prefix('('))
                        .and_then(|s| s.strip_suffix(')'))
                    {
                        if args.split(',').any(|part| {
                            let token = part.trim().split('(').next().unwrap_or("").trim();
                            matches!(token, "C" | "transparent" | "packed")
                        }) {
                            return true;
                        }
                    }
                }
            }
            _ => break,
        }
        sibling = candidate.prev_sibling();
    }
    false
}

fn extract_go_field(
    node: Node,
    source: &str,
    file_symbol_name: &str,
    symbols: &mut Vec<ExtractedSymbol>,
) {
    // Only direct fields of a named `type Foo struct { ... }` belong to `Foo`.
    // Anonymous nested structs (`x struct { a int }`) have an intervening
    // `field_declaration` before `type_spec`, so stop at the first `struct_type`.
    let Some(field_list) = bounded_parent(node).filter(|p| p.kind() == "field_declaration_list")
    else {
        return;
    };
    let Some(struct_type) = bounded_parent(field_list).filter(|p| p.kind() == "struct_type") else {
        return;
    };
    let Some(type_spec) = bounded_parent(struct_type).filter(|p| p.kind() == "type_spec") else {
        return;
    };
    if !is_module_level(type_spec) {
        return;
    }
    let Some(owner_name) = get_child_text(type_spec, "name", source) else {
        return;
    };
    let has_tag = node.child_by_field_name("tag").is_some();
    let mut cursor = node.walk();
    let names: Vec<(String, Span)> = node
        .children_by_field_name("name", &mut cursor)
        .filter(|child| child.kind() == "field_identifier")
        .map(|child| (get_node_text(child, source), node_span(child)))
        .collect();
    if !names.is_empty() {
        let signature = has_tag.then_some(crate::model::GO_TAGGED_FIELD);
        for (name, span) in names {
            let is_exported = name.chars().next().is_some_and(char::is_uppercase);
            push_field_symbol(
                file_symbol_name,
                &owner_name,
                name,
                span,
                is_exported,
                signature,
                symbols,
            );
        }
        return;
    }
    // Embedded struct field: no `name` child, only a `type` child (`Base`,
    // `*Base`, `pkg.Base`, `*pkg.Base`, `Base[T]`).
    if let Some(ty) = node.child_by_field_name("type") {
        if let Some(embedded_name) = go_embedded_field_name(ty, source, 0) {
            let is_exported = embedded_name.chars().next().is_some_and(char::is_uppercase);
            push_field_symbol(
                file_symbol_name,
                &owner_name,
                embedded_name,
                node_span(node),
                is_exported,
                Some(crate::model::GO_EMBEDDED_FIELD),
                symbols,
            );
        }
    }
}

fn go_embedded_field_name(node: Node, source: &str, depth: usize) -> Option<String> {
    if depth > 8 {
        return None;
    }
    match node.kind() {
        "pointer_type" => node
            .named_child(0)
            .and_then(|inner| go_embedded_field_name(inner, source, depth + 1)),
        "generic_type" => node
            .child_by_field_name("type")
            .and_then(|inner| go_embedded_field_name(inner, source, depth + 1)),
        "qualified_type" => get_child_text(node, "name", source).filter(|n| !n.is_empty()),
        "type_identifier" => {
            let name = get_node_text(node, source);
            (!name.is_empty()).then_some(name)
        }
        _ => None,
    }
}

fn ts_has_private_or_protected_modifier(node: Node, source: &str) -> bool {
    let mut cursor = node.walk();
    let result = node.children(&mut cursor).any(|child| {
        child.kind() == "accessibility_modifier"
            && matches!(
                get_node_text(child, source).as_str(),
                "private" | "protected"
            )
    });
    result
}

fn ts_has_parameter_property_modifier(node: Node) -> bool {
    let mut cursor = node.walk();
    let result = node.children(&mut cursor).any(|child| {
        matches!(
            child.kind(),
            "accessibility_modifier" | "readonly" | "override_modifier"
        )
    });
    result
}

fn extract_ts_class_field(
    node: Node,
    source: &str,
    file_symbol_name: &str,
    symbols: &mut Vec<ExtractedSymbol>,
) {
    // Function-valued class fields (`handle = () => ...`) are already emitted as
    // `SymbolKind::Method` in `extract_node.rs`.
    let value = node.child_by_field_name("value").map(js_unwrap_value);
    if value.is_some_and(|v| {
        matches!(
            v.kind(),
            "arrow_function" | "function_expression" | "generator_function"
        )
    }) {
        return;
    }
    let Some(class_body) = bounded_parent(node).filter(|p| p.kind() == "class_body") else {
        return;
    };
    let Some(class_node) = bounded_parent(class_body)
        .filter(|p| matches!(p.kind(), "class_declaration" | "abstract_class_declaration"))
    else {
        return;
    };
    let Some(owner_name) = get_child_text(class_node, "name", source) else {
        return;
    };
    let Some(name_node) = node.child_by_field_name("name") else {
        return;
    };
    if !matches!(
        name_node.kind(),
        "property_identifier" | "private_property_identifier"
    ) {
        return;
    }
    let name = get_node_text(name_node, source);
    let is_private = name_node.kind() == "private_property_identifier"
        || ts_has_private_or_protected_modifier(node, source);
    let is_exported = !is_private && js_symbol_is_exported(class_node, source);
    push_field_symbol(
        file_symbol_name,
        &owner_name,
        name,
        node_span(node),
        is_exported,
        None,
        symbols,
    );
}

fn extract_ts_interface_property(
    node: Node,
    source: &str,
    file_symbol_name: &str,
    symbols: &mut Vec<ExtractedSymbol>,
) {
    let Some(body) = bounded_parent(node) else {
        return;
    };
    let owner_node = match body.kind() {
        "interface_body" => bounded_parent(body).filter(|p| p.kind() == "interface_declaration"),
        "object_type" => bounded_parent(body).filter(|p| p.kind() == "type_alias_declaration"),
        _ => None,
    };
    let Some(owner_node) = owner_node else {
        return;
    };
    let Some(owner_name) = get_child_text(owner_node, "name", source) else {
        return;
    };
    let Some(name_node) = node.child_by_field_name("name") else {
        return;
    };
    if name_node.kind() != "property_identifier" {
        return;
    }
    let name = get_node_text(name_node, source);
    let is_exported = js_symbol_is_exported(owner_node, source);
    push_field_symbol(
        file_symbol_name,
        &owner_name,
        name,
        node_span(node),
        is_exported,
        None,
        symbols,
    );
}

fn extract_ts_constructor_param_property(
    node: Node,
    source: &str,
    file_symbol_name: &str,
    symbols: &mut Vec<ExtractedSymbol>,
) {
    if !ts_has_parameter_property_modifier(node) {
        return;
    }
    let Some(params) = bounded_parent(node).filter(|p| p.kind() == "formal_parameters") else {
        return;
    };
    let Some(method) = bounded_parent(params).filter(|p| p.kind() == "method_definition") else {
        return;
    };
    if get_child_text(method, "name", source).as_deref() != Some("constructor") {
        return;
    }
    let Some(class_body) = bounded_parent(method).filter(|p| p.kind() == "class_body") else {
        return;
    };
    let Some(class_node) = bounded_parent(class_body)
        .filter(|p| matches!(p.kind(), "class_declaration" | "abstract_class_declaration"))
    else {
        return;
    };
    let Some(owner_name) = get_child_text(class_node, "name", source) else {
        return;
    };
    let Some(pattern) = node.child_by_field_name("pattern") else {
        return;
    };
    if pattern.kind() != "identifier" {
        return;
    }
    let name = get_node_text(pattern, source);
    let is_private = ts_has_private_or_protected_modifier(node, source);
    let is_exported = !is_private && js_symbol_is_exported(class_node, source);
    push_field_symbol(
        file_symbol_name,
        &owner_name,
        name,
        node_span(node),
        is_exported,
        None,
        symbols,
    );
}

fn python_class_is_dataclass(class_node: Node, source: &str) -> bool {
    let Some(decorated) =
        bounded_parent(class_node).filter(|parent| parent.kind() == "decorated_definition")
    else {
        return false;
    };
    let mut cursor = decorated.walk();
    let result = decorated
        .named_children(&mut cursor)
        .filter(|child| child.kind() == "decorator")
        .any(|decorator| {
            let text = get_node_text(decorator, source);
            let base = text
                .trim()
                .trim_start_matches('@')
                .split('(')
                .next()
                .unwrap_or("")
                .trim();
            base == "dataclass" || base.ends_with(".dataclass")
        });
    result
}

fn python_string_literal_value(node: Node, source: &str) -> Option<String> {
    if node.kind() != "string" {
        return None;
    }
    let text = get_node_text(node, source);
    let trimmed = text.trim();
    // Strip optional string prefix (`r`, `u`, `b`, etc.) if single-letter before quotes.
    let quote_start = trimmed.find(['\'', '"'])?;
    let body = &trimmed[quote_start..];
    let inner = body
        .strip_prefix("\"\"\"")
        .and_then(|s| s.strip_suffix("\"\"\""))
        .or_else(|| body.strip_prefix("'''").and_then(|s| s.strip_suffix("'''")))
        .or_else(|| body.strip_prefix('"').and_then(|s| s.strip_suffix('"')))
        .or_else(|| body.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))?;
    (!inner.is_empty()).then(|| inner.to_string())
}

fn extract_python_slots(
    right: Node,
    source: &str,
    file_symbol_name: &str,
    owner_name: &str,
    signature: Option<&'static str>,
    symbols: &mut Vec<ExtractedSymbol>,
) {
    match right.kind() {
        "string" => {
            if let Some(name) = python_string_literal_value(right, source) {
                if is_user_ident(&name) {
                    push_field_symbol(
                        file_symbol_name,
                        owner_name,
                        name,
                        node_span(right),
                        false,
                        signature,
                        symbols,
                    );
                }
            }
        }
        "tuple" | "list" | "set" => {
            let mut cursor = right.walk();
            for child in right.named_children(&mut cursor) {
                if let Some(name) = python_string_literal_value(child, source) {
                    if is_user_ident(&name) {
                        push_field_symbol(
                            file_symbol_name,
                            owner_name,
                            name,
                            node_span(child),
                            false,
                            signature,
                            symbols,
                        );
                    }
                }
            }
        }
        _ => {}
    }
}

fn python_enclosing_class_of_method(func_node: Node) -> Option<Node> {
    let mut parent = bounded_parent(func_node)?;
    if parent.kind() == "decorated_definition" {
        parent = bounded_parent(parent)?;
    }
    if parent.kind() != "block" {
        return None;
    }
    bounded_parent(parent).filter(|p| p.kind() == "class_definition")
}

fn extract_python_self_attr_targets(left: Node, source: &str, out: &mut Vec<(String, Span)>) {
    match left.kind() {
        "attribute" => {
            if left.child_by_field_name("object").is_some_and(|obj| {
                obj.kind() == "identifier" && get_node_text(obj, source) == "self"
            }) {
                if let Some(attr) = left.child_by_field_name("attribute") {
                    let name = get_node_text(attr, source);
                    if is_user_ident(&name) {
                        out.push((name, node_span(left)));
                    }
                }
            }
        }
        "pattern_list" | "tuple_pattern" | "list_pattern" => {
            let mut cursor = left.walk();
            for child in left.named_children(&mut cursor) {
                extract_python_self_attr_targets(child, source, out);
            }
        }
        _ => {}
    }
}

fn extract_python_field(
    node: Node,
    source: &str,
    file_symbol_name: &str,
    symbols: &mut Vec<ExtractedSymbol>,
) {
    let Some(left) = node.child_by_field_name("left") else {
        return;
    };
    // Case A: Direct class-body attribute (`x = 1`, `x: int`, `x: int = 1`, `__slots__ = (...)`).
    if let Some(class_node) = bounded_parent(node)
        .filter(|p| p.kind() == "expression_statement")
        .and_then(bounded_parent)
        .filter(|p| p.kind() == "block")
        .and_then(bounded_parent)
        .filter(|p| p.kind() == "class_definition")
    {
        let Some(owner_name) = get_child_text(class_node, "name", source) else {
            return;
        };
        let signature = python_class_is_dataclass(class_node, source)
            .then_some(crate::model::PYTHON_DATACLASS_FIELD);
        if left.kind() == "identifier" {
            let name = get_node_text(left, source);
            if name == "__slots__" {
                if let Some(right) = node.child_by_field_name("right") {
                    extract_python_slots(
                        right,
                        source,
                        file_symbol_name,
                        &owner_name,
                        signature,
                        symbols,
                    );
                }
                return;
            }
            if is_user_ident(&name) {
                push_field_symbol(
                    file_symbol_name,
                    &owner_name,
                    name,
                    node_span(node),
                    false,
                    signature,
                    symbols,
                );
            }
        }
        return;
    }

    // Case B: `self.attr = ...` or `self.attr: T = ...` inside a method body.
    let mut self_attrs = Vec::new();
    extract_python_self_attr_targets(left, source, &mut self_attrs);
    if self_attrs.is_empty() {
        return;
    }
    let mut ancestor = bounded_parent(node);
    let mut method_node = None;
    while let Some(parent) = ancestor {
        match parent.kind() {
            "function_definition" => {
                method_node = Some(parent);
                break;
            }
            "class_definition" => return,
            _ => ancestor = bounded_parent(parent),
        }
    }
    let Some(class_node) = method_node.and_then(python_enclosing_class_of_method) else {
        return;
    };
    let Some(owner_name) = get_child_text(class_node, "name", source) else {
        return;
    };
    let signature = python_class_is_dataclass(class_node, source)
        .then_some(crate::model::PYTHON_DATACLASS_FIELD);
    for (name, span) in self_attrs {
        push_field_symbol(
            file_symbol_name,
            &owner_name,
            name,
            span,
            false,
            signature,
            symbols,
        );
    }
}
