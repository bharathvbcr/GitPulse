use super::*;

pub(super) fn maybe_push_name_reference(
    node: Node,
    source: &str,
    lang: &str,
    file_symbol_name: &str,
    references: &mut Vec<ExtractedReference>,
) {
    if let Some(table) = kind_table_for(lang) {
        let flags = table.flags(node.kind_id());
        if (flags & flag::NAME_REF_ANY) != 0 {
            maybe_push_name_reference_with_table(
                node,
                flags,
                table,
                source,
                lang,
                file_symbol_name,
                references,
            );
        }
        return;
    }
    let ref_kind = match node.kind() {
        "type_identifier" | "nested_type_identifier" | "namespace_identifier" => {
            ReferenceKind::Type
        }
        "identifier"
        | "shorthand_property_identifier"
        | "property_identifier"
        | "private_property_identifier"
        | "field_identifier"
        | "simple_identifier"
        | "shorthand_property_identifier_pattern" => ReferenceKind::Name,
        _ => return,
    };
    maybe_push_name_reference_inner(
        node,
        ref_kind,
        None,
        source,
        lang,
        file_symbol_name,
        references,
    );
}

pub(super) fn maybe_push_name_reference_with_table(
    node: Node,
    flags: u32,
    table: &KindTable,
    source: &str,
    lang: &str,
    file_symbol_name: &str,
    references: &mut Vec<ExtractedReference>,
) {
    let ref_kind = if (flags & flag::NAME_REF_TYPE) != 0 {
        ReferenceKind::Type
    } else if (flags & flag::NAME_REF_NAME) != 0 {
        ReferenceKind::Name
    } else {
        return;
    };
    maybe_push_name_reference_inner(
        node,
        ref_kind,
        Some(table),
        source,
        lang,
        file_symbol_name,
        references,
    );
}

fn maybe_push_name_reference_inner(
    node: Node,
    mut ref_kind: ReferenceKind,
    table: Option<&KindTable>,
    source: &str,
    lang: &str,
    file_symbol_name: &str,
    references: &mut Vec<ExtractedReference>,
) {
    // The package or outer-class segments of a written Java type (`p` and `Outer` of
    // `p.Outer.Inner`, `AAClass` of `AAClass<String>.BBClass`, `Range` of
    // `Range.@Nullable Spans`) are the grammar's `type_identifier`s too, but they
    // qualify the type and are no use of a bare type named by them. Recording them
    // as `TypeQualifier` keeps the written spelling unambiguous.
    if ref_kind == ReferenceKind::Type && lang == "java" && java_type_segment_is_qualifier(node) {
        ref_kind = ReferenceKind::TypeQualifier;
    }
    // Intermediate module segments of a Rust `scoped_identifier` or
    // `scoped_type_identifier` (`handlers` and `alpha` of
    // `crate::handlers::alpha::cmd()`, `sync` and `mpsc` of
    // `std::sync::mpsc::Receiver`) qualify the path and name no value
    // declaration of their own. Reclassify them as `TypeQualifier` (with
    // `assigned_to: None`) while preserving bare path heads (`Zzrecv::zzpp()`)
    // and `UpperCamelCase` intermediate type segments (`Kind` in
    // `crate::model::Kind::Variant`).
    if ref_kind == ReferenceKind::Name
        && lang == "rust"
        && rust_scoped_path_segment_is_qualifier(node, source)
    {
        ref_kind = ReferenceKind::TypeQualifier;
    }
    // Python annotations and `isinstance`/`issubclass` type arguments are
    // ordinary `identifier` nodes. Promote them to Type so resolve can see the
    // class the same way it sees a Rust/Go type annotation.
    if ref_kind == ReferenceKind::Name
        && lang == "python"
        && (python_identifier_is_type_annotation(node)
            || python_isinstance_type_argument(node, source))
    {
        ref_kind = ReferenceKind::Type;
    }
    if ref_kind == ReferenceKind::Type
        && lang == "go"
        && push_go_qualified_var_type(node, source, file_symbol_name, references)
    {
        return;
    }
    if lang == "python"
        && bounded_parent(node).is_some_and(|parent| {
            matches!(parent.kind(), "global_statement" | "nonlocal_statement")
        })
    {
        return;
    }
    let mut defining = match table {
        Some(t) => is_defining_name_with_table(node, t),
        None => is_defining_name_fallback(node, Some(lang)),
    };
    if defining
        && lang == "python"
        && ref_kind == ReferenceKind::Name
        && python_is_rebinding_target(node)
    {
        let scope = enclosing_scope_node(node);
        if is_callable_node(scope) {
            let target_name = get_node_text(node, source);
            if python_scope_declares_outer(scope, source, &target_name) {
                defining = false;
            }
        }
    }
    let arg_label = match table {
        Some(t) => is_argument_label_with_table(node, t),
        None => is_argument_label(node),
    };
    let name_field_use = match table {
        Some(t) => name_field_holds_a_use_with_table(node, t),
        None => name_field_holds_a_use(node),
    };
    // C# `member_access_expression` (`this.count`, `other.Tag`) puts its member
    // on the `name` field, so `name_field_holds_a_use` keeps `is_defining_name`
    // from treating it as a local declaration. Allow reference emission through
    // only when `member_access_receiver` produces a non-empty receiver; never
    // emit a bare `Name` reference for a receiver-less member access.
    let csharp_member_access_with_receiver = name_field_use
        && lang == "csharp"
        && bounded_parent(node).is_some_and(|parent| {
            parent.kind() == "member_access_expression" && field_contains(parent, "name", node)
        })
        && member_access_receiver(node, source).is_some();
    let arg_or_use = arg_label || (name_field_use && !csharp_member_access_with_receiver);
    if arg_or_use
        || defining
        || is_inside_import_or_export(node)
        || is_call_callee(node)
        || (lang == "protobuf"
            && bounded_parent(node).is_some_and(|parent| {
                parent.kind() == "message_or_enum_type"
                    && bounded_parent(parent).is_some_and(|grand| grand.kind() == "rpc")
            }))
        || rust_macro_member_name(node, lang)
        // Last: a declaration's own name is refused above and never pays for
        // the extra ancestor walk.
        || (lang == "swift"
            && swift_leading_dot_member(node, source)
            && swift_leading_dot_context(node, source).is_none())
    {
        return;
    }
    // `{ a }` in a pattern names a variable only where the pattern is assigned
    // to: `({ a } = obj)`, `for ({ a } of rows)`. Everywhere else it declares
    // `a`, and not every declaring position is visible to `is_defining_name` (a
    // JavaScript parameter pattern carries no field), so the shape is admitted
    // by what it writes rather than by what it is not.
    if node.kind() == "shorthand_property_identifier_pattern"
        && classify_access_mode(node, ref_kind, source) != Some(AccessMode::Write)
    {
        return;
    }
    // The member of a chain the grammar hung off a bare cast, counted and
    // refused here, before every spelling rule below: a member whose name a
    // local or parameter shadows, or that is backticked, would otherwise return
    // first and leave the call `swift_navigation_call` refused unrecorded. One
    // arm with one `return`, so each refused member is counted exactly once by
    // structure. `b` itself is the target, not the suffix, and stays. The shape
    // guard is two `bounded_parent` hops, so the cost stays small.
    if lang == "swift" && swift_member_of_bare_cast(node) {
        note_swift_bare_cast_member();
        return;
    }
    let name = get_node_text(node, source);
    // `is_user_ident` stays ASCII: other languages, and the test that pins
    // it, reject non-ASCII text. Rust identifiers are Unicode letters, so
    // `self::帮助` was dropped here and the binder never saw a Name reference.
    // JS/TS ES2022 private class fields (`#field`) start with `#` and are
    // admitted only for JavaScript/TypeScript/TSX via `js_private_property_ident`.
    if !is_user_ident(&name)
        && !rust_reference_ident(lang, &name)
        && !js_private_property_ident(lang, &name)
    {
        return;
    }
    // X40. `_` in **type position** is the inferred-type placeholder — Rust's
    // `row.get::<_, f64>(1)`, Go's blank identifier — and it references
    // nothing, so there is no attribution to attempt and no honest tier to file
    // the failure under. Measured on this repository: 275 of the 9,790 rows in
    // the tier documented as "the only tier that indicates a defect" were this
    // placeholder, every one of them a turbofish.
    //
    // Restricted to type position on purpose. `_` is a perfectly ordinary
    // value-position identifier in JavaScript (lodash) and Python (gettext), so
    // refusing it everywhere would drop real references; no language names a
    // *type* `_`.
    if ref_kind == ReferenceKind::Type && name.chars().all(|character| character == '_') {
        return;
    }
    // In Rust, bare uses of an in-scope generic type parameter (`T` in
    // `fn parse<T>(x: T) -> T`, `impl<T> Foo<T>`, etc.) refer to no indexed
    // symbol. Qualified paths (`mod_a::T`) and associated types (`T::Item`)
    // appear as the `name` field of a `scoped_type_identifier` and are kept.
    if lang == "rust" && ref_kind == ReferenceKind::Type {
        let is_scoped_type_name = bounded_parent(node).is_some_and(|parent| {
            parent.kind() == "scoped_type_identifier" && field_contains(parent, "name", node)
        });
        if !is_scoped_type_name && rust_is_enclosing_type_parameter(node, source, &name) {
            return;
        }
    }
    let receiver_expr = member_access_receiver(node, source);
    // A local destructured from a call's result, `const { goBack } = useNav()`,
    // named as a value (`{ goBack }`, `[goBack]`, `onClick={goBack}`) is the
    // member `useNav().goBack`, not a local whose value is unknown: recorded
    // with the call as its receiver, so the receiver rungs bind it or the
    // ledger says they could not.
    if ref_kind == ReferenceKind::Name
        && matches!(lang, "javascript" | "typescript" | "tsx")
        && matches!(node.kind(), "identifier" | "shorthand_property_identifier")
        && receiver_expr.is_none()
    {
        if let Some((member, receiver)) = js_destructured_call_member(node, source) {
            references.push(ExtractedReference {
                name: member,
                kind: ref_kind,
                span: node_span(node),
                enclosing_symbol: enclosing_emitted_symbol_for(
                    node,
                    source,
                    lang,
                    file_symbol_name,
                ),
                assigned_to: None,
                receiver_expr: Some(receiver),
                access_mode: Some(AccessMode::Read),
            });
            return;
        }
    }
    if ref_kind == ReferenceKind::Name
        && name_is_shadowed_by_local(node, source, &name, receiver_expr.as_deref())
    {
        return;
    }
    // A Go struct literal's key names a field of that struct, not a symbol.
    // Gated here beside the other "this spelling is not a reference" rules
    // rather than in the resolver: the resolver sees a bare identifier with no
    // receiver and has nothing left to distinguish it with.
    if ref_kind == ReferenceKind::Name && lang == "go" && go_struct_literal_field_key(node, source)
    {
        return;
    }
    references.push(ExtractedReference {
        name,
        kind: ref_kind,
        span: node_span(node),
        enclosing_symbol: enclosing_emitted_symbol_for(node, source, lang, file_symbol_name),
        assigned_to: if ref_kind == ReferenceKind::TypeQualifier {
            None
        } else {
            rust_let_bound_from_field_use(node, source)
                .or_else(|| rust_let_bound_from_type_annotation(node, source))
                .or_else(|| {
                    (lang == "swift" && ref_kind == ReferenceKind::Name && receiver_expr.is_some())
                        .then(|| crate::langcalls::swift::swift_assignment_binding(node, source))
                        .flatten()
                })
                .or_else(|| {
                    (ref_kind == ReferenceKind::Type)
                        .then(|| {
                            swift_parameter_bound_from_type(node, source)
                                .or_else(|| ts_parameter_bound_from_type(node, source))
                                .or_else(|| ts_var_bound_from_type(node, source))
                                .or_else(|| ts_field_bound_from_type(node, source))
                                .or_else(|| go_var_bound_from_type(node, source))
                                .or_else(|| python_parameter_bound_from_type(node, source))
                        })
                        .flatten()
                })
        },
        // The object half of a member access, so the resolver can tell
        // `cfg.enabled` from a bare local named `enabled`.
        receiver_expr,
        access_mode: classify_access_mode(node, ref_kind, source),
    });
}

