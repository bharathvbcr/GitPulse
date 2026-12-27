//! Svelte store payload type extraction for TypeScript/JavaScript (and Svelte
//! `<script>` blocks).
//!
//! Extracts unwrapped nominal payload types `T` from four store patterns:
//! 1. Explicit `Readable<T>` / `Writable<T>` annotations on variables,
//!    parameters, and destructured `$props()` object types.
//! 2. Interfaces and type aliases extending/aliasing `Readable<T>` / `Writable<T>`
//!    (e.g., `export interface FeatureStore extends Readable<FeatureState>`).
//! 3. `writable<T>(...)`, `readable<T>(...)`, and typed `derived(...)` initializers.
//! 4. Custom store factories (`function createRepoStore()`) calling `writable<T>`
//!    or `readable<T>` while returning `subscribe`, plus module-level object
//!    literals exposing `subscribe` from a module-level `writable<T>`/`readable<T>`.
//!
//! Nullable union suffixes (`T | null | undefined`) and `Readonly<T>` are
//! unwrapped before recording the nominal type `T`. Primitives, builtin
//! containers (`Array<T>`, `Map<K, V>`, `Set<T>`, `Record<K, V>`, etc.),
//! multi-nominal unions (`A | B`), and conflicting factory payloads abstain.

use crate::model::{SvelteStorePayload, SvelteStorePayloadKind};
use crate::syntax::Node;
use crate::treesitter::{is_module_level, push_named_children, walk_deadline_passed};
use std::collections::{BTreeMap, HashMap};

const DEADLINE_STRIDE: usize = 4096;

