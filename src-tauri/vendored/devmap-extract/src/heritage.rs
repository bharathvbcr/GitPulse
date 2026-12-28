//! Supertypes named in a declaration, and the type that names them.
//!
//! `ReferenceKind::Heritage` and `EdgeKind::Extends` / `Implements` were all
//! declared and none produced. The consumer side was already written —
//! `resolver.rs` reads `Heritage` to set `prefer_types` — so the variant was
//! dead on the producer side only, and superclass names arrived as
//! `ReferenceKind::Name`, indistinguishable from any other identifier.
//!
//! The cost: a method reached only through its base type has no inbound edge,
//! so every override is a candidate `extracted` false positive.
//!
//! **One owner, not fifteen match arms.** `extract_node` is already a
//! thousand-line per-language match; adding heritage there would scatter the
//! same decision across every arm and guarantee the arms drift. This is called
//! once from `walk_tree`, beside `extract_node`, and every language's node
//! kinds sit in one table that can be read against the grammars.
//!
//! **Node kinds are measured, not remembered.** Every kind below was read off
//! an actual parse of the language in question; the fixtures that produced them
//! are in `tests/heritage.rs`, which fails if a grammar renames one.

use crate::model::{ExtractedReference, ReferenceKind, Span, OPAQUE_BASE};
use crate::syntax::Node;

/// Whether a supertype was stated as an interface the type implements.
///
/// **Only where the grammar says so.** Java's `super_interfaces`, TypeScript's
/// `implements_clause`, PHP's `class_interface_clause`, Dart's `interfaces`,
/// Objective-C's protocol list and Rust's `impl Trait for Type` each name the
/// relation explicitly. C#, Swift, Kotlin, Python and Solidity use one syntax
/// for both, and there is no way to tell a base class from an interface without
/// resolving the supertype and inspecting it — which the extractor cannot do.
///
/// Those languages therefore yield `Extends`, because that is what the source
/// states. Guessing `Implements` from a naming convention would make the edge
/// kind mean "the name started with I", which is the class of claim this kernel
/// exists not to make.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Relation {
    Extends,
    Implements,
}

impl Relation {
    fn reference_kind(self) -> ReferenceKind {
        match self {
            Relation::Extends => ReferenceKind::Heritage,
            Relation::Implements => ReferenceKind::HeritageInterface,
        }
    }
}

/// The expression that names a Python base: parentheses and a subscript
/// (`Base[int]`) are stripped to the value they wrap. The node itself when it
/// is anything else.
fn python_base_expression(base: Node) -> Node {
    let mut current = base;
    for _ in 0..64 {
        let inner = match current.kind() {
            "parenthesized_expression" => current.named_child(0),
            "subscript" if python_subscript_is_parameterised(current) => {
                current.child_by_field_name("value")
            }
            _ => None,
        };
        match inner {
            Some(inner) => current = inner,
            None => break,
        }
    }
    current
}

/// Whether a subscript is a generic parameterisation (`Base[int]`,
/// `Generic[T]`, `Mapping[str, list[int]]`) rather than an index into a runtime
/// value (`bases[0]`, `bases[1:]`, `bases[-1]`). A lone index that is a numeric
/// literal, a slice or arithmetic cannot be a type argument, so the value it
/// subscripts is no class named by its spelling. More than one index is a
/// parameter list (`Array[float, 3]`, `Annotated[int, 3]`): an index
/// expression takes exactly one.
fn python_subscript_is_parameterised(subscript: Node) -> bool {
    let mut cursor = subscript.walk();
    let indices: Vec<Node> = subscript
        .children_by_field_name("subscript", &mut cursor)
        .collect();
    match indices.as_slice() {
        [only] => !matches!(
            only.kind(),
            "integer" | "float" | "slice" | "unary_operator" | "binary_operator"
        ),
        _ => true,
    }
}

/// `name`, `a.b.c` or either with parentheses around any part (`(a).b`,
/// `((a.b)).C`), made of plain identifiers.
fn python_is_dotted_base(node: Node) -> bool {
    // Iterative: a base nested a thousand parentheses or attributes deep must
    // not be able to exhaust the native stack.
    let mut current = node;
    loop {
        match current.kind() {
            "identifier" => return true,
            "parenthesized_expression" => {
                let mut cursor = current.walk();
                let mut inner = current
                    .named_children(&mut cursor)
                    .filter(|child| child.kind() != "comment");
                match (inner.next(), inner.next()) {
                    (Some(only), None) => current = only,
                    _ => return false,
                }
            }
            "attribute" => {
                let named = current
                    .child_by_field_name("attribute")
                    .is_some_and(|attribute| attribute.kind() == "identifier");
                match current.child_by_field_name("object") {
                    Some(object) if named => current = object,
                    _ => return false,
                }
            }
            _ => return false,
        }
    }
}