/// Whether `node` sits on the `left` field of a Python `assignment`,
/// `augmented_assignment` or `for_statement` (optionally wrapped in
/// binding/destructuring nodes).
fn python_is_rebinding_target(node: Node) -> bool {
    let mut current = node;
    while let Some(parent) = bounded_parent(current) {
        if matches!(
            parent.kind(),
            "assignment" | "augmented_assignment" | "for_statement"
        ) && field_contains(parent, "left", node)
        {
            return true;
        }
        if is_binding_wrapper(parent.kind()) {
            current = parent;
            continue;
        }
        return false;
    }
    false
}

/// Classify whether an assignment node (`assignment`, `assignment_expression`,
/// or `assignment_statement`) is a plain write (`=`) or a compound read-write
/// (`+=`, `-=`, `*=`, etc.).
fn assignment_access_mode(parent: Node, source: &str) -> AccessMode {
    if let Some(op) = parent.child_by_field_name("operator") {
        return if get_node_text(op, source).trim() == "=" {
            AccessMode::Write
        } else {
            AccessMode::ReadWrite
        };
    }
    let lhs_id = parent
        .child_by_field_name("left")
        .or_else(|| parent.child_by_field_name("target"))
        .map(|n| n.id());
    let rhs_id = parent
        .child_by_field_name("right")
        .or_else(|| parent.child_by_field_name("result"))
        .map(|n| n.id());
    let mut cursor = parent.walk();
    for child in parent.children(&mut cursor) {
        if Some(child.id()) == lhs_id || Some(child.id()) == rhs_id {
            continue;
        }
        let text = get_node_text(child, source);
        let trimmed = text.trim();
        if trimmed == "=" {
            return AccessMode::Write;
        }
        if trimmed.ends_with('=') && !matches!(trimmed, "==" | "!=" | "<=" | ">=" | ":=") {
            return AccessMode::ReadWrite;
        }
    }
    AccessMode::Write
}

/// Whether a loop header [`loop_target_may_be_plain`] admits is written with a
/// declaration: Go `for i := range xs`, JavaScript `for (const x of xs)`.
/// Without one, its `left` assigns to variables that already exist.
fn loop_header_declares(header: Node) -> bool {
    if header.kind() == "for_in_statement" {
        return header.child_by_field_name("kind").is_some();
    }
    let mut cursor = header.walk();
    let declares = header
        .children(&mut cursor)
        .any(|child| child.kind() == ":=");
    declares
}

