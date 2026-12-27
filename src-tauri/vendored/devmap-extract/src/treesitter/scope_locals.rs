use super::*;

/// Number of cached scopes. Test-only: the clear has no other observable effect
/// until an address happens to be reused, which is exactly what makes a missing
/// clear so hard to catch in the wild.
#[cfg(test)]
pub(super) fn scope_locals_len() -> usize {
    SCOPE_LOCALS.with(|cache| cache.borrow().len())
}

pub(crate) fn is_callable_node(node: Node) -> bool {
    node.is_callable()
}

pub(crate) fn is_callable_kind(kind: &str) -> bool {
    matches!(
        kind,
        "function_definition"
            | "function_declaration"
            | "method_definition"
            | "function_item"
            | "function_signature_item"
            | "method_declaration"
            | "generator_function_declaration"
            | "generator_function"
            | "arrow_function"
            | "function_expression"
            | "lambda"
            // A closure is its own scope. Without this, `collect_non_symbol_locals`
            // walked into `|marker| { … }` and treated the parameter as a local
            // of the *enclosing* function, so a later `marker("x")` in that
            // function was RA1-killed even though the binding is not in scope.
            | "closure_expression"
            // Swift and Kotlin closures: their own scope for the same reason.
            | "lambda_literal"
    )
}

pub(super) fn enclosing_scope_node(node: Node) -> Node {
    let mut current = node;
    let mut ancestor = bounded_parent(node);
    while let Some(parent) = ancestor {
        if is_callable_node(parent) {
            return parent;
        }
        current = parent;
        ancestor = bounded_parent(parent);
    }
    current
}

/// Whether a defining identifier is a module-level binding the extractor emits
/// as a `Variable` — the mirror of the emitting arms, so "binds a symbol" and
/// "is emitted as one" cannot disagree.
///
/// Filed as a *local*, such a binding shadowed itself: every read of it at
/// module level — each line of a script, another constant's initializer — was
/// dropped before the resolver saw it, so a constant read only there had no
/// inbound edge and was reported dead at 0.9 (`OUT = Path(__file__)…`, then
/// `OUT / "x"`). Every arm requires module scope, so a function's own locals are
/// untouched.
///
/// The climb passes only through destructuring patterns, and at each step the
/// node it came from must be the *binding* part of its parent — a default
/// value or a computed key is a use. Every comparison is a direct child
/// identity, so the check is linear in the pattern's depth.
pub(super) fn module_binding_is_symbol(node: Node, _source: &str) -> bool {
    let is_field_child = |parent: Node, field: &str, child: Node| {
        parent
            .child_by_field_name(field)
            .is_some_and(|bound| bound.id() == child.id())
    };
    let mut current = node;
    let mut ancestor = bounded_parent(node);
    while let Some(parent) = ancestor {
        match parent.kind() {
            "pattern_list" | "tuple_pattern" | "list_pattern" | "list_splat_pattern"
            | "object_pattern" | "array_pattern" | "rest_pattern" => {}
            "pair_pattern" => {
                if !is_field_child(parent, "value", current) {
                    return false;
                }
            }
            "assignment_pattern" | "object_assignment_pattern" => {
                if !is_field_child(parent, "left", current) {
                    return false;
                }
            }
            // Python. The root check inside `python_is_module_scope` keeps
            // other grammars' `assignment` out.
            "assignment" => {
                return is_field_child(parent, "left", current) && python_is_module_scope(parent);
            }
            "variable_declarator" => {
                return is_field_child(parent, "name", current) && is_module_level(parent);
            }
            "const_spec" | "var_spec" => {
                let mut cursor = parent.walk();
                return parent
                    .children_by_field_name("name", &mut cursor)
                    .any(|name| name.id() == node.id())
                    && is_module_level(parent);
            }
            "const_item" | "static_item" => {
                return is_field_child(parent, "name", current) && is_module_level(parent);
            }
            _ => return false,
        }
        current = parent;
        ancestor = bounded_parent(parent);
    }
    false
}

/// Whether a Rust item carries a `pub` visibility of any reach.
pub(super) fn rust_item_is_pub(node: Node, source: &str) -> bool {
    let mut cursor = node.walk();
    let is_pub = node.children(&mut cursor).any(|child| {
        child.kind() == "visibility_modifier" && get_node_text(child, source).starts_with("pub")
    });
    is_pub
}

pub(super) fn is_symbol_binding(node: Node, source: &str) -> bool {
    // A C-family function name binds a symbol, not a local. Without this the
    // `declarator` arm of `is_defining_name` would file every function's own
    // identifier into `collect_non_symbol_locals`, and `name_is_shadowed_by_local`
    // would then drop non-call references to it from inside its own body.
    if c_declarator_declaration(node).is_some_and(|declaration| {
        matches!(
            declaration.kind(),
            "function_definition" | "function_item" | "type_definition"
        )
    }) {
        return true;
    }
    // Same reasoning for Objective-C, whose class names and selector parts are
    // unnamed children rather than declarator chains.
    if is_objc_declaring_identifier(node) {
        return true;
    }
    // A Swift member property is a `Field` symbol. Filed as a file-scope local
    // instead, its own name shadowed every bare read of it written outside a
    // function body — a computed property's getter, a property initializer —
    // and the read was dropped before the resolver saw it.
    //
    // An enum case is the same: it is a symbol, so its own spelling is no local
    // either, and `.circle` in a property initializer must not be dropped
    // because `case circle` is declared in the same file.
    if crate::langdecl::swift::property_declaration_of(node).is_some()
        || crate::langdecl::swift::is_enum_case_name(node)
    {
        return true;
    }
    let Some(parent) = bounded_parent(node) else {
        return false;
    };
    if matches!(
        parent.kind(),
        "function_definition"
            | "function_declaration"
            | "method_definition"
            | "function_item"
            | "function_signature_item"
            | "method_declaration"
            | "generator_function_declaration"
            | "class_definition"
            | "class_declaration"
            | "abstract_class_declaration"
            | "type_spec"
            | "type_declaration"
            | "struct_item"
            | "enum_item"
            | "union_item"
            | "trait_item"
            | "enum_declaration"
            | "alias_declaration"
            | "field_declaration"
            | "public_field_definition"
            | "property_signature"
    ) && field_contains(parent, "name", node)
    {
        return true;
    }
    if parent.kind() == "variable_declarator" && field_contains(parent, "name", node) {
        return parent.child_by_field_name("value").is_some_and(|value| {
            matches!(
                value.kind(),
                "arrow_function" | "function_expression" | "generator_function"
            ) || js_wrapped_function(value, source).is_some()
                || js_callable_factory_initializer(value, source)
        });
    }
    false
}

fn is_python_tree(node: Node) -> bool {
    let mut current = node;
    while let Some(parent) = bounded_parent(current) {
        current = parent;
    }
    current.kind() == "module"
}

fn collect_python_import_locals(node: Node, source: &str, out: &mut HashMap<String, usize>) {
    let at = node.start_byte();
    match node.kind() {
        "import_statement" => {
            let mut cursor = node.walk();
            for target in node.children_by_field_name("name", &mut cursor) {
                let local = match target.kind() {
                    "aliased_import" => target.child_by_field_name("alias"),
                    _ => target.named_child(0),
                };
                if let Some(local) = local {
                    let name = get_node_text(local, source);
                    if is_user_ident(&name) {
                        out.entry(name)
                            .and_modify(|prev| *prev = (*prev).min(at))
                            .or_insert(at);
                    }
                }
            }
        }
        "import_from_statement" => {
            let (_, locals) = python_import_bindings(node, source);
            for name in locals {
                if is_user_ident(&name) {
                    out.entry(name)
                        .and_modify(|prev| *prev = (*prev).min(at))
                        .or_insert(at);
                }
            }
        }
        _ => {}
    }
}

pub(super) fn collect_non_symbol_locals(scope: Node, source: &str) -> ScopeLocals {
    let mut locals = HashSet::new();
    let mut py_outer_decls = HashSet::new();
    let is_python = is_python_tree(scope);
    let mut py_imported: HashMap<String, usize> = HashMap::new();
    let mut py_globals: HashMap<String, usize> = HashMap::new();
    let mut py_nonlocals: HashSet<String> = HashSet::new();
    // Names a module-level `Variable` binds. Filtered out at the end rather
    // than per occurrence: `lines = [...]` binds the symbol and a later
    // `lines += [...]` is not itself a symbol binding, but both name the one
    // module attribute, so neither may make `lines` a local that shadows the
    // module-level reads of it. Only module scope can contain these.
    let mut module_bindings = HashSet::new();
    let table = kind_table_for_node(scope);
    let mut cursor = scope.walk();
    let mut worklist = Vec::new();
    push_children(scope, &mut cursor, &mut worklist);
    let mut since_check = 0u32;
    while let Some(node) = worklist.pop() {
        // Same stride idiom as `walk_tree`: this loop is per-scope and a
        // pathological tree makes it the dominant cost of the whole
        // extraction, so it has to be interruptible on its own.
        since_check += 1;
        if since_check >= DEADLINE_CHECK_STRIDE {
            since_check = 0;
            if walk_deadline_passed() {
                break;
            }
        }
        let (is_callable, is_local_ident) = match table {
            Some(t) => {
                let f = t.flags(node.kind_id());
                ((f & flag::CALLABLE) != 0, (f & flag::LOCAL_IDENT) != 0)
            }
            None => (
                is_callable_node(node),
                matches!(
                    node.kind(),
                    "identifier"
                        | "simple_identifier"
                        | "shorthand_property_identifier"
                        | "shorthand_property_identifier_pattern"
                ),
            ),
        };
        if is_callable || in_charged_region(node) {
            continue;
        }
        if is_python {
            match node.kind() {
                // Function-scoped Python imports are resolved through
                // `python_scoped_import_bindings`, not shadowed as local
                // rebindings. Track their bound names only so an import
                // followed by `global <name>` in the same scope still marks
                // `<name>` as rebound.
                "import_statement" | "import_from_statement" => {
                    collect_python_import_locals(node, source, &mut py_imported);
                    continue;
                }
                "global_statement" => {
                    let at = node.start_byte();
                    let mut child_cursor = node.walk();
                    for child in node
                        .named_children(&mut child_cursor)
                        .filter(|child| child.kind() == "identifier")
                    {
                        let name = get_node_text(child, source);
                        if is_user_ident(&name) {
                            py_globals
                                .entry(name)
                                .and_modify(|prev| *prev = (*prev).max(at))
                                .or_insert(at);
                        }
                    }
                    continue;
                }
                "nonlocal_statement" => {
                    let mut child_cursor = node.walk();
                    for child in node
                        .named_children(&mut child_cursor)
                        .filter(|child| child.kind() == "identifier")
                    {
                        let name = get_node_text(child, source);
                        if is_user_ident(&name) {
                            py_nonlocals.insert(name);
                        }
                    }
                    continue;
                }
                "delete_statement" => {
                    if let Some(target) = node.named_child(0) {
                        for name in python_bound_names(target, source) {
                            if is_user_ident(&name) {
                                locals.insert(name);
                            }
                        }
                    }
                    continue;
                }
                "case_clause" => {
                    let mut names = Vec::new();
                    let mut child_cursor = node.walk();
                    for pattern in node
                        .named_children(&mut child_cursor)
                        .filter(|child| child.kind() == "case_pattern")
                    {
                        python_pattern_captures(pattern, source, &mut names);
                    }
                    for name in names {
                        if is_user_ident(&name) {
                            locals.insert(name);
                        }
                    }
                    // Walk the case clause's guard and consequence body, but
                    // skip `case_pattern` children already captured above.
                    let mut body_cursor = node.walk();
                    let children: Vec<Node> = node
                        .named_children(&mut body_cursor)
                        .filter(|child| child.kind() != "case_pattern")
                        .collect();
                    worklist.extend(children.into_iter().rev());
                    continue;
                }
                _ => {}
            }
        }
        let is_defining = is_local_ident
            && match table {
                Some(t) => is_defining_name_with_table(node, t),
                None => is_defining_name(node),
            };
        if is_defining
            && !js_names_a_loaded_module(node, source)
            && !is_js_export_specifier_name(node)
        {
            let name = get_node_text(node, source);
            if is_user_ident(&name) {
                if module_binding_is_symbol(node, source) {
                    module_bindings.insert(name);
                } else if !is_symbol_binding(node, source) {
                    locals.insert(name);
                }
            }
        }
        push_children_reversed(node, &mut cursor, &mut worklist);
    }
    if is_python {
        for name in py_nonlocals {
            locals.remove(&name);
            py_outer_decls.insert(name);
        }
        for (name, global_at) in py_globals {
            if py_imported
                .get(&name)
                .is_some_and(|import_at| global_at > *import_at)
            {
                locals.insert(name);
            } else {
                locals.remove(&name);
                py_outer_decls.insert(name);
            }
        }
    }
    locals.retain(|name| !module_bindings.contains(name));
    ScopeLocals {
        locals,
        py_outer_decls,
    }
}

/// Whether `name` is written in an export specifier: `f` and `g` in
/// `export { f as g }` or `export { f } from './m'`. Neither form binds a name
/// in the module. The first exports a binding made elsewhere, and the second
/// re-exports another module's without touching this one's scope. But the
/// specifier's `name` and `alias` fields read as defining names, so a facade
/// that imports `f` and also re-exports it filed `f` as a file-scope local,
/// and its module-level reads (`export const svc = { f }`) were dropped as
/// reads of that local.
fn is_js_export_specifier_name(name: Node) -> bool {
    bounded_parent(name).is_some_and(|parent| parent.kind() == "export_specifier")
}

/// Whether `name` is bound by a module load — an `import` statement
/// (`import f from`, `import { f as g } from`, `import * as m from`), or a
/// declarator whose value is one, `const m = await import('./x')`,
/// `const { a } = require('./y')`.
///
/// Such a name is an *import binding*, recorded as one in the file's imports;
/// counting it as a local variable as well made every `m.f()` through it "a
/// call on a local whose value is unknown", and the import rung never saw it.
/// For an `import` statement the cost was every module-level value use of the
/// name: `export const svc = { humanizeOption }` and `register(handler)` were
/// dropped as reads of a shadowing local, while the same read inside a
/// function, whose scope does not hold the import, was kept.
pub(super) fn js_names_a_loaded_module(name: Node, source: &str) -> bool {
    if bounded_parent(name).is_some_and(|parent| {
        matches!(
            parent.kind(),
            "import_clause" | "import_specifier" | "namespace_import"
        )
    }) {
        return true;
    }
    let mut pattern = name;
    while let Some(parent) = pattern.parent() {
        if !matches!(
            parent.kind(),
            "object_pattern" | "pair_pattern" | "object_assignment_pattern"
        ) {
            break;
        }
        pattern = parent;
    }
    let Some(declarator) = pattern
        .parent()
        .filter(|parent| parent.kind() == "variable_declarator")
        .filter(|parent| {
            parent
                .child_by_field_name("name")
                .is_some_and(|bound| bound.id() == pattern.id())
        })
    else {
        return false;
    };
    let Some(mut value) = declarator.child_by_field_name("value") else {
        return false;
    };
    while matches!(
        value.kind(),
        "await_expression" | "parenthesized_expression"
    ) {
        let Some(inner) = value.named_child(0) else {
            return false;
        };
        value = inner;
    }
    value.kind() == "call_expression"
        && value.child_by_field_name("function").is_some_and(|callee| {
            matches!(get_node_text(callee, source).as_str(), "import" | "require")
        })
}

fn with_scope_entry<R>(scope: Node, source: &str, visit: impl FnOnce(&ScopeLocals) -> R) -> R {
    let id = scope.id();
    let known = SCOPE_LOCALS.with(|cache| cache.borrow().contains_key(&id));
    if !known {
        let entry = collect_non_symbol_locals(scope, source);
        if walk_overran() {
            // A set the deadline cut short is not this scope's local-name set.
            // The file is refused either way, but caching it would serve the
            // wrong answer to every later lookup of the same scope in the
            // meantime, so it is used once and not kept.
            return visit(&entry);
        }
        SCOPE_LOCALS.with(|cache| cache.borrow_mut().insert(id, entry));
    }
    SCOPE_LOCALS.with(|cache| {
        let borrowed = cache.borrow();
        match borrowed.get(&id) {
            Some(entry) => visit(entry),
            // Unreachable: inserted just above when absent, and nothing removes
            // an entry within a file. Answering "no locals" rather than
            // panicking keeps a cache defect from failing extraction.
            None => visit(&ScopeLocals {
                locals: HashSet::new(),
                py_outer_decls: HashSet::new(),
            }),
        }
    })
}

/// Run `visit` over one scope's local-name set, computing it once per scope.
pub(super) fn with_scope_locals<R>(
    scope: Node,
    source: &str,
    visit: impl FnOnce(&HashSet<String>) -> R,
) -> R {
    with_scope_entry(scope, source, |entry| visit(&entry.locals))
}

/// Whether `name` is declared `global` or `nonlocal` in `scope` (excluding
/// names rebound by an earlier local import followed by `global`).
pub(super) fn python_scope_declares_outer(scope: Node, source: &str, name: &str) -> bool {
    with_scope_entry(scope, source, |entry| entry.py_outer_decls.contains(name))
}

/// The member and receiver a JS/TS name stands for when it is a `const`
/// object-pattern binding of a call's result: `goBack` in
/// `const { goBack } = useNav()`, and `back` in
/// `const { goBack: back } = useNav()`, are both `("goBack", "useNav()")`.
///
/// Destructuring is how a hook's result is read, and the resolver already
/// binds the member when it is written `useNav().goBack()` or through
/// `const nav = useNav()`. Read as a plain local instead, a call of it was
/// ledgered as a local binding and a value use (`{ goBack }`, `[goBack]`,
/// `onClick={goBack}`) was dropped as a shadowed local, so the hook's member
/// had neither an edge nor a ledger row.
///
/// The name is looked up outward through the enclosing scopes. A scope that
/// binds it any other way — a parameter, a `let` or `var`, a default value, a
/// rest element, a second destructuring — answers `None`: its value is then
/// not only the member's.
pub(super) fn js_destructured_call_member(node: Node, source: &str) -> Option<(String, String)> {
    let name = get_node_text(node, source);
    let mut scope = enclosing_scope_node(node);
    loop {
        let found =
            with_destructured_call_members(scope, source, |members| members.get(&name).cloned());
        if let Some(entry) = found {
            return entry;
        }
        if with_scope_locals(scope, source, |locals| locals.contains(&name))
            || callable_binds_parameter(scope, source, &name)
        {
            return None;
        }
        scope = enclosing_scope_node(bounded_parent(scope)?);
    }
}

/// Whether `scope` is a callable that binds `name` as a parameter. The scope's
/// locals do not answer this for JavaScript: an untyped `function f(a)` puts
/// `a` straight under `formal_parameters`, which carries no `pattern` field,
/// so `collect_non_symbol_locals` never sees it. Nor does a lone arrow
/// parameter, `a => …`, which is the arrow's `parameter` field.
fn callable_binds_parameter(scope: Node, source: &str, name: &str) -> bool {
    if !is_callable_node(scope) {
        return false;
    }
    if scope
        .child_by_field_name("parameter")
        .is_some_and(|parameter| get_node_text(parameter, source) == name)
    {
        return true;
    }
    let mut parameters = BTreeSet::new();
    collect_parameter_names(scope, source, &mut parameters);
    parameters.contains(name)
}

fn with_destructured_call_members<R>(
    scope: Node,
    source: &str,
    visit: impl FnOnce(&HashMap<String, Option<(String, String)>>) -> R,
) -> R {
    let id = scope.id();
    let known = DESTRUCTURED_CALL_MEMBERS.with(|cache| cache.borrow().contains_key(&id));
    if !known {
        let members = collect_destructured_call_members(scope, source);
        if walk_overran() {
            return visit(&members);
        }
        DESTRUCTURED_CALL_MEMBERS.with(|cache| cache.borrow_mut().insert(id, members));
    }
    DESTRUCTURED_CALL_MEMBERS.with(|cache| {
        let borrowed = cache.borrow();
        match borrowed.get(&id) {
            Some(members) => visit(members),
            None => visit(&HashMap::new()),
        }
    })
}

