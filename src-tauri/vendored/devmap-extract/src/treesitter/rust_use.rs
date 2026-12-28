use super::*;

pub(crate) fn is_rust_primitive_or_slice_type(name: &str) -> bool {
    matches!(
        name,
        "[T]"
            | "str"
            | "bool"
            | "char"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "f32"
            | "f64"
    )
}

pub(crate) fn rust_type_name(node: Node, source: &str, depth: usize) -> Option<String> {
    if depth > 16 {
        return None;
    }
    match node.kind() {
        "reference_type" | "pointer_type" => node
            .child_by_field_name("type")
            .and_then(|inner| rust_type_name(inner, source, depth + 1)),
        "generic_type" => rust_generic_identity_node(node, source)
            .and_then(|inner| rust_type_name(inner, source, depth + 1)),
        // `dyn Render` / `impl Render`: a value of some type implementing
        // `Render`, so the trait is where a method on it is declared. Only a
        // single named bound: `dyn A + Send` is a `bounded_type` and stays
        // unnamed rather than being read as one of its traits.
        "dynamic_type" | "abstract_type" => node
            .child_by_field_name("trait")
            .filter(|bound| {
                matches!(
                    bound.kind(),
                    "type_identifier" | "scoped_type_identifier" | "generic_type"
                )
            })
            .and_then(|bound| rust_type_name(bound, source, depth + 1)),
        "type_identifier" | "scoped_type_identifier" => {
            let text = get_node_text(node, source);
            let bare = text.rsplit("::").next().unwrap_or(&text);
            // ` a::b::{c};` is a struct expression whose name is `a::b::` and a
            // MISSING type: no name at all, which is `None`, not an empty one.
            Some(bare.split('<').next().unwrap_or(bare).trim().to_string())
                .filter(|name| !name.is_empty())
        }
        "primitive_type" => {
            let text = get_node_text(node, source);
            let trimmed = text.trim();
            matches!(
                trimmed,
                "str"
                    | "bool"
                    | "char"
                    | "i8"
                    | "i16"
                    | "i32"
                    | "i64"
                    | "i128"
                    | "isize"
                    | "u8"
                    | "u16"
                    | "u32"
                    | "u64"
                    | "u128"
                    | "usize"
                    | "f32"
                    | "f64"
            )
            .then(|| trimmed.to_string())
        }
        "slice_type" | "array_type" => Some("[T]".to_string()),
        _ => None,
    }
}

/// One leaf of a `use` tree: the module it comes from and the name it binds.
pub(super) struct RustUseLeaf {
    /// The path segments before the imported name — `["std", "collections"]`
    /// for `std::collections::BTreeMap`.
    pub(super) module: Vec<String>,
    /// The name imported from that module, or `None` for a glob.
    pub(super) name: Option<String>,
    /// The local binding, when `as` renamed it.
    pub(super) alias: Option<String>,
}

/// How deeply a `use` tree may nest before recovery stops.
///
/// A `use` group is a tree and this walk recurses per level, so an adversarially
/// nested statement is a stack-overflow shape — the same reason
/// [`rust_type_name`] is bounded. There is deliberately **no cap on the number
/// of leaves**: leaves cost source bytes, which `MAX_SOURCE_BYTES` already
/// bounds, and a leaf cap would silently truncate an import list — presenting a
/// capped sample as the file's complete set of imports, which is exactly the
/// shape that makes "nothing imports this" mean two different things.
pub(super) const RUST_USE_MAX_DEPTH: usize = 32;

/// The path segments of a `use` path node, appended to `out`.
///
/// Returns `false` for a node shape this does not recognise, and the caller
/// abandons the leaf rather than recording a partial path — half a module path
/// resolves to a *different* module, which is worse than not resolving.
pub(super) fn rust_path_segments(
    node: Node,
    source: &str,
    depth: usize,
    out: &mut Vec<String>,
) -> bool {
    if depth > RUST_USE_MAX_DEPTH {
        return false;
    }
    match node.kind() {
        "scoped_identifier" | "scoped_type_identifier" => {
            if let Some(path) = node.child_by_field_name("path") {
                if !rust_path_segments(path, source, depth + 1, out) {
                    return false;
                }
            }
            match node.child_by_field_name("name") {
                Some(name) => rust_path_segments(name, source, depth + 1, out),
                None => false,
            }
        }
        "identifier" | "type_identifier" | "primitive_type" | "super" | "crate" | "self"
        | "metavariable" => {
            let text = get_node_text(node, source);
            if text.is_empty() {
                return false;
            }
            out.push(text);
            true
        }
        _ => false,
    }
}

/// Flatten a `use` tree into one leaf per name it binds.
pub(super) fn collect_rust_use_leaves(
    node: Node,
    source: &str,
    prefix: &[String],
    depth: usize,
    out: &mut Vec<RustUseLeaf>,
) {
    if depth > RUST_USE_MAX_DEPTH {
        return;
    }
    match node.kind() {
        "use_list" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                collect_rust_use_leaves(child, source, prefix, depth + 1, out);
            }
        }
        "scoped_use_list" => {
            let mut nested = prefix.to_vec();
            if let Some(path) = node.child_by_field_name("path") {
                if !rust_path_segments(path, source, 0, &mut nested) {
                    return;
                }
            }
            if let Some(list) = node.child_by_field_name("list") {
                collect_rust_use_leaves(list, source, &nested, depth + 1, out);
            }
        }
        "use_as_clause" => {
            let mut segments = prefix.to_vec();
            let Some(path) = node.child_by_field_name("path") else {
                return;
            };
            if !rust_path_segments(path, source, 0, &mut segments) {
                return;
            }
            let alias = node
                .child_by_field_name("alias")
                .map(|child| get_node_text(child, source))
                .filter(|alias| !alias.is_empty());
            if let Some(name) = segments.pop() {
                out.push(RustUseLeaf {
                    module: segments,
                    name: Some(name),
                    alias,
                });
            }
        }
        "use_wildcard" => {
            let mut segments = prefix.to_vec();
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if !rust_path_segments(child, source, 0, &mut segments) {
                    return;
                }
            }
            out.push(RustUseLeaf {
                module: segments,
                name: None,
                alias: None,
            });
        }
        _ => {
            let mut segments = prefix.to_vec();
            if !rust_path_segments(node, source, 0, &mut segments) {
                return;
            }
            if let Some(name) = segments.pop() {
                out.push(RustUseLeaf {
                    module: segments,
                    name: Some(name),
                    alias: None,
                });
            }
        }
    }
}

/// How many **inline** `mod { … }` blocks enclose this node.
///
/// Rust's `super` is relative to the module, not to the file, and an inline
/// module is one module deeper without being one file deeper. `mod tests { use
/// super::*; }` therefore names the *file it is written in*; the same statement
/// at file level names the parent directory's module. This repository contains
/// 87 of the first spelling and none of the resolver's rungs could tell them
/// apart.
/// A Rust call receiver of exactly `super`, resolved against the inline-module
/// nesting the call is written inside.
///
/// `mod tests { super::helper() }` spends its `super` on the inline module and
/// therefore names **this file**; the identical text at file level names the
/// parent directory's module. Both reach the resolver as the receiver string
/// `"super"` and nothing downstream can tell them apart — the nesting is only
/// knowable here, while the syntax tree still exists. This is the call half of
/// the fact [`rust_use_imports`] already resolves for `use`, and it reaches the
/// same answer by the same rule: once the nesting absorbs the `super`, the
/// target is this file's own module, spelled `self::`.
///
/// Leading `super` segments are spent against the inline-module depth, the
/// same accounting [`rust_use_specifier`] uses. `super::helper()` inside
/// `mod tests` becomes `self::`. The trailing `::` is what keeps this module
/// path off the value-self rung: a bare `self` is `self.helper()`, including
/// inside a method nested in the same module. `super::Thing::build()` becomes
/// `self::Thing`: one `super` paid for the inline module, and `Thing` is still
/// this file's type. A `super` that outlasts the nesting is left in the
/// receiver (`super::super::helper` at depth one stays `super::helper`) so the
/// resolver can walk out of the file. Anything that is not a path of plain
/// identifiers is returned unchanged.
///
/// Depth beyond one is treated the same way because the extractor flattens
/// inline modules: a `fn` inside `mod a { mod b { … } }` is extracted with the
/// file-level qualified name, so every `super` that stays inside the file lands
/// in the one namespace the file has.
pub(super) fn rust_absorb_inline_super(node: Node, receiver: Option<String>) -> Option<String> {
    rust_absorb_inline_super_with_spent(node, receiver).0
}