/// Whether `child` is a part of the destructuring pattern `parent` that is
/// itself assigned when the pattern is: an element, a property's value, the
/// left of a default. A property key and a default value are read.
///
/// Rust, and Swift for tuples, spell the pattern with the literal's own node
/// kinds, so a `true` here says only that the climb may go on; the assignment
/// above decides.
fn is_destructured_part(parent: Node, child: Node) -> bool {
    let is_field = |field: &str| {
        parent
            .child_by_field_name(field)
            .is_some_and(|part| part.id() == child.id())
    };
    match parent.kind() {
        "tuple_pattern" | "list_pattern" | "list_splat_pattern" | "array_pattern"
        | "object_pattern" | "rest_pattern" | "tuple_expression" | "array_expression" => true,
        "pair_pattern" => is_field("value"),
        "assignment_pattern" | "object_assignment_pattern" => is_field("left"),
        _ => false,
    }
}

/// Classify whether a value-position `ReferenceKind::Name` occurrence is a
/// read, a write, or a read-write access. Non-value references (types,
/// heritage, qualifiers) return `None` (unrecorded).
pub(super) fn classify_access_mode(
    node: Node,
    kind: ReferenceKind,
    source: &str,
) -> Option<AccessMode> {
    if kind != ReferenceKind::Name {
        return None;
    }
    let mut expr = lift_member_access_expr(node);
    let mut destructured = false;
    // Each property level of an object pattern is two nodes, so the bound
    // leaves room for nested destructuring.
    for _ in 0..16 {
        let Some(parent) = bounded_parent(expr) else {
            break;
        };
        if matches!(
            parent.kind(),
            "parenthesized_expression"
                | "directly_assignable_expression"
                | "expression_list"
                | "pattern_list"
        ) {
            expr = parent;
            continue;
        }
        if is_destructured_part(parent, expr) {
            destructured = true;
            expr = parent;
            continue;
        }
        // Rust `&mut place` hands out the right to read and write it. `&mut (a, b)`
        // borrows a temporary built from reads of `a` and `b`.
        if parent.kind() == "reference_expression" {
            let mut cursor = parent.walk();
            let mutable = parent
                .children(&mut cursor)
                .any(|child| child.kind() == "mutable_specifier");
            if mutable && !destructured {
                return Some(AccessMode::ReadWrite);
            }
            break;
        }
        // A declared loop variable is refused before this point, so what
        // reaches a loop header's `left` is a place that already exists.
        if matches!(
            parent.kind(),
            "range_clause" | "for_in_statement" | "for_statement" | "for_in_clause"
        ) && field_contains(parent, "left", expr)
        {
            return Some(AccessMode::Write);
        }
        if matches!(
            parent.kind(),
            "augmented_assignment" | "augmented_assignment_expression" | "compound_assignment_expr"
        ) && field_contains(parent, "left", expr)
        {
            return Some(AccessMode::ReadWrite);
        }
        if matches!(
            parent.kind(),
            "update_expression" | "inc_statement" | "dec_statement"
        ) {
            return Some(AccessMode::ReadWrite);
        }
        if matches!(
            parent.kind(),
            "assignment" | "assignment_expression" | "assignment_statement"
        ) && (field_contains(parent, "left", expr)
            || (parent.kind() == "assignment" && field_contains(parent, "target", expr)))
        {
            return Some(assignment_access_mode(parent, source));
        }
        break;
    }
    Some(AccessMode::Read)
}

/// When `node` is the member identifier of a member-access expression
/// (`self.count`, `obj.prop`, `cfg.enabled`), return that enclosing
/// member-access node so assignment-LHS checks apply to the field access itself
/// rather than an intermediate receiver (`a` in `a.b = 1` stays a read).
fn lift_member_access_expr(node: Node) -> Node {
    let Some(parent) = bounded_parent(node) else {
        return node;
    };
    if parent.kind() == "navigation_suffix"
        && parent
            .child_by_field_name("suffix")
            .is_some_and(|suffix| suffix.id() == node.id())
    {
        if let Some(nav) =
            bounded_parent(parent).filter(|nav| nav.kind() == "navigation_expression")
        {
            return nav;
        }
    }
    if parent.kind() == "navigation_expression" {
        let count = parent.named_child_count();
        if count >= 2
            && parent
                .named_child(u32::try_from(count - 1).unwrap_or(u32::MAX))
                .is_some_and(|member| member.id() == node.id())
        {
            return parent;
        }
    }
    let member_field = match parent.kind() {
        "attribute" => Some("attribute"),
        "member_expression" => Some("property"),
        "selector_expression" | "field_expression" | "field_access" => Some("field"),
        "scoped_identifier" | "member_access_expression" => Some("name"),
        _ => None,
    };
    if let Some(field) = member_field {
        if parent
            .child_by_field_name(field)
            .is_some_and(|member| member.id() == node.id())
        {
            return parent;
        }
    }
    node
}

/// `var t store.Tagged`: the type a Go `var` declaration writes with a package
/// qualifier, recorded the way a parameter's is — a `Type` reference to the
/// bare `Tagged` and a `TypeQualifier` sibling carrying `store`, paired by the
/// binding they annotate (SC25), so the resolver follows the qualifier (X45)
/// and never reads the bare name alone. Returns whether it recorded them.
///
/// The name sits on the `name` field of `qualified_type`, which
/// `is_defining_name` reads as a declaration, so this position had no
/// reference at all: a type mentioned only as a local's declared type had no
/// edge from the function, and no ledger row said why (L-Go AC3, row go.R3).
///
/// Only a `var` with one name, inside a function: there the qualifier has a
/// binding to pair with, in that function's own slot. A qualified type
/// elsewhere in a body (a conversion, an assertion, a multi-name `var`) still
/// records nothing, rather than a bare name the resolver could bind to an
/// in-repo namesake of an external type; and a package-level `var` records
/// nothing, so it feeds no file-wide qualifier slot
/// (`go_qualifier_scope::a_package_level_qualified_var_feeds_no_qualifier_slot_and_is_unchanged`).
fn push_go_qualified_var_type(
    node: Node,
    source: &str,
    file_symbol_name: &str,
    references: &mut Vec<ExtractedReference>,
) -> bool {
    let Some(qualified) = bounded_parent(node).filter(|parent| {
        parent.kind() == "qualified_type" && field_contains(*parent, "name", node)
    }) else {
        return false;
    };
    let Some(package) = get_child_text(qualified, "package", source).filter(|p| !p.is_empty())
    else {
        return false;
    };
    let Some(binding) = go_var_bound_from_type(node, source) else {
        return false;
    };
    let name = get_node_text(node, source);
    if !is_user_ident(&name) {
        return false;
    }
    let enclosing_symbol = enclosing_emitted_symbol_for(node, source, "go", file_symbol_name);
    if enclosing_symbol
        .as_deref()
        .is_none_or(|scope| scope == file_symbol_name)
    {
        return false;
    }
    references.push(ExtractedReference {
        name: package,
        kind: ReferenceKind::TypeQualifier,
        span: node_span(qualified),
        enclosing_symbol: enclosing_symbol.clone(),
        assigned_to: Some(binding.clone()),
        receiver_expr: None,
        access_mode: None,
    });
    references.push(ExtractedReference {
        name,
        kind: ReferenceKind::Type,
        span: node_span(node),
        enclosing_symbol,
        assigned_to: Some(binding),
        receiver_expr: None,
        access_mode: None,
    });
    true
}

/// Whether `node` is the member name of a navigation chain based on a bare
/// `as?`/`as!` (see [`crate::langcalls::swift::swift_on_bare_cast`]).
///
/// Shape-guarded to the `suffix` field of a `navigation_suffix` under a
/// `navigation_expression`, as `member_access_receiver` reads a member, so the
/// cast's own operand is never asked.
fn swift_member_of_bare_cast(node: Node) -> bool {
    bounded_parent(node)
        .filter(|suffix| {
            suffix.kind() == "navigation_suffix"
                && suffix
                    .child_by_field_name("suffix")
                    .is_some_and(|member| member.id() == node.id())
        })
        .and_then(bounded_parent)
        .is_some_and(|nav| {
            nav.kind() == "navigation_expression"
                && crate::langcalls::swift::swift_on_bare_cast(nav)
        })
}