/// Every name one scope's `const { … } = call(…)` declarators bind, outside
/// nested callables: see [`js_destructured_call_member`].
fn collect_destructured_call_members(
    scope: Node,
    source: &str,
) -> HashMap<String, Option<(String, String)>> {
    let mut members: HashMap<String, Option<(String, String)>> = HashMap::new();
    let mut bind = |local: String, entry: Option<(String, String)>| {
        if local.is_empty() {
            return;
        }
        members
            .entry(local)
            .and_modify(|seen| *seen = None)
            .or_insert(entry);
    };
    let table = kind_table_for_node(scope);
    let mut cursor = scope.walk();
    let mut worklist = Vec::new();
    push_children(scope, &mut cursor, &mut worklist);
    let mut since_check = 0u32;
    while let Some(node) = worklist.pop() {
        since_check += 1;
        if since_check >= DEADLINE_CHECK_STRIDE {
            since_check = 0;
            if walk_deadline_passed() {
                break;
            }
        }
        let (is_callable, is_var_decl) = match table {
            Some(t) => {
                let f = t.flags(node.kind_id());
                (
                    (f & flag::CALLABLE) != 0,
                    (f & flag::VARIABLE_DECLARATOR) != 0,
                )
            }
            None => (is_callable_node(node), node.kind() == "variable_declarator"),
        };
        if is_callable || in_charged_region(node) {
            continue;
        }
        if is_var_decl {
            if let Some(pattern) = node
                .child_by_field_name("name")
                .filter(|pattern| pattern.kind() == "object_pattern")
            {
                let receiver = js_destructured_call_receiver(node, source);
                let mut cursor = pattern.walk();
                for property in pattern.named_children(&mut cursor) {
                    match property.kind() {
                        "shorthand_property_identifier_pattern" => {
                            let local = get_node_text(property, source);
                            bind(
                                local.clone(),
                                receiver.clone().map(|receiver| (local, receiver)),
                            );
                        }
                        "pair_pattern" => {
                            let (Some(key), Some(value)) = (
                                property.child_by_field_name("key"),
                                property.child_by_field_name("value"),
                            ) else {
                                continue;
                            };
                            if value.kind() != "identifier" {
                                continue;
                            }
                            let local = get_node_text(value, source);
                            let entry = (key.kind() == "property_identifier")
                                .then(|| receiver.clone())
                                .flatten()
                                .map(|receiver| (get_node_text(key, source), receiver));
                            bind(local, entry);
                        }
                        // `{ a = fallback }` and `{ ...rest }`: the value is not
                        // only the member's.
                        "object_assignment_pattern" => {
                            if let Some(left) = property.child_by_field_name("left") {
                                bind(get_node_text(left, source), None);
                            }
                        }
                        "rest_pattern" => {
                            if let Some(inner) = property.named_child(0) {
                                bind(get_node_text(inner, source), None);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        push_children_reversed(node, &mut cursor, &mut worklist);
    }
    members
}

/// The receiver a `const { … } = f(…)` declarator destructures, spelled as a
/// call's result (`useNav()`, `api.useNav()`) so the resolver's factory rungs
/// read it as `f(…).member` rather than a property of the function: `None` for a `let`
/// or `var`, a value that is not a direct call, or a module load, whose
/// bindings are imports.
fn js_destructured_call_receiver(declarator: Node, source: &str) -> Option<String> {
    if !js_declaration_is_const(declarator) {
        return None;
    }
    let mut value = declarator.child_by_field_name("value")?;
    while matches!(
        value.kind(),
        "parenthesized_expression"
            | "as_expression"
            | "satisfies_expression"
            | "non_null_expression"
    ) {
        value = value.named_child(0)?;
    }
    if value.kind() != "call_expression" {
        return None;
    }
    let callee = value.child_by_field_name("function")?;
    if !matches!(callee.kind(), "identifier" | "member_expression")
        || matches!(get_node_text(callee, source).as_str(), "require" | "import")
    {
        return None;
    }
    Some(receiver_identity(value, source, 0))
        .filter(|receiver| !receiver.is_empty() && !receiver.contains('('))
        .map(|receiver| format!("{receiver}()"))
}

/// Module fixtures with an explicit import from pytest. A bare decorator of
/// the same spelling, without that import, cannot establish framework binding.
pub(super) fn python_fixture_names(
    root: Node,
    source: &str,
    imports: &[ExtractedImport],
) -> BTreeSet<String> {
    if root.kind() != "module" {
        return BTreeSet::new();
    }
    let mut decorators = BTreeSet::new();
    for import in imports
        .iter()
        .filter(|import| import.module_specifier == "pytest")
    {
        if import.imported_names.is_empty() {
            decorators.insert(format!(
                "{}.fixture",
                import.alias.as_deref().unwrap_or("pytest")
            ));
        }
        for (index, name) in import
            .imported_names
            .iter()
            .enumerate()
            .filter(|(_, name)| *name == "fixture")
        {
            decorators.insert(
                import
                    .local_names
                    .get(index)
                    .or(import.alias.as_ref())
                    .unwrap_or(name)
                    .clone(),
            );
        }
    }
    if decorators.is_empty() {
        return BTreeSet::new();
    }
    let mut fixtures = BTreeSet::new();
    let mut cursor = root.walk();
    for decorated in root
        .named_children(&mut cursor)
        .filter(|node| node.kind() == "decorated_definition")
    {
        if walk_deadline_passed() {
            break;
        }
        let Some(definition) = decorated
            .child_by_field_name("definition")
            .filter(|node| node.kind() == "function_definition")
        else {
            continue;
        };
        let mut cursor = decorated.walk();
        let registered = decorated
            .named_children(&mut cursor)
            .filter(|node| node.kind() == "decorator")
            .any(|node| {
                let text = get_node_text(node, source);
                let name = text
                    .trim()
                    .trim_start_matches('@')
                    .split('(')
                    .next()
                    .unwrap_or("")
                    .trim();
                decorators.contains(name)
            });
        if registered {
            if let Some(name) = definition.child_by_field_name("name") {
                fixtures.insert(get_node_text(name, source));
            }
        }
    }
    fixtures
}

/// Establish binding facts while the syntax tree still exists. A named graph
/// caller may own many anonymous scopes; it cannot stand in for lexical scope.
#[allow(clippy::too_many_arguments)]
pub(super) fn collect_site_bindings<'tree>(
    root: Node<'tree>,
    source: &str,
    lang: &str,
    file_symbol_name: &str,
    calls: &[ExtractedCall],
    references: &[ExtractedReference],
    imports: &[ExtractedImport],
    site_nodes: &HashMap<(usize, usize), Node<'tree>, crate::syntax::NodeIdBuildHasher>,
) -> Vec<LocalBinding> {
    let fixtures = python_fixture_names(root, source, imports);
    let mut declared_types = binding_declared_types(references);
    if matches!(lang, "java" | "csharp") {
        drop_conflicting_block_types(&mut declared_types, references);
    }
    let mut initializers = binding_initializers(references, calls);
    collapse_initializers_to_statements(root, &mut initializers);
    if lang == "kotlin" {
        filter_kotlin_compound_initializers(root, source, &mut initializers);
    }
    let mut sites = BTreeSet::new();
    let mut parameters: HashMap<u64, BTreeSet<String>> = HashMap::new();
    // Rust only; built lazily per block, so it costs nothing elsewhere.
    let mut binders = crate::rustlocal::Binders::new(source);
    // JS/TS/TSX only; built lazily per block to avoid O(N^2) scans on large blocks.
    // Skip entirely when the file annotates no name: an element's collection is
    // one it declares, or a field of a name whose type another file declares.
    let has_js_elements = matches!(lang, "javascript" | "typescript" | "tsx")
        && references
            .iter()
            .any(|r| r.kind == ReferenceKind::Type && r.assigned_to.is_some());
    let mut js_blocks = JsBlockIndex::default();
    let is_js_ts = matches!(lang, "javascript" | "typescript" | "tsx");
    let is_rust = lang == "rust";
    let has_js_dom_roots = is_js_ts && js_source_may_have_dom_roots(source);
    let document_imported = has_js_dom_roots && js_file_imports_name(imports, "document");
    fn dotted_root(recv: &str) -> Option<&str> {
        let (first, _) = recv.split_once('.')?;
        (!first.is_empty()
            && !matches!(first, "this" | "super")
            && first
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$'))
        .then_some(first)
    }
    let inputs = calls
        .iter()
        .map(|call| {
            (
                &call.span,
                call.receiver_expr.as_deref().unwrap_or(&call.callee_name),
                false,
            )
        })
        .chain(
            calls
                .iter()
                .filter(move |_| is_js_ts)
                .filter_map(move |call| {
                    let root = dotted_root(call.receiver_expr.as_deref()?)?;
                    Some((&call.span, root, false))
                }),
        )
        .chain(
            references
                .iter()
                .filter(|r| {
                    matches!(
                        r.kind,
                        ReferenceKind::Name | ReferenceKind::Call | ReferenceKind::Constructor
                    )
                })
                .map(|r| {
                    (
                        &r.span,
                        r.receiver_expr.as_deref().unwrap_or(&r.name),
                        r.kind == ReferenceKind::Name,
                    )
                }),
        )
        .chain(
            references
                .iter()
                .filter(move |r| {
                    is_js_ts
                        && matches!(
                            r.kind,
                            ReferenceKind::Name | ReferenceKind::Call | ReferenceKind::Constructor
                        )
                })
                .filter_map(move |r| {
                    let root = dotted_root(r.receiver_expr.as_deref()?)?;
                    Some((&r.span, root, false))
                }),
        )
        .map(|(span, name, is_name)| (span, name, is_name, false))
        // The root of a Rust chain that reads a value out of a container
        // (`o.inner.lock().unwrap().put()`), where a shadowing binder makes it
        // another value than the parameter of its name.
        .chain(
            calls
                .iter()
                .map(|call| (&call.span, call.receiver_expr.as_deref()))
                .chain(
                    references
                        .iter()
                        .filter(|r| r.kind == ReferenceKind::Name)
                        .map(|r| (&r.span, r.receiver_expr.as_deref())),
                )
                .filter(move |_| is_rust)
                .filter_map(|(span, receiver)| {
                    let receiver = receiver?;
                    let root = dotted_root(receiver).filter(|root| *root != "self")?;
                    crate::model::rust_container_accesses(receiver)
                        .any(|(container, ..)| container != root)
                        .then_some((span, root, false, true))
                }),
        );
    for (span, name, is_name_reference, rust_chain_root) in inputs {
        if walk_deadline_passed() {
            break;
        }
        let Some(node) = site_nodes
            .get(&(span.start_byte, span.end_byte))
            .copied()
            .or_else(|| root.descendant_for_byte_range(span.start_byte, span.end_byte))
        else {
            continue;
        };
        let mut ancestor = bounded_parent(node);
        let mut emitted_binding = false;
        while let Some(scope) = ancestor {
            let swift_scope = lang == "swift" && crate::swiftscope::is_scope(scope);
            if is_callable_node(scope) || swift_scope || java_constructor(lang, scope) {
                // Python defaults run in the enclosing scope. The parameter's
                // own declaration is still a binding site, but its value is not.
                let in_default = scope.kind() == "function_definition"
                    && field_contains(scope, "parameters", node)
                    && (node.kind() == "call" || {
                        let mut cursor = bounded_parent(node);
                        let mut value = false;
                        while let Some(parent) = cursor {
                            if parent.id() == scope.id() {
                                break;
                            }
                            if field_contains(parent, "value", node)
                                || field_contains(parent, "type", node)
                            {
                                value = true;
                                break;
                            }
                            cursor = bounded_parent(parent);
                        }
                        value
                    });
                if swift_scope {
                    // Swift's names and written types come from its own scope
                    // reader; the shared passes read `identifier` and a
                    // `parameters` list, neither of which the grammar has.
                    let bound = crate::swiftscope::bindings(scope, source);
                    // `if let task = task(from: x)`: the binding is not in scope in
                    // its own initializer, so the use names the outer `task`.
                    if bound.contains_key(name)
                        && crate::swiftscope::use_is_in_own_initializer(node, source, name)
                    {
                        ancestor = bounded_parent(scope);
                        continue;
                    }
                    if let Some(written) = bound.get(name) {
                        let initializer = written.init.clone();
                        let element_of = written.element_of.clone();
                        let written = written.ty.clone();
                        let scope_name = scope.child(0).and_then(|child| {
                            enclosing_callable_qualified(child, source, file_symbol_name)
                        });
                        sites.insert(LocalBinding {
                            start_byte: span.start_byte,
                            name: name.to_string(),
                            declared_type: written.or_else(|| {
                                binding_declared_type_for(&declared_types, &scope_name, name)
                            }),
                            initializer,
                            scope: scope_name,
                            held_by: None,
                            element_of,
                            lambda_param_of: None,
                            dom_type: None,
                            holds: None,
                        });
                        break;
                    }
                } else if !in_default {
                    let names = parameters.entry(scope.id()).or_insert_with(|| {
                        let mut names = BTreeSet::new();
                        collect_parameter_names(scope, source, &mut names);
                        // A JavaScript arrow can have a single unparenthesized parameter.
                        if let Some(parameter) = scope.child_by_field_name("parameter") {
                            if parameter.kind() == "identifier" {
                                names.insert(get_node_text(parameter, source));
                            }
                        }
                        names
                    });
                    if names.contains(name)
                        || with_scope_locals(scope, source, |locals| locals.contains(name))
                    {
                        // Asked for a chain's root, which the function's own
                        // `(scope, name)` facts type unless a nearer binder
                        // took the name over.
                        if rust_chain_root
                            && scope.kind() == "function_item"
                            && !binders.binder_shadows_param(node, name, scope)
                        {
                            break;
                        }
                        // A pytest signature requests a declared fixture. Preserve
                        // that dependency at the signature only; uses in its body
                        // refer to the injected value and are still local bindings.
                        let fixture_request = is_name_reference
                            && fixtures.contains(name)
                            && scope.kind() == "function_definition"
                            && field_contains(scope, "parameters", node)
                            && scope.child_by_field_name("name").is_some_and(|n| {
                                let consumer = get_node_text(n, source);
                                consumer.starts_with("test_") || fixtures.contains(&consumer)
                            });
                        if !fixture_request {
                            // Rust `let x = x()` / `if let Some(x) = x()`: the
                            // binding is not in scope in its own initializer, so
                            // the use names the outer item. Skipping this only
                            // when the name is *not* also a parameter keeps
                            // `fn f(x: T) { let x = x(); }` as a local.
                            if rust_use_is_in_same_name_initializer(node, source, name)
                                && !names.contains(name)
                            {
                                break;
                            }
                            // Kotlin's `val habit = habit(..)` is the same
                            // shape: the local is not in scope in its own
                            // initializer, so the call names the function.
                            if lang == "kotlin"
                                && kotlin_use_is_in_same_name_initializer(node, source, name)
                                && !names.contains(name)
                            {
                                break;
                            }
                            let named_scope = callable_binding_name(scope, source).is_some()
                                || is_c_family_callable(scope)
                                || matches!(lang, "java" | "csharp");
                            let scope_name = named_scope
                                .then(|| {
                                    scope.child(0).and_then(|child| {
                                        // Kotlin names a member `Type.m` and an
                                        // extension `Receiver.m`, which only the
                                        // declaration emitter spells; Java and C#
                                        // also emit record/struct/interface owners
                                        // through `langdecl`, so the generic walk
                                        // would answer `F::m` and miss the emitted
                                        // identity.
                                        if matches!(lang, "kotlin" | "java" | "csharp") {
                                            crate::langcalls::scope::enclosing_emitted_symbol(
                                                child,
                                                source,
                                                lang,
                                                file_symbol_name,
                                            )
                                        } else {
                                            enclosing_callable_qualified(
                                                child,
                                                source,
                                                file_symbol_name,
                                            )
                                        }
                                    })
                                })
                                .flatten();
                            let mut declared_type =
                                binding_declared_type_for(&declared_types, &scope_name, name);
                            let mut initializer = initializer_at(&initializers, name, node, scope);
                            if initializer.is_none()
                                && declared_type.is_none()
                                && matches!(lang, "javascript" | "typescript" | "tsx")
                            {
                                // `const { store, graph } = makeStore(); store.openRepo()`:
                                // record the destructured call property (`makeStore().store`)
                                // so the resolver's structural object-type table can resolve
                                // downstream member calls on `store`.
                                if let Some((member, receiver)) =
                                    with_destructured_call_members(scope, source, |members| {
                                        members.get(name).cloned().flatten()
                                    })
                                {
                                    initializer = Some(format!("{receiver}.{member}"));
                                }
                            }
                            // The binder above this very use, where the
                            // function's text states its type — a `MutexGuard`
                            // from `Ok(guard)`, a loop variable over a `Vec<T>`.
                            // More specific than the `(scope, name)` facts,
                            // which one shadowing `let` can make about a
                            // different value, so it wins when it answers.
                            // What it cannot type alone — the value of
                            // `T::f(..)?`, a closure's parameter — it hands the
                            // resolver as an initializer shape, in place of the
                            // facts' guess at the same binding.
                            let mut held_by = None;
                            let mut holds = None;
                            if lang == "rust" {
                                holds = binders.binder_holds(node, name, scope);
                                if let Some(stated) = binders.binder_type(node, name, scope) {
                                    declared_type = Some(stated);
                                } else {
                                    if binders.binder_shadows_param(node, name, scope) {
                                        declared_type = None;
                                    }
                                    if let Some(hint) = binders.binder_hint(node, name, scope) {
                                        initializer = Some(hint);
                                    }
                                }
                                held_by = binders.binder_wrapper(node, name, scope);
                            }
                            let lambda_param_of = (lang == "kotlin"
                                && scope.kind() == "lambda_literal"
                                && declared_type.is_none())
                            .then(|| kotlin_lambda_param_of(scope, source, name))
                            .flatten();
                            let element_of = if lang == "rust" && declared_type.is_none() {
                                binders.binder_element_of(node, name, scope)
                            } else if has_js_elements && declared_type.is_none() {
                                js_ts_element_of_at(node, Some(scope), source, name, &mut js_blocks)
                            } else {
                                None
                            };
                            let dom_type = if has_js_dom_roots && declared_type.is_none() {
                                js_dom_type_for_name(
                                    node,
                                    source,
                                    name,
                                    &mut js_blocks,
                                    document_imported,
                                    0,
                                )
                            } else {
                                None
                            };
                            sites.insert(LocalBinding {
                                start_byte: span.start_byte,
                                name: name.to_string(),
                                scope: scope_name,
                                declared_type,
                                initializer,
                                held_by,
                                element_of,
                                lambda_param_of,
                                dom_type,
                                holds,
                            });
                            emitted_binding = true;
                        }
                        break;
                    }
                }
            }
            ancestor = bounded_parent(scope);
        }
        if !emitted_binding && (has_js_elements || has_js_dom_roots) {
            let element_of = if has_js_elements {
                js_ts_element_of_at(node, None, source, name, &mut js_blocks)
            } else {
                None
            };
            let dom_type = if has_js_dom_roots {
                js_dom_type_for_name(node, source, name, &mut js_blocks, document_imported, 0)
            } else {
                None
            };
            if element_of.is_some() || dom_type.is_some() {
                sites.insert(LocalBinding {
                    start_byte: span.start_byte,
                    name: name.to_string(),
                    scope: Some(file_symbol_name.to_string()),
                    declared_type: None,
                    initializer: None,
                    held_by: None,
                    element_of,
                    lambda_param_of: None,
                    dom_type,
                    holds: None,
                });
            }
        }
    }
    if matches!(lang, "javascript" | "typescript" | "tsx") {
        for call in calls {
            let on_this = call
                .receiver_expr
                .as_deref()
                .is_some_and(|receiver| receiver == "this" || receiver.starts_with("this."));
            if !on_this {
                continue;
            }
            let Some(node) = site_nodes
                .get(&(call.span.start_byte, call.span.end_byte))
                .copied()
                .or_else(|| {
                    root.descendant_for_byte_range(call.span.start_byte, call.span.end_byte)
                })
            else {
                continue;
            };
            if let Some(class) = js_lexical_this_class(node, source) {
                sites.insert(LocalBinding {
                    start_byte: call.span.start_byte,
                    name: "this".to_string(),
                    scope: call.caller_symbol.clone(),
                    declared_type: Some(class),
                    initializer: None,
                    held_by: None,
                    element_of: None,
                    lambda_param_of: None,
                    dom_type: None,
                    holds: None,
                });
            }
        }
    }
    sites.into_iter().collect()
}

/// For a Kotlin `lambda_literal` passed to a call (`zqQuery { f -> ... }`),
/// return `(callee_shape, param_index)` when `name` is an explicit lambda
/// parameter (or implicit `it` when no parameters are listed).
fn kotlin_lambda_param_of(lambda: Node, source: &str, name: &str) -> Option<(String, usize)> {
    let mut param_idx = None;
    let mut cursor = lambda.walk();
    let mut has_params = false;
    for child in lambda.named_children(&mut cursor) {
        if child.kind() == "lambda_parameters" {
            has_params = true;
            let mut p_cur = child.walk();
            for (idx, param) in child.named_children(&mut p_cur).enumerate() {
                let ident = if param.kind() == "variable_declaration" {
                    param.named_child(0)
                } else {
                    Some(param)
                };
                if let Some(ident) = ident {
                    if get_node_text(ident, source) == name {
                        param_idx = Some(idx);
                        break;
                    }
                }
            }
        }
    }
    if !has_params && name == "it" {
        param_idx = Some(0);
    }
    let idx = param_idx?;
    let mut current = lambda;
    for _ in 0..4 {
        let parent = bounded_parent(current)?;
        match parent.kind() {
            "annotated_lambda" | "value_argument" | "value_arguments" | "call_suffix" => {
                current = parent;
            }
            "call_expression" => {
                let callee = parent.named_child(0)?;
                let shape = match callee.kind() {
                    "identifier" => get_node_text(callee, source),
                    "navigation_expression" => {
                        let count = callee.named_child_count();
                        if count >= 2 {
                            let recv = get_node_text(callee.named_child(0)?, source);
                            let method = get_node_text(
                                callee.named_child(u32::try_from(count - 1).ok()?)?,
                                source,
                            );
                            format!("{recv}.{method}")
                        } else {
                            return None;
                        }
                    }
                    _ => return None,
                };
                return (!shape.is_empty()).then_some((shape, idx));
            }
            _ => return None,
        }
    }
    None
}

/// The class `this` denotes at `node` when it is *lexical*: written inside a
/// named arrow nested in a method or in a class field's initializer, where the
/// arrow's own caller symbol (`Gateway.open.connect`) is not a member of the
/// class and the enclosing-type rung cannot see the class in it.
///
/// An arrow has no `this` of its own, so the walk passes through arrows and
/// stops at the first thing that does: a method or field names the class; a
/// `function`, generator or nested class means `this` is something else, and
/// nothing is claimed. A call whose nearest named callable is the member itself
/// is the enclosing-type rung's, and is left to it, because that rung also
/// knows an indexed subtype may override the method.
pub(super) fn js_lexical_this_class(node: Node, source: &str) -> Option<String> {
    let mut through_named_arrow = false;
    let mut ancestor = bounded_parent(node);
    while let Some(parent) = ancestor {
        match parent.kind() {
            "arrow_function" => {
                if callable_binding_name(parent, source).is_some()
                    && js_function_valued_member(parent, source).is_none()
                {
                    through_named_arrow = true;
                }
            }
            "method_definition" | "public_field_definition" | "field_definition" => {
                return through_named_arrow
                    .then(|| enclosing_type_name(parent, source))
                    .flatten();
            }
            "function_declaration"
            | "generator_function_declaration"
            | "function_expression"
            | "generator_function"
            | "class_declaration"
            | "abstract_class_declaration"
            | "class" => return None,
            _ => {}
        }
        ancestor = bounded_parent(parent);
    }
    None
}

/// Type refs with `assigned_to`, keyed by `(enclosing_symbol, binding name)`.
pub(super) fn binding_declared_types(
    references: &[ExtractedReference],
) -> HashMap<(Option<String>, String), String> {
    let mut out = HashMap::new();
    for reference in references {
        if reference.kind != ReferenceKind::Type {
            continue;
        }
        let Some(bound) = reference.assigned_to.as_ref() else {
            continue;
        };
        if bound.is_empty() || reference.name.is_empty() {
            continue;
        }
        out.entry((reference.enclosing_symbol.clone(), bound.clone()))
            .or_insert_with(|| reference.name.clone());
    }
    out
}

/// Call/Constructor refs with `assigned_to`, reduced to a simple initializer
/// shape, as `binding name -> [(assignment start, shape)]` in source order.
///
/// Only the **outermost** expression of each assignment is kept. Every
/// argument of `p := NewDBLP(dep())` carries `assigned_to: p` too, and taking
/// `dep` would type `p` by its dependency; a candidate whose start lies inside
/// another candidate's call is an argument of it.
///
/// Keyed by name alone, not by enclosing symbol: which assignment a use reads
/// is decided by position in [`initializer_at`], because a name is commonly
/// reassigned in one function — every `t.Run(…, func() { p := … })` subtest
/// rebinds `p` — and the first assignment is not the one a later use sees.
pub(super) fn binding_initializers(
    references: &[ExtractedReference],
    calls: &[ExtractedCall],
) -> HashMap<String, Vec<(usize, String)>> {
    // (start, end of the expression it begins, shape) per bound name.
    let mut candidates: HashMap<String, Vec<(usize, usize, String)>> = HashMap::new();
    let calls = CallIndex::new(calls);
    for reference in references {
        let Some(bound) = reference.assigned_to.as_ref() else {
            continue;
        };
        if bound.is_empty() {
            continue;
        }
        let Some(shape) = reference.initializer_shape(&calls) else {
            continue;
        };
        if is_transparent_svelte_rune_shape(&shape) {
            continue;
        }
        let extent_end = calls.end_of(reference).unwrap_or(reference.span.end_byte);
        candidates.entry(bound.clone()).or_default().push((
            reference.span.start_byte,
            extent_end,
            shape,
        ));
    }
    candidates
        .into_iter()
        .map(|(name, mut found)| {
            found.sort_by_key(|&(start, end, _)| (start, end));
            let mut outermost: Vec<(usize, String)> = Vec::new();
            // Where the last of the candidates starting earlier ends.
            let mut reach = 0;
            for together in found.chunk_by(|left, right| left.0 == right.0) {
                let (start, shortest, _) = together[0];
                // Otherwise an argument of another candidate's call.
                if reach <= start {
                    // The outer link of a chain rooted at another candidate:
                    // `PipeDrain::new(r).expect(..)` starts where
                    // `PipeDrain::new` starts and contains it. The value is
                    // typed by the root, and the outer link's shape names a
                    // method of an expression.
                    let roots = together.iter().take_while(|(_, end, _)| *end == shortest);
                    outermost.extend(roots.map(|(_, _, shape)| (start, shape.clone())));
                }
                reach = together
                    .iter()
                    .fold(reach, |reach, found| reach.max(found.1));
            }
            outermost.sort();
            outermost.dedup();
            (name, outermost)
        })
        .collect()
}

/// Keep one initializer per assignment *statement*: the one that starts it.
///
/// [`binding_initializers`] drops a call's own arguments and a chain's outer
/// links by span, but a struct or composite literal has no call span: in
/// `let s = Scanner { bytes: text.as_bytes(), .. }` the field's
/// `text.as_bytes` carries `assigned_to: s` too, starts after `Scanner`, and —
/// being nearer the use — would be read as the value. Grouping by the
/// statement each candidate sits in, and keeping the earliest, leaves the
/// expression the statement assigns. Statements are told apart with the tree,
/// which this pass has and `binding_initializers` does not.
pub(super) fn collapse_initializers_to_statements(
    root: Node,
    initializers: &mut HashMap<String, Vec<(usize, String)>>,
) {
    for assignments in initializers.values_mut() {
        // Sorted by start, so the first candidate of each statement is its
        // earliest; a candidate whose statement the tree cannot name stands
        // alone.
        let mut current: Option<usize> = None;
        assignments.retain_mut(|(start, shape)| {
            let first = root.descendant_for_byte_range(*start, *start);
            let statement = first.map(|first| statement_of(root, first).start_byte());
            let repeats = statement.is_some() && statement == current;
            current = statement;
            if !repeats && !shape.starts_with("await ") && first.is_some_and(initializer_is_awaited)
            {
                *shape = format!("await {shape}");
            }
            !repeats
        });
    }
}

/// Whether the initializer reference `node` starts is the directly
/// awaited expression of a `variable_declarator` or `assignment_expression`
/// (`const s = await loadSvc()`, `this.s = await loadSvc()`).
fn initializer_is_awaited(mut node: Node) -> bool {
    for _ in 0..12 {
        let Some(parent) = bounded_parent(node) else {
            return false;
        };
        match parent.kind() {
            "await_expression" => {
                // Ensure the await expression itself is the value being assigned,
                // not an argument or sub-receiver of a larger expression.
                let mut cur = parent;
                for _ in 0..4 {
                    let Some(up) = bounded_parent(cur) else {
                        return false;
                    };
                    match up.kind() {
                        "parenthesized_expression" | "non_null_expression" | "as_expression" => {
                            cur = up;
                        }
                        "variable_declarator" => {
                            return up
                                .child_by_field_name("value")
                                .is_some_and(|v| v.id() == cur.id());
                        }
                        "assignment_expression" => {
                            return up
                                .child_by_field_name("right")
                                .is_some_and(|r| r.id() == cur.id());
                        }
                        _ => return false,
                    }
                }
                return false;
            }
            "identifier"
            | "property_identifier"
            | "member_expression"
            | "call_expression"
            | "new_expression"
            | "parenthesized_expression"
            | "non_null_expression" => node = parent,
            _ => return false,
        }
    }
    false
}

/// For Kotlin `val x = <rhs>`, only retain an initializer when `<rhs>` is a
/// direct call (`f()`, `Recv.f()`, `x.f()`) or an `if (...) f() else emptyList()`
/// where `emptyList`/`emptySet`/`emptyMap` is not shadowed in the same file.
/// Casts (`as`), elvis (`?:`), chained calls (`make().next()`, `.let {}`),
/// `when` expressions, and disagreeing `if` branches abstain.
fn filter_kotlin_compound_initializers(
    root: Node,
    source: &str,
    initializers: &mut HashMap<String, Vec<(usize, String)>>,
) {
    let mut local_fns: BTreeSet<String> = BTreeSet::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "function_declaration" {
            let mut cur = node.walk();
            for child in node.named_children(&mut cur) {
                if child.kind() == "identifier" || child.kind() == "simple_identifier" {
                    local_fns.insert(get_node_text(child, source));
                    break;
                }
            }
        }
        let mut cur = node.walk();
        for child in node.named_children(&mut cur) {
            stack.push(child);
        }
    }

    for assignments in initializers.values_mut() {
        assignments.retain(|(start, _)| {
            let Some(mut cur) = root.descendant_for_byte_range(*start, *start) else {
                return true;
            };
            let mut prop = None;
            while let Some(parent) = bounded_parent(cur) {
                if parent.kind() == "property_declaration" {
                    prop = Some(parent);
                    break;
                }
                if is_callable_node(parent) || parent.kind() == "source_file" {
                    break;
                }
                cur = parent;
            }
            let Some(prop) = prop else {
                return true;
            };
            // Find the initializer expression after `=`.
            let mut seen_eq = false;
            let mut rhs = None;
            let mut cursor = prop.walk();
            for child in prop.children(&mut cursor) {
                if !child.is_named() && child.kind() == "=" {
                    seen_eq = true;
                    continue;
                }
                if seen_eq && child.is_named() {
                    rhs = Some(child);
                    break;
                }
            }
            let Some(rhs) = rhs else {
                return true;
            };
            kotlin_rhs_is_direct_initializer(rhs, source, &local_fns)
        });
    }
}

fn kotlin_unwrap_parens(mut node: Node) -> Node {
    while node.kind() == "parenthesized_expression" {
        if let Some(inner) = node.named_child(0) {
            node = inner;
        } else {
            break;
        }
    }
    node
}

fn kotlin_unwrap_branch(mut node: Node) -> Node {
    loop {
        if matches!(
            node.kind(),
            "parenthesized_expression" | "control_structure_body" | "statements"
        ) && node.named_child_count() == 1
        {
            if let Some(inner) = node.named_child(0) {
                node = inner;
                continue;
            }
        }
        break;
    }
    node
}

fn kotlin_is_direct_call(node: Node) -> bool {
    let node = kotlin_unwrap_branch(node);
    if node.kind() != "call_expression" {
        return false;
    }
    let Some(callee) = node.named_child(0) else {
        return false;
    };
    match callee.kind() {
        "identifier" | "simple_identifier" => true,
        "navigation_expression" => callee
            .named_child(0)
            .is_some_and(|recv| matches!(recv.kind(), "identifier" | "simple_identifier")),
        _ => false,
    }
}

fn kotlin_empty_collection_call(node: Node, source: &str) -> Option<&'static str> {
    let node = kotlin_unwrap_branch(node);
    if node.kind() != "call_expression" {
        return None;
    }
    let callee = node.named_child(0)?;
    if !matches!(callee.kind(), "identifier" | "simple_identifier") {
        return None;
    }
    match get_node_text(callee, source).as_str() {
        "emptyList" => Some("emptyList"),
        "emptySet" => Some("emptySet"),
        "emptyMap" => Some("emptyMap"),
        _ => None,
    }
}

fn kotlin_rhs_is_direct_initializer(rhs: Node, source: &str, local_fns: &BTreeSet<String>) -> bool {
    let rhs = kotlin_unwrap_parens(rhs);
    if kotlin_is_direct_call(rhs) {
        return true;
    }
    if rhs.kind() == "if_expression" && rhs.named_child_count() == 3 {
        if let (Some(b0), Some(b1)) = (rhs.named_child(1), rhs.named_child(2)) {
            let one_empty = |empty_node: Node, other_node: Node| {
                kotlin_empty_collection_call(empty_node, source)
                    .is_some_and(|name| !local_fns.contains(name))
                    && kotlin_is_direct_call(other_node)
            };
            return one_empty(b0, b1) || one_empty(b1, b0);
        }
    }
    false
}

/// The statement holding the byte at `start`. See [`statement_of`].
pub(super) fn statement_node(root: Node, start: usize) -> Option<Node> {
    let first = root.descendant_for_byte_range(start, start)?;
    Some(statement_of(root, first))
}

/// The statement holding `node`: its highest ancestor below a block, a
/// callable, or the file.
fn statement_of<'tree>(root: Node<'tree>, mut node: Node<'tree>) -> Node<'tree> {
    while let Some(parent) = bounded_parent(node) {
        if parent.id() == root.id()
            || is_callable_node(parent)
            || matches!(
                parent.kind(),
                "block"
                    | "statement_block"
                    | "compound_statement"
                    | "func_literal"
                    | "source_file"
                    | "program"
                    | "module"
                    | "class_body"
                    | "declaration_list"
            )
        {
            return node;
        }
        node = parent;
    }
    node
}

/// Whether a use inside the statement that assigns `name` at `start` reads the
/// binding *before* that statement.
///
/// `let wrapped = spawn(move || { wrapped.snapshot(); wrapped })` moves the
/// earlier `wrapped` into the closure: the right-hand side is evaluated before
/// the name is bound, so a use there — `x = wrap(x)` too — sees what the name
/// held before. A closure is the exception where the variable is the same one
/// and is read when the closure runs, after the assignment: `x = make(() =>
/// x.run())` in JavaScript or Python, `c = Wrap(func() { c.Ping() })` in Go.
/// A Rust `let` and a Go `:=` or `var` declare a fresh variable whose scope
/// begins after the statement, so even a closure there reads the earlier one.
/// A Rust closure (`closure_expression`) is never the exception: it captures
/// when it is created, so `w = make(|| w.run())` reads the earlier `w` too.
pub(super) fn use_reads_the_earlier_binding(region: Node, start: usize, use_node: Node) -> bool {
    let Some(statement) = statement_node(region, start) else {
        return false;
    };
    let use_start = use_node.start_byte();
    if !(statement.start_byte() <= use_start && use_start < statement.end_byte()) {
        return false;
    }
    if matches!(
        statement.kind(),
        "let_declaration" | "short_var_declaration" | "var_declaration"
    ) {
        return true;
    }
    let mut node = use_node;
    while let Some(parent) = bounded_parent(node) {
        if parent.id() == statement.id() {
            break;
        }
        // Closures that read a captured variable when they run.
        if matches!(
            parent.kind(),
            "func_literal"
                | "arrow_function"
                | "function_expression"
                | "function"
                | "generator_function"
                | "lambda"
        ) {
            return false;
        }
        node = parent;
    }
    true
}

/// The initializer of `name` that a use at `use_node` reads, searched outward
/// from the use to `scope` — the callable that binds the name.
///
/// At each enclosing region (a callable, or a Go `func_literal`, which
/// `is_callable_node` does not count as a scope) the assignments to `name`
/// inside the region and before the use are walked from the nearest back:
///
/// - `x = x.with_y()` re-assigns the value from itself — a builder step — and
///   says nothing new about its type, so it is passed over;
/// - a use inside the assignment's own right-hand side reads the value from
///   before it ([`use_reads_the_earlier_binding`]), so it is passed over too;
/// - an assignment inside a block that does not also hold the use ran only on
///   some paths (`if ieee { p = NewIEEE() }`), so its shape is collected and
///   the walk continues to the value it may have left in place;
/// - the first assignment that runs on every path to the use ends the walk.
///
/// Every collected shape must agree, or the answer is `None`: naming one
/// branch's constructor would type the other branch's value. A region with no
/// assignment widens the search. This replaced a map that kept the *first*
/// assignment in the enclosing function, which typed every `t.Run` subtest's
/// `p` by the first subtest's constructor.
pub(super) fn initializer_at(
    initializers: &HashMap<String, Vec<(usize, String)>>,
    name: &str,
    use_node: Node,
    scope: Node,
) -> Option<String> {
    let assignments = initializers.get(name)?;
    let use_start = use_node.start_byte();
    // In source order, as [`binding_initializers`] leaves them.
    let before = &assignments[..assignments.partition_point(|(start, _)| *start < use_start)];
    let mut region = bounded_parent(use_node);
    while let Some(node) = region {
        let is_scope = node.id() == scope.id();
        if is_scope || is_callable_node(node) || node.kind() == "func_literal" {
            let mut seen: Option<&str> = None;
            let mut settled = false;
            let inside = before.iter().rev();
            for (start, shape) in inside.take_while(|(start, _)| *start >= node.start_byte()) {
                if reassigns_from_itself(shape, name)
                    || use_reads_the_earlier_binding(node, *start, use_node)
                {
                    continue;
                }
                match seen {
                    Some(earlier) if earlier != shape.as_str() => return None,
                    _ => seen = Some(shape.as_str()),
                }
                if !assignment_is_conditional(node, *start, use_start) {
                    settled = true;
                    break;
                }
            }
            if let Some(shape) = seen {
                // Conditional assignments with nothing unconditional before
                // them: on some path the binding came from outside this
                // region, so the shape is not the only value it can hold.
                return settled.then(|| shape.to_string());
            }
        }
        if is_scope {
            break;
        }
        region = bounded_parent(node);
    }
    None
}

/// `x = x.step()`: an initializer whose receiver is the binding itself.
///
/// A method call on the binding, and nothing else: `lexical::store::Builder::
/// new` is a path whose first segment merely shares the binding's name, and a
/// chain written across lines (`window\n  .center()`) carries the line break
/// in its receiver text.
pub(super) fn reassigns_from_itself(shape: &str, name: &str) -> bool {
    let compact: String = shape.chars().filter(|c| !c.is_whitespace()).collect();
    compact
        .strip_prefix(name)
        .is_some_and(|rest| rest.starts_with('.'))
}

/// Whether the assignment starting at `start` sits in a block that does not
/// also contain the use at `use_start`, between itself and `region`.
pub(super) fn assignment_is_conditional(region: Node, start: usize, use_start: usize) -> bool {
    let Some(mut node) = region.descendant_for_byte_range(start, start) else {
        return true;
    };
    while node.id() != region.id() {
        let contains_use = node.start_byte() <= use_start && use_start < node.end_byte();
        if contains_use {
            return false;
        }
        if matches!(
            node.kind(),
            "block" | "statement_block" | "compound_statement" | "else_clause"
        ) {
            return true;
        }
        let Some(parent) = bounded_parent(node) else {
            return true;
        };
        node = parent;
    }
    false
}

/// A Java constructor is a scope of its own: its parameters bind there, and a
/// call written in its body reports it as the caller.
///
/// Not part of [`is_callable_node`], which is shared with grammars where the
/// same node kind means something else (C# has a `constructor_declaration` too,
/// and widening the shared predicate would move its scopes).
fn java_constructor(lang: &str, node: Node) -> bool {
    lang == "java" && node.kind() == "constructor_declaration"
}

/// Withdraw every Java or C# binding written with two different types.
///
/// `binding_declared_types` keeps the first type a `(callable, name)` pair is
/// declared with, which is right when a name is declared once. Java and C#
/// reuse a name freely across sibling blocks (`for (A item : a) {…}` then
/// `for (B item : b) {…}`; `{ A x = …; }` then `{ B x = …; }`), and the first
/// would then type every use of the second: a deterministic edge to a method of
/// the wrong class. A name with conflicting declarations has no single type at
/// a use site this pass cannot place, so it has none.
///
/// Overloads are the same case, by decision. They share one qualified name, so
/// a parameter two overloads name alike with different types
/// (`Handle(OrderCreated evt)`, `Handle(OrderShipped evt)`) is one key with two
/// types, and the first would type the second overload's uses as well. The name
/// is withdrawn in both: the first overload's receiver-typed calls on it are
/// given up along with the second's mistyped ones, until bindings are keyed by
/// the declaration rather than by its name.
fn drop_conflicting_block_types(
    declared_types: &mut HashMap<(Option<String>, String), String>,
    references: &[ExtractedReference],
) {
    for reference in references {
        if reference.kind != ReferenceKind::Type {
            continue;
        }
        let Some(bound) = reference.assigned_to.as_ref() else {
            continue;
        };
        let key = (reference.enclosing_symbol.clone(), bound.clone());
        if declared_types
            .get(&key)
            .is_some_and(|first| *first != reference.name)
        {
            declared_types.remove(&key);
        }
    }
}

pub(super) fn binding_declared_type_for(
    declared_types: &HashMap<(Option<String>, String), String>,
    scope: &Option<String>,
    name: &str,
) -> Option<String> {
    let key = (scope.clone(), name.to_string());
    declared_types.get(&key).cloned().or_else(|| {
        // File-scoped Type bindings (rare) and unscoped parameter rows.
        declared_types.get(&(None, name.to_string())).cloned()
    })
}

pub(super) fn name_is_shadowed_by_local(
    node: Node,
    source: &str,
    name: &str,
    receiver_expr: Option<&str>,
) -> bool {
    if receiver_expr.is_some() {
        return false;
    }
    let scope = enclosing_scope_node(node);
    with_scope_locals(scope, source, |locals| locals.contains(name))
}

/// Every value a callable binds itself, keyed by the identity a call made inside
/// it reports as its caller.
///
/// The pairing is what makes this usable. `ExtractedCall::caller_symbol` comes
/// from `enclosing_callable_qualified`, and that walk deliberately *skips*
/// unnamed callbacks — `useEffect(() => { … })` attributes to the enclosing
/// named function rather than dropping to file scope. Naming the scopes here by
/// the callable node instead would file an arrow's parameters under a scope no
/// call ever names, and the resolver's lookup would never hit. So each callable
/// is named by running the same walk from one of its own children, and callables
/// that resolve to the same name — a function and every unnamed closure inside
/// it — merge into one set.
///
/// A callable at file scope resolves to `None` and is skipped: a call there
/// reports the file as its caller, and `scope_declares_local` refuses that key
/// outright rather than matching on a string shape.
///
/// `BTreeMap`/`BTreeSet` rather than the hashed containers `collect_non_symbol_locals`
/// returns, because this is serialized and the determinism gate digests it.
/// Nodes that hold a callable's parameters directly, one per grammar family.
pub(super) const PARAMETER_LIST_KINDS: [&str; 5] = [
    // Python `def`/`class`, Rust `fn`.
    "parameters",
    // JavaScript, TypeScript.
    "formal_parameters",
    "lambda_parameters",
    "closure_parameters",
    // Go.
    "parameter_list",
];

/// Swift and Kotlin spell a parameter with `simple_identifier` (Swift) or a
/// bare `identifier` inside `parameter` / `variable_declaration` (Kotlin), and
/// neither sits under one of [`PARAMETER_LIST_KINDS`], so the generic walk found
/// no parameter in either language. A parameter is a binding the bare-name rung
/// must never bind to a project namesake: Swift's `completion`, Kotlin's
/// `onStart`. Returns whether `callable` is one of their callables.
///
/// Covers Swift `func` and `init` parameters (the internal name, not the
/// argument label) and closure parameters, and Kotlin `fun` parameters and
/// lambda parameters. A lambda with no declared parameter binds the implicit
/// `it` (Kotlin) or `$0`.. (Swift) instead.
pub(super) fn collect_swift_kotlin_parameter_names(
    callable: Node,
    source: &str,
    out: &mut BTreeSet<String>,
) -> bool {
    let mut insert = |node: Node| {
        let name = get_node_text(node, source);
        if is_user_ident(&name) {
            out.insert(name);
        }
    };
    let mut cursor = callable.walk();
    match callable.kind() {
        // Swift `func` / `init`: `parameter` children hang off the declaration;
        // the type is also a `name` field, so the kind picks the binding.
        "function_declaration" | "init_declaration"
            if callable
                .child_by_field_name("body")
                .is_some_and(|b| b.kind() == "function_body") =>
        {
            for parameter in callable
                .children(&mut cursor)
                .filter(|c| c.kind() == "parameter")
            {
                let mut inner = parameter.walk();
                let name = parameter
                    .children_by_field_name("name", &mut inner)
                    .find(|n| n.kind() == "simple_identifier");
                if let Some(name) = name {
                    insert(name);
                }
            }
            true
        }
        "lambda_literal" => {
            let mut declared = false;
            let mut stack = vec![callable];
            while let Some(node) = stack.pop() {
                let mut inner = node.walk();
                for child in node.children(&mut inner) {
                    match child.kind() {
                        // Swift: `{ (a: Int, b) in … }` / `{ s in … }`.
                        "lambda_parameter" => {
                            let mut c = child.walk();
                            let name = child
                                .children_by_field_name("name", &mut c)
                                .find(|n| n.kind() == "simple_identifier");
                            if let Some(name) = name {
                                insert(name);
                                declared = true;
                            }
                        }
                        // Kotlin: `{ a: Int, b -> … }`.
                        "variable_declaration" if node.kind() == "lambda_parameters" => {
                            if let Some(name) = child.named_child(0) {
                                insert(name);
                                declared = true;
                            }
                        }
                        "lambda_function_type"
                        | "lambda_function_type_parameters"
                        | "lambda_parameters" => {
                            stack.push(child);
                        }
                        _ => {}
                    }
                }
            }
            if !declared {
                for implicit in ["it", "$0", "$1", "$2"] {
                    out.insert(implicit.to_string());
                }
            }
            true
        }
        // Kotlin `fun`: `function_value_parameters > parameter > identifier`.
        "function_declaration" => {
            let Some(list) = callable
                .children(&mut cursor)
                .find(|c| c.kind() == "function_value_parameters")
            else {
                return false;
            };
            let mut inner = list.walk();
            for parameter in list
                .children(&mut inner)
                .filter(|c| c.kind() == "parameter")
            {
                if let Some(name) = parameter
                    .named_child(0)
                    .filter(|n| n.kind() == "identifier")
                {
                    insert(name);
                }
            }
            true
        }
        _ => false,
    }
}

/// Names a callable's own signature binds.
///
/// Deliberately **not** folded into `collect_non_symbol_locals`, which answers a
/// different question — "does a local here shadow a reference to a symbol" — and
/// whose answers are consumed by reference emission. Merging them looked
/// tempting and was measured wrong: pytest's `def test_x(mapper)` names a
/// module-level fixture, so that parameter is genuinely *both* a binding and a
/// use, and suppressing it as a shadow deleted 231 real `References` edges,
/// several of them the only inbound edge a fixture had. Same data, two
/// questions, two owners — the rule SC17 and SC25 both landed on.
///
/// A parameter's declared type and default value are uses, not bindings, so the
/// `type` and `value` fields are not descended into: `def f(x: Widget)` binds
/// `x` and refers to `Widget`.
pub(super) fn collect_parameter_names(callable: Node, source: &str, out: &mut BTreeSet<String>) {
    if collect_swift_kotlin_parameter_names(callable, source, out) {
        return;
    }
    let mut params_cursor = callable.walk();
    let Some(params) = callable
        .children(&mut params_cursor)
        .find(|child| PARAMETER_LIST_KINDS.contains(&child.kind()))
    else {
        return;
    };
    let mut worklist = vec![params];
    while let Some(node) = worklist.pop() {
        // A JavaScript destructured parameter binds its shorthand names as
        // `shorthand_property_identifier_pattern`, not `identifier`:
        // `function probe({ run = spawnSync } = {})` binds `run`. Taking only
        // `identifier` left `run` out of the parameters, so `run(...)` in the
        // body fell through to the bare-name rung and bound to the one exported
        // `run` elsewhere in the project at UniqueGlobal confidence.
        if matches!(
            node.kind(),
            "identifier" | "shorthand_property_identifier_pattern"
        ) {
            let name = get_node_text(node, source);
            if is_user_ident(&name) {
                out.insert(name);
            }
        }
        let mut cursor = node.walk();
        for (index, child) in node.children(&mut cursor).enumerate() {
            let field = node.field_name_for_child(index as u32);
            // A destructured rename, `{ poll: pollFn }`, is a `pair_pattern`
            // whose `value` is the binding and whose `key` is the property it
            // reads (or, computed, an expression). Everywhere else `value` is a
            // default or an initializer.
            if node.kind() == "pair_pattern" {
                if field == Some("key") {
                    continue;
                }
            } else if matches!(field, Some("type") | Some("value")) {
                continue;
            }
            // A destructuring default — `{ sleep = defaultSleep }` — keeps its
            // value under `right`, not `value`. It is an expression evaluated
            // when the property is absent, not a name the signature binds;
            // collecting it made `defaultSleep` a "parameter" of the function
            // that reads it, and the resolver refused its only reference.
            if field == Some("right")
                && matches!(
                    node.kind(),
                    "assignment_pattern" | "object_assignment_pattern"
                )
            {
                continue;
            }
            worklist.push(child);
        }
    }
}
/// The **type parameters** the callable declares on itself: `T` and `E` in
/// `fn read<T, E>(…)`, `T` in `func Map[T any](…)`, `K` in
/// `function pick<K extends string>(…)`.
///
/// X40. A type parameter is a name the enclosing item binds in its own
/// signature, which is precisely what `UnresolvedClass::LocalBinding` is
/// defined as — "a bare call to a name the enclosing symbol itself declares".
/// Before this, a use of `T` in the body or the parameter list matched no
/// indexed symbol and landed in the tier documented as the one that indicates a
/// defect, which is not what a generic parameter is.
///
/// Read through the grammar's `type_parameters` node rather than from a naming
/// convention: `T`-shaped single letters are the *style*, not the rule, and a
/// parameter called `Item` is no less bound by the signature that declares it.
/// Every grammar this crate links spells the list `type_parameters`; a language
/// whose grammar does not simply contributes nothing here, which leaves its
/// generics exactly where they are today rather than guessing.
pub(super) fn collect_type_parameter_names(
    callable: Node,
    source: &str,
    out: &mut BTreeSet<String>,
) {
    let mut cursor = callable.walk();
    let Some(params) = callable
        .children(&mut cursor)
        .find(|child| child.kind() == "type_parameters")
    else {
        return;
    };
    let mut worklist = vec![params];
    while let Some(node) = worklist.pop() {
        // The declared name is the *first* identifier of each entry; a bound
        // (`T: Display`, `T any`) is a use of another type and must not be
        // recorded as though this signature declared it.
        if matches!(node.kind(), "type_parameter" | "constrained_type_parameter") {
            if let Some(name) = node
                .child_by_field_name("name")
                .or_else(|| node.named_child(0))
                .map(|child| get_node_text(child, source))
                .filter(|name| is_user_ident(name))
            {
                out.insert(name);
            }
            continue;
        }
        if matches!(node.kind(), "type_identifier" | "identifier")
            && bounded_parent(node).is_some_and(|parent| parent.kind() == "type_parameters")
        {
            let name = get_node_text(node, source);
            if is_user_ident(&name) {
                out.insert(name);
            }
            continue;
        }
        let mut children = node.walk();
        for child in node.named_children(&mut children) {
            worklist.push(child);
        }
    }
}

/// Every name a JS/TS file's top-level `const`/`let`/`var` declarations bind,
/// destructuring included, whether or not the declaration is exported.
pub(super) fn js_module_scope_names(root: Node, source: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut cursor = root.walk();
    for statement in root.named_children(&mut cursor) {
        let declaration = match statement.kind() {
            "export_statement" => statement.child_by_field_name("declaration"),
            _ => Some(statement),
        };
        let Some(declaration) = declaration.filter(|declaration| {
            matches!(
                declaration.kind(),
                "lexical_declaration" | "variable_declaration"
            )
        }) else {
            continue;
        };
        let mut inner = declaration.walk();
        for declarator in declaration.named_children(&mut inner) {
            if declarator.kind() != "variable_declarator" {
                continue;
            }
            if let Some(target) = declarator.child_by_field_name("name") {
                names.extend(js_pattern_bound_names(target, source));
            }
        }
    }
    names
}

pub(super) fn collect_scope_locals(
    root: Node,
    source: &str,
    file_symbol_name: &str,
    lang: &str,
) -> Vec<(String, String)> {
    let mut by_scope: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut worklist = vec![root];
    let mut work_cursor = root.walk();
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
        // A charged statement declares no scope of its own: its locals and its
        // lambdas' belong to nothing the file declares.
        if in_charged_region(node) {
            continue;
        }
        // A Java type-parameter list, on a class or on a callable. The names are
        // not kept (a method's are already in its own scope); the file records
        // that it has one, which is what a `java.lang` claim has to rule out.
        if lang == "java" && node.kind() == "type_parameters" {
            by_scope
                .entry(file_symbol_name.to_string())
                .or_default()
                .insert(crate::model::FILE_DECLARES_TYPE_PARAMETERS.to_string());
        }
        if is_callable_node(node) {
            // Unnamed *and* `let`-bound closures must not dump their parameters
            // into the enclosing function's `scope_locals`. That set is what
            // `classify_unresolved` reads for `LocalBinding`, and merging
            // `|marker|` or `|name|` into `run` made a later `marker("x")` /
            // `name.len()` look like a callback of `run`. The `let` binding
            // itself (`handler`) is still a local of `run` via the body walk;
            // only the closure's *parameters* stay out.
            //
            // Previously `let`-bound closures were merged so their parameters
            // shared the caller's scope key. That contradicted
            // `a_rust_closure_parameter_does_not_hide_an_outer_function` and
            // `scope_locals_are_keyed_by_the_identity_calls_report_as_their_caller`.
            let skip_merge = node.kind() == "closure_expression";
            if !skip_merge {
                if let Some(scope) = node.child(0).and_then(|child| {
                    if lang == "csharp" {
                        crate::langcalls::scope::enclosing_emitted_symbol(
                            child,
                            source,
                            lang,
                            file_symbol_name,
                        )
                    } else {
                        enclosing_callable_qualified(child, source, file_symbol_name)
                    }
                }) {
                    let entry = by_scope.entry(scope).or_default();
                    with_scope_locals(node, source, |locals| {
                        entry.extend(locals.iter().cloned());
                    });
                    // `collect_non_symbol_locals` recognises a parameter only when
                    // the grammar wraps it in a node carrying `name` or `pattern`,
                    // so `def f(a)`, `def f(a: T)`, `function f(a)` and `|handler|`
                    // all fell through. The same declaration counted as a binding or
                    // not depending on whether the author wrote a default or a type,
                    // which is why `next_gap_id: Callable[…]` and `cls` were the two
                    // largest remaining unattributed callees on this repository.
                    collect_parameter_names(node, source, entry);
                    // X40. A type parameter is bound by this signature exactly as a
                    // value parameter is, and the resolver reads both from the same
                    // per-scope set. Rust skips in-scope generic type parameters at
                    // reference-extraction time and separates value/type namespaces,
                    // so Rust type parameters must not pollute value `scope_locals`.
                    if lang != "rust" {
                        collect_type_parameter_names(node, source, entry);
                    }
                    if lang == "swift" {
                        // A dotted key (`open.transform`) types a member path, not a name.
                        entry.extend(
                            crate::swiftscope::bindings(node, source)
                                .keys()
                                .filter(|name| !name.contains('.') && !name.starts_with('\u{1}'))
                                .cloned(),
                        );
                    }
                }
            }
        }
        push_children(node, &mut work_cursor, &mut worklist);
    }
    // A JS/TS module-scope `const x = …` is a binding of the file itself, keyed
    // by the file's own name — the caller a module-level call reports. Only the
    // exported ones become symbols, so without this a private
    // `const fetchThing = vi.fn()` was invisible and `fetchThing()` bound to
    // whichever other file exports that name.
    if matches!(lang, "javascript" | "typescript" | "tsx") {
        let module_names = js_module_scope_names(root, source);
        if !module_names.is_empty() {
            by_scope
                .entry(file_symbol_name.to_string())
                .or_default()
                .extend(module_names);
        }
    }
    // The CommonJS exports this file withholds, so a `require` that finds none
    // can say why.
    if matches!(lang, "javascript" | "typescript" | "tsx") {
        let withheld = cjs_withheld_names(root, source);
        if !withheld.is_empty() {
            by_scope
                .entry(file_symbol_name.to_string())
                .or_default()
                .extend(
                    withheld
                        .into_iter()
                        .map(|name| format!("{}{name}", crate::model::CJS_WITHHELD_PREFIX)),
                );
        }
    }
    // A Python module-scope name bound by a `for`/`with`/`except` target, a
    // walrus, a `del` or a `global` declaration is a binding of the file itself,
    // keyed by the file's own name as the JS/TS ones are. None of them is a
    // symbol, so without this a name an import brought in could be rebound
    // beneath the resolver without a trace.
    if lang == "python" {
        let facts = python_file_facts(root, source);
        if !facts.rebound.is_empty() {
            by_scope
                .entry(file_symbol_name.to_string())
                .or_default()
                .extend(facts.rebound.iter().cloned());
        }
        // What `from this_module import *` takes, when `__all__` says: filed
        // under a scope no symbol can have (`{file}::__all__`), so a reader that
        // asks about a real scope never sees it. `*` there says the names
        // are not what the list holds, and the empty name that it holds none.
        let list = python_all_list(root, source);
        let mut all = list.names;
        if list.computed || facts.rebound.contains("__all__") {
            all.insert("*".to_string());
        } else if list.empty {
            all.insert(String::new());
        }
        if !all.is_empty() {
            by_scope
                .entry(format!("{file_symbol_name}::__all__"))
                .or_default()
                .extend(all);
        }
    }
    by_scope
        .into_iter()
        .flat_map(|(scope, locals)| locals.into_iter().map(move |local| (scope.clone(), local)))
        .collect()
}

pub(super) fn is_inside_import_or_export(node: Node) -> bool {
    let mut current = bounded_parent(node);
    while let Some(parent) = current {
        if matches!(
            parent.kind(),
            "import_specifier"
                | "export_specifier"
                | "import_spec"
                | "export_clause"
                | "named_imports"
                | "namespace_import"
                | "import_clause"
                | "use_declaration"
                | "use_list"
                | "using_declaration"
                | "namespace_alias_definition"
        ) {
            return true;
        }
        // A declaration body is a use site. Stop before `export function`
        // / `export const` would otherwise hide every identifier in the
        // exported item.
        if matches!(
            parent.kind(),
            "statement_block"
                | "class_body"
                | "function_body"
                | "block"
                | "compound_statement"
                | "function_declaration"
                | "function_definition"
                | "arrow_function"
                | "function_expression"
                | "method_definition"
                | "class_declaration"
                | "lexical_declaration"
                | "variable_declaration"
        ) {
            return false;
        }
        if matches!(
            parent.kind(),
            "import_statement" | "import_declaration" | "import_from_statement"
        ) {
            return true;
        }
        current = bounded_parent(parent);
    }
    false
}

pub(super) fn is_call_callee(node: Node) -> bool {
    let Some(parent) = bounded_parent(node) else {
        return false;
    };
    // `f<T>(x)`: the call's `function` field is the wrapper, and the name
    // inside it is the callee. Without this the name was also emitted as a
    // `Name` reference beside the `Call` one — two references for one site.
    let (node, parent) = if is_template_wrapper_name(parent, node) {
        match bounded_parent(parent) {
            Some(grand) => (parent, grand),
            None => return false,
        }
    } else {
        (node, parent)
    };
    // An Objective-C keyword message has one `method` field per selector part,
    // so the single-field lookup below would only ever recognise the first.
    // Each part is the callee's name, never a use of some same-named symbol.
    if parent.kind() == "message_expression" {
        let mut cursor = parent.walk();
        if cursor.goto_first_child() {
            loop {
                if cursor.field_name() == Some("method") && cursor.node().id() == node.id() {
                    return true;
                }
                if !cursor.goto_next_sibling() {
                    break;
                }
            }
        }
    }
    if matches!(
        parent.kind(),
        "call" | "call_expression" | "new_expression" | "composite_literal"
    ) {
        let callee = parent
            .child_by_field_name("function")
            .or_else(|| parent.child_by_field_name("constructor"))
            .or_else(|| parent.child_by_field_name("type"));
        if let Some(callee) = callee {
            // A walk up from `node` used to sit here, looking for the callee
            // among its ancestors. It was dead by construction: this branch is
            // only entered when `bounded_parent(node)` *is* the call, so the first
            // ancestor examined is always that same parent and the walk broke
            // immediately. Instrumented over 4,421 files in five languages it
            // never once reached the callee or iterated twice.
            if callee.id() == node.id() {
                return true;
            }
        }
    }
    // Kotlin: the member half of `a.b(..)`. The call record already carries it,
    // and the walker's own `Name` reference for it was a second row that
    // resolved on the name alone — `super.go()` inside `Child.go` was read as a
    // use of `Child.go` itself.
    if parent.kind() == "navigation_expression"
        && u32::try_from(parent.named_child_count().saturating_sub(1))
            .ok()
            .and_then(|idx| parent.named_child(idx))
            .is_some_and(|member| member.id() == node.id())
        && parent.named_child_count() >= 2
        && bounded_parent(parent).is_some_and(|grand| {
            grand.kind() == "call_expression"
                && grand
                    .named_child(0)
                    .is_some_and(|callee| callee.id() == parent.id())
        })
    {
        return true;
    }
    if matches!(
        parent.kind(),
        "selector_expression" | "member_expression" | "attribute"
    ) {
        // Only the *member* half is the callee. `console.print(…)` names two
        // things: the method, which the call record already carries, and the
        // receiver, which is an ordinary use of a different symbol and the only
        // evidence that symbol is alive.
        //
        // Refusing both made every method receiver invisible to the graph. A
        // module-level singleton used the way singletons are used —
        // `console = _common.console` at the top of a file and `console.print`
        // in every function below — had no inbound edge at all and was reported
        // dead at 0.9 in eleven files of this repository at once.
        let is_member_half = parent
            .child_by_field_name("attribute")
            .or_else(|| parent.child_by_field_name("property"))
            .or_else(|| parent.child_by_field_name("field"))
            .is_some_and(|member| member.id() == node.id());
        if is_member_half {
            if let Some(grand) = bounded_parent(parent) {
                // The `function` check is redundant in every linked grammar —
                // arguments are wrapped in `arguments`/`argument_list`, so a
                // member expression that is a direct child of a call is always
                // its callee, measured zero counterexamples over the same
                // corpus. It is kept as a guard: without it, a grammar that
                // nests arguments differently would silently classify an
                // argument as the callee.
                if matches!(grand.kind(), "call" | "call_expression")
                    && grand
                        .child_by_field_name("function")
                        .is_some_and(|function| function.id() == parent.id())
                {
                    return true;
                }
            }
        }
    }
    false
}

/// The field a Python `self.name = callee(..)` assigns, spelled `self.name`,
/// when `origin` is the callee of the call that is the assignment's whole
/// right-hand side.
///
/// Spelled with the `self.` prefix so it can never equal a local's name: the
/// receiver maps key a local by its bare name, and a field is not in scope as
/// a variable (Swift's `swift_assignment_binding` refuses the same spelling for
/// that reason). The resolver reads the prefix and routes the initializer to
/// the owning class's field table instead.
///
/// Only the direct right-hand side counts. `self.xs = [Engine()]` holds a list,
/// `self.e = wrap(Engine())` holds what `wrap` returns, and
/// `self.e = Engine() if c else None` is not one type: binding any of them to
/// the inner call would type the field wrongly, and nothing here can tell a
/// wrapper from the value.
pub(super) fn python_self_field_binding(
    assignment: Node,
    origin: Node,
    source: &str,
) -> Option<String> {
    let left = assignment.child_by_field_name("left")?;
    if left.kind() != "attribute" {
        return None;
    }
    let object = left.child_by_field_name("object")?;
    let attribute = left.child_by_field_name("attribute")?;
    if object.kind() != "identifier"
        || attribute.kind() != "identifier"
        || get_node_text(object, source) != "self"
    {
        return None;
    }
    let right = assignment.child_by_field_name("right")?;
    if right.kind() != "call" {
        return None;
    }
    // The callee must be a name (`Engine`, `mod.make`): `A()()`, `A().build()`,
    // `(lambda: A())()` and `fns[0]()` return what some other value returns,
    // and the inner call is not that value.
    let function = right.child_by_field_name("function")?;
    if !python_is_dotted_name(function) || !python_self_names_an_instance(assignment, source) {
        return None;
    }
    // The call itself, or its callee: an argument lies past the callee's end.
    (origin.id() == right.id()
        || (origin.start_byte() >= right.start_byte() && origin.end_byte() <= function.end_byte()))
    .then(|| format!("self.{}", get_node_text(attribute, source)))
}

/// `self.<field>: T`, as `(the field's type slot, T)`, when `T` is one dotted name: a
/// container, optional or quoted annotation is not a class to look a method up
/// in (`z6_a_generic_field_annotation_binds_nothing`).
pub(super) fn python_self_field_annotation(
    assignment: Node,
    source: &str,
) -> Option<(String, String)> {
    let annotation = assignment.child_by_field_name("type")?;
    let left = assignment
        .child_by_field_name("left")
        .filter(|left| left.kind() == "attribute")?;
    let object = left.child_by_field_name("object")?;
    let attribute = left.child_by_field_name("attribute")?;
    let written = annotation
        .named_child(0)
        .filter(|only| annotation.named_child_count() == 1 && python_is_dotted_name(*only))?;
    (object.kind() == "identifier"
        && get_node_text(object, source) == "self"
        && python_self_names_an_instance(assignment, source))
    .then(|| {
        (
            format!(
                "self.{}{}",
                get_node_text(attribute, source),
                crate::model::PYTHON_FIELD_TYPE_SLOT
            ),
            get_node_text(written, source),
        )
    })
}

/// `name` or `a.b.c`, with nothing but identifiers in it.
pub(crate) fn python_is_dotted_name(node: Node) -> bool {
    match node.kind() {
        "identifier" => true,
        "attribute" => {
            node.child_by_field_name("attribute")
                .is_some_and(|attribute| attribute.kind() == "identifier")
                && node
                    .child_by_field_name("object")
                    .is_some_and(python_is_dotted_name)
        }
        _ => false,
    }
}

/// The name a Python parameter binds: `x`, `x: T`, `x=1`, `x: T = 1`.
pub(super) fn python_parameter_name<'a>(parameter: Node<'a>, source: &str) -> Option<String> {
    match parameter.kind() {
        "identifier" => Some(get_node_text(parameter, source)),
        "typed_parameter" => parameter
            .named_child(0)
            .filter(|name| name.kind() == "identifier")
            .map(|name| get_node_text(name, source)),
        "default_parameter" | "typed_default_parameter" => parameter
            .child_by_field_name("name")
            .filter(|name| name.kind() == "identifier")
            .map(|name| get_node_text(name, source)),
        _ => None,
    }
}

/// The root of the tree `node` is in.
pub(super) fn python_tree_root(node: Node) -> Node {
    let mut root = node;
    while let Some(parent) = bounded_parent(root) {
        root = parent;
    }
    root
}

/// Whether `object`, the left side of `X.staticmethod`, read at byte `at`, is
/// the `builtins` module: the name `builtins` or a module-scope `import builtins
/// as X`, neither rebound before `at`, or the call `__import__('builtins')`.
pub(super) fn python_names_the_builtins_module(
    object: Node,
    at: usize,
    facts: &PythonFileFacts,
    source: &str,
) -> bool {
    match object.kind() {
        "identifier" => facts.names_builtins_module(&get_node_text(object, source), at),
        "call" => {
            let named_import = object
                .child_by_field_name("function")
                .is_some_and(|function| get_node_text(function, source) == "__import__");
            let mut cursor = object.walk();
            let argument = object
                .child_by_field_name("arguments")
                .and_then(|arguments| arguments.named_children(&mut cursor).next());
            named_import
                && argument.is_some_and(|argument| {
                    argument.kind() == "string"
                        && get_node_text(argument, source).trim_matches(['"', '\'']) == "builtins"
                })
        }
        _ => false,
    }
}

/// Whether a decorator makes its method take no instance: its expression is the
/// builtin `staticmethod` or `classmethod`.
///
/// A bare name is the builtin unless the file binds it textually before the
/// decorator (an import, a `def`, an assignment, a `for` target ...), or it is
/// the member `from builtins import staticmethod [as sm]` bound. An attribute
/// `X.staticmethod` is the builtin only when `X` is the `builtins` module
/// ([`python_names_the_builtins_module`]): `deco.staticmethod` is some other
/// object's attribute that merely shares the spelling. Any other expression
/// leaves the method an instance method.
///
/// Read from the expression node, not the decorator's text: the text carries a
/// trailing comment (`@classmethod  # build`), which is no part of the
/// expression. The module's names come from [`python_file_facts`], read once
/// per file.
pub(super) fn python_decorator_drops_instance(decorator: Node, source: &str) -> bool {
    let mut cursor = decorator.walk();
    let expression = decorator
        .named_children(&mut cursor)
        .find(|child| child.kind() != "comment");
    let is_builtin_name = |name: &str| matches!(name, "staticmethod" | "classmethod");
    let Some(expression) = expression.filter(|e| matches!(e.kind(), "identifier" | "attribute"))
    else {
        return false;
    };
    let facts = python_file_facts(python_tree_root(decorator), source);
    let at = decorator.start_byte();
    match expression.kind() {
        "identifier" => facts
            .builtin_for_bare_name(&get_node_text(expression, source), at)
            .is_some_and(|name| is_builtin_name(&name)),
        _ => {
            expression
                .child_by_field_name("attribute")
                .is_some_and(|name| is_builtin_name(&get_node_text(name, source)))
                && expression
                    .child_by_field_name("object")
                    .is_some_and(|object| {
                        python_names_the_builtins_module(object, at, &facts, source)
                    })
        }
    }
}

/// Whether the `self` an assignment names is the instance of a class: the
/// outermost function around the assignment is an instance method of a class
/// (its first parameter is `self`, and it is neither a `@staticmethod` nor a
/// `@classmethod`), and no function nested between rebinds `self` as its own
/// parameter. A closure inside the method still writes the method's `self`.
pub(super) fn python_self_names_an_instance(assignment: Node, source: &str) -> bool {
    let mut method: Option<Node> = None;
    let mut current = assignment;
    for _ in 0..64 {
        let Some(parent) = bounded_parent(current) else {
            return false;
        };
        match parent.kind() {
            "function_definition" => {
                if let Some(inner) = method {
                    // A nested function that takes its own `self` shadows it.
                    let rebinds = inner
                        .child_by_field_name("parameters")
                        .into_iter()
                        .flat_map(|parameters| {
                            let mut cursor = parameters.walk();
                            parameters
                                .named_children(&mut cursor)
                                .filter_map(|p| python_parameter_name(p, source))
                                .collect::<Vec<_>>()
                        })
                        .any(|name| name == "self");
                    if rebinds {
                        return false;
                    }
                }
                method = Some(parent);
            }
            "lambda" => {}
            "class_definition" => {
                let Some(method) = method else {
                    return false;
                };
                let first = method
                    .child_by_field_name("parameters")
                    .and_then(|parameters| parameters.named_child(0))
                    .and_then(|first| python_parameter_name(first, source));
                if first.as_deref() != Some("self") {
                    return false;
                }
                let decorated = bounded_parent(method)
                    .filter(|wrapper| wrapper.kind() == "decorated_definition");
                return !decorated.is_some_and(|wrapper| {
                    let mut cursor = wrapper.walk();
                    let mut decorators = wrapper.named_children(&mut cursor);
                    decorators.any(|decorator| {
                        decorator.kind() == "decorator"
                            && python_decorator_drops_instance(decorator, source)
                    })
                });
            }
            _ => {}
        }
        current = parent;
    }
    false
}

pub(super) fn assignment_binding(mut node: Node, source: &str) -> Option<String> {
    let origin = node;
    let mut steps = 0usize;
    let mut rune_hops = 0usize;
    while steps < 4 {
        // The child of `node` this climb came up through: `origin` is in
        // exactly that child's subtree and no other.
        let came_from = node;
        node = bounded_parent(node)?;
        // Transparent Svelte 5 rune wrappers (`$state(untrack(fn()))`) add
        // `arguments` + `call_expression` levels that should not exhaust the
        // 4-step climb budget.
        if rune_hops < 6
            && (is_transparent_svelte_rune_call(node, source)
                || (node.kind() == "arguments"
                    && bounded_parent(node)
                        .is_some_and(|p| is_transparent_svelte_rune_call(p, source))))
        {
            rune_hops += 1;
        } else {
            steps += 1;
        }
        if node.kind() == "assignment" {
            if let Some(field) = python_self_field_binding(node, origin, source) {
                return Some(field);
            }
        }
        if node.kind() == "assignment_expression" {
            if let Some(field) = js_this_field_binding(node, origin, source) {
                return Some(field);
            }
        }
        if matches!(node.kind(), "public_field_definition" | "field_definition") {
            if let Some(field) = js_field_initializer_binding(node, origin, source) {
                return Some(field);
            }
        }
        let binding = match node.kind() {
            "assignment"
            | "assignment_expression"
            | "augmented_assignment"
            | "short_var_declaration"
            | "assignment_statement" => node
                .child_by_field_name("left")
                .or_else(|| node.child_by_field_name("name")),
            "variable_declarator" => node.child_by_field_name("name"),
            // Go `var x = New()` / `const x = …`, at package level or in a
            // function. `name` repeats for `var a, b = …`, which binds two
            // names to two values; nothing here says which value is whose, so
            // only the single-name spec binds.
            "var_spec" | "const_spec" => {
                let mut cursor = node.walk();
                let mut names = node.children_by_field_name("name", &mut cursor);
                match (names.next(), names.next()) {
                    (Some(only), None) => Some(only),
                    _ => return None,
                }
            }
            "let_declaration" => node
                .child_by_field_name("pattern")
                .or_else(|| node.child_by_field_name("name")),
            // `origin` is in the `value` field exactly when the climb came up
            // through the `value` child. Asked of the child rather than by
            // searching the field from the top (`field_contains`): a C array
            // initializer is one `initializer_list` with tens of thousands of
            // children, every call inside it reaches this arm, and a search
            // that scans the list's children once per call is quadratic in
            // the list — a generated tree-sitter `parser.c` went from 1.5 s
            // to over the 25 s parse budget on it.
            "init_declarator" => node.child_by_field_name("declarator").filter(|_| {
                node.child_by_field_name("value")
                    .is_some_and(|value| value.id() == came_from.id())
            }),
            _ => None,
        };
        if let Some(binding) = binding {
            return simple_binding_name(binding, source);
        }
        if matches!(
            node.kind(),
            "expression_statement"
                | "return_statement"
                | "function_definition"
                | "function_declaration"
                | "method_definition"
        ) {
            break;
        }
    }
    None
}

/// The single local name a binding node introduces, if it introduces exactly one.
///
/// Go wraps a `:=` target in an `expression_list` even when there is only one
/// target, so `worker := NewWorker()` reached this as a list rather than an
/// identifier and bound nothing — every Go value constructed the idiomatic way
/// had a receiver with no type behind it.
///
/// A list with more than one target is deliberately *not* bound: in
/// `value, err := New()` nothing here says which target receives the
/// constructed value, and a guess would bind a real name to the wrong type,
/// which is worse than leaving it unresolved.
pub(super) fn simple_binding_name(mut node: Node, source: &str) -> Option<String> {
    for _ in 0..8 {
        if matches!(node.kind(), "pointer_declarator" | "reference_declarator") {
            node = node
                .child_by_field_name("declarator")
                .or_else(|| node.named_child(0))?;
            continue;
        }
        break;
    }
    if matches!(node.kind(), "expression_list" | "pattern_list") {
        if node.named_child_count() != 1 {
            return None;
        }
        return node
            .named_child(0)
            .and_then(|only| simple_binding_name(only, source));
    }
    if matches!(
        node.kind(),
        "identifier" | "variable_name" | "shorthand_property_identifier_pattern"
    ) {
        let name = get_node_text(node, source);
        if !name.is_empty() {
            return Some(name);
        }
    }
    None
}

/// The parameter a Swift type annotation types, when `node` is that type.
///
/// tree-sitter-swift puts the parameter name *and* its type on the `name`
/// field, so a Type reference for `Reader` in `func load(_ reader: Reader)`
/// used to carry no `assigned_to`. Without that binding, `reader.read()`
/// cannot dispatch on `Reader` and falls to AmbiguousGlobal the moment a
/// second type also declares `read` — the MarkDev save/highlight shape.
///
/// A type written inside a collection, tuple or function type is not what the
/// parameter holds: `cs: [Command.Type]` is an array, and `m: [String: Item]`
/// was recorded as a `String`.
pub(super) fn swift_parameter_bound_from_type(node: Node, source: &str) -> Option<String> {
    let mut current = node;
    for _ in 0..8 {
        let parent = bounded_parent(current)?;
        if matches!(
            parent.kind(),
            "array_type" | "dictionary_type" | "tuple_type" | "function_type"
        ) {
            return None;
        }
        if parent.kind() == "parameter" {
            let mut cursor = parent.walk();
            if !cursor.goto_first_child() {
                return None;
            }
            loop {
                if cursor.field_name() == Some("name")
                    && cursor.node().kind() == "simple_identifier"
                {
                    let name = get_node_text(cursor.node(), source);
                    if is_user_ident(&name) && name != "_" {
                        return Some(name);
                    }
                }
                if !cursor.goto_next_sibling() {
                    return None;
                }
            }
        }
        if matches!(
            parent.kind(),
            "function_declaration" | "function_body" | "statements" | "class_declaration"
        ) {
            return None;
        }
        current = parent;
    }
    None
}

/// The parameter a Python annotation types: `def summarise(shape: Shape)`.
///
/// The annotation was already read as a Type reference — that is how
/// `summarise -> Shape` existed — but nothing bound it to `shape`, so
/// `shape.describe()` had no receiver type and `Shape.describe` was reported
/// dead with its caller in the same signature. Only an annotation that *is*
/// the type counts — the identifier must be the whole `type` node: in
/// `xs: list[Shape]` or `s: Shape | None` the name is not what the parameter
/// holds, so nothing is bound.
pub(super) fn python_parameter_bound_from_type(node: Node, source: &str) -> Option<String> {
    let annotation = bounded_parent(node).filter(|parent| parent.kind() == "type")?;
    let parameter = bounded_parent(annotation)
        .filter(|parent| matches!(parent.kind(), "typed_parameter" | "typed_default_parameter"))?;
    if !parameter
        .child_by_field_name("type")
        .is_some_and(|ty| ty.id() == annotation.id())
    {
        return None;
    }
    // `typed_default_parameter` names its binding; `typed_parameter` holds it
    // as its first child, which is a `list_splat_pattern` for `*args: T`.
    let binding = parameter
        .child_by_field_name("name")
        .or_else(|| parameter.named_child(0))
        .filter(|binding| binding.kind() == "identifier")?;
    let name = get_node_text(binding, source);
    (is_user_ident(&name) && name != "self" && name != "cls").then_some(name)
}

/// The variable a Go `var w T` declares, when `node` is that type.
///
/// The Go spelling of a typed local with no initializer, and the idiomatic
/// one for a value decoded in place: `var w requirementWire;
/// json.Unmarshal(data, &w); w.Priority.valid()`. A parameter's type was
/// already bound to its name; this declaration was not, so `w` had no type and
/// every method reached through it — the `valid` checks on each decoded field
/// — was reported dead.
///
/// Only a pointer or package qualifier may stand between the type and the
/// spec: `var xs []T` and `var m map[K]T` do not make `xs` a `T`. A spec
/// declaring several names (`var a, b T`) types each of them identically,
/// but which one this reference serves is not knowable from one
/// `assigned_to`, so it binds none.
pub(super) fn go_var_bound_from_type(node: Node, source: &str) -> Option<String> {
    let mut current = node;
    for _ in 0..4 {
        let parent = bounded_parent(current)?;
        match parent.kind() {
            "pointer_type" | "qualified_type" => current = parent,
            "var_spec" => {
                if !parent
                    .child_by_field_name("type")
                    .is_some_and(|ty| ty.id() == current.id())
                {
                    return None;
                }
                let mut cursor = parent.walk();
                let mut names = parent
                    .children_by_field_name("name", &mut cursor)
                    .filter(|name| name.kind() == "identifier");
                let only = names.next()?;
                if names.next().is_some() {
                    return None;
                }
                let name = get_node_text(only, source);
                return (is_user_ident(&name) && name != "_").then_some(name);
            }
            _ => return None,
        }
    }
    None
}

/// The local a Rust `let` binds, when `node` is a `field_expression` used as
/// the let's value — including through `&`, `if`/`else`, and a block.
pub(super) fn rust_let_bound_from_field_use(node: Node, source: &str) -> Option<String> {
    let parent = bounded_parent(node)?;
    if parent.kind() != "field_expression" {
        return None;
    }
    let member = parent.child_by_field_name("field")?;
    if member.id() != node.id() {
        return None;
    }
    rust_let_bound_from_value(parent, source)
}

/// The local a Rust `let x: T` binds, when `node` is that type annotation.
pub(super) fn rust_let_bound_from_type_annotation(node: Node, source: &str) -> Option<String> {
    let mut current = node;
    for _ in 0..8 {
        let parent = bounded_parent(current)?;
        if parent.kind() == "let_declaration" {
            if field_contains(parent, "type", node) {
                return parent
                    .child_by_field_name("pattern")
                    .and_then(|pattern| simple_binding_name(pattern, source));
            }
            return None;
        }
        if matches!(
            parent.kind(),
            "function_item" | "closure_expression" | "block" | "source_file"
        ) {
            return None;
        }
        current = parent;
    }
    None
}

/// The field a JavaScript/TypeScript `this.name = new Foo()` or
/// `this.name = makeFoo()` assigns, spelled `this.name`, when `origin` is the
/// constructor/call that is the assignment's direct right-hand side.
///
/// Mirrors [`python_self_field_binding`]: spelled with the `this.` prefix so it
/// can never collide with a local variable's bare name. The resolver reads the
/// prefix and routes the initializer to the owning class's `field_initializers`
/// table with conflict and shadowing poisoning.
pub(super) fn js_this_field_binding(
    assignment: Node,
    origin: Node,
    source: &str,
) -> Option<String> {
    let left = assignment.child_by_field_name("left")?;
    if left.kind() != "member_expression" {
        return None;
    }
    let object = left.child_by_field_name("object")?;
    let property = left.child_by_field_name("property")?;
    if object.kind() != "this" || !is_js_property_ident_kind(property.kind()) {
        return None;
    }
    let mut right = assignment.child_by_field_name("right")?;
    for _ in 0..4 {
        match right.kind() {
            "parenthesized_expression" | "await_expression" | "non_null_expression" => {
                right = right.named_child(0)?;
            }
            _ => break,
        }
    }
    let target = match right.kind() {
        "new_expression" => right.child_by_field_name("constructor")?,
        "call_expression" => right.child_by_field_name("function")?,
        _ => return None,
    };
    if !js_is_dotted_name(target) {
        return None;
    }
    let field_name = get_node_text(property, source);
    if !is_js_property_ident(&field_name) {
        return None;
    }
    (origin.id() == right.id()
        || (origin.start_byte() >= right.start_byte() && origin.end_byte() <= target.end_byte()))
    .then(|| format!("this.{field_name}"))
}

fn js_is_dotted_name(node: Node) -> bool {
    match node.kind() {
        "identifier" => true,
        "member_expression" => {
            node.child_by_field_name("property")
                .is_some_and(|p| p.kind() == "property_identifier")
                && node
                    .child_by_field_name("object")
                    .is_some_and(js_is_dotted_name)
        }
        _ => false,
    }
}

/// The `this.<field>` target of a non-static JS/TS class field initializer
/// (`field = new Map()`, `field = (new Map())`) when `origin` is the
/// initializer expression itself (after transparent wrappers), never a
/// descendant nested inside an array/object/call argument (`values = [new Map()]`).
fn js_field_initializer_binding(field_def: Node, origin: Node, source: &str) -> Option<String> {
    if js_field_is_static(field_def, source) {
        return None;
    }
    let name_node = field_def
        .child_by_field_name("name")
        .or_else(|| field_def.child_by_field_name("property"))
        .filter(|n| is_js_property_ident_kind(n.kind()))?;
    let mut right = field_def.child_by_field_name("value")?;
    for _ in 0..4 {
        match right.kind() {
            "parenthesized_expression"
            | "await_expression"
            | "non_null_expression"
            | "as_expression"
            | "satisfies_expression"
            | "type_assertion" => {
                right = right.named_child(0)?;
            }
            _ => break,
        }
    }
    let direct_match = origin.id() == right.id()
        || (right.kind() == "new_expression"
            && right
                .child_by_field_name("constructor")
                .is_some_and(|ctor| ctor.id() == origin.id()))
        || (right.kind() == "call_expression"
            && right
                .child_by_field_name("function")
                .is_some_and(|func| func.id() == origin.id()));
    if !direct_match {
        return None;
    }
    let field_name = get_node_text(name_node, source);
    is_js_property_ident(&field_name).then(|| format!("this.{field_name}"))
}

pub(super) fn js_field_is_static(node: Node, source: &str) -> bool {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if !child.is_named() && get_node_text(child, source).trim() == "static" {
            return true;
        }
    }
    false
}

/// Whether `union_node` is a single non-nullish type union (`T | null`,
/// `T | undefined`, `T | null | undefined`), returning that single non-nullish
/// child when true. Refuses multi-type unions (`A | B`).
fn ts_single_non_nullish_union_member<'a>(union_node: Node<'a>, source: &str) -> Option<Node<'a>> {
    let mut cursor = union_node.walk();
    let mut single: Option<Node<'a>> = None;
    for child in union_node.named_children(&mut cursor) {
        let text = get_node_text(child, source);
        let trimmed = text.trim();
        if trimmed == "null" || trimmed == "undefined" {
            continue;
        }
        if single.is_some() {
            return None;
        }
        single = Some(child);
    }
    single
}