pub(crate) fn collect(root: Node, source: &str, file_path: &str) -> Vec<SvelteStorePayload> {
    if !source.contains("Readable")
        && !source.contains("Writable")
        && !source.contains("writable")
        && !source.contains("readable")
        && !source.contains("derived")
    {
        return Vec::new();
    }

    let mut results: BTreeMap<(String, Option<String>, SvelteStorePayloadKind), Option<String>> =
        BTreeMap::new();

    // Module-level `writable<T>` / `readable<T>` / `derived` bindings, including
    // destructured `const { subscribe } = writable<T>(...)`, used to resolve
    // module-level object literals like `export const previewStore = { subscribe, ... }`.
    let mut module_store_vars: HashMap<String, Option<String>> = HashMap::new();
    let mut module_typed_vars: HashMap<String, Option<String>> = HashMap::new();
    let mut module_object_decls: Vec<(String, Node)> = Vec::new();
    let mut module_fn_returns: HashMap<String, Option<String>> = HashMap::new();
    let mut deferred_derived_fns: Vec<(String, Option<String>, String)> = Vec::new();
    let mut deferred_return_type_aliases: Vec<(String, String)> = Vec::new();

    if !walk(root, |node| match node.kind() {
        "interface_declaration" => {
            if let Some((name, payload)) = interface_store_type(node, source) {
                record(
                    &mut results,
                    name,
                    None,
                    SvelteStorePayloadKind::StoreType,
                    payload,
                );
            }
            for (iface_name, prop_name, payload) in interface_store_properties(node, source) {
                record(
                    &mut results,
                    prop_name,
                    Some(iface_name),
                    SvelteStorePayloadKind::Binding,
                    payload,
                );
            }
        }
        "type_alias_declaration" => {
            if let Some((name, payload)) = type_alias_store_type(node, source) {
                record(
                    &mut results,
                    name,
                    None,
                    SvelteStorePayloadKind::StoreType,
                    payload,
                );
            } else if let Some((name, fn_name)) = type_alias_return_type_of_fn(node, source) {
                deferred_return_type_aliases.push((name, fn_name));
            }
        }
        "variable_declarator" => {
            let scope = enclosing_scope(node, source, file_path);
            let excluded = enclosing_type_params(node, source);
            let excluded_refs: Vec<&str> = excluded.iter().map(String::as_str).collect();

            // Pattern 1a: `const x: Readable<T> = ...` or `let { a }: { a: Readable<T> } = $props()`
            if let Some(name_node) = node.child_by_field_name("name") {
                if name_node.kind() == "identifier" {
                    let var_name = text(name_node, source);
                    if !var_name.is_empty() {
                        if let Some(ty_node) = node.child_by_field_name("type") {
                            if let Some(payload) =
                                readable_or_writable_payload(ty_node, source, &excluded_refs)
                            {
                                record(
                                    &mut results,
                                    var_name.to_string(),
                                    scope.clone(),
                                    SvelteStorePayloadKind::Binding,
                                    payload,
                                );
                            } else if scope.is_none() {
                                let raw = text(unwrap_type(ty_node), source);
                                merge_var(
                                    &mut module_typed_vars,
                                    var_name,
                                    extract_nominal_payload_type(raw, &excluded_refs),
                                );
                            }
                        }
                    }
                } else if name_node.kind() == "object_pattern" {
                    if let Some(ty_node) = node.child_by_field_name("type") {
                        for (prop_name, payload) in object_pattern_store_annotations(
                            name_node,
                            ty_node,
                            source,
                            &excluded_refs,
                        ) {
                            record(
                                &mut results,
                                prop_name,
                                scope.clone(),
                                SvelteStorePayloadKind::Binding,
                                payload,
                            );
                        }
                    }
                }
            }

            // Pattern 3 & 4 on initializer
            if let Some(value_node) = node.child_by_field_name("value") {
                let unwrapped = unwrap_expr(value_node);
                if let Some(name_node) = node.child_by_field_name("name") {
                    if name_node.kind() == "identifier" {
                        let var_name = text(name_node, source);
                        if !var_name.is_empty() {
                            if let Some(payload_opt) = store_call_payload(
                                unwrapped,
                                source,
                                &excluded_refs,
                                if scope.is_none() {
                                    Some(&module_typed_vars)
                                } else {
                                    None
                                },
                            ) {
                                if scope.is_none() {
                                    merge_var(
                                        &mut module_store_vars,
                                        var_name,
                                        payload_opt.clone(),
                                    );
                                }
                                if let Some(payload) = payload_opt {
                                    record(
                                        &mut results,
                                        var_name.to_string(),
                                        scope.clone(),
                                        SvelteStorePayloadKind::Binding,
                                        payload,
                                    );
                                }
                            } else if is_module_level(node)
                                && matches!(
                                    unwrapped.kind(),
                                    "arrow_function" | "function_expression"
                                )
                            {
                                if let Some(payload) =
                                    factory_payload(unwrapped, source, &excluded_refs)
                                {
                                    record(
                                        &mut results,
                                        var_name.to_string(),
                                        None,
                                        SvelteStorePayloadKind::Factory,
                                        payload,
                                    );
                                }
                            } else if scope.is_none() && unwrapped.kind() == "object" {
                                module_object_decls.push((var_name.to_string(), unwrapped));
                            }
                            if let Some(derived_fn) = derived_named_callback(unwrapped, source) {
                                deferred_derived_fns.push((
                                    var_name.to_string(),
                                    scope.clone(),
                                    derived_fn,
                                ));
                            }
                        }
                    } else if name_node.kind() == "object_pattern" && scope.is_none() {
                        // Module-level `const { subscribe, set } = writable<T>(...)`
                        if let Some(payload_opt) = store_call_payload(
                            unwrapped,
                            source,
                            &excluded_refs,
                            Some(&module_typed_vars),
                        ) {
                            if let Some(local_sub) =
                                destructured_subscribe_binding(name_node, source)
                            {
                                merge_var(&mut module_store_vars, &local_sub, payload_opt);
                            }
                        }
                    }
                }
            }
        }
        "required_parameter" | "optional_parameter" => {
            if let (Some(pat), Some(ty_node)) = (
                node.child_by_field_name("pattern"),
                node.child_by_field_name("type"),
            ) {
                if pat.kind() == "identifier" {
                    let param_name = text(pat, source);
                    if !param_name.is_empty() {
                        let scope = enclosing_scope(node, source, file_path);
                        let excluded = enclosing_type_params(node, source);
                        let excluded_refs: Vec<&str> =
                            excluded.iter().map(String::as_str).collect();
                        if let Some(payload) =
                            readable_or_writable_payload(ty_node, source, &excluded_refs)
                        {
                            record(
                                &mut results,
                                param_name.to_string(),
                                scope,
                                SvelteStorePayloadKind::Binding,
                                payload,
                            );
                        }
                    }
                }
            }
        }
        "function_declaration" | "generator_function_declaration" if is_module_level(node) => {
            if let Some(name_node) = node.child_by_field_name("name") {
                let fn_name = text(name_node, source);
                if !fn_name.is_empty() {
                    let excluded = enclosing_type_params(node, source);
                    let excluded_refs: Vec<&str> = excluded.iter().map(String::as_str).collect();
                    if let Some(ret) = node.child_by_field_name("return_type") {
                        let raw = text(unwrap_type(ret), source);
                        merge_var(
                            &mut module_fn_returns,
                            fn_name,
                            extract_nominal_payload_type(raw, &excluded_refs),
                        );
                    }
                    if let Some(payload) = factory_payload(node, source, &excluded_refs) {
                        record(
                            &mut results,
                            fn_name.to_string(),
                            None,
                            SvelteStorePayloadKind::Factory,
                            payload,
                        );
                    }
                }
            }
        }
        _ => {}
    }) {
        return Vec::new();
    }

    for (var_name, scope, fn_name) in deferred_derived_fns {
        if let Some(Some(payload)) = module_fn_returns.get(&fn_name) {
            record(
                &mut results,
                var_name,
                scope,
                SvelteStorePayloadKind::Binding,
                payload.clone(),
            );
        }
    }

    for (alias_name, fn_name) in deferred_return_type_aliases {
        if let Some(Some(payload)) = results
            .get(&(fn_name, None, SvelteStorePayloadKind::Factory))
            .cloned()
        {
            record(
                &mut results,
                alias_name,
                None,
                SvelteStorePayloadKind::StoreType,
                payload,
            );
        }
    }

    // Resolve module-level object literals exposing `subscribe` from a
    // module-level `writable<T>` / `readable<T>` (e.g., `export const previewStore = { subscribe, ... }`).
    let empty_objs: HashMap<String, Node> = HashMap::new();
    for (name, obj_node) in module_object_decls {
        if let Some(Some(payload)) =
            object_subscribe_payload(obj_node, source, &module_store_vars, &empty_objs, None, 0)
        {
            record(
                &mut results,
                name,
                None,
                SvelteStorePayloadKind::Binding,
                payload,
            );
        }
    }

    results
        .into_iter()
        .filter_map(|((name, scope, kind), payload)| {
            Some(SvelteStorePayload {
                name,
                scope,
                kind,
                payload_type: payload?,
            })
        })
        .collect()
}