/// Whether `node` is the member name of a `recv.name` written inside a macro's
/// token tree.
///
/// A macro argument is an unstructured `token_tree`, so `assert_eq!(g.level(), 1)`
/// reaches here as the loose tokens `g` `.` `level` and a `( )` group. The
/// identifier after the dot names something `g` owns, never a file-level item,
/// yet as a bare `Name` it bound to the free `fn level` beside it (`References`,
/// 1.0, `SameFile`) and kept that function alive. The method call itself is
/// recovered, with its receiver, by `rust_macro_calls`; a field read has no
/// graph node to reference.
pub(super) fn rust_macro_member_name(node: Node, lang: &str) -> bool {
    lang == "rust"
        && node.kind() == "identifier"
        && bounded_parent(node).is_some_and(|parent| parent.kind() == "token_tree")
        && node.prev_sibling().is_some_and(|prev| prev.kind() == ".")
}

/// Grammar keys with a language-specific arm in `extract_node`.
///
/// Everything else reaches the generic arm, whose declaration identity comes
/// from `langdecl` — so a reference made inside one of those languages must be
/// attributed through `langdecl` too, or it names a symbol the emitter never
/// produced. Measured: with Kotlin extension functions owned by their receiver,
/// `enclosing_callable_qualified` still answered `Main.kt::extra` for a
/// reference inside `fun Person.extra()`, where the emitted symbol is
/// `Main.kt::Person.extra` — an orphaned edge of exactly the SC9/SC10 shape.
///
/// Not trusted: `every_language_attributes_its_references_to_an_emitted_symbol`
/// in `tests/declarations.rs` runs a declaration-plus-use snippet through every
/// language named here **and** through the languages served by the generic arm,
/// and fails if any reference names a symbol the emitter did not produce.
/// Demonstrated in both directions rather than asserted: adding `"kotlin"` here
/// makes a reference inside `fun Person.extra()` report `a.kt::extra`, and
/// removing `"rust"` makes a reference inside an `impl` block report
/// `a.rs::outer` where the emitter said `a.rs::S.outer`. Both are orphans.
pub(super) const SPECIALISED_ARM_LANGUAGES: &[&str] = &[
    "go",
    "hcl",
    "javascript",
    "python",
    "rust",
    "tsx",
    "typescript",
];

/// The enclosing symbol a reference belongs to, asked of whichever path emitted
/// the enclosing declaration.
pub(super) fn enclosing_emitted_symbol_for(
    node: Node,
    source: &str,
    lang: &str,
    file_symbol_name: &str,
) -> Option<String> {
    if SPECIALISED_ARM_LANGUAGES.contains(&lang) {
        return enclosing_callable_qualified(node, source, file_symbol_name);
    }
    crate::langcalls::scope::enclosing_emitted_symbol(node, source, lang, file_symbol_name)
}

/// Whether `node` is the name an R assignment binds.
///
/// `<-`, `<<-` and `=` bind their right operand to their left; `->` and `->>`
/// bind the other way. Every other `binary_operator` — arithmetic, comparison,
/// a pipe — has operands that are uses, and this must not suppress them.
pub(super) fn is_r_binding_target(node: Node) -> bool {
    let Some(parent) = bounded_parent(node) else {
        return false;
    };
    if parent.kind() != "binary_operator" {
        return false;
    }
    let Some(operator) = parent.child_by_field_name("operator") else {
        return false;
    };
    let operator = operator.kind();
    match operator {
        "<-" | "<<-" | "=" => field_contains(parent, "lhs", node),
        "->" | "->>" => field_contains(parent, "rhs", node),
        _ => false,
    }
}

pub(crate) fn is_user_ident(name: &str) -> bool {
    let Some(first) = name.chars().next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_' || first == '$')
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '$')
}

/// Whether `name` is a Rust identifier the ASCII predicate refused.
///
/// Called only after [`is_user_ident`] returned false. Rust accepts Unicode
/// letters (`帮助`, `_帮助`). Emoji, bidi overrides (U+202E) and U+200B are
/// not letters or digits, so they stay out. `$` is not a Rust identifier
/// character. This is `char::is_alphabetic` / `is_alphanumeric`, not the
/// Unicode XID tables: a combining mark is still refused, and no
/// `unicode-ident` dependency is added. Other languages stay on the ASCII
/// predicate.
pub(crate) fn rust_reference_ident(lang: &str, name: &str) -> bool {
    if lang != "rust" {
        return false;
    }
    let Some(first) = name.chars().next() else {
        return false;
    };
    (first.is_alphabetic() || first == '_')
        && name.chars().all(|ch| ch.is_alphanumeric() || ch == '_')
}

/// Whether `name` is an ES2022 private class field/method identifier (`#foo`)
/// that [`is_user_ident`] refused because of its leading `#`.
///
/// Scoped to JavaScript, TypeScript, and TSX so non-JS languages stay on the
/// ASCII [`is_user_ident`] predicate. The suffix after `#` must itself satisfy
/// [`is_user_ident`] (rejecting bare `#`, `##foo`, `#9foo`, `#foo-bar`, etc.).
pub(crate) fn js_private_property_ident(lang: &str, name: &str) -> bool {
    matches!(lang, "javascript" | "typescript" | "tsx")
        && name.strip_prefix('#').is_some_and(is_user_ident)
}

/// Whether `kind` is a JS/TS class or member property identifier syntax node
/// (`property_identifier` or ES2022 `private_property_identifier`).
pub(crate) fn is_js_property_ident_kind(kind: &str) -> bool {
    matches!(kind, "property_identifier" | "private_property_identifier")
}

/// Whether `name` is a valid JS/TS class property name (ordinary or `#private`).
pub(crate) fn is_js_property_ident(name: &str) -> bool {
    is_user_ident(name) || name.strip_prefix('#').is_some_and(is_user_ident)
}

/// Whether `needle` lies inside the first child of `parent` on `field`.
///
/// Deliberately the *first*, not all of them. Several grammars put more than one
/// child on `name`, and they do not agree on what the extra ones are:
/// tree-sitter-dart's `constructor_signature` puts the class, a `.` and the
/// constructor name there, all of them declaration sites, while
/// tree-sitter-swift's `parameter` puts the parameter name **and its type**
/// there. Widening this to every `name` child was measured and reverted: it
/// suppressed 796 real type references across 342 `.swift` files, because every
/// parameter type stopped counting as a use. The grammars that genuinely need
/// the wider rule get a named clause in `is_defining_name` instead.
pub(super) fn field_contains(parent: Node, field: &str, needle: Node) -> bool {
    parent
        .child_by_field_name(field)
        .is_some_and(|haystack| node_contains(haystack, needle))
}

/// Like [`field_contains`], but checks every child matching `field`.
/// Only call on small declaration nodes (e.g. Go `var_spec` / `const_spec`
/// with `var a, b int`) — never on large container nodes like `module`/`block`.
fn field_contains_any(parent: Node, field: &str, needle: Node) -> bool {
    let mut cursor = parent.walk();
    let found = parent
        .children_by_field_name(field, &mut cursor)
        .any(|haystack| node_contains(haystack, needle));
    found
}