/// Climb from a TypeScript type identifier (e.g. `Service`, `Map`, `ReadonlySet`)
/// up through admissible outer type wrappers (`parenthesized_type`,
/// `type_annotation`, `readonly_type`, nullable single-type `union_type`,
/// `Readonly<T>`, or the head of a `generic_type`) to the owning declaration
/// node (`variable_declarator`, parameter, or class field) and the `type` child
/// it entered through.
///
/// Refuses type arguments of non-`Readonly` generics (`Map<K, V>` does not bind
/// `K` or `V`), `array_type` element types (`T[]` does not bind `T`), multi-type
/// unions (`A | B`), tuples, and function types.
fn ts_climb_type_annotation<'a>(node: Node<'a>, source: &str) -> Option<(Node<'a>, Node<'a>)> {
    let mut current = node;
    for _ in 0..10 {
        let parent = bounded_parent(current)?;
        match parent.kind() {
            "parenthesized_type" | "type_annotation" | "readonly_type" => current = parent,
            "union_type" => {
                ts_single_non_nullish_union_member(parent, source)?;
                current = parent;
            }
            "generic_type" => {
                let head = parent
                    .child_by_field_name("name")
                    .or_else(|| parent.named_child(0))?;
                if head.id() != current.id() || get_node_text(head, source) == "Readonly" {
                    return None;
                }
                current = parent;
            }
            "type_arguments" => {
                let owner = bounded_parent(parent)?;
                if owner.kind() == "generic_type" {
                    let head = owner
                        .child_by_field_name("name")
                        .or_else(|| owner.named_child(0))?;
                    if get_node_text(head, source) != "Readonly" || parent.named_child_count() != 1
                    {
                        return None;
                    }
                    current = owner;
                } else if owner.kind() == "call_expression"
                    && parent.named_child_count() == 1
                    && is_svelte_typed_rune_call(owner, source)
                {
                    current = owner;
                    // Peel outer parentheses around `$state<T>(...)`.
                    for _ in 0..4 {
                        if let Some(p) = bounded_parent(current)
                            .filter(|p| p.kind() == "parenthesized_expression")
                        {
                            current = p;
                        } else {
                            break;
                        }
                    }
                } else {
                    return None;
                }
            }
            "variable_declarator"
            | "required_parameter"
            | "optional_parameter"
            | "typed_parameter"
            | "public_field_definition"
            | "field_definition" => return Some((parent, current)),
            _ => return None,
        }
    }
    None
}