/// The segments of a dotted Python name, member first and then the qualifier
/// from the root down (`C`, `a`, `b` for `a.b.C`), read from the attribute
/// nodes. A comment or line continuation between segments is no part of any of
/// them, so nothing here reads a span's text. `None` unless the node is plain
/// identifiers joined by attributes.
fn python_dotted_segments(node: Node, source: &str) -> Option<Vec<String>> {
    if !python_is_dotted_base(node) {
        return None;
    }
    let mut outward_in = Vec::new();
    let mut current = node;
    loop {
        match current.kind() {
            "attribute" => {
                outward_in
                    .push(text(current.child_by_field_name("attribute")?, source).to_string());
                current = current.child_by_field_name("object")?;
            }
            "parenthesized_expression" => {
                let mut cursor = current.walk();
                let inner = current
                    .named_children(&mut cursor)
                    .find(|child| child.kind() != "comment")?;
                current = inner;
            }
            _ => break,
        }
    }
    outward_in.push(text(current, source).to_string());
    let member = outward_in.remove(0);
    Some(
        std::iter::once(member)
            .chain(outward_in.into_iter().rev())
            .collect(),
    )
}

/// The names a Python base records: a dotted name as one name per segment,
/// the member first and then the qualifier from the root down (`C`, `a`, `b`
/// for `a.b.C`), over the one span of the base. Anything that is not a dotted
/// name of plain identifiers is the single [`OPAQUE_BASE`] marker.
///
/// Spelled here rather than left to `names_under`'s traversal and the sort's
/// tie-break by name, because the order is the only thing that says which
/// segment is the class and how the qualifier reads: `treesitter` keeps the
/// emission order of Python heritage rows that share a span.
fn python_base_names(clause: Node, source: &str) -> Vec<String> {
    python_dotted_segments(clause, source).unwrap_or_else(|| vec![OPAQUE_BASE.to_string()])
}

fn text<'a>(node: Node, source: &'a str) -> &'a str {
    source
        .get(node.start_byte()..node.end_byte())
        .unwrap_or_default()
}

/// A supertype name, stripped of the decoration a grammar leaves attached.
///
/// `Base()` in Kotlin's `delegation_specifier` is a constructor invocation;
/// `public Base` in C++ carries the access specifier; `Base<T>` carries type
/// arguments. All three name the same supertype, and the resolver matches on a
/// symbol name.
fn supertype_name(raw: &str) -> Option<String> {
    let mut name = raw.trim();
    // Drop an access specifier or `virtual` prefix (C++).
    for prefix in ["public ", "private ", "protected ", "virtual "] {
        name = name.trim_prefix(prefix).trim_start();
    }
    // Drop a constructor call (Kotlin, Scala) and then type arguments.
    //
    // Sequentially, not chained: written as one chain, the second
    // `unwrap_or(name)` falls back to the *original* string and silently
    // discards the first strip, so `Base()` came back as `Base()` whenever it
    // carried no type arguments. The integration matrix did not catch it —
    // Kotlin's `delegation_specifier` nests a `user_type` whose text is already
    // bare — which is why the unit test below exercises the function directly.
    let name = match name.split_once('(') {
        Some((head, _)) => head,
        None => name,
    };
    // Strip balanced generic type argument clauses (`<...>`) rather than
    // truncating at the first `<`: `AAClass<String>.BBClass` names `BBClass`,
    // while `Base<String>` still yields `Base`.
    let stripped_generics;
    let name = if name.contains('<') {
        stripped_generics = strip_angle_brackets(name);
        stripped_generics.as_str()
    } else {
        name
    };
    let name = name.trim();
    // Keep the last segment of a qualified name: the resolver indexes symbols
    // by their own name, so `com.example.Base` must be looked up as `Base`.
    let name = name.rsplit(['.', ':']).next().unwrap_or(name).trim();
    // Strip leading type-use annotations on the final segment (e.g. Java
    // `Range.@Nullable Spans` -> `Spans`).
    let name = strip_leading_type_annotations(name);
    (!name.is_empty()
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_alphabetic() || c == '_'))
    .then(|| name.to_string())
}