fn record(
    map: &mut BTreeMap<(String, Option<String>, SvelteStorePayloadKind), Option<String>>,
    name: String,
    scope: Option<String>,
    kind: SvelteStorePayloadKind,
    payload: String,
) {
    let key = (name, scope, kind);
    match map.entry(key) {
        std::collections::btree_map::Entry::Vacant(slot) => {
            slot.insert(Some(payload));
        }
        std::collections::btree_map::Entry::Occupied(mut slot) => {
            if slot.get().as_deref() != Some(payload.as_str()) {
                slot.insert(None);
            }
        }
    }
}

fn merge_var(map: &mut HashMap<String, Option<String>>, name: &str, payload: Option<String>) {
    match map.entry(name.to_string()) {
        std::collections::hash_map::Entry::Vacant(slot) => {
            slot.insert(payload);
        }
        std::collections::hash_map::Entry::Occupied(mut slot) => {
            if *slot.get() != payload {
                slot.insert(None);
            }
        }
    }
}

fn walk<'tree>(root: Node<'tree>, mut visit: impl FnMut(Node<'tree>)) -> bool {
    let mut cursor = root.walk();
    let mut worklist = vec![root];
    let mut visited = 0usize;
    while let Some(node) = worklist.pop() {
        visited += 1;
        if visited.is_multiple_of(DEADLINE_STRIDE) && walk_deadline_passed() {
            return false;
        }
        visit(node);
        let mark = worklist.len();
        push_named_children(node, &mut cursor, &mut worklist);
        worklist[mark..].reverse();
    }
    true
}

fn text<'a>(node: Node, source: &'a str) -> &'a str {
    source.get(node.start_byte()..node.end_byte()).unwrap_or("")
}

fn unwrap_expr(mut node: Node) -> Node {
    loop {
        match node.kind() {
            "as_expression"
            | "satisfies_expression"
            | "parenthesized_expression"
            | "non_null_expression" => {
                if let Some(inner) = node.named_child(0) {
                    node = inner;
                } else {
                    break;
                }
            }
            "type_assertion" => {
                if let Some(inner) = u32::try_from(node.named_child_count().saturating_sub(1))
                    .ok()
                    .and_then(|idx| node.named_child(idx))
                {
                    node = inner;
                } else {
                    break;
                }
            }
            _ => break,
        }
    }
    node
}

fn unwrap_type(mut node: Node) -> Node {
    while matches!(
        node.kind(),
        "type_annotation" | "parenthesized_type" | "readonly_type"
    ) {
        if let Some(inner) = node.named_child(0) {
            node = inner;
        } else {
            break;
        }
    }
    node
}

/// Extract the unwrapped nominal payload `T` from a `Readable<T>` or `Writable<T>`
/// type node (including `svelte/store` namespace prefixes like `Store.Readable<T>`).
fn readable_or_writable_payload(
    type_node: Node,
    source: &str,
    excluded_type_params: &[&str],
) -> Option<String> {
    let inner = unwrap_type(type_node);
    match inner.kind() {
        "generic_type" => {
            let name_node = inner.child_by_field_name("name")?;
            let base = text(name_node, source).trim();
            let tail = base.rsplit('.').next().unwrap_or(base);
            if !matches!(tail, "Readable" | "Writable") {
                return None;
            }
            let type_args = inner.child_by_field_name("type_arguments")?;
            let mut cursor = type_args.walk();
            let args: Vec<Node> = type_args.named_children(&mut cursor).collect();
            if args.len() != 1 {
                return None;
            }
            extract_nominal_payload_type(text(args[0], source), excluded_type_params)
        }
        "intersection_type" => {
            let mut cursor = inner.walk();
            let mut found: Option<String> = None;
            for child in inner.named_children(&mut cursor) {
                if let Some(payload) =
                    readable_or_writable_payload(child, source, excluded_type_params)
                {
                    if let Some(prev) = &found {
                        if prev != &payload {
                            return None;
                        }
                    } else {
                        found = Some(payload);
                    }
                }
            }
            found
        }
        _ => None,
    }
}

/// Pattern 2a: `interface FeatureStore extends Readable<FeatureState> { ... }`
fn interface_store_type(node: Node, source: &str) -> Option<(String, String)> {
    let name = text(node.child_by_field_name("name")?, source).trim();
    if name.is_empty() {
        return None;
    }
    let excluded = own_type_params(node, source);
    let excluded_refs: Vec<&str> = excluded.iter().map(String::as_str).collect();
    let mut cursor = node.walk();
    let mut found: Option<String> = None;
    for child in node.named_children(&mut cursor) {
        if child.kind() != "extends_type_clause" {
            continue;
        }
        let mut ext_cursor = child.walk();
        for base in child.named_children(&mut ext_cursor) {
            if let Some(payload) = readable_or_writable_payload(base, source, &excluded_refs) {
                if let Some(prev) = &found {
                    if prev != &payload {
                        return None;
                    }
                } else {
                    found = Some(payload);
                }
            }
        }
    }
    Some((name.to_string(), found?))
}