/// The local variable a TypeScript `variable_declarator` type annotation types:
/// `const x: Service = ...`, `let x: Service | null = null`,
/// `const x: Readonly<Service> = ...`, `const m: Map<K, V> = ...`,
/// or a Svelte 5 rune call generic type argument when no explicit `: Type`
/// annotation is present (`let x = $state<Service>(...)`,
/// `let x = $state.raw<Service>(...)`, `const x = $derived<Service>(...)`).
pub(super) fn ts_var_bound_from_type(node: Node, source: &str) -> Option<String> {
    let (parent, type_child) = ts_climb_type_annotation(node, source)?;
    if parent.kind() != "variable_declarator" || js_node_in_anonymous_callable(parent, source) {
        return None;
    }
    let from_explicit_type = parent
        .child_by_field_name("type")
        .is_some_and(|ty| ty.id() == type_child.id());
    let from_rune_value = parent.child_by_field_name("type").is_none()
        && parent
            .child_by_field_name("value")
            .is_some_and(|val| val.id() == type_child.id());
    if !from_explicit_type && !from_rune_value {
        return None;
    }
    let name_node = parent
        .child_by_field_name("name")
        .filter(|n| n.kind() == "identifier")?;
    let name = get_node_text(name_node, source);
    is_user_ident(&name).then_some(name)
}