/// Whether `needle` is `haystack` or one of its descendants.
///
/// An explicit stack, not a recursion: the haystack is a whole field — a
/// `let`'s initializer, an assignment's left side — and one frame per level
/// let `let g = ((((g()))))` 20,000 deep abort the process on a 256 KiB stack.
/// Only children whose bytes enclose the needle's are entered, since a node's
/// span encloses every descendant's; that leaves the one path down plus the
/// zero-width nodes at its edges, rather than the whole field.
pub(super) fn node_contains(haystack: Node, needle: Node) -> bool {
    let (start, end) = (needle.start_byte(), needle.end_byte());
    let mut stack = vec![haystack];
    while let Some(node) = stack.pop() {
        if node.id() == needle.id() {
            return true;
        }
        let mut cursor = node.walk();
        stack.extend(
            node.children(&mut cursor)
                .filter(|child| child.start_byte() <= start && end <= child.end_byte()),
        );
    }
    false
}

/// The declaration a C-family `declarator` chain binds, when `node` is the
/// identifier it names.
///
/// C, C++, Objective-C, CUDA and Metal do not put a `name` field on a
/// declaration: the name hangs off a `declarator` chain
/// (`function_definition -> function_declarator -> identifier`). The
/// `name`-field tests in `is_defining_name` therefore never recognised a
/// C-family declaration's own identifier, so every declaration emitted a
/// `Name` reference to itself, `analyze_liveness` counted that self-reference
/// as a use, and no C-family symbol could ever be reported dead.
///
/// The walk follows `declarator` *identity* links, never `field_contains`
/// subtree containment: `function_declarator` holds the signature under
/// `parameters` and `array_declarator` holds its bound under `size`, so a
/// containment test would also swallow parameter types and array bounds, which
/// are genuine references. Returns the outermost node of the chain — the
/// declaration itself — so callers can tell a function definition from a
/// variable or parameter binding.
/// Whether `parent` is a C++ template wrapper whose `name` field is `node`.
///
/// `template_function` (`f<T>` as a callee, or an explicit specialization's
/// declarator), `template_method` (`obj.f<T>`) and `template_type`
/// (`Tiles<4>`) all put the name they wrap on a `name` field, and none of
/// them binds anything: the wrapper is transparent, and whether the name
/// declares or uses is decided one level up. The generic "a `name` field is a
/// binding" rule in [`is_defining_name`] read the wrapper itself as the
/// declaration, so every template *call* filed its callee as a local of the
/// calling function — the resolver then classified the site `local_binding`
/// and the helper was published confidently dead. Measured on MLSystemsLab:
/// every `__device__` helper and every Metal `inline` helper reached through
/// `f<T>(…)`, and every template struct whose only mentions were
/// instantiations.
pub(super) fn is_template_wrapper_name(parent: Node, node: Node) -> bool {
    matches!(
        parent.kind(),
        "template_function" | "template_method" | "template_type"
    ) && parent
        .child_by_field_name("name")
        .is_some_and(|name| name.id() == node.id())
}

pub(super) fn c_declarator_declaration(node: Node) -> Option<Node> {
    let mut current = node;
    let mut climbed = false;
    while let Some(parent) = bounded_parent(current) {
        // `spec<float>` in `template <> void spec<float>(float *p) {…}`: the
        // declarator chain runs through the wrapper, and stopping at it would
        // leave the specialization's own name looking like a use of the
        // primary template — the self-reference shape
        // `c_family_declarations_do_not_reference_themselves` pins.
        if is_template_wrapper_name(parent, current) {
            current = parent;
            continue;
        }
        if parent
            .child_by_field_name("declarator")
            .is_none_or(|declarator| declarator.id() != current.id())
        {
            break;
        }
        climbed = true;
        current = parent;
    }
    climbed.then_some(current)
}

/// Whether `node` is the member of a Swift leading-dot expression: the
/// `minute` of `f(.minute)` or the `size` of `return .size`.
///
/// tree-sitter-swift parses `.minute` as a `prefix_expression` whose target is
/// the bare identifier, so it looked exactly like a bare read of `minute`. A
/// leading-dot member names a case or static member of the *contextual* type —
/// a type this extractor cannot see — so it is no reference to any declaration
/// that merely shares the spelling: a free function `minute`, or a property
/// `size` of the type the expression is written inside.
pub(super) fn swift_leading_dot_member(node: Node, source: &str) -> bool {
    swift_leading_dot_prefix(node, source).is_some()
}

/// The `.` prefix of the Swift leading-dot chain that `node` is the base of:
/// for `caption` in `.caption.weight(.medium)`, the `prefix_expression` that
/// spells the leading dot.
///
/// tree-sitter-swift 0.7.3 bound the dot to the first member alone, so
/// `.a.b.c` parsed as `navigation(navigation(prefix(., a), b), c)` and the
/// base's parent was the prefix. 0.7.4 binds every prefix operator over the
/// whole member chain up to the first argument list —
/// `prefix(., navigation(navigation(a, b), c))` — so the base sits under one
/// or more `navigation_expression`s, each holding it (or the chain built on
/// it) as its `target`, before the prefix. Both shapes are climbed here, so a
/// leading-dot base is never read as a bare name of the same spelling.
pub(crate) fn swift_leading_dot_prefix<'tree>(
    node: Node<'tree>,
    source: &str,
) -> Option<Node<'tree>> {
    let mut current = node;
    // Bounded like `swift_sum_tail`: a chain longer than this is not climbed.
    for _ in 0..=16 {
        let parent = bounded_parent(current)?;
        if parent
            .child_by_field_name("target")
            .is_none_or(|target| target.id() != current.id())
        {
            return None;
        }
        match parent.kind() {
            "navigation_expression" => current = parent,
            "prefix_expression" => {
                return source
                    .get(parent.start_byte()..current.start_byte())
                    .is_some_and(|operator| operator.trim() == ".")
                    .then_some(parent);
            }
            _ => return None,
        }
    }
    None
}

/// The type a Swift leading-dot expression is written against, when the source
/// states it: `Shape` for the `.circle(1)` of `func unit() -> Shape { .circle(1) }`
/// (an implicit or explicit `return`), of `var v: Shape = .circle(1)` and of
/// `var w: Shape { .square }`.
///
/// Anything else — an argument (`f(.minute)`, whose parameter type is the
/// callee's), an assignment, a `switch` pattern — has no contextual type this
/// extractor can read, and the member then names nothing. Only a plain
/// capitalised type name counts: an optional, an array or a generic names a
/// different thing than the member's owner.
pub(super) fn swift_leading_dot_context(node: Node, source: &str) -> Option<String> {
    let simple_type = |ty: Node| -> Option<String> {
        if ty.kind() != "user_type" || ty.named_child_count() != 1 {
            return None;
        }
        let name = ty
            .named_child(0)
            .filter(|n| n.kind() == "type_identifier")?;
        let name = get_node_text(name, source);
        // A generic parameter of the enclosing function or type stands for any
        // type: a real `struct T` elsewhere is not what `-> T` names there.
        if crate::swiftscope::is_generic_parameter(node, source, &name) {
            return None;
        }
        name.chars()
            .next()
            .is_some_and(char::is_uppercase)
            .then_some(name)
    };
    let mut current = bounded_parent(node)?;
    let mut returned = false;
    for _ in 0..8 {
        let parent = bounded_parent(current)?;
        match parent.kind() {
            // `.circle(1)`: the member is the callee, the call is the value.
            "call_expression"
                if parent
                    .named_child(0)
                    .is_some_and(|c| c.id() == current.id()) => {}
            "control_transfer_statement"
                if source
                    .get(parent.start_byte()..parent.end_byte())
                    .is_some_and(|text| text.trim_start().starts_with("return")) =>
            {
                returned = true;
            }
            // An implicit return is the body's last expression.
            "statements"
                if returned
                    || u32::try_from(parent.named_child_count().checked_sub(1)?)
                        .ok()
                        .and_then(|idx| parent.named_child(idx))
                        .is_some_and(|last| last.id() == current.id()) => {}
            "function_body" | "computed_property" | "computed_getter" => {}
            "function_declaration" => {
                let mut cursor = parent.walk();
                let returns = parent
                    .named_children(&mut cursor)
                    .find(|child| child.kind() == "user_type");
                return returns.and_then(simple_type);
            }
            "property_declaration" => {
                let mut cursor = parent.walk();
                let annotation = parent
                    .named_children(&mut cursor)
                    .find(|child| child.kind() == "type_annotation")?;
                return annotation.child_by_field_name("name").and_then(simple_type);
            }
            _ => return None,
        }
        current = parent;
    }
    None
}