/// Remove balanced `<...>` generic argument clauses while keeping any `.Inner`
/// segment that follows a closing `>`.
fn strip_angle_brackets(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut depth = 0usize;
    for ch in raw.chars() {
        match ch {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out
}

/// Strip leading `@Annotation` / `@Annotation(...)` prefixes on a type segment.
fn strip_leading_type_annotations(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        let Some(rest) = s.strip_prefix('@') else {
            return s;
        };
        let after_ident =
            rest.trim_start_matches(|c: char| c.is_alphanumeric() || c == '_' || c == '$');
        let after_ws = after_ident.trim_start();
        if let Some(after_open) = after_ws.strip_prefix('(') {
            let mut depth = 1usize;
            let mut end = None;
            for (idx, ch) in after_open.char_indices() {
                match ch {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            end = Some(idx + 1);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            match end {
                Some(idx) => s = &after_open[idx..],
                None => return s,
            }
        } else {
            s = after_ident;
        }
    }
}

/// Node kinds inside a heritage clause that name a modifier, not a supertype.
///
/// C++ makes `public` a *named* child of `base_class_clause`, so recursing over
/// named children without this reports `class W : public Base` as extending two
/// types, one of them called `public`. Stripping the word from the clause text
/// is not enough — the recursion reaches the access specifier as its own node,
/// where there is no prefix left to strip.
fn is_modifier_node(kind: &str) -> bool {
    matches!(
        kind,
        "access_specifier"
            | "virtual"
            | "visibility_modifier"
            | "annotation"
            | "marker_annotation"
            | "comment"
            | "line_comment"
            | "block_comment"
            | "lifetime"
    )
}

/// Node kinds that are a *complete* type reference: stop, do not recurse.
///
/// Java parses `com.example.Base<String>` as
/// `generic_type > scoped_type_identifier > type_identifier × 3` plus a
/// `type_arguments` child. Recursing to the leaves therefore yielded four
/// supertypes — `Base`, `String`, `com` and `example` — three of which are not
/// types at all and one of which is a type argument. Taking the whole node's
/// text and letting `supertype_name` strip the decoration yields the one name
/// the resolver can look up.
///
/// Listed as terminals rather than listing the containers to recurse through,
/// so an unrecognised container still descends and finds its type nodes. The
/// failure mode of the other direction is silence.
fn is_terminal_type_node(kind: &str) -> bool {
    matches!(
        kind,
        "type_identifier"
            | "nested_type_identifier"
            | "scoped_type_identifier"
            | "generic_type"
            | "member_expression"
            | "qualified_name"
            | "scoped_identifier"
            | "user_type"
            | "user_defined_type"
            | "type_name"
            | "identifier"
            | "simple_identifier"
            | "constant"
            | "name"
            | "type"
    )
}

/// Type arguments are not supertypes.
///
/// `class W extends Base<String>` extends `Base`, not `String`. Left in, every
/// generic base class would emit an edge to each of its type parameters.
fn is_type_argument_node(kind: &str) -> bool {
    matches!(kind, "type_arguments" | "type_parameters")
}

/// Every supertype `node` names.
fn names_under(node: Node, source: &str, out: &mut Vec<String>) {
    let mut pending = vec![node];
    while let Some(node) = pending.pop() {
        if crate::treesitter::walk_deadline_passed() {
            return;
        }
        if is_modifier_node(node.kind()) || is_type_argument_node(node.kind()) {
            continue;
        }
        // A JS/TS base is an expression, and `React.Component` arrives as one
        // `member_expression`. Reduced to `Component` alone, it is the same
        // reference as `import { Component } from 'some-lib'`, and which
        // library's contract the class inherits is lost. So it is recorded the
        // way Python's `attribute` base already is — one reference per segment
        // over one span, innermost first — and the resolver, which reduces
        // every heritage name to its last segment, reads the first as before.
        if node.kind() == "member_expression" {
            let written = text(node, source);
            if written.split('.').all(|segment| {
                let segment = segment.trim();
                !segment.is_empty()
                    && segment
                        .chars()
                        .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
            }) {
                out.extend(written.rsplit('.').filter_map(supertype_name));
                continue;
            }
        }
        if is_terminal_type_node(node.kind()) {
            if let Some(name) = supertype_name(text(node, source)) {
                out.push(name);
            }
            continue;
        }
        let start = pending.len();
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if crate::treesitter::walk_deadline_passed() {
                return;
            }
            if !is_modifier_node(child.kind()) && !is_type_argument_node(child.kind()) {
                pending.push(child);
            }
        }
        if pending.len() == start {
            if let Some(name) = supertype_name(text(node, source)) {
                out.push(name);
            }
        } else {
            // A LIFO worklist must visit siblings in the original source order.
            pending[start..].reverse();
        }
    }
}

/// The declaring type's own name, from the container node.
fn declared_type_name<'a>(node: Node, source: &'a str) -> Option<&'a str> {
    if let Some(name) = node.child_by_field_name("name") {
        return Some(text(name, source));
    }
    // Grammars without a `name` field: take the first identifier-ish child.
    let mut cursor = node.walk();
    let found = node.named_children(&mut cursor).find(|child| {
        matches!(
            child.kind(),
            "identifier" | "type_identifier" | "constant" | "name" | "simple_identifier"
        )
    })?;
    Some(text(found, source))
}