/// Whether `node` is a Svelte 5 typed rune call (`$state<T>(...)`,
/// `$state.raw<T>(...)`, `$derived<T>(...)`).
fn is_svelte_typed_rune_call(node: Node, source: &str) -> bool {
    if node.kind() != "call_expression" {
        return false;
    }
    let Some(func) = node.child_by_field_name("function") else {
        return false;
    };
    match func.kind() {
        "identifier" => matches!(get_node_text(func, source).as_str(), "$state" | "$derived"),
        "member_expression" => {
            let obj = func
                .child_by_field_name("object")
                .filter(|n| n.kind() == "identifier")
                .map(|n| get_node_text(n, source));
            let prop = func
                .child_by_field_name("property")
                .map(|n| get_node_text(n, source));
            obj.as_deref() == Some("$state") && prop.as_deref() == Some("raw")
        }
        _ => false,
    }
}

/// Whether `node` is a transparent Svelte 5 rune wrapper call (`$state(...)`,
/// `$state.raw(...)`, `$derived(...)`, `untrack(...)`) whose runtime value is
/// its inner argument rather than the wrapper itself.
pub(super) fn is_transparent_svelte_rune_call(node: Node, source: &str) -> bool {
    if is_svelte_typed_rune_call(node, source) {
        return true;
    }
    if node.kind() != "call_expression" {
        return false;
    }
    node.child_by_field_name("function")
        .filter(|f| f.kind() == "identifier")
        .is_some_and(|f| get_node_text(f, source) == "untrack")
}