fn rust_absorb_inline_super_with_spent(
    node: Node,
    receiver: Option<String>,
) -> (Option<String>, usize) {
    let Some(receiver) = receiver else {
        return (None, 0);
    };
    let depth = rust_inline_module_depth(node);
    if depth == 0
        || !receiver.split("::").all(|segment| {
            !segment.is_empty()
                && segment
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
    {
        return (Some(receiver), 0);
    }
    let mut segments: Vec<&str> = receiver.split("::").collect();
    if segments.first() != Some(&"super") {
        return (Some(receiver), 0);
    }
    let mut spent = 0usize;
    while spent < depth && segments.first() == Some(&"super") {
        segments.remove(0);
        spent += 1;
    }
    if spent == 0 {
        return (Some(receiver), 0);
    }
    if segments.is_empty() {
        // `self::`, not `self`. The bare word is the value (`self.helper()`).
        // This path names the file's own module after the inline `super`s are
        // spent, and a method in that module must not receive it as `self`.
        return (Some("self::".to_string()), spent);
    }
    if segments.first() == Some(&"super") {
        return (Some(segments.join("::")), spent);
    }
    (Some(format!("self::{}", segments.join("::"))), spent)
}

/// The inline `mod name { … }` blocks and the `impl Deref for T { type Target
/// = U; }` pairs of a Rust file, each sorted and deduplicated.
///
/// A `mod name;` declaration has no body and names a file, so it is not an
/// inline module. The walk is an explicit worklist, bounded by the same
/// deadline every other whole-tree pass here honours.
pub(super) fn collect_rust_item_facts(root: Node, source: &str) -> RustItemFacts {
    let mut modules = BTreeSet::new();
    let mut scopes: Vec<RustScopeSpan> = Vec::new();
    let mut macros = BTreeSet::new();
    let mut macro_calls: Vec<RustMacroCall> = Vec::new();
    let mut macros_defined = BTreeSet::new();
    // Per `macro_rules!` name: what its definitions invoke, while every one of
    // them declares nothing by itself.
    let mut macro_inertness: BTreeMap<String, Option<Vec<String>>> = BTreeMap::new();
    let mut attr_macros: Vec<RustAttrMacro> = Vec::new();
    let mut macro_use = false;
    let mut no_std = false;
    let mut no_implicit_prelude = false;
    let mut extern_crates: Vec<RustExternCrate> = Vec::new();
    let mut macro_use_mods: BTreeSet<String> = BTreeSet::new();
    let mut pending_derives: Vec<(Vec<String>, usize)> = Vec::new();
    let mut foreign_derive_names: BTreeSet<String> = BTreeSet::new();
    let mut restricted: Vec<(usize, String)> = Vec::new();
    let mut cfg_spans: Vec<(usize, usize)> = Vec::new();
    let mut cfg_attr_spans: Vec<(usize, usize)> = Vec::new();
    let mut method_impls: Vec<RustMethodImpl> = Vec::new();
    let mut absorbed_super_sites: Vec<(usize, usize)> = Vec::new();
    let mut derefs = BTreeSet::new();
    let mut blankets = BTreeSet::new();
    let mut complete = true;
    let mut stack = vec![root];
    let mut walk_cursor = root.walk();
    while let Some(node) = stack.pop() {
        if walk_deadline_passed() {
            complete = false;
            break;
        }
        match node.kind() {
            "mod_item" => {
                if let Some(body) = node.child_by_field_name("body") {
                    if let Some(name) = get_child_text(node, "name", source) {
                        scopes.push(RustScopeSpan {
                            kind: RustScopeKind::Module,
                            name: name.clone(),
                            start: body.start_byte(),
                            end: body.end_byte(),
                        });
                        modules.insert(name);
                    }
                }
            }
            "block" => {
                let mut cursor = node.walk();
                let holds_names = node.named_children(&mut cursor).any(|child| {
                    rust_node_declares_names(child.kind()) || rust_statement_macro(child)
                });
                if holds_names {
                    scopes.push(RustScopeSpan {
                        kind: RustScopeKind::Block,
                        name: String::new(),
                        start: node.start_byte(),
                        end: node.end_byte(),
                    });
                }
            }
            "call_expression" => {
                if let Some(func) = node.child_by_field_name("function") {
                    if let Some((_, receiver_expr)) =
                        super::cfamily::split_call_target(func, source)
                    {
                        let (_, spent) = rust_absorb_inline_super_with_spent(node, receiver_expr);
                        if spent > 0 {
                            absorbed_super_sites.push((node.start_byte(), spent));
                            if func.start_byte() != node.start_byte() {
                                absorbed_super_sites.push((func.start_byte(), spent));
                            }
                        }
                    }
                }
            }
            // An invocation that stands where an item would: its parent is an
            // item list, or the `;`-terminated statement the grammar wraps it
            // in at that position. One that stands as a statement of a block
            // can declare items and `use`s for that block as well. One inside
            // an expression cannot.
            "macro_invocation" => {
                for (_, receiver_expr) in super::calls::rust_macro_calls(node, source, "") {
                    let (_, spent) = rust_absorb_inline_super_with_spent(node, receiver_expr);
                    if spent > 0 {
                        absorbed_super_sites.push((node.start_byte(), spent));
                        break;
                    }
                }
                let as_item = rust_macro_stands_as_item(node);
                if as_item || rust_macro_stands_as_statement(node) {
                    if let Some(path) = node.child_by_field_name("macro") {
                        let name = get_node_text(path, source);
                        if as_item {
                            macros.insert(name.clone());
                        }
                        let declares = if name.rsplit("::").next() == Some("thread_local") {
                            rust_thread_local_statics(node, source)
                        } else {
                            Vec::new()
                        };
                        macro_calls.push(RustMacroCall {
                            name,
                            start: node.start_byte(),
                            declares,
                            plain_arguments: rust_macro_invocation_tokens(node)
                                .and_then(|tokens| rust_tokens_declare_nothing(tokens, source)),
                        });
                    }
                }
            }
            "attribute_item" | "inner_attribute_item" => {
                let text = get_node_text(node, source);
                let inner = rust_attribute_body(&text);
                let leaves = rust_attribute_leaves(inner);
                // The prelude facts: `#![no_std]` (possibly through a `cfg_attr`)
                // and `#![no_implicit_prelude]` change which macros every module
                // of the crate sees before any import.
                no_std |= leaves.iter().any(|leaf| leaf.name == "no_std");
                no_implicit_prelude |= leaves.iter().any(|leaf| leaf.name == "no_implicit_prelude");
                let mut next = node.next_sibling();
                while let Some(n) = next {
                    if matches!(
                        n.kind(),
                        "attribute_item" | "line_comment" | "block_comment"
                    ) {
                        next = n.next_sibling();
                    } else {
                        break;
                    }
                }
                // `#[macro_use]` on a module publishes that module's own
                // `macro_rules!`, which the crate's `defined` names once the
                // module's file is read: an inline module is read here, an
                // out-of-line one only when its file is indexed, so its name is
                // recorded for the resolver to check (a `#[path]` module is not
                // followed at all). On an `extern crate` it is recorded with the
                // item. Anywhere else (or with no item after it) it is not
                // understood.
                if leaves.iter().any(|leaf| leaf.name == "macro_use") {
                    let item = next.filter(|_| node.kind() == "attribute_item");
                    match item.map(|item| item.kind()) {
                        Some("extern_crate_declaration") => {}
                        Some("mod_item") => {
                            let item = item.expect("a mod item");
                            if item.child_by_field_name("body").is_none() {
                                let path_attr = rust_item_attribute_leaves(item, source)
                                    .iter()
                                    .any(|leaf| leaf.name == "path");
                                match (
                                    get_child_text(item, "name", source),
                                    rust_inline_module_chain(item, source),
                                ) {
                                    (Some(name), Some(mut chain)) if !path_attr => {
                                        chain.push(name);
                                        macro_use_mods.insert(chain.join("/"));
                                    }
                                    _ => macro_use = true,
                                }
                            }
                        }
                        _ => macro_use = true,
                    }
                }
                // An inner attribute (`#![..]`) belongs to the module or crate that
                // holds it, and stable Rust has no inner attribute macro, so it is
                // never a macro on the item that follows it.
                let eligible = || {
                    let in_block = node.parent().is_some_and(|p| p.kind() == "block");
                    node.kind() == "attribute_item"
                        && next
                            .filter(|n| rust_node_declares_names(n.kind()))
                            .is_some_and(|item| {
                                in_block
                                    || matches!(
                                        item.kind(),
                                        "use_declaration" | "mod_item" | "extern_crate_declaration"
                                    )
                            })
                };
                if let Some(leaf) = leaves
                    .iter()
                    .find(|leaf| !rust_attribute_is_inert(&leaf.name, &leaf.whole))
                {
                    if eligible() {
                        attr_macros.push(RustAttrMacro {
                            name: leaf.name.clone(),
                            start: node.start_byte(),
                        });
                    }
                } else {
                    // Every derive here names a bare std trait. It is the std one
                    // unless a `use` of another crate rebinds the name, which is
                    // known once the walk has seen every `use`.
                    let bare: Vec<String> = leaves
                        .iter()
                        .filter(|leaf| leaf.name == "derive")
                        .flat_map(|leaf| rust_bare_derive_names(&leaf.whole))
                        .collect();
                    if !bare.is_empty() && eligible() {
                        pending_derives.push((bare, node.start_byte()));
                    }
                }
            }
            "use_declaration" => {
                let text = get_node_text(node, source);
                for name in rust_foreign_derive_imports(&text) {
                    foreign_derive_names.insert(name);
                }
            }
            "extern_crate_declaration" => {
                if let Some(name) = get_child_text(node, "name", source) {
                    extern_crates.push(RustExternCrate {
                        name,
                        alias: get_child_text(node, "alias", source),
                        macro_use: rust_item_attribute_leaves(node, source)
                            .iter()
                            .any(|leaf| leaf.name == "macro_use"),
                    });
                }
            }
            "macro_definition" => {
                if let Some(name) = get_child_text(node, "name", source) {
                    let inert = rust_macro_definition_declares_nothing(node, source);
                    match (macro_inertness.get_mut(&name), inert) {
                        (None, inert) => {
                            macro_inertness.insert(name.clone(), inert);
                        }
                        (Some(Some(known)), Some(more)) => known.extend(more),
                        (Some(known), _) => *known = None,
                    }
                    macros_defined.insert(name);
                }
            }
            "impl_item" => {
                if let Some(pair) = rust_deref_impl(node, source) {
                    derefs.insert(pair);
                }
                if let Some(param) = rust_blanket_impl_param(node, source) {
                    blankets.insert(param);
                }
                rust_collect_block_methods(node, source, &mut method_impls);
            }
            "trait_item" => {
                rust_collect_block_methods(node, source, &mut method_impls);
            }
            _ => {}
        }
        if matches!(
            node.kind(),
            "function_item"
                | "struct_item"
                | "enum_item"
                | "union_item"
                | "trait_item"
                | "const_item"
                | "static_item"
                | "type_item"
                | "mod_item"
                | "function_signature_item"
        ) {
            let mut cursor = node.walk();
            let modifier = node
                .children(&mut cursor)
                .find(|child| child.kind() == "visibility_modifier");
            if let Some(modifier) = modifier {
                let text = get_node_text(modifier, source);
                if text.contains('(') {
                    restricted.push((
                        node.start_byte(),
                        text.split_whitespace().collect::<String>(),
                    ));
                }
            }
        }
        if matches!(
            node.kind(),
            "function_item"
                | "impl_item"
                | "mod_item"
                | "use_declaration"
                | "struct_item"
                | "enum_item"
                | "trait_item"
                | "type_item"
        ) {
            if let Some(kind) = rust_item_cfg_kind(node, source) {
                match kind {
                    RustCfgKind::Cfg => cfg_spans.push((node.start_byte(), node.end_byte())),
                    RustCfgKind::CfgAttr => {
                        cfg_attr_spans.push((node.start_byte(), node.end_byte()))
                    }
                }
            }
        }
        push_named_children(node, &mut walk_cursor, &mut stack);
    }
    for (names, start) in pending_derives {
        if names.iter().any(|name| foreign_derive_names.contains(name)) {
            attr_macros.push(RustAttrMacro {
                name: "derive".to_string(),
                start,
            });
        }
    }
    sort_rust_scope_spans(&mut scopes);
    scopes.dedup();
    restricted.sort();
    restricted.dedup();
    cfg_spans.sort();
    cfg_spans.dedup();
    cfg_attr_spans.sort();
    cfg_attr_spans.dedup();
    macro_calls.sort_by_key(|call| call.start);
    macro_calls.dedup();
    method_impls.sort();
    method_impls.dedup();
    absorbed_super_sites.sort_unstable();
    absorbed_super_sites.dedup();
    RustItemFacts {
        inline_modules: modules.into_iter().collect(),
        scope_facts: complete.then(|| RustScopeFacts {
            scopes,
            item_macros: macros.into_iter().collect(),
            restricted_visibility: restricted,
            cfg_spans,
            cfg_attr_spans,
            macros: Some(RustMacroFacts {
                facts_version: RUST_MACRO_FACTS_VERSION,
                no_std,
                no_implicit_prelude,
                calls: macro_calls,
                defined: macros_defined.into_iter().collect(),
                inert: macro_inertness
                    .into_iter()
                    .filter_map(|(name, invokes)| {
                        let mut invokes = invokes?;
                        invokes.sort();
                        invokes.dedup();
                        Some(RustInertMacro { name, invokes })
                    })
                    .collect(),
                attrs: attr_macros,
                macro_use,
                extern_crates,
                macro_use_mods: macro_use_mods.into_iter().collect(),
            }),
            method_impls,
            absorbed_super_sites,
        }),
        deref_targets: derefs.into_iter().collect(),
        blanket_impl_params: blankets.into_iter().collect(),
    }
}

/// Whether a node of this kind, as a direct child of a block, declares or
/// imports a name that only that block can see.
fn rust_node_declares_names(kind: &str) -> bool {
    matches!(
        kind,
        "use_declaration"
            | "function_item"
            | "struct_item"
            | "enum_item"
            | "union_item"
            | "trait_item"
            | "impl_item"
            | "const_item"
            | "static_item"
            | "type_item"
            | "mod_item"
            | "macro_definition"
            | "extern_crate_declaration"
            | "foreign_mod_item"
    )
}

/// Sort scope spans so outer scopes precede inner scopes, including when two
/// scopes start at the same byte offset.
pub(super) fn sort_rust_scope_spans(scopes: &mut [RustScopeSpan]) {
    scopes.sort_by_key(|scope| (scope.start, std::cmp::Reverse(scope.end)));
}

/// Record every method declared or implemented inside one `impl` or `trait`
/// block, aligned with [`rust_block_owner_name`].
fn rust_collect_block_methods(block: Node, source: &str, out: &mut Vec<RustMethodImpl>) {
    let Some(body) = block.child_by_field_name("body") else {
        return;
    };
    let Some(owner) = rust_block_owner_name(block, source) else {
        return;
    };
    let kind = if block.kind() == "trait_item" {
        RustImplKind::TraitDecl
    } else if let Some(trait_node) = block.child_by_field_name("trait") {
        let text = get_node_text(trait_node, source);
        let trait_path = text.split('<').next().unwrap_or(&text).trim().to_string();
        RustImplKind::TraitImpl { trait_path }
    } else {
        RustImplKind::Inherent
    };
    let module = rust_inline_module_chain(block, source)
        .map(|chain| chain.join("::"))
        .unwrap_or_default();
    let specialized = matches!(kind, RustImplKind::Inherent)
        && block
            .child_by_field_name("type")
            .is_some_and(|ty| ty.kind() == "generic_type");
    let mut cursor = body.walk();
    for child in body.named_children(&mut cursor) {
        if !matches!(child.kind(), "function_item" | "function_signature_item") {
            continue;
        }
        let Some(method_name) = get_child_text(child, "name", source) else {
            continue;
        };
        out.push(RustMethodImpl {
            owner: owner.clone(),
            method_name,
            kind: kind.clone(),
            module: module.clone(),
            specialized,
            span: TextRange {
                start_byte: child.start_byte(),
                end_byte: child.end_byte(),
            },
        });
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RustCfgKind {
    Cfg,
    CfgAttr,
}

/// Whether the attributes written directly above `node` include a `#[cfg(..)]`
/// gate or a `#[cfg_attr(..)]` conditional attribute, kept distinct so
/// `#[cfg_attr(..)]` does not poison `cfg_spans` for `R-cfg`.
fn rust_item_cfg_kind(node: Node, source: &str) -> Option<RustCfgKind> {
    let mut has_cfg_attr = false;
    let mut previous = node.prev_sibling();
    while let Some(sibling) = previous {
        match sibling.kind() {
            "attribute_item" => {
                let text = get_node_text(sibling, source);
                // The attribute's name is the identifier after `#[`, however it
                // is spaced: `#[cfg (x)]` and `#[ cfg(x) ]` are `cfg` too.
                let inner = text.trim_start().trim_start_matches("#[").trim_start();
                let name_end = inner
                    .find(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
                    .unwrap_or(inner.len());
                match &inner[..name_end] {
                    "cfg" => return Some(RustCfgKind::Cfg),
                    "cfg_attr" => has_cfg_attr = true,
                    _ => {}
                }
            }
            "line_comment" | "block_comment" => {}
            _ => break,
        }
        previous = sibling.prev_sibling();
    }
    has_cfg_attr.then_some(RustCfgKind::CfgAttr)
}

/// Whether a Rust `#[cfg(...)]` predicate requires `test` to be active.
///
/// - `test` -> `true`
/// - `not(...)` -> `false` (specifically ensures `#[cfg(not(test))]` is never
///   tagged as test-scoped)
/// - `all(a, b, ...)` -> `true` if any conjunct requires `test` (e.g.
///   `#[cfg(all(test, feature = "parse"))]`)
/// - `any(a, b, ...)` -> `true` only if every disjunct requires `test` (so
///   `#[cfg(any(test, feature = "bench"))]` stays production-scoped)
pub(crate) fn cfg_predicate_requires_test(expr: &str) -> bool {
    cfg_predicate_requires_test_inner(expr, 0)
}

fn cfg_predicate_requires_test_inner(expr: &str, depth: usize) -> bool {
    if depth > 16 {
        return false;
    }
    let expr = expr.trim();
    if expr == "test" {
        return true;
    }
    let Some(open) = expr.find('(') else {
        return false;
    };
    let Some(args) = expr[open..]
        .strip_prefix('(')
        .and_then(|rest| rest.trim_end().strip_suffix(')'))
    else {
        return false;
    };
    let head = expr[..open].trim();
    match head {
        "not" => false,
        "all" => rust_split_top_level_commas(args)
            .into_iter()
            .filter(|part| !part.trim().is_empty())
            .any(|part| cfg_predicate_requires_test_inner(part, depth + 1)),
        "any" => {
            let parts: Vec<&str> = rust_split_top_level_commas(args)
                .into_iter()
                .filter(|part| !part.trim().is_empty())
                .collect();
            !parts.is_empty()
                && parts
                    .into_iter()
                    .all(|part| cfg_predicate_requires_test_inner(part, depth + 1))
        }
        _ => false,
    }
}

/// Whether a Rust `attribute_item` or `inner_attribute_item` text is a
/// `#[cfg(...)]` / `#![cfg(...)]` gate that requires `test`.
///
/// `#[cfg_attr(test, ...)]` does not gate the item's compilation and returns
/// `false`.
pub(crate) fn rust_attribute_is_cfg_test(attr_text: &str) -> bool {
    let body = rust_attribute_body(attr_text);
    let name_end = body
        .find(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
        .unwrap_or(body.len());
    if &body[..name_end] != "cfg" {
        return false;
    }
    let rest = body[name_end..].trim();
    let Some(args) = rest
        .strip_prefix('(')
        .and_then(|inner| inner.trim_end().strip_suffix(')'))
    else {
        return false;
    };
    cfg_predicate_requires_test(args)
}

/// Whether an attribute above `node` satisfies `wanted`.
fn rust_item_has_attr(node: Node, source: &str, wanted: fn(&str) -> bool) -> bool {
    let mut previous = node.prev_sibling();
    while let Some(sibling) = previous {
        match sibling.kind() {
            "attribute_item" => {
                let text = get_node_text(sibling, source);
                if wanted(&text) {
                    return true;
                }
            }
            "line_comment" | "block_comment" => {}
            _ => break,
        }
        previous = sibling.prev_sibling();
    }
    false
}

/// Whether `text` is `#[cfg_attr(not(test), allow(dead_code))]` (or `expect(dead_code)`):
/// Rust's standard idiom for a test helper defined outside a `#[cfg(test)]` block.
///
/// It only silences a lint. The item still ships, so it is exempt from the dead
/// list and is not test code: what it calls is used by production.
fn rust_attribute_is_cfg_not_test_dead_code(text: &str) -> bool {
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let Some(inner) = compact
        .strip_prefix("#[cfg_attr(")
        .and_then(|s| s.strip_suffix(")]"))
    else {
        return false;
    };
    inner.starts_with("not(test),")
        && (inner.contains("allow(dead_code)") || inner.contains("expect(dead_code)"))
}

/// Collect byte spans of every Rust item/module gated by `#[cfg(test)]` (or
/// `#[cfg(all(test, ...))]`), plus whether the entire file has `#![cfg(test)]`.
///
/// The third value is the spans whose author allowed dead code outside tests.
///
/// Returns `None` if the walk deadline passes.
#[allow(clippy::type_complexity)]
pub(super) fn collect_rust_cfg_test_spans(
    root: Node,
    source: &str,
) -> Option<(Vec<(usize, usize)>, bool, Vec<(usize, usize)>)> {
    let mut allowed_dead: Vec<(usize, usize)> = Vec::new();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut file_is_cfg_test = false;
    let mut stack = vec![root];
    let mut cursor = root.walk();
    let mut visited = 0usize;
    while let Some(node) = stack.pop() {
        if visited.is_multiple_of(DEADLINE_CHECK_STRIDE as usize) && walk_deadline_passed() {
            return None;
        }
        visited += 1;
        match node.kind() {
            "inner_attribute_item" => {
                let text = get_node_text(node, source);
                if rust_attribute_is_cfg_test(&text) {
                    if let Some(parent) = node.parent() {
                        if parent.kind() == "source_file" {
                            file_is_cfg_test = true;
                        } else {
                            spans.push((parent.start_byte(), parent.end_byte()));
                        }
                    }
                }
            }
            "mod_item"
            | "function_item"
            | "struct_item"
            | "enum_item"
            | "union_item"
            | "trait_item"
            | "impl_item"
            | "const_item"
            | "static_item"
            | "type_item"
            | "macro_definition"
            | "use_declaration"
            | "foreign_mod_item"
            | "extern_crate_declaration"
            | "associated_type"
            | "function_signature_item"
            | "field_declaration" => {
                let span = (node.start_byte(), node.end_byte());
                if rust_item_has_attr(node, source, rust_attribute_is_cfg_test) {
                    spans.push(span);
                } else if rust_item_has_attr(node, source, rust_attribute_is_cfg_not_test_dead_code)
                {
                    allowed_dead.push(span);
                }
            }
            _ => {}
        }
        push_named_children(node, &mut cursor, &mut stack);
    }
    spans.sort_unstable();
    spans.dedup();
    Some((spans, file_is_cfg_test, allowed_dead))
}

/// Exempt the symbols inside `spans` from the dead list, and claim nothing else
/// about them. See [`rust_attribute_is_cfg_not_test_dead_code`].
pub(super) fn exempt_allowed_dead_code(extraction: &mut Extraction, spans: &[(usize, usize)]) {
    let exempt: Vec<WiringAnnotation> = extraction
        .symbols
        .iter()
        .filter(|sym| {
            sym.kind != SymbolKind::File
                && spans
                    .iter()
                    .any(|&(s, e)| s <= sym.span.start_byte && sym.span.end_byte <= e)
        })
        .map(|sym| WiringAnnotation {
            kind: WiringKind::StructuralExempt,
            target_symbol: sym.qualified_name.clone(),
            details: "Rust item whose author allows dead code outside tests".to_string(),
        })
        .collect();
    extraction.wiring.extend(exempt);
}

/// Tag every symbol in `extraction` that lives inside a test scope:
/// - a test file (`WiringKind::TestFile`) or `#![cfg(test)]` file;
/// - a Rust `#[cfg(test)]` module or item (excluding `#[cfg(not(test))]`);
/// - a test-harness entry point (`is_test_harness_reason`), plus any symbol
///   nested inside its span.
pub(super) fn stamp_test_scopes(
    extraction: &mut Extraction,
    rust_cfg_test_spans: &[(usize, usize)],
    rust_file_is_cfg_test: bool,
) {
    let is_test_file = rust_file_is_cfg_test
        || extraction
            .wiring
            .iter()
            .any(|w| w.kind == WiringKind::TestFile);
    if is_test_file {
        for sym in &mut extraction.symbols {
            sym.is_test_scoped = true;
        }
        return;
    }

    let test_harness_targets: HashSet<String> = extraction
        .wiring
        .iter()
        .filter(|w| {
            w.kind == WiringKind::RuntimeEntryPoint
                && crate::wiring::is_test_harness_reason(&w.details)
        })
        .map(|w| w.target_symbol.clone())
        .collect();

    if test_harness_targets.is_empty() && rust_cfg_test_spans.is_empty() {
        return;
    }

    let harness_spans: Vec<(usize, usize)> = extraction
        .symbols
        .iter()
        .filter(|sym| {
            sym.kind != SymbolKind::File && test_harness_targets.contains(&sym.qualified_name)
        })
        .map(|sym| (sym.span.start_byte, sym.span.end_byte))
        .collect();

    for sym in &mut extraction.symbols {
        if sym.kind == SymbolKind::File {
            continue;
        }
        let in_harness = test_harness_targets.contains(&sym.qualified_name)
            || harness_spans
                .iter()
                .any(|&(s, e)| s <= sym.span.start_byte && sym.span.end_byte <= e);
        let in_cfg_test = rust_cfg_test_spans
            .iter()
            .any(|&(s, e)| s <= sym.span.start_byte && sym.span.end_byte <= e);
        if in_harness || in_cfg_test {
            sym.is_test_scoped = true;
        }
    }
}

/// The std derives that emit an `impl` and nothing else.
const STD_DERIVES: &[&str] = &[
    "Debug",
    "Clone",
    "Copy",
    "PartialEq",
    "Eq",
    "Hash",
    "PartialOrd",
    "Ord",
    "Default",
];

/// The attributes written directly above `item`, comments between them skipped.
fn rust_item_attribute_leaves(item: Node, source: &str) -> Vec<AttributeLeaf> {
    let mut leaves = Vec::new();
    let mut previous = item.prev_sibling();
    while let Some(sibling) = previous {
        match sibling.kind() {
            "attribute_item" => {
                let text = get_node_text(sibling, source);
                leaves.extend(rust_attribute_leaves(rust_attribute_body(&text)));
            }
            "line_comment" | "block_comment" => {}
            _ => break,
        }
        previous = sibling.prev_sibling();
    }
    leaves
}

/// The bare names a `derive(..)` attribute lists (no path).
fn rust_bare_derive_names(whole: &str) -> Vec<String> {
    let args = whole
        .split_once('(')
        .map_or("", |(_, rest)| rest.trim_end_matches(')'));
    rust_split_top_level_commas(args)
        .into_iter()
        .map(str::trim)
        .filter(|t| !t.is_empty() && !t.contains("::"))
        .map(str::to_string)
        .collect()
}

/// The inline modules (`mod outer { .. }`) that hold `item`, outermost first;
/// `None` when it sits in a block, whose module path the file layout does not
/// follow.
fn rust_inline_module_chain(item: Node, source: &str) -> Option<Vec<String>> {
    let mut chain = Vec::new();
    let mut current = item.parent();
    while let Some(parent) = current {
        match parent.kind() {
            "block" => return None,
            "declaration_list" => {
                if let Some(module) = parent.parent().filter(|m| m.kind() == "mod_item") {
                    chain.push(get_child_text(module, "name", source)?);
                }
            }
            _ => {}
        }
        current = parent.parent();
    }
    chain.reverse();
    Some(chain)
}

/// The std derive names a `use` declaration may bind to something that is not
/// std's: any listed name that appears in a `use` path that does not start at
/// `std`, `core` or `alloc`. A braced list is taken apart, so
/// `use {std::fmt::Debug, dep::Clone};` names dep's `Clone` and not std's `Debug`.
fn rust_foreign_derive_imports(use_text: &str) -> Vec<String> {
    let body = use_text
        .split_once("use")
        .map_or(use_text, |(_, rest)| rest)
        .trim()
        .trim_end_matches(';');
    rust_foreign_derive_tree(body)
}

fn rust_foreign_derive_tree(tree: &str) -> Vec<String> {
    let tree = tree.trim().trim_start_matches("::").trim_start();
    if let Some(inner) = tree.strip_prefix('{') {
        let inner = inner.trim_end().strip_suffix('}').unwrap_or(inner);
        return rust_split_top_level_commas(inner)
            .into_iter()
            .flat_map(rust_foreign_derive_tree)
            .collect();
    }
    let root = tree
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .next()
        .unwrap_or("");
    if matches!(root, "std" | "core" | "alloc") {
        return Vec::new();
    }
    tree.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|token| STD_DERIVES.contains(token))
        .map(str::to_string)
        .collect()
}

/// What sits between `#[` and `]` (or `#![` and `]`) of an attribute item.
fn rust_attribute_body(text: &str) -> &str {
    text.trim()
        .trim_start_matches("#!")
        .trim_start_matches("#")
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim()
}

/// One attribute as the compiler will see it: its path and its whole text.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AttributeLeaf {
    name: String,
    whole: String,
}

/// The attributes an attribute body stands for. `cfg_attr(pred, a, b(..))` is
/// `a` and `b(..)` whenever `pred` holds; the predicate is not evaluated, so each
/// inner attribute counts as possibly present. Nesting is followed to a bounded
/// depth; a `cfg_attr` that cannot be taken apart is itself returned, and it is
/// not inert.
fn rust_attribute_leaves(body: &str) -> Vec<AttributeLeaf> {
    let mut leaves = Vec::new();
    rust_attribute_leaves_into(body, 0, &mut leaves);
    leaves
}

fn rust_attribute_leaves_into(body: &str, depth: usize, out: &mut Vec<AttributeLeaf>) {
    let body = body.trim();
    let end = body
        .find(|c: char| c == '(' || c == '=' || c.is_whitespace())
        .unwrap_or(body.len());
    let name = body[..end].trim();
    if name != "cfg_attr" {
        out.push(AttributeLeaf {
            name: name.to_string(),
            whole: body.to_string(),
        });
        return;
    }
    let args = body[end..]
        .trim_start()
        .strip_prefix('(')
        .and_then(|rest| rest.trim_end().strip_suffix(')'));
    match args {
        Some(args) if depth < 8 => {
            // The first argument is the predicate; the rest are attributes.
            for attribute in rust_split_top_level_commas(args).into_iter().skip(1) {
                if !attribute.trim().is_empty() {
                    rust_attribute_leaves_into(attribute, depth + 1, out);
                }
            }
        }
        _ => out.push(AttributeLeaf {
            name: name.to_string(),
            whole: body.to_string(),
        }),
    }
}

/// `text` split at the commas that are not inside brackets or a string literal.
fn rust_split_top_level_commas(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0usize, 0usize);
    let (mut in_string, mut escaped) = (false, false);
    for (at, c) in text.char_indices() {
        if in_string {
            match (escaped, c) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => in_string = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_string = true,
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&text[start..at]);
                start = at + 1;
            }
            _ => {}
        }
    }
    parts.push(&text[start..]);
    parts
}

/// Attributes that cannot emit an item or a `use`. A `derive` is inert only when
/// every trait it names is a std one that emits an `impl` and nothing else: a bare
/// std name, or a path rooted at `std`, `core` or `alloc`.
fn rust_attribute_is_inert(name: &str, whole: &str) -> bool {
    const INERT: &[&str] = &[
        "cfg",
        "allow",
        "warn",
        "deny",
        "forbid",
        "expect",
        "doc",
        "inline",
        "must_use",
        "test",
        "ignore",
        "should_panic",
        "repr",
        "non_exhaustive",
        "deprecated",
        "track_caller",
        "cold",
        "link",
        "link_name",
        "link_section",
        "no_mangle",
        "export_name",
        "path",
        "macro_use",
        "macro_export",
        "global_allocator",
        "automatically_derived",
    ];
    if INERT.contains(&name) || name.starts_with("clippy::") || name.starts_with("rustfmt::") {
        return true;
    }
    if name == "derive" {
        let args = whole
            .split_once('(')
            .map_or("", |(_, rest)| rest.trim_end_matches(')'));
        return rust_split_top_level_commas(args)
            .into_iter()
            .map(|t| t.trim().trim_start_matches("::").trim())
            .filter(|t| !t.is_empty())
            .all(|t| {
                let mut segments = t.split("::").map(str::trim);
                let first = segments.next().unwrap_or("");
                let last = t.rsplit("::").next().unwrap_or("").trim();
                let rooted_in_std = t.contains("::") && matches!(first, "std" | "core" | "alloc");
                (!t.contains("::") || rooted_in_std) && STD_DERIVES.contains(&last)
            });
    }
    false
}

/// The names a `thread_local!` invocation declares: the identifier after each
/// `static` keyword among the invocation's own tokens. Strings, comments and the
/// `'static` lifetime are nodes of their own and never read as the keyword, and
/// what sits inside a nested token tree (an initializer) declares nothing here.
fn rust_thread_local_statics(invocation: Node, source: &str) -> Vec<String> {
    let mut cursor = invocation.walk();
    let Some(tokens) = invocation
        .children(&mut cursor)
        .find(|child| child.kind() == "token_tree")
    else {
        return Vec::new();
    };
    let mut names = Vec::new();
    let mut after_static = false;
    let mut after_apostrophe = false;
    let mut cursor = tokens.walk();
    for token in tokens.children(&mut cursor) {
        if matches!(token.kind(), "line_comment" | "block_comment") {
            continue;
        }
        let text = get_node_text(token, source);
        // In a macro's token tree the apostrophe of `'static` is a token of its
        // own, so the lifetime's name reads as the keyword unless it is checked.
        let quoted = std::mem::replace(&mut after_apostrophe, text == "'");
        if after_static {
            after_static = false;
            if token.kind() == "identifier" {
                names.push(text);
                continue;
            }
        }
        after_static = text == "static"
            && !quoted
            && !matches!(
                token.kind(),
                "string_literal" | "raw_string_literal" | "token_tree"
            );
    }
    names
}

/// Whether the invocation is a statement of a block: directly, or wrapped in
/// the expression statement the grammar puts around `mk!();`.
fn rust_macro_stands_as_statement(node: Node) -> bool {
    match node.parent() {
        Some(p) if p.kind() == "block" => true,
        Some(p) if p.kind() == "expression_statement" => {
            p.parent().is_some_and(|b| b.kind() == "block")
        }
        _ => false,
    }
}

/// The token tree of a macro invocation.
fn rust_macro_invocation_tokens(invocation: Node) -> Option<Node> {
    let mut cursor = invocation.walk();
    let tokens = invocation
        .children(&mut cursor)
        .find(|child| child.kind() == "token_tree");
    tokens
}

/// [`rust_tokens_declare_nothing`] over what a `macro_rules!` definition can
/// expand to: the right-hand side of each of its rules. A rule the grammar
/// could not split into its two sides answers `None`.
fn rust_macro_definition_declares_nothing(definition: Node, source: &str) -> Option<Vec<String>> {
    let mut invoked: Vec<String> = Vec::new();
    let mut cursor = definition.walk();
    let mut rules = 0usize;
    for child in definition.children(&mut cursor) {
        if child.is_error() || child.is_missing() {
            return None;
        }
        if child.kind() != "macro_rule" {
            continue;
        }
        rules += 1;
        let right = child.child_by_field_name("right")?;
        invoked.extend(rust_tokens_declare_nothing(right, source)?);
    }
    if rules == 0 {
        return None;
    }
    Some(invoked)
}

/// The keywords one of which every declaration of a name in a scope needs: an
/// item, a `use`, an `extern crate`, a `let`, or a macro definition.
const RUST_DECLARING_KEYWORDS: &[&str] = &[
    "fn",
    "struct",
    "enum",
    "union",
    "trait",
    "impl",
    "mod",
    "use",
    "type",
    "const",
    "static",
    "extern",
    "let",
    "macro",
    "macro_rules",
];

/// The reserved words that can stand before the operator `!`. A macro cannot
/// have a reserved word for its name.
const RUST_KEYWORDS_BEFORE_A_NOT: &[&str] = &[
    "as", "async", "await", "box", "break", "const", "do", "dyn", "else", "false", "if", "in",
    "loop", "match", "move", "mut", "ref", "return", "true", "unsafe", "where", "while", "yield",
];

/// Whether the tokens under `root` (a `macro_rules!` definition, or the token
/// tree of an invocation) hold nothing that can declare a name: `Some` with the
/// macros invoked among them when no token is one of
/// [`RUST_DECLARING_KEYWORDS`] and every macro invoked is written as a bare
/// name; `None` otherwise, and when the walk is cut short.
///
/// Strings, characters and comments are nodes of their own and are not read.
/// The name of the `'static` lifetime is not the keyword. A token the grammar
/// could not place (an error node) answers `None`.
fn rust_tokens_declare_nothing(root: Node, source: &str) -> Option<Vec<String>> {
    const MAX_TOKENS: usize = 4096;
    let mut invoked: Vec<String> = Vec::new();
    let mut seen = 0usize;
    // Depth-first, in source order: the last three leaves decide what a `!` is.
    let mut stack = vec![root];
    let mut previous: [Option<(&str, &str)>; 2] = [None, None];
    let mut pending_bang: Option<String> = None;
    while let Some(node) = stack.pop() {
        if node.is_error() || node.is_missing() {
            return None;
        }
        let kind = node.kind();
        // `name ! /* why */ ( .. )` is an invocation too.
        if matches!(kind, "line_comment" | "block_comment") {
            continue;
        }
        if matches!(
            kind,
            "string_literal" | "raw_string_literal" | "char_literal"
        ) {
            pending_bang = None;
            previous = [previous[1], Some((kind, ""))];
            continue;
        }
        if node.child_count() > 0 {
            // `name ! ( .. )`: the delimited tree right after the `!`.
            if matches!(kind, "token_tree" | "token_tree_pattern") {
                if let Some(name) = pending_bang.take() {
                    invoked.push(name);
                }
            }
            let mut cursor = node.walk();
            let children: Vec<Node> = node.children(&mut cursor).collect();
            stack.extend(children.into_iter().rev());
            continue;
        }
        seen += 1;
        if seen > MAX_TOKENS {
            return None;
        }
        let text = source.get(node.byte_range())?;
        // A `!` that was not followed by a delimited tree invoked nothing.
        let opens_tree = matches!(text, "(" | "[" | "{");
        if !opens_tree {
            pending_bang = None;
        }
        let after_apostrophe = previous[1].is_some_and(|(_, text)| text == "'");
        if RUST_DECLARING_KEYWORDS.contains(&text) && !(text == "static" && after_apostrophe) {
            return None;
        }
        if text == "!" {
            if let Some((prev_kind, prev_text)) = previous[1] {
                // `$m!(..)` invokes whatever macro the caller names.
                if prev_kind == "metavariable" {
                    return None;
                }
                // Any other word names a macro. The grammar has kinds of
                // their own for some words a macro may be called (`str`, `u8`,
                // `gen`, `default`), so the kind alone does not say.
                if prev_text.starts_with(|c: char| c == '_' || c.is_alphabetic())
                    && !RUST_KEYWORDS_BEFORE_A_NOT.contains(&prev_text)
                {
                    // A path (`a::b!`, `$crate::b!`) names a macro this reader
                    // cannot place.
                    if previous[0].is_some_and(|(_, before)| before.ends_with("::")) {
                        return None;
                    }
                    pending_bang = Some(prev_text.to_string());
                }
            }
        }
        if !opens_tree {
            previous = [previous[1], Some((kind, text))];
        }
    }
    invoked.sort();
    invoked.dedup();
    Some(invoked)
}

/// Whether a child of a block is a statement-position macro invocation.
fn rust_statement_macro(child: Node) -> bool {
    match child.kind() {
        "macro_invocation" => true,
        "expression_statement" => {
            let mut cursor = child.walk();
            let first = child.named_children(&mut cursor).next();
            first.is_some_and(|inner| inner.kind() == "macro_invocation")
        }
        _ => false,
    }
}

fn rust_macro_stands_as_item(node: Node) -> bool {
    let item_list = |n: Node| matches!(n.kind(), "source_file" | "declaration_list");
    match node.parent() {
        Some(p) if item_list(p) => true,
        Some(p) if p.kind() == "expression_statement" => p.parent().is_some_and(item_list),
        _ => false,
    }
}

/// What one pass over a Rust file's items collects. Every list is sorted and
/// deduplicated, and every one is empty for a file with nothing to report.
#[derive(Default)]
pub(super) struct RustItemFacts {
    pub inline_modules: Vec<String>,
    /// `None` when the walk was cut short: the facts are then absent, not partial.
    pub scope_facts: Option<RustScopeFacts>,
    pub deref_targets: Vec<(String, String)>,
    pub blanket_impl_params: Vec<String>,
}

/// `T` for a blanket impl, `impl<T: Display> Describe for T`: a trait impl
/// whose self type is one of the impl's own type parameters.
pub(super) fn rust_blanket_impl_param(node: Node, source: &str) -> Option<String> {
    node.child_by_field_name("trait")?;
    let self_type = node.child_by_field_name("type")?;
    if self_type.kind() != "type_identifier" {
        return None;
    }
    let self_type = get_node_text(self_type, source);
    let params = node.child_by_field_name("type_parameters")?;
    let mut cursor = params.walk();
    let declared = params.named_children(&mut cursor).any(|param| {
        let name = match param.kind() {
            "type_identifier" => Some(get_node_text(param, source)),
            "constrained_type_parameter" => get_child_text(param, "left", source),
            "type_parameter" | "optional_type_parameter" => get_child_text(param, "name", source),
            _ => None,
        };
        name.as_deref() == Some(self_type.as_str())
    });
    declared.then_some(self_type)
}

/// `(Guard, Inner)` for `impl Deref for Guard { type Target = Inner; .. }`.
pub(super) fn rust_deref_impl(node: Node, source: &str) -> Option<(String, String)> {
    let trait_name = get_node_text(node.child_by_field_name("trait")?, source);
    if trait_name.rsplit("::").next()?.trim() != "Deref" {
        return None;
    }
    let owner = rust_type_name(node.child_by_field_name("type")?, source, 0)?;
    let body = node.child_by_field_name("body")?;
    let mut cursor = body.walk();
    let target = body
        .named_children(&mut cursor)
        .filter(|item| item.kind() == "type_item")
        .find(|item| get_child_text(*item, "name", source).as_deref() == Some("Target"))?;
    let target = rust_type_name(target.child_by_field_name("type")?, source, 0)?;
    Some((owner, target))
}

pub(super) fn rust_inline_module_depth(node: Node) -> usize {
    let mut depth = 0usize;
    let mut current = bounded_parent(node);
    while let Some(parent) = current {
        if parent.kind() == "mod_item" && parent.child_by_field_name("body").is_some() {
            depth += 1;
        }
        current = bounded_parent(parent);
    }
    depth
}

/// The module specifier a leaf's path denotes, with `super` resolved against
/// the inline-module nesting it was written inside.
///
/// `super` spent against an inline module does not leave the file, so once the
/// nesting is used up the target is this file — spelled `self`, which the
/// resolver reads as "the file this import is written in".
///
/// Known limit, stated rather than papered over: where the nesting absorbs every
/// `super` and segments remain (`mod tests { use super::helpers::thing; }`),
/// the remainder is emitted as `self::helpers`, which resolves to a sibling
/// *file* module. That is right when `helpers` is `mod helpers;` and wrong when
/// it is `mod helpers { … }` in this same file — and telling those apart needs
/// the file's own inline-module table, which this function does not have. The
/// wrong case resolves to nothing, which is where it already sat.
pub(super) fn rust_use_specifier(module: &[String], inline_depth: usize) -> String {
    let leading_super = module
        .iter()
        .take_while(|segment| *segment == "super")
        .count();
    let spent = leading_super.min(inline_depth);
    let remaining = leading_super - spent;
    let mut segments: Vec<&str> = Vec::with_capacity(module.len());
    if leading_super > 0 && remaining == 0 {
        segments.push("self");
    } else {
        segments.extend(std::iter::repeat_n("super", remaining));
    }
    segments.extend(module[leading_super..].iter().map(String::as_str));
    segments.join("::")
}

/// Read a `use_declaration` into one [`ExtractedImport`] per module it names.
///
/// The arm this replaces stored the statement's own text as the module
/// specifier: `use tree_sitter::{Language, Node, Parser};` became one import
/// whose module was the literal string `"tree_sitter::{Language, Node,
/// Parser}"`, with an empty `imported_names`. Both fields are what every
/// consumer of an import reads, so nothing downstream worked at all — measured
/// on this repository, no `.rs` file produced a single `Imports` edge and
/// `UnresolvedClass::External` never fired once for Rust, while the same ladder
/// produced 8,734 External rows for Python from the same evidence shape.
///
/// A glob is emitted as the `.` alias rather than as a name. That spelling
/// already exists for Go's dot-import and means exactly this — bind everything
/// this module exports — so the resolver needs no second rung for it.
///
/// A `pub use` is additionally an **export**, and emitting nothing for it was a
/// hole the size of the standard Rust library layout. `lib.rs` republishes the
/// crate surface and every consumer imports through the crate root, so the
/// import binding pointed at `lib.rs`, `lib.rs` declares none of those names,
/// and the ladder fell through to the bare-name global lookup — the exact
/// failure `compute_reexport_chains` was built to stop, with no Rust input to
/// feed it. Measured on this repository: `devmap-store/src/lib.rs` carries
/// `pub use schema::*;`, and `CURRENT_SCHEMA_VERSION` had six callers, all in
/// the one file naming `crate::schema::` directly. The migration-ladder test
/// that guards it had no edge to the schema at all.
///
/// Only a bare `pub` republishes across the crate boundary. A private `use`
/// binds the name for this file, and `pub(crate)` / `pub(super)` / `pub(in …)`
/// stop short of the surface a consumer can import, so recording a chain
/// through any of them would name a route the language does not have.
pub(super) fn rust_use_imports(
    node: Node,
    source: &str,
    span: Span,
    imports: &mut Vec<ExtractedImport>,
    exports: &mut Vec<ExtractedExport>,
) -> Option<()> {
    let raw = get_node_text(node, source);
    let argument = node.child_by_field_name("argument")?;
    let inline_depth = rust_inline_module_depth(node);
    let mut leaves: Vec<RustUseLeaf> = Vec::new();
    collect_rust_use_leaves(argument, source, &[], 0, &mut leaves);

    // Grouped by module so `use std::{fmt, io}` is one import of `std` naming
    // two symbols, the shape every other language's extractor produces. Ordered
    // by module for determinism (R4); names keep source order within a module.
    let mut named: BTreeMap<String, (Vec<String>, Vec<String>)> = BTreeMap::new();
    let mut whole_module: BTreeMap<String, Option<String>> = BTreeMap::new();
    for leaf in leaves {
        // `use serde;` and `use super::{self, thing};` import the module
        // itself, not a name out of it.
        let names_the_module = leaf.module.is_empty() || leaf.name.as_deref() == Some("self");
        if names_the_module {
            let mut module = leaf.module.clone();
            if leaf.name.as_deref() != Some("self") {
                if let Some(name) = leaf.name.clone() {
                    module.push(name);
                }
            }
            if module.is_empty() {
                continue;
            }
            whole_module.insert(rust_use_specifier(&module, inline_depth), leaf.alias);
            continue;
        }
        let specifier = rust_use_specifier(&leaf.module, inline_depth);
        match leaf.name {
            // A glob binds the module's whole surface, which is what the
            // resolver's `.` alias means.
            None => {
                whole_module.insert(specifier, Some(".".to_string()));
            }
            Some(name) => {
                let local = leaf.alias.unwrap_or_else(|| name.clone());
                let entry = named.entry(specifier).or_default();
                entry.0.push(name);
                entry.1.push(local);
            }
        }
    }

    // A `pub use` republishes what it names, so it is an export as well as an
    // import. Derived from the same two maps rather than from a second pass
    // over the leaves, so the two records cannot disagree about what the
    // statement said.
    if rust_use_is_public(node, source) {
        for (specifier, (imported_names, local_names)) in &named {
            for (imported, local) in imported_names.iter().zip(local_names.iter()) {
                // `pub use m::a as b;` publishes `b` and asks `m` for `a`,
                // which is the `exported_name` / `local_name` split the chain
                // builder already reads for `export { a as b } from './m'`.
                exports.push(ExtractedExport {
                    exported_name: local.clone(),
                    local_name: Some(imported.clone()),
                    module_specifier: Some(specifier.clone()),
                    span: span.clone(),
                });
            }
        }
        for (specifier, alias) in &whole_module {
            // Only the glob. `pub use m;` republishes the module itself, which
            // names no symbol for a chain to terminate on.
            if alias.as_deref() == Some(".") {
                exports.push(ExtractedExport {
                    exported_name: "*".to_string(),
                    local_name: None,
                    module_specifier: Some(specifier.clone()),
                    span: span.clone(),
                });
            }
        }
    }

    for (specifier, (imported_names, local_names)) in named {
        imports.push(ExtractedImport {
            raw_import: raw.clone(),
            module_specifier: specifier,
            imported_names,
            local_names,
            alias: None,
            span: span.clone(),
            path_load: None,
        });
    }
    for (specifier, alias) in whole_module {
        imports.push(ExtractedImport {
            raw_import: raw.clone(),
            module_specifier: specifier,
            imported_names: vec![],
            local_names: vec![],
            alias,
            span: span.clone(),
            path_load: None,
        });
    }
    Some(())
}

/// The callee an object-literal method is handed to, when the syntax hands it
/// to one.
///
/// `created.registerLinkProvider({ provideLinks() {…} })` gives the terminal
/// library an object and lets it call the member; there is no call site in this
/// corpus and there never will be, so `provideLinks` was reported dead at the
/// confident tier. Every callback interface has this shape — a comparator, a
/// visitor, an event map, a plugin — and the name lists that covered a handful
/// of them could not generalise.
///
/// **Where the walk stops is the whole of the precision.** Only an `object`,
/// an `array`, a `pair`, or a value-preserving TypeScript wrapper may sit
/// between the method and the argument list, because those carry the value
/// outward unchanged. Anything else — a function body, a statement, an
/// assignment — means the method is *not* part of what the call receives:
///
/// - `f({ m() {} })` and `f({ outer: { m() {} } })` hand `m` over.
/// - `const o = { m() {} }` does not: `o` is a local, and if nothing calls
///   `o.m()` then `m` really is dead. Reporting it is the correct answer and
///   this must not take it away.
/// - `f({ cb() { const o = { helper() {} }; } })` does not hand `helper` over
///   either, and the walk hits `cb`'s body and refuses before reaching the
///   argument list.
///
/// That asymmetry is deliberate: `liveness.rs` states throughout that an
/// over-inclusive exemption costs correctness while an omission costs only
/// noise, so the walk refuses on anything it does not positively recognise.
pub(super) fn js_object_literal_argument_callee(node: Node, source: &str) -> Option<String> {
    let mut current = bounded_parent(node)?;
    loop {
        match current.kind() {
            // Literal structure: the value travels outward unchanged.
            "object" | "array" | "pair" => {}
            // TypeScript wrappers that change the type and not the value.
            "as_expression" | "satisfies_expression" | "parenthesized_expression" => {}
            // The argument list: this call receives the object.
            "arguments" => {
                let call = bounded_parent(current)?;
                if !matches!(call.kind(), "call_expression" | "new_expression") {
                    return None;
                }
                let callee = call
                    .child_by_field_name("function")
                    .or_else(|| call.child_by_field_name("constructor"))?;
                let text = get_node_text(callee, source);
                return (!text.trim().is_empty()).then_some(text);
            }
            _ => return None,
        }
        current = bounded_parent(current)?;
    }
}

/// A Rust function's header — from the item's start to its body, or the whole
/// item for a bodiless signature — with whitespace collapsed to single spaces.
///
/// What the skeleton shows for the function, and what the resolver reads a
/// return type and a closure parameter's type out of (see
/// [`crate::rustsig`]): `fn read(conn: &Connection) -> Result<Self>`.
/// A header longer than [`crate::rustsig::MAX_SIGNATURE_BYTES`] is not
/// recorded, because a truncated one would read as a different header.
pub(super) fn rust_fn_signature(node: Node, source: &str) -> Option<String> {
    let end = node
        .child_by_field_name("body")
        .map_or(node.end_byte(), |body| body.start_byte());
    let header = source.get(node.start_byte()..end)?;
    let header = header.trim().trim_end_matches(';').trim_end();
    if header.is_empty() || header.len() > crate::rustsig::MAX_SIGNATURE_BYTES {
        return None;
    }
    Some(header.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// Whether a `use_declaration` republishes beyond the crate that wrote it.
///
/// Exactly a bare `pub`. `pub(crate)`, `pub(super)` and `pub(in path)` are all
/// `visibility_modifier` nodes too, and all of them stop short of the surface
/// an outside consumer can import — so matching on the node kind alone would
/// publish names that cannot be reached, which is the same overreach as
/// publishing a private `use` one scope wider.
pub(super) fn rust_use_is_public(node: Node, source: &str) -> bool {
    let mut cursor = node.walk();
    let public = node.children(&mut cursor).any(|child| {
        child.kind() == "visibility_modifier" && get_node_text(child, source).trim() == "pub"
    });
    public
}

/// Whether the generic declaration arm binds a callable's parameters to their
/// declared types through [`param_type_bindings`].
///
/// The one predicate `extract_node` asks, so adding a language is an arm in
/// `param_type_bindings` and a line here, and never an edit to the arm that
/// asks. Rust and Go take their own arms and call `param_type_bindings`
/// directly; this is the answer for the languages the generic arm serves, which
/// is the C family today.
pub(super) fn binds_param_types_in_generic_arm(lang: &str) -> bool {
    is_c_family_grammar(lang)
}

/// Parameter name → declared type, for languages whose parameters carry one.
///
/// A parameter's declared type binds its name to that type just as firmly as a
/// constructor assignment does, and it is the *only* binding available to a
/// function operating on a value it did not construct. Without it,
/// `fn run(g: &English) { g.greet() }` produced no call edge at all: receiver
/// resolution had nothing to look up, so the call vanished from the graph
/// rather than merely being uncertain (SC12).
/// Parameter bindings as `(name, bare type, qualifying module)`.
///
/// The qualifier is carried separately rather than folded into the type name,
/// because the two answer different questions. The bare name is the dispatch
/// key — it is what `symbol_index` is keyed by, so `pkg.Widget` must still look
/// up as `Widget`. The qualifier is the *provenance*: `*testing.T` names a type
/// no indexed file declares, and `testing` is the import that proves it (SC25).
pub(super) fn param_type_bindings(
    node: Node,
    source: &str,
    lang: &str,
) -> Vec<(String, String, Option<String>)> {
    let Some(params) = parameter_list_of(node) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut cursor = params.walk();
    for child in params.named_children(&mut cursor) {
        let binding = match (lang, child.kind()) {
            ("rust", "parameter") => {
                let name = child
                    .child_by_field_name("pattern")
                    .map(|pattern| get_node_text(pattern, source));
                let ty_node = child.child_by_field_name("type");
                let ty = ty_node.and_then(|ty| rust_type_name(ty, source, 0));
                let qualifier = ty_node.and_then(|ty| rust_type_qualifier(ty, source, 0));
                // `w: Weak<T>` also records the `T` its `upgrade()` yields,
                // under its own key (see `model::RUST_UPGRADE_SLOT`).
                if let (Some(name), Some(target)) = (
                    name.as_deref().filter(|name| is_rust_binding_ident(name)),
                    ty_node.and_then(|ty| rust_weak_target(ty, source)),
                ) {
                    out.push((
                        format!("{name}{}", crate::model::RUST_UPGRADE_SLOT),
                        target,
                        None,
                    ));
                }
                if let (Some(name), Some(ty_node)) = (
                    name.as_deref().filter(|name| is_rust_binding_ident(name)),
                    ty_node,
                ) {
                    if let Some((slot, held)) = rust_container_target(ty_node, source) {
                        out.push((format!("{name}{slot}"), held, None));
                    }
                    let raw_ty = get_node_text(ty_node, source);
                    if let Some(elem) = crate::rustsig::peel_collection_element(&raw_ty) {
                        out.push((
                            format!("{name}{}", crate::model::RUST_ELEMENT_SLOT),
                            elem.to_string(),
                            None,
                        ));
                    }
                }
                name.zip(ty).map(|(name, ty)| (name, ty, qualifier))
            }
            ("go", "parameter_declaration") => {
                let name = get_child_text(child, "name", source);
                let ty_node = child.child_by_field_name("type");
                let ty = ty_node.and_then(|ty| go_type_name(ty, source, 0));
                let qualifier = ty_node.and_then(|ty| go_type_qualifier(ty, source, 0));
                name.zip(ty).map(|(name, ty)| (name, ty, qualifier))
            }
            // C / C++ / Objective-C / CUDA: parameters hang off the
            // `function_declarator`, and each `parameter_declaration` names
            // its binding through a (possibly pointer/reference-wrapped)
            // `declarator` field rather than a `name` field. Without this
            // arm, `int driver(S s) { return s.compute(1); }` leaves `s`
            // untyped, so the method call stays an uninferred receiver and
            // the out-of-line member looks dead.
            (lang, "parameter_declaration") if is_c_family_grammar(lang) => {
                let name = child
                    .child_by_field_name("declarator")
                    .and_then(|declarator| c_param_name(declarator, source, 0));
                let ty_node = child.child_by_field_name("type");
                let ty = ty_node.and_then(|ty| c_type_name(ty, source, 0));
                name.zip(ty).map(|(name, ty)| (name, ty, None))
            }
            _ => None,
        };
        if let Some((name, ty, qualifier)) = binding {
            if !name.is_empty() && !ty.is_empty() && name != "_" {
                out.push((name, ty, qualifier));
            }
        }
    }
    out
}

/// The nominal `T` a written Rust type upgrades to when it is a `Weak<T>`:
/// `Weak<T>`, `&Weak<T>`, `sync::Weak<T>`, `std::rc::Weak<T>`, and one
/// seen through a deref-transparent wrapper (`Arc<Weak<T>>`). `T` is reduced
/// exactly as a parameter's own type is, so `Weak<Arc<Runtime>>` is `Runtime`.
///
/// Anything else answers `None`: `Option<Weak<T>>` must be unwrapped before
/// it can be upgraded, and nothing here claims that it was.
/// The deref-transparent wrappers a written Rust type holds its value
/// through, outermost first and `/`-separated (see
/// `crate::deref::rust_wrapper_answers`): `Arc<T>`, `&Arc<T>` and
/// `std::rc::Rc<T>` answer their wrapper, `Box<Arc<T>>` answers `Box/Arc`;
/// anything else (`T`, `Vec<T>`, `Weak<T>`, `Arc<T, A>`) answers `None`.
/// The chain stops at the first type that is not such a wrapper, and at a
/// reference inside one. Known limit: `Box<&Arc<T>>` answers `Box`, so its
/// `clone` (which copies the reference) is still read as the operand's.
pub(crate) fn rust_holding_wrapper(node: Node, source: &str) -> Option<String> {
    let mut ty = node;
    let mut chain: Vec<&'static str> = Vec::new();
    for _ in 0..16 {
        match ty.kind() {
            "reference_type" | "pointer_type" if chain.is_empty() => {
                ty = ty.child_by_field_name("type")?;
            }
            "generic_type" => {
                let Some(head) = ty.child_by_field_name("type") else {
                    break;
                };
                let head = get_node_text(head, source);
                let bare = head.rsplit("::").next().unwrap_or(&head).trim();
                let Some(wrapper) = crate::deref::RUST_DEREF_TRANSPARENT
                    .iter()
                    .copied()
                    .find(|wrapper| *wrapper == bare)
                else {
                    break;
                };
                let Some(args) = ty.child_by_field_name("type_arguments") else {
                    break;
                };
                let mut cursor = args.walk();
                let types: Vec<Node> = args
                    .named_children(&mut cursor)
                    .filter(|arg| arg.kind() != "lifetime")
                    .collect();
                let [only] = types.as_slice() else {
                    break;
                };
                chain.push(wrapper);
                ty = *only;
            }
            _ => break,
        }
    }
    (!chain.is_empty()).then(|| chain.join("/"))
}

pub(crate) fn rust_weak_target(node: Node, source: &str) -> Option<String> {
    let mut ty = node;
    for _ in 0..16 {
        match ty.kind() {
            "reference_type" | "pointer_type" => ty = ty.child_by_field_name("type")?,
            "generic_type" => {
                let head = get_node_text(ty.child_by_field_name("type")?, source);
                let bare = head.rsplit("::").next().unwrap_or(&head).trim().to_string();
                let args = ty.child_by_field_name("type_arguments")?;
                let mut cursor = args.walk();
                let types: Vec<Node> = args
                    .named_children(&mut cursor)
                    .filter(|arg| arg.kind() != "lifetime")
                    .collect();
                let [only] = types.as_slice() else {
                    return None;
                };
                if bare == "Weak" {
                    return rust_type_name(*only, source, 0);
                }
                if !crate::deref::RUST_DEREF_TRANSPARENT.contains(&bare.as_str()) {
                    return None;
                }
                ty = *only;
            }
            _ => return None,
        }
    }
    None
}

/// What a standard container a Rust type is written as holds, and the slot it
/// is filed under (`model::RUST_CONTAINER_SLOTS`): `&Mutex<Store>` and
/// `Arc<Mutex<Store>>` are `(".<mutex>", "Store")`, `HashMap<K, V>` is `V`.
///
/// `None` for a type that names no nominal value, for a type parameter of the
/// item around it, and for a path into another crate (`Option<serde_json::Value>`),
/// whose last segment alone would name an unrelated type here.
pub(crate) fn rust_container_target(node: Node, source: &str) -> Option<(&'static str, String)> {
    let mut ty = node;
    for _ in 0..16 {
        match ty.kind() {
            "reference_type" | "pointer_type" => ty = ty.child_by_field_name("type")?,
            "generic_type" => {
                let head = get_node_text(ty.child_by_field_name("type")?, source);
                let bare = head.rsplit("::").next().unwrap_or(&head).trim().to_string();
                let args = ty.child_by_field_name("type_arguments")?;
                let mut cursor = args.walk();
                let types: Vec<Node> = args
                    .named_children(&mut cursor)
                    .filter(|arg| arg.kind() != "lifetime")
                    .collect();
                let Some((_, slot)) = crate::model::RUST_CONTAINER_SLOTS
                    .iter()
                    .find(|(container, _)| *container == bare)
                else {
                    let [only] = types.as_slice() else {
                        return None;
                    };
                    if !crate::deref::RUST_DEREF_TRANSPARENT.contains(&bare.as_str()) {
                        return None;
                    }
                    ty = *only;
                    continue;
                };
                // A map with a third argument names its hasher.
                let held = match (bare.as_str(), types.as_slice()) {
                    ("HashMap" | "BTreeMap", [_, value] | [_, value, _]) => *value,
                    ("HashMap" | "BTreeMap", _) => return None,
                    (_, [only]) => *only,
                    _ => return None,
                };
                let nominal = rust_type_name(held, source, 0).filter(|name| {
                    name != "Self"
                        && !name.is_empty()
                        && !is_rust_primitive_or_slice_type(name)
                        && !rust_is_enclosing_type_parameter(node, source, name)
                })?;
                if rust_type_qualifier(held, source, 0).is_some_and(|qualifier| {
                    !matches!(
                        qualifier.split("::").next(),
                        Some("" | "crate" | "self" | "super")
                    )
                }) || nominal.contains('<')
                {
                    return None;
                }
                return Some((*slot, get_node_text(held, source)));
            }
            _ => return None,
        }
    }
    None
}

/// A parameter pattern that is one plain binding name — not `mut x`, `&x`,
/// `(a, b)` or `_`.
fn is_rust_binding_ident(name: &str) -> bool {
    name != "_"
        && !name.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

/// The `parameter_list` belonging to a callable node.
///
/// Rust and Go put `parameters` on the function/method node itself. The C
/// family puts it on the nested `function_declarator` (and that declarator
/// may itself be wrapped in pointer/reference declarators), so a direct
/// field lookup on the definition always answers `None`.
pub(super) fn parameter_list_of(node: Node<'_>) -> Option<Node<'_>> {
    if let Some(params) = node.child_by_field_name("parameters") {
        return Some(params);
    }
    let mut declarator = node.child_by_field_name("declarator")?;
    for _ in 0..16 {
        if let Some(params) = declarator.child_by_field_name("parameters") {
            return Some(params);
        }
        declarator = declarator.child_by_field_name("declarator")?;
    }
    None
}

/// Parameter binding name under a C-family declarator, unwrapping pointers
/// and references. Bounded so a pathological nesting cannot recurse forever.
pub(super) fn c_param_name(node: Node, source: &str, depth: usize) -> Option<String> {
    if depth > 16 {
        return None;
    }
    match node.kind() {
        "identifier" => {
            let text = get_node_text(node, source);
            (!text.is_empty()).then_some(text)
        }
        "pointer_declarator"
        | "reference_declarator"
        | "array_declarator"
        | "parenthesized_declarator"
        | "function_declarator"
        | "attributed_declarator" => {
            if let Some(inner) = node.child_by_field_name("declarator") {
                return c_param_name(inner, source, depth + 1);
            }
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if let Some(name) = c_param_name(child, source, depth + 1) {
                    return Some(name);
                }
            }
            None
        }
        _ => None,
    }
}

/// Bare type name for a C-family parameter type, unwrapping pointers and
/// references so `S *` / `S&` / `const S` dispatch on `S`.
pub(crate) fn c_type_name(node: Node, source: &str, depth: usize) -> Option<String> {
    if depth > 16 {
        return None;
    }
    match node.kind() {
        "type_identifier" | "identifier" | "primitive_type" | "sized_type_specifier" => {
            let text = get_node_text(node, source);
            (!text.is_empty()).then_some(text)
        }
        "type_descriptor" | "qualified_identifier" | "scoped_type_identifier" => {
            if let Some(name_node) = node.child_by_field_name("name") {
                if let Some(name) = c_type_name(name_node, source, depth + 1) {
                    return Some(name);
                }
            }
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if let Some(name) = c_type_name(child, source, depth + 1) {
                    return Some(name);
                }
            }
            None
        }
        "pointer_declarator" | "reference_declarator" | "abstract_pointer_declarator" => node
            .child_by_field_name("declarator")
            .and_then(|inner| c_type_name(inner, source, depth + 1))
            .or_else(|| {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if let Some(name) = c_type_name(child, source, depth + 1) {
                        return Some(name);
                    }
                }
                None
            }),
        // The C++ half of the deref-transparent rule `crate::deref`
        // states. `std::shared_ptr<Service> s; s->compute();` forwards
        // through `operator->` to `Service::compute`, so the receiver's nominal
        // type is the argument, not the wrapper — and without this arm the `_`
        // fallback below finds the `name` field first and answers
        // `shared_ptr`, leaving every out-of-line member reachable only through
        // a smart pointer looking dead. That is the same defect the
        // `parameter_declaration` arm above was added to fix for plain values.
        //
        // `weak_ptr` is deliberately absent: it has no `operator->`, and a
        // caller must `.lock()` it into a `shared_ptr` first, so its methods
        // really are `weak_ptr`'s own.
        "template_type" => {
            let outer = node.child_by_field_name("name");
            let unwrapped = outer
                .map(|name| get_node_text(name, source))
                .map(|text| text.rsplit("::").next().unwrap_or(&text).trim().to_string())
                .filter(|bare| crate::deref::CPP_DEREF_TRANSPARENT.contains(&bare.as_str()))
                .and_then(|_| node.child_by_field_name("arguments"))
                .and_then(|args| {
                    let mut cursor = args.walk();
                    let named: Vec<Node> = args.named_children(&mut cursor).collect();
                    match named.as_slice() {
                        [only] => c_type_name(*only, source, depth + 1),
                        _ => None,
                    }
                });
            // Falls back to the wrapper's own name, so a template this rule
            // does not cover answers exactly what it answered before.
            unwrapped.or_else(|| outer.and_then(|name| c_type_name(name, source, depth + 1)))
        }
        _ => {
            // `const S` / elaborated types may put the identifier deeper.
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if let Some(name) = c_type_name(child, source, depth + 1) {
                    return Some(name);
                }
            }
            None
        }
    }
}

/// The package a Go type is qualified by, unwrapping the type constructors
/// around it: `[]*testing.T` is qualified by `testing`.
///
/// Separate from `go_type_name` for the SC17 reason — that function answers
/// "what type is this value, for dispatch", and must keep returning the bare
/// name. Bounded depth so a pathological nesting cannot recurse without end.
pub(crate) fn go_type_qualifier(node: Node, source: &str, depth: usize) -> Option<String> {
    if depth > 16 {
        return None;
    }
    match node.kind() {
        "qualified_type" => get_child_text(node, "package", source).filter(|p| !p.is_empty()),
        "pointer_type" => node
            .named_child(0)
            .and_then(|inner| go_type_qualifier(inner, source, depth + 1)),
        "slice_type" | "array_type" => node
            .child_by_field_name("element")
            .and_then(|inner| go_type_qualifier(inner, source, depth + 1)),
        "map_type" => node
            .child_by_field_name("value")
            .and_then(|inner| go_type_qualifier(inner, source, depth + 1)),
        "generic_type" => node
            .child_by_field_name("type")
            .and_then(|inner| go_type_qualifier(inner, source, depth + 1)),
        _ => None,
    }
}

/// The crate or module root a Rust type path is rooted at: `&reqwest::Client`
/// is qualified by `reqwest`.
///
/// Takes the *first* segment because that is what a `use` binds and therefore
/// what an import can be matched against. `crate::`, `self::` and `super::`
/// roots are returned as written and simply never match an external import,
/// which is the correct outcome for an in-corpus path.
/// The qualifying module path a written Rust type carries, or `None` for a
/// bare type (`&std::sync::mpsc::Receiver<()>` -> `Some("std::sync::mpsc")`,
/// `crate::foo::Bar` -> `Some("crate::foo")`, `&reqwest::Client` ->
/// `Some("reqwest")`).
pub(crate) fn rust_type_qualifier(node: Node, source: &str, depth: usize) -> Option<String> {
    if depth > 16 {
        return None;
    }
    match node.kind() {
        "reference_type" | "pointer_type" => node
            .child_by_field_name("type")
            .and_then(|inner| rust_type_qualifier(inner, source, depth + 1)),
        // Reads [`rust_generic_identity_node`] rather than the `type` field, so
        // the qualifier describes whichever node gave the *name*. Taking the
        // wrapper's qualifier while the name came from the argument is how
        // `std::sync::Arc<Service>` would come to claim that `Service` lives in
        // `std`.
        "generic_type" => rust_generic_identity_node(node, source)
            .and_then(|inner| rust_type_qualifier(inner, source, depth + 1)),
        "dynamic_type" | "abstract_type" => node
            .child_by_field_name("trait")
            .filter(|bound| {
                matches!(
                    bound.kind(),
                    "type_identifier" | "scoped_type_identifier" | "generic_type"
                )
            })
            .and_then(|bound| rust_type_qualifier(bound, source, depth + 1)),
        "scoped_type_identifier" => {
            if let Some(path) = node.child_by_field_name("path") {
                let raw = get_node_text(path, source);
                let normalized: String = raw
                    .split("::")
                    .map(str::trim)
                    .collect::<Vec<_>>()
                    .join("::");
                (!normalized.is_empty()).then_some(normalized)
            } else {
                let raw = get_node_text(node, source);
                raw.trim_start().starts_with("::").then(|| "::".to_string())
            }
        }
        _ => None,
    }
}

/// The bare name of a Go type, unwrapping the pointers around it.
///
/// Bounded depth for the same reason as `go_type_qualifier` above, and measured
/// rather than assumed: `func (r **…*T) M() {}` at 10,000 levels — a ~10 KB
/// file, four orders of magnitude under `MAX_SOURCE_BYTES` — overflowed the
/// stack and aborted `devmap build` with exit 134. The tree walk itself is an
/// explicit worklist and never recurses, so this function and `rust_type_name`
/// were the whole of that overflow. Past the bound the receiver is not
/// recovered and the method is named `file::M` rather than `file::T.M` — a lost
/// qualification, never a guessed one.
pub(super) fn go_type_name(node: Node, source: &str, depth: usize) -> Option<String> {
    if depth > 16 {
        return None;
    }
    match node.kind() {
        "pointer_type" => {
            let mut pointer_cursor = node.walk();
            for child in node.named_children(&mut pointer_cursor) {
                if let Some(name) = go_type_name(child, source, depth + 1) {
                    return Some(name);
                }
            }
            None
        }
        "type_identifier" | "identifier" | "field_identifier" => {
            let text = get_node_text(node, source);
            (!text.is_empty()).then_some(text)
        }
        "qualified_type" => get_child_text(node, "name", source).or_else(|| {
            let text = get_node_text(node, source);
            text.rsplit('.').next().map(str::to_string)
        }),
        // `Box[T]`, `*Box[T]`, `pkg.Box[int]`: the type arguments are not part
        // of the type's name, so a method declared on `(b *Box[T])` is `Box`'s
        // and a value typed `Box[int]` is a `Box`.
        "generic_type" => node
            .child_by_field_name("type")
            .and_then(|inner| go_type_name(inner, source, depth + 1)),
        _ => None,
    }
}

/// The dotted package a Kotlin or Java file declares, if it declares one.
pub(super) fn jvm_package_name(root: Node, source: &str) -> Option<String> {
    let mut cursor = root.walk();
    let header = root
        .named_children(&mut cursor)
        .find(|child| matches!(child.kind(), "package_header" | "package_declaration"))?;
    let name = header.named_children(&mut header.walk()).find(|child| {
        matches!(
            child.kind(),
            "qualified_identifier" | "scoped_identifier" | "identifier"
        )
    })?;
    let text: String = get_node_text(name, source)
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect();
    (!text.is_empty()).then_some(text)
}

pub(super) fn go_package_name(root: Node, source: &str) -> Option<String> {
    let mut package_cursor = root.walk();
    let mut identifier_cursor = root.walk();
    for child in root.named_children(&mut package_cursor) {
        if child.kind() != "package_clause" {
            continue;
        }
        let name = get_child_text(child, "name", source).or_else(|| {
            child
                .named_children(&mut identifier_cursor)
                .find(|node| node.kind() == "package_identifier")
                .map(|node| get_node_text(node, source))
        })?;
        if !name.is_empty() {
            return Some(name);
        }
    }
    None
}

/// Every `GOOS` value Go recognises, from `go/build/syslist.go`.
///
/// A filename ending `_<GOOS>.go` carries an implicit build constraint even
/// with no `//go:build` line, so the list is part of the constraint test rather
/// than decoration. Held as a sorted constant so membership is a fact about the
/// toolchain rather than a guess about what an OS name looks like — a
/// name-shaped heuristic would read `_other.go` and `_test.go` as constraints.
pub(super) const GO_OS_VALUES: &[&str] = &[
    "aix",
    "android",
    "darwin",
    "dragonfly",
    "freebsd",
    "hurd",
    "illumos",
    "ios",
    "js",
    "linux",
    "nacl",
    "netbsd",
    "openbsd",
    "plan9",
    "solaris",
    "wasip1",
    "windows",
    "zos",
];

/// Every `GOARCH` value Go recognises, from `go/build/syslist.go`.
pub(super) const GO_ARCH_VALUES: &[&str] = &[
    "386",
    "amd64",
    "amd64p32",
    "arm",
    "arm64",
    "arm64be",
    "armbe",
    "loong64",
    "mips",
    "mips64",
    "mips64le",
    "mips64p32",
    "mips64p32le",
    "mipsle",
    "ppc",
    "ppc64",
    "ppc64le",
    "riscv",
    "riscv64",
    "s390",
    "s390x",
    "sparc",
    "sparc64",
    "wasm",
];

/// Whether a Go file is excluded from some builds — by a `//go:build` or
/// `// +build` directive, or by an implicit `_GOOS`/`_GOARCH` filename suffix.
///
/// Both halves are needed and neither subsumes the other. `procgroup_other.go`
/// has no recognisable suffix and is constrained only by `//go:build !unix`;
/// a `foo_windows.go` with no directive is constrained only by its name.
///
/// The directive scan stops at the package clause because that is where Go
/// stops looking: a `//go:build` line below it is an ordinary comment, and
/// treating it as a constraint would let a comment anywhere in a file suppress
/// a real finding.
pub(super) fn go_build_constrained(path: &str, source: &str) -> bool {
    go_has_build_directive(source) || go_filename_is_constrained(path)
}

pub(super) fn go_has_build_directive(source: &str) -> bool {
    for line in source.lines() {
        let trimmed = line.trim();
        // The header ends at the package clause; nothing below it constrains
        // the build.
        if trimmed.starts_with("package ") || trimmed == "package" {
            return false;
        }
        if trimmed.starts_with("//go:build") {
            return true;
        }
        // The legacy form is `// +build`, with the space required.
        if let Some(rest) = trimmed.strip_prefix("//") {
            if rest.trim_start().starts_with("+build") {
                return true;
            }
        }
    }
    false
}

/// Whether the `_GOOS` / `_GOARCH` / `_GOOS_GOARCH` filename suffix applies.
///
/// `_test` is stripped first: Go reads `foo_linux_test.go` as the linux-only
/// test file for `foo`, so the constraint sits one component further left.
pub(super) fn go_filename_is_constrained(path: &str) -> bool {
    let file = path.rsplit('/').next().unwrap_or(path);
    let Some(stem) = file.strip_suffix(".go") else {
        return false;
    };
    let stem = stem.trim_suffix("_test");
    let mut parts = stem.split('_').rev();
    let Some(last) = parts.next() else {
        return false;
    };
    // Go only honours the suffix when something precedes it: a file *named*
    // `linux.go` is not constrained, `net_linux.go` is.
    let has_prefix = parts.clone().next().is_some();
    if !has_prefix {
        return false;
    }
    if GO_OS_VALUES.contains(&last) {
        return true;
    }
    if GO_ARCH_VALUES.contains(&last) {
        // `_GOARCH` alone constrains; `_GOOS_GOARCH` does too, and the OS half
        // is only meaningful when it really is an OS.
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::sort_rust_scope_spans;
    use crate::model::{RustScopeKind, RustScopeSpan};

    #[test]
    fn same_start_scopes_sort_outer_before_inner() {
        let mut scopes = vec![
            RustScopeSpan {
                kind: RustScopeKind::Block,
                name: String::new(),
                start: 10,
                end: 25,
            },
            RustScopeSpan {
                kind: RustScopeKind::Block,
                name: String::new(),
                start: 10,
                end: 80,
            },
            RustScopeSpan {
                kind: RustScopeKind::Module,
                name: "inner".to_string(),
                start: 0,
                end: 100,
            },
        ];
        sort_rust_scope_spans(&mut scopes);
        assert_eq!(
            scopes.iter().map(|s| (s.start, s.end)).collect::<Vec<_>>(),
            vec![(0, 100), (10, 80), (10, 25)]
        );
    }
}