/// Whether `node` is a call's argument label — the `x` of Python `f(x=…)`,
/// C# `F(x: …)` and `[A(x = …)]`, R and PHP `f(x = …)` / `f(x: …)`, Solidity
/// `f({x: …})`, Scala `T[x = …]`.
///
/// A label names a parameter of the *callee*: it neither binds anything where
/// it is written nor reads anything. These grammars put it on a `name` field,
/// so [`is_defining_name`] read it as a declaration and filed it as a local of
/// the enclosing scope — after which every read of a same-named symbol there
/// was dropped as shadowed. `register(handler=handler)` lost its only reference
/// to `handler`, and `dict(codegraph="CodeGraph")` at module level hid every
/// later module-level read of the constant `codegraph`, reported dead at 0.9.
/// Reference emission must refuse it too, or the label would become a
/// fabricated read of whatever shares its name.
pub(super) fn is_argument_label(node: Node) -> bool {
    bounded_parent(node).is_some_and(|parent| {
        // Swift's `f(count: 1)` wraps the label in its own node:
        // `value_argument > name: value_argument_label > simple_identifier`, so
        // the label is never on a `name` field of the identifier's own parent.
        parent.kind() == "value_argument_label"
            || (matches!(
                parent.kind(),
                "keyword_argument"
                    | "argument"
                    | "attribute_argument"
                    | "call_struct_argument"
                    | "named_type_argument"
            ) && parent
                .child_by_field_name("name")
                .is_some_and(|label| label.id() == node.id()))
    })
}

/// Whether `node` is the `name` field of a node kind that spells a *use* there.
///
/// The generic rule in [`is_defining_name`] reads any identifier on a `name`
/// field as a declaration, and most grammars agree. These do not — enumerated
/// from every vendored grammar's `node-types.json` (each kind whose `name`
/// field admits an identifier), then classified by hand:
///
/// - JSX `jsx_opening_element` / `jsx_closing_element` /
///   `jsx_self_closing_element`: `<HomePage …/>` names the component it
///   renders. Read as a declaration, the tag made `HomePage` a local of every
///   component that rendered it, and the resolver then refused the tag's own
///   call as "a local binding whose value is not known" — so an imported
///   component rendered inside another component had no caller at all.
///   Measured on ScholarLM: `HomePage`, `ResultsPage`, `UserModeProvider` and
///   3,686 TSX sites in all were filed `local_binding`.
/// - C# `member_access_expression` / `member_binding_expression`:
///   `other.Format` / `x?.Format` read a member; as a declaration it shadowed a
///   bare `Format(…)` call later in the same method.
/// - Java/Dart `annotation` / `marker_annotation`, C-family and C# `attribute`,
///   C `macro_type_specifier`, and the preprocessor's `#ifdef` / `#elifdef` /
///   `#undef`: each names something declared elsewhere.
///
/// Left alone, deliberately: C# `qualified_name` / `alias_qualified_name`
/// (also the spelling of a `namespace A.B` declaration, and only ever in type
/// position inside a body, where it cannot shadow a value call), and C++
/// `qualified_identifier` (the spelling of an out-of-line definition, which
/// [`c_declarator_declaration`] owns).
///
/// Reference emission refuses these positions too, which keeps it exactly as
/// it was: a JSX tag is already a `JsxTag` reference plus a call, and a C#
/// member name carries no receiver here, so a bare `Name` for it could bind to
/// an unrelated symbol of the same name.
pub(super) fn name_field_holds_a_use(node: Node) -> bool {
    bounded_parent(node).is_some_and(|parent| {
        matches!(
            parent.kind(),
            "jsx_opening_element"
                | "jsx_closing_element"
                | "jsx_self_closing_element"
                | "member_access_expression"
                | "member_binding_expression"
                | "annotation"
                | "marker_annotation"
                | "attribute"
                | "macro_type_specifier"
                | "preproc_ifdef"
                | "preproc_elifdef"
                | "preproc_undef"
        ) && field_contains(parent, "name", node)
    })
}

fn is_argument_label_with_table(node: Node, table: &KindTable) -> bool {
    bounded_parent(node).is_some_and(|parent| {
        let pf = table.flags(parent.kind_id());
        (pf & flag::ARG_LABEL_DIRECT) != 0
            || ((pf & flag::ARG_LABEL_NAME_FIELD) != 0
                && parent
                    .child_by_field_name("name")
                    .is_some_and(|label| label.id() == node.id()))
    })
}

fn name_field_holds_a_use_with_table(node: Node, table: &KindTable) -> bool {
    bounded_parent(node).is_some_and(|parent| {
        table.has(parent.kind_id(), flag::NAME_FIELD_USE) && field_contains(parent, "name", node)
    })
}

pub(super) fn is_defining_name(node: Node) -> bool {
    if let Some(table) = kind_table_for_node(node) {
        return is_defining_name_with_table(node, table);
    }
    is_defining_name_fallback(node, None)
}