/// Whether an initializer shape names a transparent Svelte 5 rune wrapper.
fn is_transparent_svelte_rune_shape(shape: &str) -> bool {
    matches!(shape, "$state" | "$state.raw" | "$derived" | "untrack")
}

/// The single generic type argument of `$state<T>(...)`, `$state.raw<T>(...)`,
/// or `$derived<T>(...)`, peeling outer parentheses.
pub(super) fn ts_svelte_rune_type_arg<'a>(mut node: Node<'a>, source: &str) -> Option<Node<'a>> {
    for _ in 0..4 {
        if node.kind() == "parenthesized_expression" {
            node = node.named_child(0)?;
        } else {
            break;
        }
    }
    if !is_svelte_typed_rune_call(node, source) {
        return None;
    }
    let type_args = node.child_by_field_name("type_arguments")?;
    if type_args.named_child_count() != 1 {
        return None;
    }
    type_args.named_child(0)
}

/// Peel transparent Svelte 5 rune calls (`$state(...)`, `$state.raw(...)`,
/// `$derived(...)`, `untrack(...)`) and parentheses to reach the inner value
/// expression.
pub(super) fn ts_unwrap_transparent_svelte_rune_value<'a>(
    mut node: Node<'a>,
    source: &str,
) -> Node<'a> {
    for _ in 0..6 {
        if node.kind() == "parenthesized_expression" {
            if let Some(inner) = node.named_child(0) {
                node = inner;
                continue;
            }
            break;
        }
        if is_transparent_svelte_rune_call(node, source) {
            if let Some(arg) = node
                .child_by_field_name("arguments")
                .filter(|args| args.named_child_count() == 1)
                .and_then(|args| args.named_child(0))
            {
                node = arg;
                continue;
            }
        }
        break;
    }
    node
}

/// Extract a single nominal or generic-head type name from a TypeScript type
/// node (`TabState`, `TabState | null`, `Readonly<TabState>`, `Map<K, V>`),
/// matching `ts_climb_type_annotation`'s admissibility rules.
fn ts_admissible_binding_type_name(mut node: Node, source: &str) -> Option<String> {
    for _ in 0..8 {
        match node.kind() {
            "type_annotation" | "parenthesized_type" | "readonly_type" => {
                node = node.named_child(0)?;
            }
            "union_type" => {
                node = ts_single_non_nullish_union_member(node, source)?;
            }
            "generic_type" => {
                let head = node
                    .child_by_field_name("name")
                    .or_else(|| node.named_child(0))?;
                let head_name = get_node_text(head, source);
                if head_name == "Readonly" {
                    let args = node.child_by_field_name("type_arguments")?;
                    if args.named_child_count() != 1 {
                        return None;
                    }
                    node = args.named_child(0)?;
                    continue;
                }
                return (head.kind() == "type_identifier" && is_user_ident(&head_name))
                    .then_some(head_name);
            }
            "type_identifier" => {
                let name = get_node_text(node, source);
                return is_user_ident(&name).then_some(name);
            }
            _ => return None,
        }
    }
    None
}

/// Collect property signature type nodes from a TypeScript type expression
/// (`object_type`, same-file `interface_declaration` / `type_alias_declaration`,
/// `intersection_type`, `Readonly<...>`), with cycle and depth guards.
fn collect_ts_object_property_types<'a>(
    mut node: Node<'a>,
    source: &str,
    same_file_interfaces: &HashMap<String, Node<'a>>,
    same_file_type_aliases: &HashMap<String, Node<'a>>,
    visited: &mut HashSet<String>,
    depth: usize,
    out: &mut HashMap<String, Node<'a>>,
) {
    if depth >= 6 || walk_deadline_passed() {
        return;
    }
    for _ in 0..6 {
        match node.kind() {
            "type_annotation" | "parenthesized_type" | "readonly_type" => {
                let Some(inner) = node.named_child(0) else {
                    return;
                };
                node = inner;
            }
            "generic_type" => {
                let Some(head) = node
                    .child_by_field_name("name")
                    .or_else(|| node.named_child(0))
                else {
                    return;
                };
                if get_node_text(head, source) == "Readonly" {
                    let Some(inner) = node
                        .child_by_field_name("type_arguments")
                        .filter(|a| a.named_child_count() == 1)
                        .and_then(|a| a.named_child(0))
                    else {
                        return;
                    };
                    node = inner;
                } else {
                    break;
                }
            }
            _ => break,
        }
    }
    match node.kind() {
        "object_type" | "interface_body" => {
            let mut cursor = node.walk();
            for member in node.named_children(&mut cursor) {
                if member.kind() != "property_signature" {
                    continue;
                }
                let Some(prop_name_node) = member.child_by_field_name("name") else {
                    continue;
                };
                let Some(prop_ty_node) = member.child_by_field_name("type") else {
                    continue;
                };
                let raw_name = get_node_text(prop_name_node, source);
                let prop_name = raw_name.trim().trim_matches(|c| c == '"' || c == '\'');
                if !prop_name.is_empty() {
                    out.entry(prop_name.to_string()).or_insert(prop_ty_node);
                }
            }
        }
        "intersection_type" => {
            let mut cursor = node.walk();
            for member in node.named_children(&mut cursor) {
                collect_ts_object_property_types(
                    member,
                    source,
                    same_file_interfaces,
                    same_file_type_aliases,
                    visited,
                    depth + 1,
                    out,
                );
            }
        }
        "type_identifier" => {
            let name = get_node_text(node, source);
            if name.is_empty() || !visited.insert(name.clone()) {
                return;
            }
            if let Some(&iface) = same_file_interfaces.get(&name) {
                if let Some(body) = iface.child_by_field_name("body") {
                    collect_ts_object_property_types(
                        body,
                        source,
                        same_file_interfaces,
                        same_file_type_aliases,
                        visited,
                        depth + 1,
                        out,
                    );
                }
                let mut cursor = iface.walk();
                for child in iface.named_children(&mut cursor) {
                    if child.kind() == "extends_type_clause" {
                        let mut ext_cur = child.walk();
                        for base in child.named_children(&mut ext_cur) {
                            let base_ident = if base.kind() == "generic_type" {
                                base.child_by_field_name("name")
                                    .or_else(|| base.named_child(0))
                            } else {
                                Some(base)
                            };
                            if let Some(base_ident) = base_ident {
                                collect_ts_object_property_types(
                                    base_ident,
                                    source,
                                    same_file_interfaces,
                                    same_file_type_aliases,
                                    visited,
                                    depth + 1,
                                    out,
                                );
                            }
                        }
                    }
                }
            } else if let Some(&alias) = same_file_type_aliases.get(&name) {
                if let Some(val) = alias.child_by_field_name("value") {
                    collect_ts_object_property_types(
                        val,
                        source,
                        same_file_interfaces,
                        same_file_type_aliases,
                        visited,
                        depth + 1,
                        out,
                    );
                }
            }
            visited.remove(&name);
        }
        _ => {}
    }
}

/// Extract general property types from typed Svelte 5 `$props()` object
/// destructuring (`let { a, b }: Props = $props()` and
/// `let { a, b }: { a: A; b: B } = $props()`), emitting `ReferenceKind::Type`
/// references with `assigned_to`, `JS_BUILTIN_SLOT`, and `JS_ELEMENT_SLOT`.
pub(super) fn collect_svelte_props_type_refs(
    root: Node,
    source: &str,
    file_symbol_name: &str,
    references: &mut Vec<ExtractedReference>,
) {
    if !source.contains("$props") {
        return;
    }
    let mut same_file_interfaces: HashMap<String, Node> = HashMap::new();
    let mut same_file_type_aliases: HashMap<String, Node> = HashMap::new();
    let mut props_decls: Vec<(Node, Node, Node)> = Vec::new();

    let mut stack = vec![root];
    let mut cursor = root.walk();
    let mut steps = 0usize;
    while let Some(node) = stack.pop() {
        steps += 1;
        if steps.is_multiple_of(4096) && walk_deadline_passed() {
            return;
        }
        match node.kind() {
            "interface_declaration" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = get_node_text(name_node, source);
                    if !name.is_empty() {
                        same_file_interfaces.entry(name).or_insert(node);
                    }
                }
            }
            "type_alias_declaration" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = get_node_text(name_node, source);
                    if !name.is_empty() {
                        same_file_type_aliases.entry(name).or_insert(node);
                    }
                }
            }
            "variable_declarator" if !js_node_in_anonymous_callable(node, source) => {
                if let (Some(pat), Some(ty), Some(mut val)) = (
                    node.child_by_field_name("name")
                        .filter(|n| n.kind() == "object_pattern"),
                    node.child_by_field_name("type"),
                    node.child_by_field_name("value"),
                ) {
                    for _ in 0..4 {
                        if val.kind() == "parenthesized_expression" {
                            if let Some(inner) = val.named_child(0) {
                                val = inner;
                                continue;
                            }
                        }
                        break;
                    }
                    let is_props_call = val.kind() == "call_expression"
                        && val
                            .child_by_field_name("function")
                            .filter(|f| f.kind() == "identifier")
                            .is_some_and(|f| get_node_text(f, source) == "$props");
                    if is_props_call {
                        props_decls.push((node, pat, ty));
                    }
                }
            }
            _ => {}
        }
        push_named_children(node, &mut cursor, &mut stack);
    }

    for (decl_node, pattern, type_ann) in props_decls {
        if walk_deadline_passed() {
            return;
        }
        let mut prop_types: HashMap<String, Node> = HashMap::new();
        let mut visited: HashSet<String> = HashSet::new();
        collect_ts_object_property_types(
            type_ann,
            source,
            &same_file_interfaces,
            &same_file_type_aliases,
            &mut visited,
            0,
            &mut prop_types,
        );
        if prop_types.is_empty() {
            continue;
        }
        let mut pcursor = pattern.walk();
        for child in pattern.named_children(&mut pcursor) {
            let (prop_key, local_name) = match child.kind() {
                "shorthand_property_identifier_pattern" => {
                    let name = get_node_text(child, source).trim().to_string();
                    (name.clone(), name)
                }
                "object_assignment_pattern" => {
                    let Some(left) = child
                        .child_by_field_name("left")
                        .filter(|n| n.kind() == "shorthand_property_identifier_pattern")
                    else {
                        continue;
                    };
                    let name = get_node_text(left, source).trim().to_string();
                    (name.clone(), name)
                }
                "pair_pattern" => {
                    let (Some(key), Some(val)) = (
                        child.child_by_field_name("key"),
                        child.child_by_field_name("value"),
                    ) else {
                        continue;
                    };
                    let key_name = get_node_text(key, source)
                        .trim()
                        .trim_matches(|c| c == '"' || c == '\'')
                        .to_string();
                    let local = if val.kind() == "identifier" {
                        get_node_text(val, source).trim().to_string()
                    } else if val.kind() == "assignment_pattern" {
                        val.child_by_field_name("left")
                            .filter(|n| n.kind() == "identifier")
                            .map(|n| get_node_text(n, source).trim().to_string())
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                    (key_name, local)
                }
                _ => continue,
            };
            if local_name.is_empty() || !is_user_ident(&local_name) {
                continue;
            }
            let Some(&prop_ty_node) = prop_types.get(&prop_key) else {
                continue;
            };
            if let Some(builtin) = ts_type_annotation_builtin_name(prop_ty_node, source) {
                references.push(extracted_reference(
                    decl_node,
                    source,
                    file_symbol_name,
                    builtin.to_string(),
                    ReferenceKind::Type,
                    Some(format!("{local_name}{}", crate::model::JS_BUILTIN_SLOT)),
                ));
            }
            if let Some(elem_type) = ts_type_annotation_collection_element(prop_ty_node, source) {
                references.push(extracted_reference(
                    decl_node,
                    source,
                    file_symbol_name,
                    elem_type,
                    ReferenceKind::Type,
                    Some(format!("{local_name}{}", crate::model::JS_ELEMENT_SLOT)),
                ));
            }
            if let Some(type_name) = ts_admissible_binding_type_name(prop_ty_node, source) {
                references.push(extracted_reference(
                    decl_node,
                    source,
                    file_symbol_name,
                    type_name,
                    ReferenceKind::Type,
                    Some(local_name),
                ));
            }
        }
    }
}

/// Whether `node` sits directly inside an anonymous JS/TS callable
/// (`arrow_function`, `function_expression`, `generator_function`) that has no
/// emitted callable symbol of its own (`callable_binding_name` is `None`).
/// Emitting a lexical binding for such a node would attribute it to the outer
/// enclosing named function and collide with outer parameters or locals.
pub(super) fn js_node_in_anonymous_callable(node: Node, source: &str) -> bool {
    let mut current = node;
    for _ in 0..64 {
        let Some(parent) = bounded_parent(current) else {
            return false;
        };
        if matches!(
            parent.kind(),
            "arrow_function"
                | "function_expression"
                | "generator_function"
                | "function_declaration"
                | "method_definition"
                | "generator_function_declaration"
        ) {
            return callable_binding_name(parent, source).is_none();
        }
        current = parent;
    }
    false
}

/// The parameter a TypeScript/JavaScript type annotation types.
pub(super) fn ts_parameter_bound_from_type(node: Node, source: &str) -> Option<String> {
    let (parent, type_child) = ts_climb_type_annotation(node, source)?;
    if !matches!(
        parent.kind(),
        "required_parameter" | "optional_parameter" | "typed_parameter"
    ) || js_node_in_anonymous_callable(parent, source)
    {
        return None;
    }
    if let Some(ty) = parent.child_by_field_name("type") {
        if ty.id() != type_child.id() {
            return None;
        }
    }
    ts_parameter_binding_name(parent, source)
}

/// Extract the simple identifier name of a TypeScript parameter node
/// (`required_parameter`, `optional_parameter`, `typed_parameter`), unwrapping
/// `rest_pattern` (`...args: string[]`).
pub(super) fn ts_parameter_binding_name(param: Node, source: &str) -> Option<String> {
    let pattern = param
        .child_by_field_name("pattern")
        .or_else(|| param.child_by_field_name("name"))?;
    let pattern = if pattern.kind() == "rest_pattern" {
        pattern.named_child(0)?
    } else {
        pattern
    };
    if pattern.kind() == "identifier" {
        let name = get_node_text(pattern, source);
        is_user_ident(&name).then_some(name)
    } else {
        simple_binding_name(pattern, source)
    }
}