/// Pattern 1c: `interface DiagnosticsStore { readonly health: Readable<DiagnosticsHealth>; }`
fn interface_store_properties(node: Node, source: &str) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let Some(iface_name) = node
        .child_by_field_name("name")
        .map(|n| text(n, source).trim())
        .filter(|s| !s.is_empty())
    else {
        return out;
    };
    let Some(body) = node.child_by_field_name("body") else {
        return out;
    };
    let excluded = own_type_params(node, source);
    let excluded_refs: Vec<&str> = excluded.iter().map(String::as_str).collect();
    let mut cursor = body.walk();
    for member in body.named_children(&mut cursor) {
        if member.kind() != "property_signature" {
            continue;
        }
        let Some(prop_name) = member
            .child_by_field_name("name")
            .map(|n| text(n, source).trim())
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(ty_node) = member.child_by_field_name("type") else {
            continue;
        };
        if let Some(payload) = readable_or_writable_payload(ty_node, source, &excluded_refs) {
            out.push((iface_name.to_string(), prop_name.to_string(), payload));
        }
    }
    out
}

/// Pattern 2b: `type MyStore = Readable<MyState> & { ... }`
fn type_alias_store_type(node: Node, source: &str) -> Option<(String, String)> {
    let name = text(node.child_by_field_name("name")?, source).trim();
    if name.is_empty() {
        return None;
    }
    let value = node.child_by_field_name("value")?;
    let excluded = own_type_params(node, source);
    let excluded_refs: Vec<&str> = excluded.iter().map(String::as_str).collect();
    let payload = readable_or_writable_payload(value, source, &excluded_refs)?;
    Some((name.to_string(), payload))
}

/// Pattern 2c: `type ProductTourStore = ReturnType<typeof createProductTour>`
fn type_alias_return_type_of_fn(node: Node, source: &str) -> Option<(String, String)> {
    let name = text(node.child_by_field_name("name")?, source).trim();
    if name.is_empty() {
        return None;
    }
    let value = unwrap_type(node.child_by_field_name("value")?);
    if value.kind() != "generic_type" {
        return None;
    }
    let base = value.child_by_field_name("name")?;
    if text(base, source).trim() != "ReturnType" {
        return None;
    }
    let type_args = value.child_by_field_name("type_arguments")?;
    let mut cursor = type_args.walk();
    let args: Vec<Node> = type_args.named_children(&mut cursor).collect();
    if args.len() != 1 {
        return None;
    }
    let arg = unwrap_type(args[0]);
    if arg.kind() != "type_query" {
        return None;
    }
    let target = arg.named_child(0)?;
    if target.kind() != "identifier" {
        return None;
    }
    let fn_name = text(target, source).trim();
    if fn_name.is_empty() {
        return None;
    }
    Some((name.to_string(), fn_name.to_string()))
}