pub(super) fn is_defining_name_with_table(node: Node, table: &KindTable) -> bool {
    let direct_parent = bounded_parent(node);
    let direct_parent_flags = direct_parent.map_or(0, |p| table.flags(p.kind_id()));

    if let Some(parent) = direct_parent {
        if (direct_parent_flags & flag::ARG_LABEL_DIRECT) != 0
            || ((direct_parent_flags & flag::ARG_LABEL_NAME_FIELD) != 0
                && parent
                    .child_by_field_name("name")
                    .is_some_and(|label| label.id() == node.id()))
            || ((direct_parent_flags & flag::NAME_FIELD_USE) != 0
                && field_contains(parent, "name", node))
        {
            return false;
        }
    }

    // C++ `using ext::trimx;` and `namespace a = b::c;` inside a function block
    // are not local variable declarations; treating their `qualified_identifier`
    // `name` child as a local binding causes `scope_locals` / `local_bindings`
    // to shadow the `using` as `LocalBinding`.
    // Gated to C++, CUDA, and Objective-C++ grammars so non-C++ languages
    // never climb to the AST root.
    if table.has_cpp_using_climb {
        let mut anc = direct_parent;
        while let Some(parent) = anc {
            let pf = table.flags(parent.kind_id());
            if (pf & flag::CPP_USING_OR_ALIAS) != 0 {
                return false;
            }
            if (pf & flag::CPP_CLIMB_STOP) != 0 {
                break;
            }
            anc = bounded_parent(parent);
        }
    }

    // A grammar's `name` field is not necessarily a declaration. Java/Lua
    // invocation nodes use it for the callee; recording that use as a local
    // binding suppresses the very call it names (RA1).
    if (direct_parent_flags & flag::INVOCATION) != 0 {
        return false;
    }
    if table.is_c_family {
        if c_declarator_declaration(node).is_some() || is_objc_declaring_identifier(node) {
            return true;
        }
        if is_bodyless_type_specifier_name(node) {
            return false;
        }
    }
    if (direct_parent_flags & flag::PROTO_DECL_NAME) != 0 {
        return true;
    }
    if table.has_enum_entry && (direct_parent_flags & flag::ENUM_ENTRY) != 0 {
        return true;
    }
    if table.has_var_decl_or_param
        && (direct_parent_flags & flag::VAR_DECL_OR_PARAM) != 0
        && direct_parent.is_some_and(|parent| {
            parent
                .named_child(0)
                .is_some_and(|first| first.id() == node.id())
        })
    {
        return true;
    }
    if table.is_r && is_r_binding_target(node) {
        return true;
    }
    if table.has_constructor_signature && (direct_parent_flags & flag::CONSTRUCTOR_SIGNATURE) != 0 {
        return true;
    }

    let mut current = node;
    let mut next_parent = direct_parent;
    let mut next_flags = direct_parent_flags;
    loop {
        let Some(parent) = next_parent else {
            return false;
        };
        if (next_flags & (flag::SCOPED_PATH | flag::GENERIC_TYPE)) != 0 {
            return false;
        }
        if (next_flags & flag::STRUCT_EXPRESSION) != 0 && field_contains(parent, "name", current) {
            return false;
        }
        if table.is_c_family && is_template_wrapper_name(parent, current) {
            current = parent;
            next_parent = bounded_parent(current);
            next_flags = next_parent.map_or(0, |p| table.flags(p.kind_id()));
            continue;
        }
        if (next_flags & flag::ASSIGNMENT_PATTERN) != 0
            && parent
                .child_by_field_name("right")
                .is_some_and(|right| right.id() == current.id())
        {
            return false;
        }
        if field_contains(parent, "name", node)
            || field_contains(parent, "alias", node)
            || field_contains(parent, "parameter", node)
            || field_contains(parent, "pattern", node)
            || (parent.kind() == "field_definition" && field_contains(parent, "property", node))
        {
            return true;
        }
        if (next_flags & flag::MULTI_NAME_SPEC) != 0 && field_contains_any(parent, "name", node) {
            return true;
        }
        if (next_flags & flag::ASSIGNMENT_LEFT) != 0 && field_contains(parent, "left", node) {
            return (next_flags & flag::PLAIN_LOOP_TARGET) == 0 || loop_header_declares(parent);
        }
        if (next_flags & flag::CLOSURE_PARAMETERS) != 0 {
            return true;
        }
        if (next_flags & flag::PAIR) != 0 {
            if let Some(key) = parent.child_by_field_name("key") {
                if key.id() == node.id() {
                    return true;
                }
            }
        }
        if (next_flags & flag::BINDING_WRAPPER) != 0 {
            if field_contains(parent, "type", current) {
                return false;
            }
            current = parent;
            next_parent = bounded_parent(current);
            next_flags = next_parent.map_or(0, |p| table.flags(p.kind_id()));
            continue;
        }
        return false;
    }
}

pub(super) fn is_defining_name_fallback(node: Node, lang: Option<&str>) -> bool {
    if is_argument_label(node) || name_field_holds_a_use(node) {
        return false;
    }
    // C++ `using ext::trimx;` and `namespace a = b::c;` inside a function block
    // are not local variable declarations; treating their `qualified_identifier`
    // `name` child as a local binding causes `scope_locals` / `local_bindings`
    // to shadow the `using` as `LocalBinding`.
    {
        let mut anc = bounded_parent(node);
        while let Some(parent) = anc {
            match parent.kind() {
                "using_declaration" | "namespace_alias_definition" => return false,
                "compound_statement"
                | "function_definition"
                | "declaration_list"
                | "field_declaration_list"
                | "translation_unit" => break,
                _ => anc = bounded_parent(parent),
            }
        }
    }
    // A grammar's `name` field is not necessarily a declaration. Java/Lua
    // invocation nodes use it for the callee; recording that use as a local
    // binding suppresses the very call it names (RA1).
    if bounded_parent(node).is_some_and(|parent| {
        matches!(
            parent.kind(),
            "method_invocation"
                | "function_call"
                | "call"
                | "call_expression"
                | "invocation_expression"
        )
    }) {
        return false;
    }
    if c_declarator_declaration(node).is_some()
        || is_objc_declaring_identifier(node)
        || bounded_parent(node).is_some_and(|parent| {
            matches!(
                parent.kind(),
                "message_name" | "enum_name" | "service_name" | "rpc_name"
            )
        })
    {
        return true;
    }
    // `struct render_state *state` names the type in the same `name` field that
    // `struct render_state { … }` uses, so the generic test below calls both a
    // definition and suppresses the reference. Only the form with a body
    // defines; the other is a use, and it is frequently the *only* use, because
    // C code that never typedefs a struct mentions it exclusively this way.
    //
    // The mirror of the rule in `c_family_declaration`, which is why they are
    // stated in the same terms: a bodyless specifier neither declares a symbol
    // nor suppresses a reference.
    if is_bodyless_type_specifier_name(node) {
        return false;
    }
    // A Kotlin `enum_entry` names its constant in an unlabelled `identifier`
    // child, so the `name`-field test below cannot see it. Once enum entries
    // became symbols, the declaration site was being recorded as a *use* of the
    // symbol it declares — `Main.kt::Mode.FAST` referencing `Main.kt::Mode.FAST`
    // — which is the self-reference shape
    // `c_family_declarations_do_not_reference_themselves` already pins for C.
    if bounded_parent(node).is_some_and(|parent| parent.kind() == "enum_entry") {
        return true;
    }
    // Kotlin names a local (`val clock = …`, `for (item in …)`) in the first
    // identifier of a `variable_declaration`, a Kotlin function parameter in
    // the first identifier of a `parameter`, and a Python typed parameter
    // (`count: int`) in the first named child of a `typed_parameter`; none
    // carries a `name` field, so the field test below cannot see them.
    if bounded_parent(node).is_some_and(|parent| {
        (matches!(parent.kind(), "variable_declaration" | "parameter")
            || (parent.kind() == "typed_parameter" && lang.is_none_or(|l| l == "python")))
            && parent
                .named_child(0)
                .is_some_and(|first| first.id() == node.id())
    }) {
        return true;
    }
    // R spells every function declaration as an assignment — `helper <-
    // function(a) …` — so the name being declared sits on `lhs` of a
    // `binary_operator`, a node kind that also covers `a + 1`. Gated on the
    // operator actually binding, so an arithmetic operand is never suppressed.
    // Without it a four-function R file recorded four file-scoped references to
    // its own declarations, and every uncalled R function looked used.
    if is_r_binding_target(node) {
        return true;
    }
    // tree-sitter-dart spells a named constructor `Widget.named` as three
    // children on the `name` field — `Widget`, `.`, `named` — so the generic
    // first-child test below sees only `Widget` and reported the constructor's
    // own name as a *use* of the symbol it declares:
    // `app.dart::Widget.named` referencing `app.dart::Widget.named`, the
    // self-reference shape `c_family_declarations_do_not_reference_themselves`
    // pins for C. A parameter's identifiers hang off `formal_parameter_list`
    // rather than off the signature, so this reaches only the name.
    if bounded_parent(node).is_some_and(|parent| parent.kind() == "constructor_signature") {
        return true;
    }
    let mut current = node;
    loop {
        let Some(parent) = bounded_parent(current) else {
            return false;
        };
        // A path segment is a use, not a declaration. `Self::stamp_rule` as a
        // value (`.map(Self::stamp_rule)`) puts `stamp_rule` on the `name`
        // field of `scoped_identifier`, and C++ `ns::f(x)` puts `f` on the
        // `name` field of `qualified_identifier`; treating either as a binding
        // both suppressed the reference and filed `f` into `scope_locals`.
        if matches!(
            parent.kind(),
            "scoped_identifier" | "scoped_type_identifier" | "qualified_identifier"
        ) {
            return false;
        }
        // `Foo<T>` writes the instantiated type on the `name` field of
        // `generic_type`. That is a use: `export type Contract = AssertTrue<…>`
        // is the only mention of `AssertTrue` besides its alias, and treating
        // it as a binding suppresses the Type reference, so a compile-time
        // contract looks confidently dead.
        if parent.kind() == "generic_type" {
            return false;
        }
        // Rust's struct literal writes the type it constructs on the `name`
        // field of `struct_expression`. That is a use: a serde record built
        // only as `to_string(&FileRecord { .. })` has no other mention, and
        // reading it as a binding suppressed the Type reference, so the type
        // was reported dead at 0.9. `Self { .. }` is the same position, and
        // the resolver reads a Rust `Self` type reference as the enclosing
        // impl's type. The arm's `Constructor` reference cannot stand in: it
        // carries the `let` binding only, and the resolver skips that kind as
        // the duplicate of a call no struct literal has.
        if parent.kind() == "struct_expression" && field_contains(parent, "name", current) {
            return false;
        }
        // The C++ spelling of the same shape, but transparent rather than a
        // verdict: `f<T>(x)` is a use and `template <> struct Tiles<8> {…}` is
        // a declaration, and only the node above the wrapper can tell which.
        if is_template_wrapper_name(parent, current) {
            current = parent;
            continue;
        }
        // A destructuring default is a use, not a binding. In
        // `({ sleep = defaultSleep, cwd = repoRoot() }) => …` the left side
        // binds and the right side is an expression evaluated when the
        // property is absent — but the whole pattern sits on the parameter's
        // `pattern` field, so the test below read `defaultSleep` as a
        // declaration and dropped its only reference. The 2026-10-09 audit
        // measured the result: `defaultSleep` published dead at 0.9 (TS V17).
        if matches!(
            parent.kind(),
            "assignment_pattern" | "object_assignment_pattern"
        ) && parent
            .child_by_field_name("right")
            .is_some_and(|right| right.id() == current.id())
        {
            return false;
        }
        if field_contains(parent, "name", node)
            || field_contains(parent, "alias", node)
            || field_contains(parent, "parameter", node)
            || field_contains(parent, "pattern", node)
        {
            return true;
        }
        if matches!(parent.kind(), "var_spec" | "const_spec")
            && field_contains_any(parent, "name", node)
        {
            return true;
        }
        let is_assignment_left = matches!(
            parent.kind(),
            "short_var_declaration"
                | "range_clause"
                | "for_statement"
                | "for_in_statement"
                | "for_of_statement"
                | "for_in_clause"
                | "for_of_clause"
                | "var_spec"
                | "const_spec"
        ) || (lang.is_some_and(assignment_declares_local)
            && matches!(
                parent.kind(),
                "assignment"
                    | "assignment_expression"
                    | "assignment_statement"
                    | "augmented_assignment"
                    | "augmented_assignment_expression"
            ));
        if is_assignment_left && field_contains(parent, "left", node) {
            return !lang.is_some_and(|lang| loop_target_may_be_plain(lang, parent.kind()))
                || loop_header_declares(parent);
        }
        // A Rust closure parameter is a binding site. `closure_parameters`
        // has no fields, so neither the `pattern` test above nor the wrapper
        // climb reaches an untyped `|handler|`; `|handler: H|` was recognised
        // only because the `parameter` node in between does carry `pattern`.
        // Half a rule is worse than none: the typed form counted as a local and
        // the untyped form did not. Closures are callables, so uses *inside*
        // them stay local while uses outside no longer inherit the parameter —
        // but the parameter identifier itself is still a binding and must
        // not be emitted as a Name reference to some same-named symbol.
        if parent.kind() == "closure_parameters" {
            return true;
        }
        if parent.kind() == "pair" {
            if let Some(key) = parent.child_by_field_name("key") {
                if key.id() == node.id() {
                    return true;
                }
            }
        }
        if is_binding_wrapper(parent.kind()) {
            if field_contains(parent, "type", current) {
                return false;
            }
            current = parent;
            continue;
        }
        return false;
    }
}