/// The class field (`this.<field>`) a TypeScript `public_field_definition` or
/// `field_definition` type annotation types (e.g. `private openApprovals: ReadonlyMap<...>`).
pub(super) fn ts_field_bound_from_type(node: Node, source: &str) -> Option<String> {
    let (parent, type_child) = ts_climb_type_annotation(node, source)?;
    if !matches!(
        parent.kind(),
        "public_field_definition" | "field_definition"
    ) || js_field_is_static(parent, source)
    {
        return None;
    }
    if !parent
        .child_by_field_name("type")
        .is_some_and(|ty| ty.id() == type_child.id())
    {
        return None;
    }
    let name_node = parent
        .child_by_field_name("name")
        .or_else(|| parent.child_by_field_name("property"))
        .filter(|n| is_js_property_ident_kind(n.kind()))?;
    let field_name = get_node_text(name_node, source);
    is_js_property_ident(&field_name).then(|| format!("this.{field_name}"))
}

/// Builtin type name (`Array`, `string`, `number`, `boolean`, `bigint`, `symbol`)
/// for a TypeScript `type_annotation` whose outermost admissible type is an
/// `array_type` (`T[]`, `readonly T[]`) or `predefined_type` (including nullable
/// single-type unions `string | null`, `T[] | undefined`).
pub(super) fn ts_type_annotation_builtin_name(
    mut node: Node,
    source: &str,
) -> Option<&'static str> {
    for _ in 0..8 {
        match node.kind() {
            "type_annotation" | "parenthesized_type" | "readonly_type" => {
                node = node.named_child(0)?;
            }
            "union_type" => {
                node = ts_single_non_nullish_union_member(node, source)?;
            }
            "array_type" => return Some("Array"),
            "predefined_type" => {
                return match get_node_text(node, source).trim() {
                    "string" => Some("string"),
                    "number" => Some("number"),
                    "boolean" => Some("boolean"),
                    "bigint" => Some("bigint"),
                    "symbol" => Some("symbol"),
                    _ => None,
                };
            }
            _ => return None,
        }
    }
    None
}

/// Builtin type name for a JS/TS literal initializer expression:
/// `[]` -> `"Array"`, string / template literal -> `"string"`, `/.../` -> `"RegExp"`.
pub(super) fn js_literal_initializer_type(mut node: Node) -> Option<&'static str> {
    for _ in 0..4 {
        if node.kind() == "parenthesized_expression" {
            node = node.named_child(0)?;
        } else {
            break;
        }
    }
    match node.kind() {
        "array" => Some("Array"),
        "string" | "template_string" => Some("string"),
        "regex" => Some("RegExp"),
        _ => None,
    }
}

/// Whether `name` is a JS/TS primitive, special type, or builtin container/utility
/// type that must not be emitted as a nominal collection element type.
fn ts_is_non_nominal_element_type(name: &str) -> bool {
    matches!(
        name,
        "any"
            | "unknown"
            | "never"
            | "void"
            | "null"
            | "undefined"
            | "object"
            | "string"
            | "number"
            | "boolean"
            | "bigint"
            | "symbol"
            | "Array"
            | "ReadonlyArray"
            | "Set"
            | "ReadonlySet"
            | "Map"
            | "ReadonlyMap"
            | "WeakMap"
            | "WeakSet"
            | "Record"
            | "Promise"
            | "Function"
            | "Object"
            | "Date"
            | "RegExp"
            | "Error"
            | "Readonly"
            | "Partial"
            | "Required"
            | "Pick"
            | "Omit"
            | "Exclude"
            | "Extract"
            | "NonNullable"
            | "ReturnType"
            | "Parameters"
            | "InstanceType"
    )
}

/// Whether `name` is declared as a generic type parameter (`<T>`) on any
/// enclosing TypeScript function, method, class, interface, or type alias.
fn ts_is_enclosing_type_parameter(node: Node, source: &str, name: &str) -> bool {
    let mut current = Some(node);
    for _ in 0..64 {
        let Some(cur) = current else {
            break;
        };
        if let Some(params) = cur.child_by_field_name("type_parameters") {
            let mut cursor = params.walk();
            for child in params.named_children(&mut cursor) {
                if child.kind() == "type_parameter" {
                    let param_name = child
                        .child_by_field_name("name")
                        .or_else(|| child.named_child(0));
                    if let Some(param_name) = param_name {
                        if get_node_text(param_name, source).trim() == name {
                            return true;
                        }
                    }
                }
            }
        }
        current = bounded_parent(cur);
    }
    false
}

/// Whether `name` is declared as a generic type parameter (`<T>`) on any
/// enclosing Rust item (`function_item`, `function_signature_item`, `impl_item`,
/// `struct_item`, `enum_item`, `union_item`, `trait_item`, or `type_item`).
pub(crate) fn rust_is_enclosing_type_parameter(node: Node, source: &str, name: &str) -> bool {
    let mut current = Some(node);
    for _ in 0..64 {
        let Some(cur) = current else {
            break;
        };
        if matches!(
            cur.kind(),
            "function_item"
                | "function_signature_item"
                | "impl_item"
                | "struct_item"
                | "enum_item"
                | "union_item"
                | "trait_item"
                | "type_item"
        ) {
            let params = cur.child_by_field_name("type_parameters").or_else(|| {
                let mut cursor = cur.walk();
                let found = cur
                    .named_children(&mut cursor)
                    .find(|child| child.kind() == "type_parameters");
                found
            });
            if let Some(params) = params {
                let mut cursor = params.walk();
                for param in params.named_children(&mut cursor) {
                    let param_name = match param.kind() {
                        "type_identifier" => Some(get_node_text(param, source)),
                        "constrained_type_parameter" => get_child_text(param, "left", source),
                        "type_parameter" | "optional_type_parameter" => {
                            get_child_text(param, "name", source)
                        }
                        _ => None,
                    };
                    if param_name.as_deref().map(str::trim) == Some(name) {
                        return true;
                    }
                }
            }
        }
        current = bounded_parent(cur);
    }
    false
}

/// Extract a single nominal `type_identifier` from an element type node,
/// peeling parentheses, `readonly`, `Readonly<T>`, and single-non-nullish
/// unions (`T | null`). Fails closed on multi-type unions, tuples,
/// intersections, inline object types, primitives, `any`/`unknown`, nested
/// arrays, and enclosing generic type parameters.
fn ts_unwrap_nominal_element_type(mut node: Node, source: &str) -> Option<String> {
    for _ in 0..8 {
        match node.kind() {
            "parenthesized_type" | "readonly_type" => {
                node = node.named_child(0)?;
            }
            "union_type" => {
                node = ts_single_non_nullish_union_member(node, source)?;
            }
            "generic_type" => {
                let head = node
                    .child_by_field_name("name")
                    .or_else(|| node.named_child(0))?;
                if get_node_text(head, source) != "Readonly" {
                    return None;
                }
                let args = node.child_by_field_name("type_arguments")?;
                if args.named_child_count() != 1 {
                    return None;
                }
                node = args.named_child(0)?;
            }
            "type_identifier" => {
                let name = get_node_text(node, source);
                if !is_user_ident(&name)
                    || ts_is_non_nominal_element_type(&name)
                    || ts_is_enclosing_type_parameter(node, source, &name)
                {
                    return None;
                }
                return Some(name);
            }
            _ => return None,
        }
    }
    None
}

/// Explicit nominal element type `T` from a TypeScript collection annotation:
/// `T[]`, `readonly T[]`, `Array<T>`, `ReadonlyArray<T>`, `Set<T>`,
/// `ReadonlySet<T>`, and nullable single-type forms like `T[] | null`.
pub(super) fn ts_type_annotation_collection_element(
    mut node: Node,
    source: &str,
) -> Option<String> {
    for _ in 0..8 {
        match node.kind() {
            "type_annotation" | "parenthesized_type" | "readonly_type" => {
                node = node.named_child(0)?;
            }
            "union_type" => {
                node = ts_single_non_nullish_union_member(node, source)?;
            }
            "array_type" => {
                let elem = node.named_child(0)?;
                return ts_unwrap_nominal_element_type(elem, source);
            }
            "generic_type" => {
                let head = node
                    .child_by_field_name("name")
                    .or_else(|| node.named_child(0))?;
                let head_name = get_node_text(head, source);
                if !matches!(
                    head_name.as_str(),
                    "Array" | "ReadonlyArray" | "Set" | "ReadonlySet"
                ) {
                    return None;
                }
                let args = node.child_by_field_name("type_arguments")?;
                if args.named_child_count() != 1 {
                    return None;
                }
                let elem = args.named_child(0)?;
                return ts_unwrap_nominal_element_type(elem, source);
            }
            _ => return None,
        }
    }
    None
}

/// Explicit nominal element type `T` from `new Set<T>()` or `new Array<T>()`.
pub(super) fn ts_new_collection_element(mut node: Node, source: &str) -> Option<String> {
    for _ in 0..4 {
        if node.kind() == "parenthesized_expression" {
            node = node.named_child(0)?;
        } else {
            break;
        }
    }
    if node.kind() != "new_expression" {
        return None;
    }
    let ctor = node.child_by_field_name("constructor")?;
    if ctor.kind() != "identifier" {
        return None;
    }
    let ctor_name = get_node_text(ctor, source);
    if !matches!(ctor_name.as_str(), "Set" | "Array") {
        return None;
    }
    let args = node.child_by_field_name("type_arguments")?;
    if args.named_child_count() != 1 {
        return None;
    }
    let elem = args.named_child(0)?;
    ts_unwrap_nominal_element_type(elem, source)
}

/// Extract the collection receiver name (`nodes`, `this.nodes` or `model.nodes`) from a JS/TS
/// collection expression, unwrapping parentheses, non-null assertions,
/// single-spread copies (`[...nodes]`), and element-preserving array methods
/// (`.filter`, `.slice`, `.sort`, `.reverse`, `.toSorted`, `.toReversed`).
fn js_collection_receiver_name(mut node: Node, source: &str) -> Option<String> {
    for _ in 0..6 {
        match node.kind() {
            "parenthesized_expression" | "non_null_expression" => {
                node = node.named_child(0)?;
            }
            "array" if node.named_child_count() == 1 => {
                let only = node.named_child(0)?;
                if only.kind() == "spread_element" {
                    node = only.named_child(0)?;
                } else {
                    return None;
                }
            }
            "call_expression" => {
                let func = node.child_by_field_name("function")?;
                if func.kind() != "member_expression" {
                    return None;
                }
                let prop = func.child_by_field_name("property")?;
                let method = get_node_text(prop, source);
                if matches!(
                    method.as_str(),
                    "filter" | "slice" | "sort" | "reverse" | "toSorted" | "toReversed"
                ) {
                    node = func.child_by_field_name("object")?;
                } else {
                    return None;
                }
            }
            _ => break,
        }
    }
    match node.kind() {
        "identifier" => {
            let name = get_node_text(node, source);
            is_user_ident(&name).then_some(name)
        }
        "member_expression" => {
            let obj = node.child_by_field_name("object")?;
            let prop = node.child_by_field_name("property")?;
            if !is_js_property_ident_kind(prop.kind()) {
                return None;
            }
            let field = get_node_text(prop, source);
            let owner = match obj.kind() {
                "this" => "this".to_string(),
                // `model.nodes`: a field of whatever `model` is declared as,
                // which the resolver reads across files. One level only.
                "identifier" => {
                    let name = get_node_text(obj, source);
                    is_user_ident(&name).then_some(name)?
                }
                _ => return None,
            };
            is_js_property_ident(&field).then(|| format!("{owner}.{field}"))
        }
        _ => None,
    }
}

/// Whether `pattern` (identifier or destructuring pattern) binds `name`.
fn js_pattern_binds_name(pattern: Node, source: &str, name: &str) -> bool {
    if pattern.kind() == "identifier" {
        return get_node_text(pattern, source) == name;
    }
    js_pattern_bound_names(pattern, source)
        .iter()
        .any(|bound| bound == name)
}

/// Lazily cached index of direct `variable_declarator`s per JS/TS block node,
/// keyed by `(block_id -> (bound_name -> [(decl_end_byte, declarator_node)]))`
/// in source order so repeated lookups across thousands of sites stay linear.
#[derive(Default)]
struct JsBlockIndex<'tree> {
    blocks: HashMap<u64, HashMap<String, Vec<(usize, Node<'tree>)>>>,
}

impl<'tree> JsBlockIndex<'tree> {
    fn last_preceding_declarator(
        &mut self,
        block: Node<'tree>,
        before_byte: usize,
        source: &str,
        name: &str,
    ) -> Option<Node<'tree>> {
        let entry = self.blocks.entry(block.id()).or_insert_with(|| {
            let mut map: HashMap<String, Vec<(usize, Node<'tree>)>> = HashMap::new();
            let mut cursor = block.walk();
            for stmt in block.named_children(&mut cursor) {
                let decl_node = if stmt.kind() == "export_statement" {
                    stmt.child_by_field_name("declaration").unwrap_or(stmt)
                } else {
                    stmt
                };
                if !matches!(
                    decl_node.kind(),
                    "lexical_declaration" | "variable_declaration"
                ) {
                    continue;
                }
                let mut d_cur = decl_node.walk();
                for child in decl_node.named_children(&mut d_cur) {
                    if child.kind() != "variable_declarator" {
                        continue;
                    }
                    let Some(target) = child.child_by_field_name("name") else {
                        continue;
                    };
                    if target.kind() == "identifier" {
                        map.entry(get_node_text(target, source))
                            .or_default()
                            .push((child.end_byte(), child));
                    } else {
                        for bound in js_pattern_bound_names(target, source) {
                            map.entry(bound)
                                .or_default()
                                .push((child.end_byte(), child));
                        }
                    }
                }
            }
            map
        });
        let list = entry.get(name)?;
        let idx = list.partition_point(|(end_byte, _)| *end_byte <= before_byte);
        idx.checked_sub(1).map(|i| list[i].1)
    }
}

/// Inspect a JS/TS callable's parameters for `name`, returning
/// `(param_index, has_type_annotation, is_simple_identifier, param_node)`.
fn js_callable_param_info<'a>(
    callable: Node<'a>,
    source: &str,
    name: &str,
) -> Option<(usize, bool, bool, Node<'a>)> {
    if let Some(single) = callable.child_by_field_name("parameter") {
        if single.kind() == "identifier" && get_node_text(single, source) == name {
            return Some((0, false, true, single));
        }
    }
    let params = callable.child_by_field_name("parameters")?;
    let mut cursor = params.walk();
    let mut idx = 0usize;
    for child in params.named_children(&mut cursor) {
        match child.kind() {
            "identifier" => {
                if get_node_text(child, source) == name {
                    return Some((idx, false, true, child));
                }
                idx += 1;
            }
            "required_parameter" | "optional_parameter" | "typed_parameter" => {
                let pattern = child
                    .child_by_field_name("pattern")
                    .or_else(|| child.child_by_field_name("name"));
                if let Some(pat) = pattern {
                    if js_pattern_binds_name(pat, source, name) {
                        let has_type = child.child_by_field_name("type").is_some();
                        let is_simple = pat.kind() == "identifier";
                        return Some((idx, has_type, is_simple, child));
                    }
                }
                idx += 1;
            }
            "rest_pattern" | "assignment_pattern" | "object_pattern" | "array_pattern" => {
                if js_pattern_binds_name(child, source, name) {
                    return Some((idx, false, false, child));
                }
                idx += 1;
            }
            _ => {}
        }
    }
    None
}

/// Whether `for_in_statement` is a `for..of` loop (not `for..in`).
fn js_for_in_is_of(for_node: Node) -> bool {
    for i in 0..for_node.child_count() {
        if let Some(child) = for_node.child(u32::try_from(i).unwrap_or(u32::MAX)) {
            if !child.is_named() {
                if child.kind() == "of" {
                    return true;
                }
                if child.kind() == "in" {
                    return false;
                }
            }
        }
    }
    false
}

/// Verify that `coll` (a bare identifier referenced at `binder`) is not lexically
/// shadowed by an untyped/non-collection local or parameter, nor declared only
/// inside an anonymous callable whose bindings are not indexed in the outer scope.
///
/// For a field of a name (`model.nodes`) the question is asked of `model`, and
/// the binding that answers has to state a type of its own: the resolver types
/// `model` by name within the function, so one bound by a loop, by a callback or
/// to a value nobody annotated would be read as an outer namesake.
fn js_ts_collection_binding_valid_at<'tree>(
    binder: Node<'tree>,
    source: &str,
    coll: &str,
    js_blocks: &mut JsBlockIndex<'tree>,
) -> bool {
    if coll.starts_with("this.") {
        return true;
    }
    let (coll, of_field) = match coll.split_once('.') {
        Some((root, _)) => (root, true),
        None => (coll, false),
    };
    let mut current = bounded_parent(binder);
    for _ in 0..64 {
        let Some(node) = current else {
            break;
        };
        match node.kind() {
            "for_in_statement" => {
                if let (Some(left), Some(body)) = (
                    node.child_by_field_name("left"),
                    node.child_by_field_name("body"),
                ) {
                    if body.start_byte() <= binder.start_byte()
                        && binder.end_byte() <= body.end_byte()
                        && js_pattern_binds_name(left, source, coll)
                    {
                        return false;
                    }
                }
            }
            "statement_block" | "program" | "switch_case" | "switch_default" => {
                if let Some(decl) =
                    js_blocks.last_preceding_declarator(node, binder.start_byte(), source, coll)
                {
                    if js_node_in_anonymous_callable(decl, source) {
                        return false;
                    }
                    if of_field {
                        return decl.child_by_field_name("type").is_some()
                            || decl
                                .child_by_field_name("value")
                                .is_some_and(|value| value.kind() == "new_expression");
                    }
                    let has_elem = decl
                        .child_by_field_name("type")
                        .and_then(|ty| ts_type_annotation_collection_element(ty, source))
                        .is_some()
                        || decl
                            .child_by_field_name("value")
                            .and_then(|val| ts_new_collection_element(val, source))
                            .is_some();
                    return has_elem;
                }
            }
            "arrow_function"
            | "function_expression"
            | "function_declaration"
            | "method_definition"
            | "generator_function"
            | "generator_function_declaration" => {
                if let Some((_, _, is_simple, param_node)) =
                    js_callable_param_info(node, source, coll)
                {
                    if !is_simple || callable_binding_name(node, source).is_none() {
                        return false;
                    }
                    if of_field {
                        return param_node.child_by_field_name("type").is_some();
                    }
                    return param_node
                        .child_by_field_name("type")
                        .and_then(|ty| ts_type_annotation_collection_element(ty, source))
                        .is_some();
                }
            }
            _ => {}
        }
        current = bounded_parent(node);
    }
    // Nothing here declares it. A field of such a name (`process.argv`) has no type
    // to read.
    !of_field
}

/// If `callable` is an anonymous callback passed as the first argument to a
/// standard array/set iteration call (`coll.map(...)`, `coll.filter(...)`,
/// `coll.forEach(...)`, `coll.find(...)`, `coll.some(...)`, `coll.every(...)`,
/// `coll.flatMap(...)`, or `coll.sort(...)`), return `(call_expr, coll_name)`
/// when `param_idx` is an element parameter of that method.
fn js_callback_collection_source<'a>(
    callable: Node<'a>,
    param_idx: usize,
    source: &str,
) -> Option<(Node<'a>, String)> {
    let mut arg_node = callable;
    for _ in 0..4 {
        let parent = bounded_parent(arg_node)?;
        if parent.kind() == "parenthesized_expression" {
            arg_node = parent;
        } else {
            break;
        }
    }
    let args = bounded_parent(arg_node)?;
    if args.kind() != "arguments" {
        return None;
    }
    if args.named_child(0)?.id() != arg_node.id() {
        return None;
    }
    let call_expr = bounded_parent(args)?;
    if call_expr.kind() != "call_expression" {
        return None;
    }
    let func = call_expr.child_by_field_name("function")?;
    if func.kind() != "member_expression" {
        return None;
    }
    let prop = func.child_by_field_name("property")?;
    let method = get_node_text(prop, source);
    let admissible = match method.as_str() {
        "map" | "filter" | "forEach" | "find" | "some" | "every" | "flatMap" => param_idx == 0,
        "sort" => param_idx == 0 || param_idx == 1,
        _ => false,
    };
    if !admissible {
        return None;
    }
    let object = func.child_by_field_name("object")?;
    let coll = js_collection_receiver_name(object, source)?;
    Some((call_expr, coll))
}