/// Pattern 1b: `let { store, alias: renamed }: { store: Readable<Foo>; alias: Writable<Bar> } = $props();`
fn object_pattern_store_annotations(
    pattern: Node,
    type_node: Node,
    source: &str,
    excluded_type_params: &[&str],
) -> Vec<(String, String)> {
    let obj_type = unwrap_type(type_node);
    if obj_type.kind() != "object_type" {
        return Vec::new();
    }
    let mut prop_payloads: HashMap<String, String> = HashMap::new();
    let mut tcursor = obj_type.walk();
    for member in obj_type.named_children(&mut tcursor) {
        if member.kind() != "property_signature" {
            continue;
        }
        let Some(prop_name_node) = member.child_by_field_name("name") else {
            continue;
        };
        let Some(prop_ty_node) = member.child_by_field_name("type") else {
            continue;
        };
        let prop_name = text(prop_name_node, source).trim();
        if let Some(payload) =
            readable_or_writable_payload(prop_ty_node, source, excluded_type_params)
        {
            prop_payloads.insert(prop_name.to_string(), payload);
        }
    }
    if prop_payloads.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut pcursor = pattern.walk();
    for child in pattern.named_children(&mut pcursor) {
        match child.kind() {
            "shorthand_property_identifier_pattern" => {
                let name = text(child, source).trim();
                if let Some(payload) = prop_payloads.get(name) {
                    out.push((name.to_string(), payload.clone()));
                }
            }
            "object_assignment_pattern" => {
                if let Some(left) = child.child_by_field_name("left") {
                    if left.kind() == "shorthand_property_identifier_pattern" {
                        let name = text(left, source).trim();
                        if let Some(payload) = prop_payloads.get(name) {
                            out.push((name.to_string(), payload.clone()));
                        }
                    }
                }
            }
            "pair_pattern" => {
                let Some(key) = child.child_by_field_name("key") else {
                    continue;
                };
                let Some(val) = child.child_by_field_name("value") else {
                    continue;
                };
                let key_name = text(key, source).trim();
                let local = if val.kind() == "identifier" {
                    text(val, source).trim()
                } else if val.kind() == "assignment_pattern" {
                    val.child_by_field_name("left")
                        .filter(|n| n.kind() == "identifier")
                        .map_or("", |n| text(n, source).trim())
                } else {
                    ""
                };
                if !local.is_empty() {
                    if let Some(payload) = prop_payloads.get(key_name) {
                        out.push((local.to_string(), payload.clone()));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Pattern 3: `writable<T>(...)`, `readable<T>(...)`, or typed `derived(...)`.
///
/// Returns:
/// - `Some(Some(T))` when the call is a Svelte store constructor with nominal payload `T`.
/// - `Some(None)` when the call is a Svelte store constructor whose payload is non-nominal
///   (e.g., `writable<number>(0)`, `writable<Array<T>>([])`, `writable(initial)`).
/// - `None` when the expression is not a `writable`/`readable`/`derived` call.
fn store_call_payload(
    node: Node,
    source: &str,
    excluded_type_params: &[&str],
    typed_vars: Option<&HashMap<String, Option<String>>>,
) -> Option<Option<String>> {
    if node.kind() != "call_expression" {
        return None;
    }
    let callee = node.child_by_field_name("function")?;
    let callee_name = match callee.kind() {
        "identifier" => text(callee, source),
        "member_expression" => callee
            .child_by_field_name("property")
            .map_or("", |p| text(p, source)),
        _ => return None,
    };
    match callee_name {
        "writable" | "readable" => {
            if let Some(type_args) = node.child_by_field_name("type_arguments") {
                let mut cursor = type_args.walk();
                let args: Vec<Node> = type_args.named_children(&mut cursor).collect();
                if args.len() != 1 {
                    return Some(None);
                }
                return Some(extract_nominal_payload_type(
                    text(args[0], source),
                    excluded_type_params,
                ));
            }
            if let Some(vars) = typed_vars {
                if let Some(arguments) = node.child_by_field_name("arguments") {
                    if let Some(first_arg) = arguments.named_child(0).map(unwrap_expr) {
                        if first_arg.kind() == "identifier" {
                            if let Some(Some(payload)) = vars.get(text(first_arg, source)) {
                                return Some(Some(payload.clone()));
                            }
                        }
                    }
                }
            }
            Some(None)
        }
        "derived" => {
            // 3a: `derived<Stores, T>(...)`
            if let Some(type_args) = node.child_by_field_name("type_arguments") {
                let mut cursor = type_args.walk();
                let args: Vec<Node> = type_args.named_children(&mut cursor).collect();
                if args.len() == 2 {
                    return Some(extract_nominal_payload_type(
                        text(args[1], source),
                        excluded_type_params,
                    ));
                }
            }
            // 3b: `derived(stores, ($s): T => ...)`
            if let Some(arguments) = node.child_by_field_name("arguments") {
                let mut cursor = arguments.walk();
                let args: Vec<Node> = arguments.named_children(&mut cursor).collect();
                if let Some(callback) = args.get(1).copied().map(unwrap_expr) {
                    if matches!(callback.kind(), "arrow_function" | "function_expression") {
                        if let Some(ret) = callback.child_by_field_name("return_type") {
                            let raw = text(unwrap_type(ret), source);
                            return Some(extract_nominal_payload_type(raw, excluded_type_params));
                        }
                    }
                }
            }
            Some(None)
        }
        _ => None,
    }
}

/// If `node` is `derived(stores, fnIdent)`, return `fnIdent`.
fn derived_named_callback(node: Node, source: &str) -> Option<String> {
    if node.kind() != "call_expression" {
        return None;
    }
    let callee = node.child_by_field_name("function")?;
    let callee_name = match callee.kind() {
        "identifier" => text(callee, source),
        "member_expression" => callee
            .child_by_field_name("property")
            .map_or("", |p| text(p, source)),
        _ => return None,
    };
    if callee_name != "derived" {
        return None;
    }
    let arguments = node.child_by_field_name("arguments")?;
    let mut cursor = arguments.walk();
    let args: Vec<Node> = arguments.named_children(&mut cursor).collect();
    let cb = args.get(1).copied().map(unwrap_expr)?;
    if cb.kind() == "identifier" {
        let name = text(cb, source).trim();
        if !name.is_empty() {
            return Some(name.to_string());
        }
    }
    None
}

/// If `object_pattern` destructures `subscribe` (either `{ subscribe }` or
/// `{ subscribe: localSub }`), return the bound local identifier name.
fn destructured_subscribe_binding(pattern: Node, source: &str) -> Option<String> {
    let mut cursor = pattern.walk();
    for child in pattern.named_children(&mut cursor) {
        match child.kind() {
            "shorthand_property_identifier_pattern" if text(child, source) == "subscribe" => {
                return Some("subscribe".to_string());
            }
            "pair_pattern" => {
                let key = child.child_by_field_name("key")?;
                let val = child.child_by_field_name("value")?;
                if text(key, source) == "subscribe" && val.kind() == "identifier" {
                    return Some(text(val, source).to_string());
                }
            }
            _ => {}
        }
    }
    None
}

/// Pattern 4: Custom store factory returning an object/binding with `subscribe`
/// backed by `writable<T>` or `readable<T>`.
fn factory_payload(fn_node: Node, source: &str, excluded_type_params: &[&str]) -> Option<String> {
    let body = fn_node.child_by_field_name("body")?;
    if body.kind() != "statement_block" {
        return None;
    }

    // Collect factory-local store bindings, object literals, and all
    // `writable`/`readable` call payloads in the factory's own body (skipping
    // nested functions).
    let mut store_vars: HashMap<String, Option<String>> = HashMap::new();
    let mut local_typed_vars: HashMap<String, Option<String>> = HashMap::new();
    let mut local_objects: HashMap<String, Node> = HashMap::new();
    let mut all_store_calls: Vec<Option<String>> = Vec::new();
    let mut returns: Vec<Node> = Vec::new();

    walk_shallow_body(body, &mut |node| match node.kind() {
        "variable_declarator" => {
            let Some(name_node) = node.child_by_field_name("name") else {
                return;
            };
            let Some(value_node) = node.child_by_field_name("value") else {
                return;
            };
            let unwrapped = unwrap_expr(value_node);
            if name_node.kind() == "identifier" {
                let var_name = text(name_node, source);
                if let Some(ty_node) = node.child_by_field_name("type") {
                    if let Some(payload) =
                        readable_or_writable_payload(ty_node, source, excluded_type_params)
                    {
                        merge_var(&mut store_vars, var_name, Some(payload));
                        return;
                    }
                    let raw = text(unwrap_type(ty_node), source);
                    merge_var(
                        &mut local_typed_vars,
                        var_name,
                        extract_nominal_payload_type(raw, excluded_type_params),
                    );
                }
                if let Some(payload_opt) = store_call_payload(
                    unwrapped,
                    source,
                    excluded_type_params,
                    Some(&local_typed_vars),
                ) {
                    all_store_calls.push(payload_opt.clone());
                    merge_var(&mut store_vars, var_name, payload_opt);
                } else if unwrapped.kind() == "object" {
                    local_objects.insert(var_name.to_string(), unwrapped);
                }
            } else if name_node.kind() == "object_pattern" {
                if let Some(payload_opt) = store_call_payload(
                    unwrapped,
                    source,
                    excluded_type_params,
                    Some(&local_typed_vars),
                ) {
                    all_store_calls.push(payload_opt.clone());
                    if let Some(sub_name) = destructured_subscribe_binding(name_node, source) {
                        merge_var(&mut store_vars, &sub_name, payload_opt);
                    }
                }
            }
        }
        "return_statement" => {
            if let Some(expr) = node.named_child(0) {
                returns.push(unwrap_expr(expr));
            }
        }
        _ => {}
    });

    if returns.is_empty() {
        return None;
    }

    // Unique unambiguous payload across all `writable`/`readable` calls in the
    // factory (only used as fallback when `subscribe` is a custom method wrapper
    // rather than direct shorthand / `s.subscribe`).
    let unique_factory_call_payload: Option<String> = if all_store_calls.is_empty() {
        None
    } else {
        let mut unique: Option<&str> = None;
        let mut ok = true;
        for call_payload in &all_store_calls {
            let Some(ty) = call_payload.as_deref() else {
                ok = false;
                break;
            };
            match unique {
                None => unique = Some(ty),
                Some(prev) if prev == ty => {}
                Some(_) => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            unique.map(str::to_string)
        } else {
            None
        }
    };

    let mut agreed: Option<String> = None;
    for ret_expr in returns {
        let resolved: Option<String> = match ret_expr.kind() {
            "object" => object_subscribe_payload(
                ret_expr,
                source,
                &store_vars,
                &local_objects,
                unique_factory_call_payload.as_deref(),
                0,
            )
            .flatten(),
            "identifier" => {
                let ret_name = text(ret_expr, source);
                if let Some(obj) = local_objects.get(ret_name).copied() {
                    object_subscribe_payload(
                        obj,
                        source,
                        &store_vars,
                        &local_objects,
                        unique_factory_call_payload.as_deref(),
                        0,
                    )
                    .flatten()
                } else {
                    store_vars.get(ret_name).cloned().flatten()
                }
            }
            "call_expression" => store_call_payload(
                ret_expr,
                source,
                excluded_type_params,
                Some(&local_typed_vars),
            )
            .flatten(),
            _ => None,
        };
        let payload = resolved?;
        match &agreed {
            None => agreed = Some(payload),
            Some(prev) if prev == &payload => {}
            Some(_) => return None,
        }
    }
    agreed
}

/// Inspect an object literal `{ ... }` for a `subscribe` property (or spread of
/// a store variable) and return:
/// - `Some(Some(T))` if it exposes `subscribe` with nominal payload `T`
/// - `Some(None)` if it exposes `subscribe` backed by a non-nominal or conflicting store
/// - `None` if it does not expose `subscribe`.
fn object_subscribe_payload(
    obj: Node,
    source: &str,
    store_vars: &HashMap<String, Option<String>>,
    local_objects: &HashMap<String, Node>,
    unique_factory_payload: Option<&str>,
    depth: usize,
) -> Option<Option<String>> {
    if depth >= 4 {
        return None;
    }
    let mut cursor = obj.walk();
    for child in obj.named_children(&mut cursor) {
        match child.kind() {
            "shorthand_property_identifier" if text(child, source) == "subscribe" => {
                return Some(store_vars.get("subscribe").cloned().flatten());
            }
            "pair" => {
                let Some(key) = child.child_by_field_name("key") else {
                    continue;
                };
                if text(key, source) != "subscribe" {
                    continue;
                }
                let Some(val) = child.child_by_field_name("value").map(unwrap_expr) else {
                    return Some(None);
                };
                match val.kind() {
                    "identifier" => {
                        return Some(store_vars.get(text(val, source)).cloned().flatten());
                    }
                    "member_expression" => {
                        let prop = val
                            .child_by_field_name("property")
                            .map_or("", |p| text(p, source));
                        let obj_expr = val.child_by_field_name("object").map(unwrap_expr);
                        if prop == "subscribe" {
                            if let Some(base) = obj_expr.filter(|n| n.kind() == "identifier") {
                                return Some(store_vars.get(text(base, source)).cloned().flatten());
                            }
                        }
                        return Some(unique_factory_payload.map(str::to_string));
                    }
                    "arrow_function" | "function_expression" => {
                        return Some(unique_factory_payload.map(str::to_string));
                    }
                    _ => return Some(None),
                }
            }
            "method_definition" => {
                let name = child
                    .child_by_field_name("name")
                    .map_or("", |n| text(n, source));
                if name == "subscribe" {
                    return Some(
                        unique_factory_payload
                            .map(str::to_string)
                            .or_else(|| subscribe_listener_param_payload(child, source)),
                    );
                }
            }
            "spread_element" => {
                if let Some(arg) = child.named_child(0).map(unwrap_expr) {
                    if arg.kind() == "identifier" {
                        let spread_name = text(arg, source);
                        if let Some(payload) = store_vars.get(spread_name) {
                            return Some(payload.clone());
                        }
                        if let Some(spread_obj) = local_objects.get(spread_name).copied() {
                            if let Some(found) = object_subscribe_payload(
                                spread_obj,
                                source,
                                store_vars,
                                local_objects,
                                unique_factory_payload,
                                depth + 1,
                            ) {
                                return Some(found);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    None
}

/// Extract `T` from a `subscribe(listener: (value: T) => void)` method signature.
fn subscribe_listener_param_payload(method: Node, source: &str) -> Option<String> {
    let params = method.child_by_field_name("parameters")?;
    let first_param = params.named_child(0)?;
    let ty_node = first_param.child_by_field_name("type")?;
    let fn_ty = unwrap_type(ty_node);
    if fn_ty.kind() != "function_type" {
        return None;
    }
    let fn_params = fn_ty.child_by_field_name("parameters")?;
    let val_param = fn_params.named_child(0)?;
    let val_ty = val_param.child_by_field_name("type")?;
    extract_nominal_payload_type(text(unwrap_type(val_ty), source), &[])
}

/// Walk statements/nodes inside a function body without descending into nested
/// function/class/arrow bodies.
fn walk_shallow_body<'tree>(body: Node<'tree>, visit: &mut impl FnMut(Node<'tree>)) {
    let mut cursor = body.walk();
    let mut worklist = Vec::new();
    push_named_children(body, &mut cursor, &mut worklist);
    worklist.reverse();
    while let Some(node) = worklist.pop() {
        visit(node);
        if matches!(
            node.kind(),
            "function_declaration"
                | "generator_function_declaration"
                | "function_expression"
                | "arrow_function"
                | "method_definition"
                | "class_declaration"
                | "class"
        ) {
            continue;
        }
        let mark = worklist.len();
        push_named_children(node, &mut cursor, &mut worklist);
        worklist[mark..].reverse();
    }
}

/// Unwrap nullable union suffixes (`T | null | undefined`) and `Readonly<T>` to
/// obtain a single nominal payload type name `T`. Abstains on primitives,
/// builtin containers (`Array<T>`, `Map<K, V>`, etc.), multi-nominal unions,
/// and enclosing generic type parameters.
pub(crate) fn extract_nominal_payload_type(
    raw: &str,
    excluded_type_params: &[&str],
) -> Option<String> {
    let trimmed = strip_outer_parens(raw.trim());
    if trimmed.is_empty() {
        return None;
    }

    let arms = split_top_level_union(trimmed);
    let mut non_null_arms = Vec::new();
    for arm in arms {
        let arm = strip_outer_parens(arm.trim());
        if matches!(arm, "" | "null" | "undefined" | "void" | "never") {
            continue;
        }
        non_null_arms.push(arm);
    }
    if non_null_arms.len() != 1 {
        return None;
    }

    let mut candidate = strip_outer_parens(non_null_arms[0]);
    while let Some(inner) = unwrap_readonly_generic(candidate) {
        candidate = strip_outer_parens(inner);
    }

    // Refuse arrays, tuples, object types, function types, generics, literals,
    // intersections, and `typeof` expressions.
    if candidate.is_empty()
        || candidate.starts_with("typeof ")
        || candidate.starts_with("readonly ")
        || candidate.contains([
            '<', '>', '[', ']', '{', '}', '(', ')', '&', '|', ',', ';', ':', '\'', '"', '`', ' ',
            '\t', '\n', '\r',
        ])
    {
        return None;
    }

    let tail = if candidate.contains('.') {
        if !candidate.split('.').all(is_valid_js_ident) {
            return None;
        }
        candidate.rsplit('.').next()?
    } else {
        if !is_valid_js_ident(candidate) {
            return None;
        }
        candidate
    };

    if is_primitive_or_builtin_container(tail) || excluded_type_params.contains(&tail) {
        return None;
    }

    Some(tail.to_string())
}

fn strip_outer_parens(mut s: &str) -> &str {
    loop {
        let trimmed = s.trim();
        if let Some(inner) = trimmed.strip_prefix('(').and_then(|r| r.strip_suffix(')')) {
            let mut depth = 0i32;
            let mut balanced = true;
            for ch in inner.chars() {
                match ch {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth < 0 {
                            balanced = false;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if balanced && depth == 0 {
                s = inner;
                continue;
            }
        }
        return trimmed;
    }
}

fn split_top_level_union(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut angle = 0usize;
    let mut paren = 0usize;
    let mut brace = 0usize;
    let mut bracket = 0usize;
    let mut quote: Option<u8> = None;
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' | b'"' | b'`' => quote = Some(b),
            b'<' => angle += 1,
            b'>' => {
                // Ignore `=>` arrow token
                if i == 0 || bytes[i - 1] != b'=' {
                    angle = angle.saturating_sub(1);
                }
            }
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'{' => brace += 1,
            b'}' => brace = brace.saturating_sub(1),
            b'[' => bracket += 1,
            b']' => bracket = bracket.saturating_sub(1),
            b'|' if angle == 0 && paren == 0 && brace == 0 && bracket == 0 => {
                parts.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    parts.push(&s[start..]);
    parts
}

fn unwrap_readonly_generic(s: &str) -> Option<&str> {
    let inner = s.strip_prefix("Readonly<")?.strip_suffix('>')?;
    let mut depth = 0i32;
    for ch in inner.chars() {
        match ch {
            '<' => depth += 1,
            '>' => {
                depth -= 1;
                if depth < 0 {
                    return None;
                }
            }
            ',' if depth == 0 => return None,
            _ => {}
        }
    }
    (depth == 0).then_some(inner.trim())
}

fn is_valid_js_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_' || first == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

fn is_primitive_or_builtin_container(name: &str) -> bool {
    matches!(
        name,
        "string"
            | "number"
            | "boolean"
            | "bigint"
            | "symbol"
            | "object"
            | "unknown"
            | "any"
            | "void"
            | "never"
            | "null"
            | "undefined"
            | "true"
            | "false"
            | "Array"
            | "ReadonlyArray"
            | "Map"
            | "ReadonlyMap"
            | "WeakMap"
            | "Set"
            | "ReadonlySet"
            | "WeakSet"
            | "Record"
            | "Promise"
            | "Partial"
            | "Required"
            | "Pick"
            | "Omit"
            | "NonNullable"
            | "ReturnType"
            | "Parameters"
            | "Awaited"
            | "Date"
            | "RegExp"
            | "Error"
            | "Function"
            | "Object"
            | "String"
            | "Number"
            | "Boolean"
            | "Symbol"
            | "BigInt"
    )
}

fn own_type_params(node: Node, source: &str) -> Vec<String> {
    let mut out = Vec::new();
    let Some(tp) = node.child_by_field_name("type_parameters") else {
        return out;
    };
    let mut cursor = tp.walk();
    for child in tp.named_children(&mut cursor) {
        if child.kind() == "type_parameter" {
            if let Some(name) = child.child_by_field_name("name") {
                let s = text(name, source).trim();
                if !s.is_empty() {
                    out.push(s.to_string());
                }
            }
        }
    }
    out
}

fn enclosing_type_params(node: Node, source: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = Some(node);
    while let Some(cur) = current {
        if matches!(
            cur.kind(),
            "function_declaration"
                | "generator_function_declaration"
                | "function_expression"
                | "arrow_function"
                | "method_definition"
                | "class_declaration"
                | "class"
                | "interface_declaration"
                | "type_alias_declaration"
        ) {
            out.extend(own_type_params(cur, source));
        }
        current = cur.parent();
    }
    out
}

fn enclosing_scope(node: Node, source: &str, file_path: &str) -> Option<String> {
    let mut current = node.parent();
    while let Some(cur) = current {
        match cur.kind() {
            "function_declaration" | "generator_function_declaration" => {
                if let Some(name) = cur.child_by_field_name("name") {
                    let s = text(name, source).trim();
                    if !s.is_empty() {
                        return Some(format!("{file_path}::{s}"));
                    }
                }
            }
            "method_definition" => {
                let method = cur
                    .child_by_field_name("name")
                    .map_or("", |n| text(n, source).trim());
                if !method.is_empty() {
                    let mut p = cur.parent();
                    while let Some(anc) = p {
                        if matches!(anc.kind(), "class_declaration" | "class") {
                            if let Some(cname) = anc.child_by_field_name("name") {
                                let c = text(cname, source).trim();
                                if !c.is_empty() {
                                    return Some(format!("{file_path}::{c}.{method}"));
                                }
                            }
                            break;
                        }
                        p = anc.parent();
                    }
                    return Some(format!("{file_path}::{method}"));
                }
            }
            "arrow_function" | "function_expression" => {
                if let Some(parent) = cur.parent() {
                    if parent.kind() == "variable_declarator" {
                        if let Some(name) = parent.child_by_field_name("name") {
                            let s = text(name, source).trim();
                            if !s.is_empty() {
                                return Some(format!("{file_path}::{s}"));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        current = cur.parent();
    }
    None
}