/// Heritage clauses for one container node, as `(relation, node)` pairs.
///
/// Returns `None` when this node is not a type declaration in this language,
/// which is the overwhelmingly common case — this runs on every node of every
/// walk, so the miss has to be one `match` on a `&str`.
fn heritage_clauses<'a>(
    node: Node<'a>,
    source: &str,
    lang: &str,
) -> Option<Vec<(Relation, Node<'a>)>> {
    let container = node.kind();
    let interesting = matches!(
        (lang, container),
        (
            "typescript" | "tsx" | "javascript",
            "class_declaration" | "class"
        ) | (
            "typescript" | "tsx",
            "abstract_class_declaration" | "interface_declaration"
        ) | ("python", "class_definition")
            | (
                "java",
                "class_declaration"
                    | "interface_declaration"
                    | "record_declaration"
                    | "enum_declaration"
            )
            | (
                "csharp",
                "class_declaration" | "struct_declaration" | "interface_declaration"
            )
            | ("cpp" | "cuda", "class_specifier" | "struct_specifier")
            | ("ruby", "class" | "module")
            | ("php", "class_declaration" | "interface_declaration")
            | ("swift", "class_declaration" | "protocol_declaration")
            | ("kotlin", "class_declaration" | "object_declaration")
            | (
                "scala",
                "class_definition" | "object_definition" | "trait_definition"
            )
            | ("dart", "class_declaration")
            | ("rust", "impl_item" | "trait_item")
            | ("objc", "class_interface" | "class_implementation")
            | ("solidity", "contract_declaration" | "interface_declaration")
            | ("go", "type_spec")
    );
    if !interesting {
        return None;
    }

    let mut clauses = Vec::new();
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        // Kinds verified against a real parse of each language; see
        // `tests/heritage.rs`.
        let relation = match (lang, child.kind()) {
            // `class_heritage` wraps `extends_clause` and `implements_clause`
            // in TypeScript; in JavaScript it holds the base directly.
            ("typescript" | "tsx" | "javascript", "class_heritage") => {
                collect_ts_heritage(child, &mut clauses);
                continue;
            }
            ("typescript" | "tsx", "extends_type_clause") => Relation::Extends,
            ("rust", "trait_bounds") if container == "trait_item" => Relation::Extends,
            // Python states no relation: `class W(Base, Mixin)` is an
            // `argument_list` and a metaclass keyword argument lives there too.
            // Only the positional entries are bases: `metaclass=M` and any
            // other `k=v` configure the class statement and are not in its MRO.
            // A subscripted base (`Base[int]`) is the base named by its value,
            // and parentheses around a base are no part of it. A positional
            // base that is none of a name, an attribute or a subscript of one
            // (`*mixins`, `make_base()`, `A if c else B`) is still a base, in
            // its position, whose class nothing here can name: it is pushed as
            // it stands and `push_heritage_references` records the
            // [`OPAQUE_BASE`] marker for it.
            ("python", "argument_list") => {
                let mut inner = child.walk();
                for base in child.named_children(&mut inner) {
                    if matches!(
                        base.kind(),
                        "comment" | "keyword_argument" | "dictionary_splat"
                    ) {
                        continue;
                    }
                    clauses.push((Relation::Extends, python_base_expression(base)));
                }
                continue;
            }
            ("java", "superclass") => Relation::Extends,
            ("java", "super_interfaces" | "extends_interfaces") => Relation::Implements,
            ("csharp", "base_list") => Relation::Extends,
            ("cpp" | "cuda", "base_class_clause") => Relation::Extends,
            ("ruby", "superclass") => Relation::Extends,
            ("php", "base_clause") => Relation::Extends,
            ("php", "class_interface_clause") => Relation::Implements,
            ("swift", "inheritance_specifier") => Relation::Extends,
            ("kotlin", "delegation_specifiers" | "delegation_specifier") => Relation::Extends,
            ("scala", "extends_clause") => Relation::Extends,
            ("dart", "superclass") => Relation::Extends,
            ("dart", "interfaces" | "mixins") => Relation::Implements,
            ("solidity", "inheritance_specifier") => Relation::Extends,
            _ => continue,
        };
        clauses.push((relation, child));
    }

    if lang == "rust" {
        collect_rust_impl(node, &mut clauses);
    }
    if lang == "ruby" {
        collect_ruby_mixins(node, source, &mut clauses);
    }
    if lang == "objc" {
        collect_objc_heritage(node, &mut clauses);
    }
    if lang == "go" {
        collect_go_heritage(node, &mut clauses);
    }
    Some(clauses)
}