/// Nodes that wrap a binding without being one, so the defining-name walk
/// climbs through them.
///
/// The `_target` suffix is load-bearing and easy to mistake for dead breadth:
/// Python's `with … as handle` puts `handle` in an `as_pattern_target`, which
/// appears in `node-types.json` only as a *field type* of `as_pattern` and not
/// as a top-level entry, so a scan of top-level node kinds does not find it.
/// Without the clause the walk stops there, `handle` stops being a binding
/// site, and both it and every later mention become module-level uses.
pub(super) fn is_binding_wrapper(kind: &str) -> bool {
    matches!(
        kind,
        "expression_list"
            | "identifier_list"
            | "pattern_list"
            | "parenthesized_expression"
            | "spread_element"
            | "list_splat_pattern"
            | "pattern"
    ) || kind.ends_with("_pattern")
        || kind.ends_with("_target")
}

/// Whether a Java `type_identifier` is a qualifier segment of a written type: in
/// `p.Outer.Inner` (`scoped_type_identifier` nested to the left), `AAClass<String>.BBClass`
/// (a `generic_type` base qualifying an inner type), or `Range.@Nullable Spans`
/// (an annotated inner type), every segment before the last type segment.
fn java_type_segment_is_qualifier(node: Node) -> bool {
    let mut current = node;
    while let Some(parent) = bounded_parent(current) {
        match parent.kind() {
            "scoped_type_identifier" => {
                let mut cursor = parent.walk();
                let last_type_child = parent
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
                    .last();
                if last_type_child.is_none_or(|last| last.id() != current.id()) {
                    return true;
                }
                current = parent;
            }
            "generic_type" => {
                // Only the base type (first named child) of `AAClass<String>`
                // can qualify an enclosing `scoped_type_identifier`; a type
                // argument inside `<...>` is never a qualifier of the outer type.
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

/// Whether a Rust `identifier` is an intermediate module-path segment inside a
/// `scoped_identifier` or `scoped_type_identifier` (e.g. `handlers` and `alpha`
/// in `crate::handlers::alpha::cmd()`, or `sync` and `mpsc` in
/// `std::sync::mpsc::Receiver`).
///
/// Bare path heads (such as `Zzrecv` in `Zzrecv::zzpp()`) sit in the `path`
/// field rather than `name`, so they return `false` and stay `Name`.
/// `UpperCamelCase` intermediate type segments (such as `Kind` in
/// `crate::model::Kind::Variant`) also return `false` so type/enum liveness
/// references remain resolvable.
fn rust_scoped_path_segment_is_qualifier(node: Node, source: &str) -> bool {
    let Some(parent) = bounded_parent(node) else {
        return false;
    };
    if !matches!(
        parent.kind(),
        "scoped_identifier" | "scoped_type_identifier"
    ) {
        return false;
    }
    if !parent
        .child_by_field_name("name")
        .is_some_and(|name| name.id() == node.id())
    {
        return false;
    }
    let Some(grandparent) = bounded_parent(parent) else {
        return false;
    };
    if !matches!(
        grandparent.kind(),
        "scoped_identifier" | "scoped_type_identifier"
    ) || !grandparent
        .child_by_field_name("path")
        .is_some_and(|path| path.id() == parent.id())
    {
        return false;
    }
    !get_node_text(node, source)
        .chars()
        .next()
        .is_some_and(char::is_uppercase)
}