/// Resolve the collection receiver name (`nodes` or `this.nodes`) whose element
/// type flows into `name` at `use_node` in JS/TS/Svelte, respecting lexical
/// shadowing across nested blocks and callables.
fn js_ts_element_of_at<'tree>(
    use_node: Node<'tree>,
    stop_scope: Option<Node<'tree>>,
    source: &str,
    name: &str,
    js_blocks: &mut JsBlockIndex<'tree>,
) -> Option<String> {
    let mut current = bounded_parent(use_node);
    for _ in 0..64 {
        let Some(node) = current else {
            break;
        };
        match node.kind() {
            "for_in_statement" => {
                if let (Some(left), Some(body)) = (
                    node.child_by_field_name("left"),
                    node.child_by_field_name("body"),
                ) {
                    if body.start_byte() <= use_node.start_byte()
                        && use_node.end_byte() <= body.end_byte()
                        && js_pattern_binds_name(left, source, name)
                    {
                        if left.kind() != "identifier" || !js_for_in_is_of(node) {
                            return None;
                        }
                        let right = node.child_by_field_name("right")?;
                        let coll = js_collection_receiver_name(right, source)?;
                        return js_ts_collection_binding_valid_at(node, source, &coll, js_blocks)
                            .then_some(coll);
                    }
                }
            }
            "statement_block" | "program" | "switch_case" | "switch_default" => {
                if let Some(decl) =
                    js_blocks.last_preceding_declarator(node, use_node.start_byte(), source, name)
                {
                    let target = decl.child_by_field_name("name")?;
                    if target.kind() != "identifier" || decl.child_by_field_name("type").is_some() {
                        return None;
                    }
                    let mut val = decl.child_by_field_name("value")?;
                    for _ in 0..4 {
                        if matches!(
                            val.kind(),
                            "parenthesized_expression" | "non_null_expression"
                        ) {
                            val = val.named_child(0)?;
                        } else {
                            break;
                        }
                    }
                    let coll = match val.kind() {
                        "subscript_expression" => {
                            let obj = val.child_by_field_name("object")?;
                            js_collection_receiver_name(obj, source)?
                        }
                        "call_expression" => {
                            let func = val.child_by_field_name("function")?;
                            if func.kind() != "member_expression" {
                                return None;
                            }
                            let prop = func.child_by_field_name("property")?;
                            if get_node_text(prop, source) != "at" {
                                return None;
                            }
                            let args = val.child_by_field_name("arguments")?;
                            if args.named_child_count() != 1 {
                                return None;
                            }
                            let obj = func.child_by_field_name("object")?;
                            js_collection_receiver_name(obj, source)?
                        }
                        _ => return None,
                    };
                    // A module's own constant is a symbol. A site that called it a
                    // local would hide it from the bare names that read it.
                    if node.kind() == "program" && coll.contains('.') {
                        return None;
                    }
                    return js_ts_collection_binding_valid_at(decl, source, &coll, js_blocks)
                        .then_some(coll);
                }
            }
            "arrow_function"
            | "function_expression"
            | "function_declaration"
            | "method_definition"
            | "generator_function"
            | "generator_function_declaration" => {
                if let Some((param_idx, has_type, is_simple, _)) =
                    js_callable_param_info(node, source, name)
                {
                    if !is_simple || has_type {
                        return None;
                    }
                    if matches!(node.kind(), "arrow_function" | "function_expression") {
                        let (call_expr, coll) =
                            js_callback_collection_source(node, param_idx, source)?;
                        return js_ts_collection_binding_valid_at(
                            call_expr, source, &coll, js_blocks,
                        )
                        .then_some(coll);
                    }
                    return None;
                }
                if stop_scope.is_some_and(|s| s.id() == node.id()) {
                    return None;
                }
            }
            _ => {}
        }
        current = bounded_parent(node);
    }
    None
}

/// Whether a Python identifier sits in a type annotation (`x: T`, `-> T`).
pub(super) fn python_identifier_is_type_annotation(node: Node) -> bool {
    let mut current = node;
    for _ in 0..8 {
        let Some(parent) = bounded_parent(current) else {
            return false;
        };
        if field_contains(parent, "type", node) || field_contains(parent, "return_type", node) {
            return true;
        }
        if is_callable_node(parent) || matches!(parent.kind(), "module" | "block") {
            return false;
        }
        current = parent;
    }
    false
}

/// Whether a Python identifier is a type argument of `isinstance` / `issubclass`.
///
/// The first argument is the value; every later positional argument (and each
/// element of a tuple of types) names a class. Those are Type uses, not Name.
pub(super) fn python_isinstance_type_argument(node: Node, source: &str) -> bool {
    let mut current = node;
    for _ in 0..8 {
        let Some(parent) = bounded_parent(current) else {
            return false;
        };
        if parent.kind() == "tuple" {
            current = parent;
            continue;
        }
        if parent.kind() == "argument_list" {
            let Some(call) = bounded_parent(parent) else {
                return false;
            };
            if call.kind() != "call" {
                return false;
            }
            let Some(function) = call.child_by_field_name("function") else {
                return false;
            };
            let callee = get_node_text(function, source);
            if callee != "isinstance" && callee != "issubclass" {
                return false;
            }
            // Skip the value (first positional). Everything after is a type.
            let mut cursor = parent.walk();
            let mut index = 0usize;
            for child in parent.named_children(&mut cursor) {
                if child.kind() == "keyword_argument" {
                    continue;
                }
                if index == 0 {
                    index += 1;
                    continue;
                }
                if node_contains(child, node) {
                    return true;
                }
                index += 1;
            }
            return false;
        }
        if matches!(
            parent.kind(),
            "call" | "function_definition" | "module" | "block"
        ) {
            return false;
        }
        current = parent;
    }
    false
}

pub(super) fn rust_let_bound_from_value(mut node: Node, source: &str) -> Option<String> {
    for _ in 0..12 {
        let parent = bounded_parent(node)?;
        if matches!(
            parent.kind(),
            "call_expression" | "function_item" | "closure_expression"
        ) {
            return None;
        }
        if parent.kind() == "let_declaration" {
            return parent
                .child_by_field_name("pattern")
                .and_then(|pattern| simple_binding_name(pattern, source));
        }
        if matches!(
            parent.kind(),
            "reference_expression"
                | "unary_expression"
                | "try_expression"
                | "parenthesized_expression"
                | "await_expression"
                | "block"
                | "expression_statement"
                | "if_expression"
                | "else_clause"
                | "match_expression"
                | "match_arm"
                | "match_block"
        ) {
            node = parent;
            continue;
        }
        return None;
    }
    None
}

/// Whether a use sits in the initializer of a Rust `let` / `if let` that
/// binds the same name — a position where that binding is not yet in scope.
pub(super) fn rust_use_is_in_same_name_initializer(node: Node, source: &str, name: &str) -> bool {
    let mut ancestor = bounded_parent(node);
    while let Some(parent) = ancestor {
        // A closure is part of the initializer it is written in, so a *call* of
        // the name walks through it: `let (n, f) = (1, opt.and_then(|p| f(p)))`
        // calls the outer item `f` from inside the closure. A closure that
        // binds the name itself (`|f| f()`) shadows it, and a name used as a
        // value or receiver (`let w = spawn(move || w.run())`) is an earlier
        // *local* the closure captured, not an item, so it still stops here.
        if parent.kind() == "closure_expression" {
            let shadowed = parent
                .child_by_field_name("parameters")
                .is_some_and(|parameters| rust_pattern_binds(parameters, source, name));
            // The use is either the call node or its callee identifier,
            // depending on which span the extractor recorded.
            let callee_is_name = |call: Node| {
                call.kind() == "call_expression"
                    && call
                        .child_by_field_name("function")
                        .is_some_and(|function| {
                            function.kind() == "identifier"
                                && get_node_text(function, source) == name
                        })
            };
            let called = callee_is_name(node)
                || (node.kind() == "identifier"
                    && get_node_text(node, source) == name
                    && bounded_parent(node).is_some_and(callee_is_name));
            if shadowed || !called {
                return false;
            }
        } else if is_callable_node(parent) {
            return false;
        }
        if matches!(parent.kind(), "let_declaration" | "let_condition") {
            let in_value = field_contains(parent, "value", node);
            let binds = parent
                .child_by_field_name("pattern")
                .is_some_and(|pattern| rust_pattern_binds(pattern, source, name));
            return in_value && binds;
        }
        ancestor = bounded_parent(parent);
    }
    false
}

/// Whether a use sits in the initializer of a Kotlin `val` / `var` that
/// declares the same name — a position where that local is not yet in scope.
pub(super) fn kotlin_use_is_in_same_name_initializer(node: Node, source: &str, name: &str) -> bool {
    let mut ancestor = bounded_parent(node);
    while let Some(parent) = ancestor {
        if is_callable_node(parent) {
            return false;
        }
        if parent.kind() == "property_declaration" {
            let declares = parent
                .named_children(&mut parent.walk())
                .find(|child| child.kind() == "variable_declaration")
                .and_then(|declaration| declaration.named_child(0))
                .is_some_and(|declared| get_node_text(declared, source) == name);
            // A use inside the declaration's own name or type is not an
            // initializer use; only what follows the `variable_declaration` is.
            let in_declaration = parent
                .named_children(&mut parent.walk())
                .find(|child| child.kind() == "variable_declaration")
                .is_some_and(|declaration| {
                    declaration.start_byte() <= node.start_byte()
                        && node.end_byte() <= declaration.end_byte()
                });
            return declares && !in_declaration;
        }
        ancestor = bounded_parent(parent);
    }
    false
}

pub(super) fn rust_pattern_binds(pattern: Node, source: &str, name: &str) -> bool {
    let mut cursor = pattern.walk();
    let mut worklist = vec![pattern];
    while let Some(node) = worklist.pop() {
        if node.kind() == "identifier" && get_node_text(node, source) == name {
            let constructor =
                bounded_parent(node).is_some_and(|parent| field_contains(parent, "type", node));
            if !constructor {
                return true;
            }
        }
        push_named_children(node, &mut cursor, &mut worklist);
    }
    false
}

pub(crate) fn get_child_text(node: Node, field: &str, source: &str) -> Option<String> {
    node.child_by_field_name(field)
        .map(|n| get_node_text(n, source))
}

pub(crate) fn get_node_text(node: Node, source: &str) -> String {
    let start = node.start_byte();
    let end = node.end_byte();
    if start <= end && end <= source.len() {
        source[start..end].to_string()
    } else {
        String::new()
    }
}

pub(crate) fn node_span(node: Node) -> Span {
    Span {
        start_byte: node.start_byte(),
        end_byte: node.end_byte(),
    }
}

/// Fast linear pre-check: a JS/TS file with no `document`, `Element`,
/// `ShadowRoot`, or `DocumentFragment` token cannot produce any [`DomType`]
/// binding or receiver hint, so DOM propagation skips it in O(n) bytes.
fn js_source_may_have_dom_roots(source: &str) -> bool {
    source.contains("document")
        || source.contains("Element")
        || source.contains("ShadowRoot")
        || source.contains("DocumentFragment")
}

/// Whether `imports` binds `name` locally in this file (alias or named import).
fn js_file_imports_name(imports: &[ExtractedImport], name: &str) -> bool {
    imports.iter().any(|imp| {
        imp.alias.as_deref() == Some(name) || imp.local_names.iter().any(|local| local == name)
    })
}

/// Whether `name` is locally shadowed at `node` by a file import, enclosing
/// callable parameter, local variable/function/class declaration, or preceding
/// block declarator.
fn js_name_is_locally_shadowed<'tree>(
    node: Node<'tree>,
    source: &str,
    name: &str,
    js_blocks: &mut JsBlockIndex<'tree>,
    file_imported: bool,
) -> bool {
    if file_imported {
        return true;
    }
    let use_byte = node.start_byte();
    let mut cur = bounded_parent(node);
    while let Some(scope) = cur {
        if is_callable_node(scope)
            && (js_callable_param_info(scope, source, name).is_some()
                || with_scope_locals(scope, source, |locals| locals.contains(name)))
        {
            return true;
        }
        if matches!(
            scope.kind(),
            "statement_block"
                | "program"
                | "switch_case"
                | "switch_default"
                | "for_statement"
                | "for_in_statement"
        ) {
            if js_blocks
                .last_preceding_declarator(scope, use_byte, source, name)
                .is_some()
            {
                return true;
            }
            if scope.kind() == "program" {
                let mut cursor = scope.walk();
                for stmt in scope.named_children(&mut cursor) {
                    let decl = if stmt.kind() == "export_statement" {
                        stmt.child_by_field_name("declaration").unwrap_or(stmt)
                    } else {
                        stmt
                    };
                    if matches!(
                        decl.kind(),
                        "function_declaration"
                            | "generator_function_declaration"
                            | "class_declaration"
                    ) && get_child_text(decl, "name", source).as_deref() == Some(name)
                    {
                        return true;
                    }
                }
            }
        }
        cur = bounded_parent(scope);
    }
    false
}

/// Extract a lightweight [`DomType`] from a TypeScript `type_annotation` node
/// (including `HTMLElement | null` / `Element | undefined` unions).
fn js_type_annotation_dom_type(type_ann: Node, source: &str) -> Option<DomType> {
    let mut cur = type_ann.named_child(0)?;
    for _ in 0..8 {
        match cur.kind() {
            "type_identifier" | "predefined_type" => {
                return DomType::from_type_name(&get_node_text(cur, source));
            }
            "generic_type" => {
                let name = cur.child_by_field_name("name")?;
                return DomType::from_type_name(&get_node_text(name, source));
            }
            "parenthesized_type" | "readonly_type" => {
                cur = cur.named_child(0)?;
            }
            "union_type" => {
                let mut cursor = cur.walk();
                let mut found: Option<DomType> = None;
                for branch in cur.named_children(&mut cursor) {
                    let text = get_node_text(branch, source);
                    if matches!(text.as_str(), "null" | "undefined" | "void") {
                        continue;
                    }
                    let dt = match branch.kind() {
                        "type_identifier" | "predefined_type" => DomType::from_type_name(&text),
                        "generic_type" => branch
                            .child_by_field_name("name")
                            .and_then(|n| DomType::from_type_name(&get_node_text(n, source))),
                        _ => None,
                    }?;
                    match found {
                        None => found = Some(dt),
                        Some(prev) if prev == dt => {}
                        Some(_) => return None,
                    }
                }
                return found;
            }
            _ => return None,
        }
    }
    None
}

/// Infer a lightweight [`DomType`] for an identifier `name` used at `use_node`
/// by walking outward through enclosing blocks and callables.
fn js_dom_type_for_name<'tree>(
    use_node: Node<'tree>,
    source: &str,
    name: &str,
    js_blocks: &mut JsBlockIndex<'tree>,
    document_imported: bool,
    depth: usize,
) -> Option<DomType> {
    if depth > 4 || name == "document" || name.is_empty() {
        return None;
    }
    let use_byte = use_node.start_byte();
    let mut cur = bounded_parent(use_node);
    while let Some(scope) = cur {
        if is_callable_node(scope) {
            if let Some((_, has_type, is_simple, param_node)) =
                js_callable_param_info(scope, source, name)
            {
                if has_type && is_simple {
                    if let Some(type_ann) = param_node.child_by_field_name("type") {
                        return js_type_annotation_dom_type(type_ann, source);
                    }
                }
                return None;
            }
        }
        if matches!(
            scope.kind(),
            "statement_block"
                | "program"
                | "switch_case"
                | "switch_default"
                | "for_statement"
                | "for_in_statement"
        ) {
            if let Some(decl) = js_blocks.last_preceding_declarator(scope, use_byte, source, name) {
                let target = decl.child_by_field_name("name")?;
                if target.kind() != "identifier" || use_byte < decl.end_byte() {
                    return None;
                }
                if let Some(type_ann) = decl.child_by_field_name("type") {
                    return js_type_annotation_dom_type(type_ann, source);
                }
                let value = decl.child_by_field_name("value")?;
                return js_dom_expr_type(value, source, js_blocks, document_imported, depth + 1);
            }
        }
        cur = bounded_parent(scope);
    }
    None
}

/// Infer a lightweight [`DomType`] for a JS/TS/TSX expression rooted in an
/// unshadowed `document` query/creation API or a DOM-typed local/chain.
fn js_dom_expr_type<'tree>(
    expr: Node<'tree>,
    source: &str,
    js_blocks: &mut JsBlockIndex<'tree>,
    document_imported: bool,
    depth: usize,
) -> Option<DomType> {
    if depth > 6 {
        return None;
    }
    let node = unwrap_js_transparent(expr);
    match node.kind() {
        "identifier" => {
            let name = get_node_text(node, source);
            if name == "document" {
                return None;
            }
            js_dom_type_for_name(node, source, &name, js_blocks, document_imported, depth + 1)
        }
        "call_expression" => {
            let mut func = unwrap_js_transparent(node.child_by_field_name("function")?);
            if func.kind() == "generic_function" {
                func = unwrap_js_transparent(func.child_by_field_name("function")?);
            }
            if func.kind() != "member_expression" {
                return None;
            }
            let obj = unwrap_js_transparent(func.child_by_field_name("object")?);
            let prop = get_child_text(func, "property", source)?;
            if obj.kind() == "identifier" && get_node_text(obj, source) == "document" {
                if js_name_is_locally_shadowed(
                    obj,
                    source,
                    "document",
                    js_blocks,
                    document_imported,
                ) {
                    return None;
                }
                return match prop.as_str() {
                    "getElementById" | "createElement" | "createElementNS" => {
                        Some(DomType::HTMLElement)
                    }
                    "querySelector" | "elementFromPoint" => Some(DomType::Element),
                    "querySelectorAll" => Some(DomType::NodeList),
                    "getElementsByClassName"
                    | "getElementsByTagName"
                    | "getElementsByTagNameNS"
                    | "getElementsByName" => Some(DomType::HTMLCollection),
                    "createDocumentFragment" => Some(DomType::DocumentFragment),
                    _ => None,
                };
            }
            let base_ty = js_dom_expr_type(obj, source, js_blocks, document_imported, depth + 1)?;
            if base_ty.is_element_like() {
                return match prop.as_str() {
                    "querySelector" | "closest" | "cloneNode" => Some(DomType::Element),
                    "querySelectorAll" => Some(DomType::NodeList),
                    "getElementsByClassName"
                    | "getElementsByTagName"
                    | "getElementsByTagNameNS" => Some(DomType::HTMLCollection),
                    "getBoundingClientRect" => Some(DomType::DOMRect),
                    _ => None,
                };
            }
            None
        }
        "member_expression" => {
            let obj = unwrap_js_transparent(node.child_by_field_name("object")?);
            let prop = get_child_text(node, "property", source)?;
            if obj.kind() == "identifier" && get_node_text(obj, source) == "document" {
                if js_name_is_locally_shadowed(
                    obj,
                    source,
                    "document",
                    js_blocks,
                    document_imported,
                ) {
                    return None;
                }
                return match prop.as_str() {
                    "body" | "head" | "documentElement" | "activeElement" | "scrollingElement" => {
                        Some(DomType::HTMLElement)
                    }
                    _ => None,
                };
            }
            let base_ty = js_dom_expr_type(obj, source, js_blocks, document_imported, depth + 1)?;
            if base_ty.is_element_like() {
                return match prop.as_str() {
                    "classList" => Some(DomType::DOMTokenList),
                    "style" => Some(DomType::CSSStyleDeclaration),
                    "dataset" => Some(DomType::DOMStringMap),
                    "parentElement"
                    | "firstElementChild"
                    | "lastElementChild"
                    | "nextElementSibling"
                    | "previousElementSibling"
                    | "offsetParent" => Some(DomType::HTMLElement),
                    "children" => Some(DomType::HTMLCollection),
                    "childNodes" => Some(DomType::NodeList),
                    "shadowRoot" => Some(DomType::ShadowRoot),
                    _ => None,
                };
            }
            None
        }
        _ => None,
    }
}

/// Populate `ExtractedCall::receiver_dom_type` for JS/TS/TSX calls (including
/// embedded Svelte and HTML scripts) whose receiver expression evaluates to a
/// known DOM type (e.g. `document.querySelector(...).click()`, `btn.classList.add(...)`,
/// `el.closest('.card').getAttribute('id')`).
pub(super) fn stamp_js_dom_receiver_types<'tree>(
    root: Node<'tree>,
    source: &str,
    imports: &[ExtractedImport],
    site_nodes: &HashMap<(usize, usize), Node<'tree>, crate::syntax::NodeIdBuildHasher>,
    calls: &mut [ExtractedCall],
) {
    if !js_source_may_have_dom_roots(source) {
        return;
    }
    let document_imported = js_file_imports_name(imports, "document");
    let mut js_blocks = JsBlockIndex::default();
    for call in calls.iter_mut() {
        if walk_deadline_passed() {
            break;
        }
        if call.receiver_expr.is_none()
            || !matches!(
                call.receiver_kind,
                Some(ReceiverKind::CallResult | ReceiverKind::PropertyPath)
            )
        {
            continue;
        }
        let Some(mut node) = site_nodes
            .get(&(call.span.start_byte, call.span.end_byte))
            .copied()
            .or_else(|| root.descendant_for_byte_range(call.span.start_byte, call.span.end_byte))
        else {
            continue;
        };
        while node.kind() != "call_expression" {
            let Some(parent) = bounded_parent(node) else {
                break;
            };
            if parent.start_byte() == call.span.start_byte
                && parent.end_byte() == call.span.end_byte
            {
                node = parent;
            } else {
                break;
            }
        }
        if node.kind() != "call_expression" {
            continue;
        }
        let Some(func) = node.child_by_field_name("function") else {
            continue;
        };
        let mut target = unwrap_js_transparent(func);
        if target.kind() == "generic_function" {
            if let Some(inner) = target.child_by_field_name("function") {
                target = unwrap_js_transparent(inner);
            }
        }
        if target.kind() != "member_expression" {
            continue;
        }
        let Some(object) = target.child_by_field_name("object") else {
            continue;
        };
        call.receiver_dom_type =
            js_dom_expr_type(object, source, &mut js_blocks, document_imported, 0);
    }
}