/// The type name an embedded Go field or interface names.
///
/// `*pkg.Reader` and `pkg.Reader[T]` are one type, `Reader`. Passing the whole
/// `qualified_type` to `names_under` would also emit the package, which is not
/// a supertype. A named field (`Name string`, `a, b int`) is not an embedding
/// and never reaches here.
fn go_embedded_name_node(node: Node<'_>) -> Option<Node<'_>> {
    let mut current = node;
    for _ in 0..4 {
        match current.kind() {
            "pointer_type" | "parenthesized_type" => current = current.named_child(0)?,
            "generic_type" => current = current.child_by_field_name("type")?,
            "qualified_type" => return current.child_by_field_name("name"),
            "type_identifier" => return Some(current),
            _ => return None,
        }
    }
    None
}

/// The package a Go embedding is qualified by: `io` for `io.Reader` and
/// `*io.Reader`, `None` for a type of the declaring package.
///
/// Carried as the reference's receiver so the resolver follows the qualifier
/// through the file's imports, as it does for `pkg.F()`. Without it the
/// embedding reached the resolver as a bare `Reader`, and the global rung
/// bound the standard library's `io.Reader` to an in-repo `usage.Reader`.
fn go_embedding_qualifier(lang: &str, name: Node, source: &str) -> Option<String> {
    if lang != "go" {
        return None;
    }
    let qualified = name.parent().filter(|p| p.kind() == "qualified_type")?;
    qualified
        .child_by_field_name("package")
        .map(|package| text(package, source).to_string())
}

/// Go states embedding by omitting the field name. A struct field with a name,
/// and an interface element that is a method or a union, add no supertype.
/// The grammar does not spell `implements`; an embedded interface is still
/// `Extends` here, and the resolver rewrites it when the target is an indexed
/// interface.
fn collect_go_heritage<'a>(node: Node<'a>, clauses: &mut Vec<(Relation, Node<'a>)>) {
    let Some(body) = node.child_by_field_name("type") else {
        return;
    };
    match body.kind() {
        "struct_type" => {
            let mut cursor = body.walk();
            let Some(list) = body
                .named_children(&mut cursor)
                .find(|child| child.kind() == "field_declaration_list")
            else {
                return;
            };
            let mut fields = list.walk();
            for decl in list.named_children(&mut fields) {
                if decl.kind() != "field_declaration" {
                    continue;
                }
                let mut names = decl.walk();
                if decl
                    .children_by_field_name("name", &mut names)
                    .next()
                    .is_some()
                {
                    continue;
                }
                let Some(ty) = decl.child_by_field_name("type") else {
                    continue;
                };
                if let Some(name) = go_embedded_name_node(ty) {
                    clauses.push((Relation::Extends, name));
                }
            }
        }
        "interface_type" => {
            let mut cursor = body.walk();
            for child in body.named_children(&mut cursor) {
                if child.kind() != "type_elem" || child.named_child_count() != 1 {
                    continue;
                }
                let Some(only) = child.named_child(0).filter(|only| {
                    matches!(
                        only.kind(),
                        "type_identifier" | "qualified_type" | "generic_type"
                    )
                }) else {
                    continue;
                };
                if let Some(name) = go_embedded_name_node(only) {
                    clauses.push((Relation::Extends, name));
                }
            }
        }
        _ => {}
    }
}

/// `include Reader` / `prepend Reader` in a class or module body: the module is
/// in the declarer's ancestor chain, so a bare send the declarer makes can reach
/// the module's methods. `extend` puts the module on the *singleton* and is not
/// an instance ancestor, so it is not a supertype here.
///
/// Only a receiverless send of constants directly in the body: `include` inside
/// a method, a conditional or a block is a runtime decision this does not claim.
fn collect_ruby_mixins<'a>(node: Node<'a>, source: &str, clauses: &mut Vec<(Relation, Node<'a>)>) {
    let Some(body) = node.child_by_field_name("body").or_else(|| {
        let mut cursor = node.walk();
        let found = node
            .named_children(&mut cursor)
            .find(|child| child.kind() == "body_statement");
        found
    }) else {
        return;
    };
    let mut cursor = body.walk();
    for statement in body.named_children(&mut cursor) {
        if statement.kind() != "call" || statement.child_by_field_name("receiver").is_some() {
            continue;
        }
        let is_mixin = statement
            .child_by_field_name("method")
            .is_some_and(|method| matches!(text(method, source), "include" | "prepend"));
        if !is_mixin {
            continue;
        }
        if let Some(arguments) = statement.child_by_field_name("arguments") {
            clauses.push((Relation::Implements, arguments));
        }
    }
}

/// TypeScript separates the two clauses; JavaScript has only the base.
fn collect_ts_heritage<'a>(heritage: Node<'a>, clauses: &mut Vec<(Relation, Node<'a>)>) {
    let mut cursor = heritage.walk();
    let mut saw_clause = false;
    for child in heritage.named_children(&mut cursor) {
        match child.kind() {
            "extends_clause" => {
                saw_clause = true;
                clauses.push((Relation::Extends, child));
            }
            "implements_clause" => {
                saw_clause = true;
                clauses.push((Relation::Implements, child));
            }
            _ => {}
        }
    }
    if !saw_clause {
        // JavaScript: `class_heritage` holds `extends` and the base directly.
        clauses.push((Relation::Extends, heritage));
    }
}

/// The module path a Rust `impl path::Trait for Type` is qualified by:
/// `std::fmt` for `impl std::fmt::Display for Diagnostic`, `crate::foo` for
/// `impl crate::foo::MyTrait<T> for Bar`, `None` for a bare `impl Display`.
///
/// Carried as `receiver_expr` (matching `go_embedding_qualifier`) so the
/// resolver follows the qualifier through Rust's module/import rules instead
/// of reading the bare trait name alone.
fn rust_impl_trait_qualifier(lang: &str, clause: Node, source: &str) -> Option<String> {
    if lang != "rust" {
        return None;
    }
    let mut current = clause;
    for _ in 0..4 {
        match current.kind() {
            "generic_type" => current = current.child_by_field_name("type")?,
            "scoped_type_identifier" => {
                if let Some(path) = current.child_by_field_name("path") {
                    let raw = text(path, source).trim();
                    let normalized: String = raw
                        .split("::")
                        .map(str::trim)
                        .collect::<Vec<_>>()
                        .join("::");
                    return (!normalized.is_empty()).then_some(normalized);
                }
                let raw = text(current, source).trim_start();
                return raw.starts_with("::").then(|| "::".to_string());
            }
            _ => return None,
        }
    }
    None
}

/// `impl Doer for Thing` — the trait is the supertype, the type is the
/// declarer. `impl Thing { … }` names no supertype and must contribute nothing.
///
/// The grammar gives `impl_item` a `trait` field only in the `for` form, which
/// is exactly the discriminator: without it, this is an inherent impl.
fn collect_rust_impl<'a>(node: Node<'a>, clauses: &mut Vec<(Relation, Node<'a>)>) {
    if let Some(trait_node) = node.child_by_field_name("trait") {
        clauses.push((Relation::Implements, trait_node));
    }
}

/// `@interface W : Base <IFace>` — the superclass is the *second* identifier,
/// and the protocol list is a separate node.
///
/// The first identifier is the class being declared, so taking every identifier
/// would make every class its own supertype.
fn collect_objc_heritage<'a>(node: Node<'a>, clauses: &mut Vec<(Relation, Node<'a>)>) {
    let mut cursor = node.walk();
    let mut identifiers = node
        .named_children(&mut cursor)
        .filter(|child| child.kind() == "identifier");
    let _declared = identifiers.next();
    if let Some(superclass) = identifiers.next() {
        clauses.push((Relation::Extends, superclass));
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "parameterized_arguments" || child.kind() == "protocol_qualifiers" {
            clauses.push((Relation::Implements, child));
        }
    }
}

/// Record every supertype this node names, attributed to the type that names it.
///
/// Called once per node from `walk_tree`. The `heritage_clauses` miss is one
/// string match, so the cost on a node that is not a type declaration — which
/// is nearly all of them — is a `match` and a return.
pub(crate) fn push_heritage_references(
    node: Node,
    source: &str,
    lang: &str,
    file_symbol_name: &str,
    references: &mut Vec<ExtractedReference>,
) {
    let Some(clauses) = heritage_clauses(node, source, lang) else {
        return;
    };
    if clauses.is_empty() {
        return;
    }

    // Rust attributes the impl to the type, not to the `impl` block, which has
    // no name of its own. For C++/CUDA/ObjC, reuse `c_family_declaration` so
    // namespace-qualified types (`file::mlx.core.Derived`) and nested types
    // match the emitted symbol identity exactly.
    let (declarer, enclosing) = if crate::treesitter::is_c_family_grammar(lang) {
        if let Some(decl) = crate::treesitter::c_family_declaration(node, source) {
            let enclosing = decl.qualified(file_symbol_name);
            (decl.name, enclosing)
        } else {
            let Some(declarer) = declared_type_name(node, source).and_then(supertype_name) else {
                return;
            };
            let enclosing = format!("{file_symbol_name}::{declarer}");
            (declarer, enclosing)
        }
    } else {
        let declarer = if lang == "rust" && node.kind() == "impl_item" {
            node.child_by_field_name("type").and_then(|n| {
                let raw = text(n, source);
                supertype_name(raw).or_else(|| {
                    (crate::treesitter::rust_type_name(n, source, 0).as_deref() == Some("[T]"))
                        .then(|| "[T]".to_string())
                })
            })
        } else {
            declared_type_name(node, source).and_then(supertype_name)
        };
        let Some(declarer) = declarer else {
            // No declaring type means an edge with one endpoint, which is not an
            // edge. Dropping is the honest outcome; inventing a source symbol would
            // attribute the supertype to the file and claim the file extends it.
            return;
        };
        let enclosing = format!("{file_symbol_name}::{declarer}");
        (declarer, enclosing)
    };

    for (relation, clause) in clauses {
        let names = if lang == "python" {
            python_base_names(clause, source)
        } else {
            let mut names = Vec::new();
            names_under(clause, source, &mut names);
            names
        };
        // A type never extends itself, so a base that is exactly the declarer's
        // own bare name is dropped. Python's one-segment base is the only
        // shape that can be the bare name; a segment of a dotted base is one
        // part of a different name (`class Model(models.Model)` extends
        // `models.Model`) and is never dropped by comparison with the declarer.
        let own_bare_name = lang == "python" && names.len() == 1;
        for name in names {
            if (lang != "python" || own_bare_name) && name == declarer {
                continue;
            }
            references.push(ExtractedReference {
                name,
                kind: relation.reference_kind(),
                span: Span {
                    start_byte: clause.start_byte(),
                    end_byte: clause.end_byte(),
                },
                enclosing_symbol: Some(enclosing.clone()),
                assigned_to: None,
                receiver_expr: go_embedding_qualifier(lang, clause, source)
                    .or_else(|| rust_impl_trait_qualifier(lang, clause, source)),
                access_mode: None,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_supertype_name_is_stripped_of_grammar_decoration() {
        assert_eq!(supertype_name("Base"), Some("Base".to_string()));
        assert_eq!(supertype_name("public Base"), Some("Base".to_string()));
        assert_eq!(supertype_name("Base()"), Some("Base".to_string()));
        assert_eq!(supertype_name("Base<T>"), Some("Base".to_string()));
        assert_eq!(
            supertype_name("com.example.Base"),
            Some("Base".to_string()),
            "the resolver indexes symbols by their own name"
        );
        assert_eq!(supertype_name(""), None);
        assert_eq!(supertype_name("   "), None);
        assert_eq!(
            supertype_name("123"),
            None,
            "a supertype name starts like an identifier"
        );
    }
}
