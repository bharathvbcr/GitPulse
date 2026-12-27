//! A declared field's type, for every grammar that declares one.
//!
//! `h.engine.tick()` and `lease.revalidate()` name a method on whatever
//! `engine` and `lease` are, and a typed field declaration is the file's own
//! written answer. Without it the resolver reaches `UninferredReceiver` and the
//! method reads as callerless.
//!
//! # What the 57% is, and is not
//!
//! 57% of this workspace's `UninferredReceiver` rows, and 60% of an independent
//! Swift corpus's, have a bare lowercase identifier for a receiver —
//! `directory`, `lock`, `workspace`. That is the **opportunity size**: the share
//! of rows shaped like something a field declaration *could* answer. It is not
//! a predicted reduction, and this module does not deliver one anywhere near it,
//! because most of those receivers are locals, or fields whose type the author
//! never wrote, or fields typed by a collection this module refuses on purpose.
//!
//! Nor is `unresolved_uninferred_receiver` the number to read it against. Every
//! `Type` reference this module emits is itself an attribution site, so reading
//! more declarations *adds* rows to the denominator while resolving others: on a
//! 306-file Swift corpus the total unresolved count rose from 47,217 to 48,748
//! in the same build where unexplained sites fell by 218 and the dead-symbol
//! list returned to its untouched baseline. Judge it on edges and on explained
//! share, and only against a corpus held identical across the two builds —
//! measured that way here, `uninferred_receiver` fell 66,083 to 66,017 and edges
//! rose 35,476 to 35,530. A run that indexes this module's own new files is
//! comparing two different corpora and will show the count going up.
//!
//! The evidence was already consumed: [`Resolver::field_type_on`] reads
//! `declared_types["{file}:{name}@type"]`, written from any `Type` reference
//! carrying `assigned_to`. It was only ever *produced* by two grammars. Rust
//! grew the arm first and Go copied it, each with its own owner walk and its own
//! type reducer, and the Go copy's comment records the cost of the gap it was
//! closing — "Rust already emits this; Go did not, so every method reached only
//! through a typed field stayed untyped." That sentence was true of the other
//! twenty-nine grammars when it was written.
//!
//! This module is that arm, once, for all of them. Both originals are deleted
//! rather than left beside it: a third copy is how the second one happened.
//!
//! # Where it runs
//!
//! At the universal seam at the end of `treesitter::extract_node`, beside
//! `langimports::extract_imports`, and for its reason — Rust, Go, Python and
//! HCL reach the walk through *specialised* `match lang` arms, and the C family
//! through `c_family`, so an inner position silently excludes whichever
//! language gains a specialised arm next.
//!
//! # What it refuses
//!
//! A wrapper that denotes the same value is unwrapped — a reference, a pointer,
//! an optional. A generic reduces to its head, because `Box<Lease>` is a `Box`
//! and `List<Lease>` is a `List`.
//!
//! A **collection is not its element**, and that is the line this module holds:
//! `var many: [Lease]` makes `many.first()` a call on `Array`, not on `Lease`,
//! so an array, slice, map, tuple or function type yields nothing at all.
//! Answering `Lease` there would hand the resolver a confident wrong type, and
//! a wrong `DETERMINISTIC` edge is worse than the missing one it replaces.
//! Both original arms already abstained here; the rule is theirs, made explicit.

use crate::syntax::Node;

use crate::model::{ExtractedReference, ReferenceKind};
use crate::treesitter::{
    bounded_parent, get_child_text, get_node_text, go_type_qualifier, is_callable_node, node_span,
};

/// Push the `Type` reference a field declaration states, if this node is one.
///
/// Called per AST node in the hottest loop in the workspace, so the shape is a
/// single `match` on the language key and an early return for the overwhelming
/// majority of nodes, which are not field declarations in any grammar.
pub(crate) fn extract_field_type(
    lang: &str,
    node: Node,
    source: &str,
    file_symbol_name: &str,
    references: &mut Vec<ExtractedReference>,
) -> Option<()> {
    if lang == "rust" && node.kind() == "ordered_field_declaration_list" {
        return extract_rust_tuple_struct_fields(node, source, file_symbol_name, references);
    }
    let field = field_of(lang, node, source)?;
    if field.name.is_empty() {
        return None;
    }
    // A Java parameter or typed local is the enclosing method's, never a field of
    // the type around it: the owner walk below does not stop at a constructor,
    // so a constructor parameter would be typed as a field of its class. Only a
    // record component, written in the record's header, is both.
    let java_binding =
        lang == "java" && node.kind() != "field_declaration" && !java_is_record_component(node);
    let csharp_binding = lang == "csharp"
        && !matches!(node.kind(), "field_declaration" | "property_declaration")
        && !csharp_is_record_component(node);
    let enclosing = if matches!(lang, "c" | "cpp" | "cuda") {
        if node.kind() == "declaration" {
            if !c_is_in_function(node) {
                return None;
            }
            crate::langcalls::scope::enclosing_emitted_symbol(node, source, lang, file_symbol_name)?
        } else {
            let owner = crate::treesitter::c_enclosing_type(node, source)?;
            match crate::treesitter::c_enclosing_namespace(node, source) {
                Some(ns) => format!("{file_symbol_name}::{ns}.{owner}"),
                None => format!("{file_symbol_name}::{owner}"),
            }
        }
    } else {
        match owning_type_name(node, source).filter(|_| !java_binding && !csharp_binding) {
            Some(owner) => format!("{file_symbol_name}::{owner}"),
            // A Kotlin parameter, or a typed local, is the enclosing function's: the
            // owner walk stops at a callable, and the binding is that callable's.
            None if lang == "kotlin" || lang == "php" => {
                crate::langcalls::scope::enclosing_emitted_symbol(
                    node,
                    source,
                    lang,
                    file_symbol_name,
                )?
            }
            None if java_binding && java_binding_is_in_a_callable(node) => {
                crate::langcalls::scope::enclosing_emitted_symbol(
                    node,
                    source,
                    lang,
                    file_symbol_name,
                )?
            }
            None if csharp_binding && csharp_binding_is_in_a_callable(node) => {
                crate::langcalls::scope::enclosing_emitted_symbol(
                    node,
                    source,
                    lang,
                    file_symbol_name,
                )?
            }
            None => return None,
        }
    };
    // A Rust collection field (`Vec<T>`, `VecDeque<T>`, `HashSet<T>`,
    // `BTreeSet<T>`, `&[T]`, `[T; N]`, through `&`/`Arc`/`Rc`/`Box`) records
    // its element type in its own slot (`model::RUST_ELEMENT_SLOT`) before the
    // nominal-type early return below so slice/array fields are covered too.
    if lang == "rust" {
        if let Some(ty_node) = node.child_by_field_name("type") {
            if let Some((slot, held)) = crate::treesitter::rust_container_target(ty_node, source) {
                references.push(ExtractedReference {
                    name: held,
                    kind: ReferenceKind::Type,
                    span: node_span(node),
                    enclosing_symbol: Some(enclosing.clone()),
                    assigned_to: Some(format!("{}{slot}", field.name)),
                    receiver_expr: None,
                    access_mode: None,
                });
            }
            let raw_ty = get_node_text(ty_node, source);
            if let Some(elem) = crate::rustsig::peel_collection_element(&raw_ty) {
                references.push(ExtractedReference {
                    name: elem.to_string(),
                    kind: ReferenceKind::Type,
                    span: node_span(node),
                    enclosing_symbol: Some(enclosing.clone()),
                    assigned_to: Some(format!("{}{}", field.name, crate::model::RUST_ELEMENT_SLOT)),
                    receiver_expr: None,
                    access_mode: None,
                });
            }
        }
    }
    // Both halves are gated on the type resolving, which is the original Go
    // arm's shape and not an accident of it: a package qualifier with no type
    // beside it says a field came from somewhere without saying what it is, and
    // `field_type_on` has nothing to do with the first fact alone.
    let type_name = field.type_name.filter(|name| !name.is_empty())?;
    let span = node_span(node);
    // Go names a foreign type through its package (`*pkg.Lease`), and that is
    // the half saying which file the type lives in. `declared_types` namespaces
    // it under `@mod` rather than `@type`, so the two cannot overwrite.
    let qualifier = field.qualifier.filter(|q| !q.is_empty());
    let has_qualifier = qualifier.is_some();
    if let Some(qualifier) = qualifier {
        references.push(ExtractedReference {
            name: qualifier,
            kind: ReferenceKind::TypeQualifier,
            span: span.clone(),
            enclosing_symbol: Some(enclosing.clone()),
            assigned_to: Some(field.name.clone()),
            receiver_expr: None,
            access_mode: None,
        });
    }
    // A field held through `Arc`/`Rc`/`Box` records the wrapper in its own
    // slot (see `model::RUST_HELD_BY`): its type is the operand, and the
    // wrapper is what answers `clone`/`as_ref` on it.
    if lang == "rust" {
        if let Some(wrapper) = node
            .child_by_field_name("type")
            .and_then(|ty| crate::treesitter::rust_holding_wrapper(ty, source))
        {
            references.push(ExtractedReference {
                name: wrapper,
                kind: ReferenceKind::Type,
                span: span.clone(),
                enclosing_symbol: Some(enclosing.clone()),
                assigned_to: Some(format!("{}{}", field.name, crate::model::RUST_HELD_BY)),
                receiver_expr: None,
                access_mode: None,
            });
        }
    }
    // A `Weak<T>` field also records the `T` its `upgrade()` yields, in its
    // own slot (see `model::RUST_UPGRADE_SLOT`).
    if lang == "rust" {
        if let Some(target) = node
            .child_by_field_name("type")
            .and_then(|ty| crate::treesitter::rust_weak_target(ty, source))
            .filter(|target| {
                !crate::treesitter::rust_is_enclosing_type_parameter(node, source, target)
            })
        {
            references.push(ExtractedReference {
                name: target,
                kind: ReferenceKind::Type,
                span: span.clone(),
                enclosing_symbol: Some(enclosing.clone()),
                assigned_to: Some(format!("{}{}", field.name, crate::model::RUST_UPGRADE_SLOT)),
                receiver_expr: None,
                access_mode: None,
            });
        }
    }
    // PHP 8 constructor property promotion (`public function __construct(private Client $client)`):
    // the parameter is a property of the enclosing class (`owning_type_name`
    // walks out past `method_declaration`, so `enclosing` is the class) AND a
    // local parameter of `__construct`, so emit the callable-scoped binding too.
    if lang == "php" && php_is_promoted_parameter(node) {
        if let Some(callable) =
            crate::langcalls::scope::enclosing_emitted_symbol(node, source, lang, file_symbol_name)
                .filter(|callable| *callable != enclosing)
        {
            references.push(ExtractedReference {
                name: type_name.clone(),
                kind: ReferenceKind::Type,
                span: span.clone(),
                enclosing_symbol: Some(callable),
                assigned_to: Some(field.name.clone()),
                receiver_expr: None,
                access_mode: None,
            });
        }
    }
    if lang == "rust"
        && !has_qualifier
        && crate::treesitter::rust_is_enclosing_type_parameter(node, source, &type_name)
    {
        return Some(());
    }
    references.push(ExtractedReference {
        name: type_name,
        kind: ReferenceKind::Type,
        span,
        enclosing_symbol: Some(enclosing),
        assigned_to: Some(field.name),
        receiver_expr: None,
        access_mode: None,
    });
    Some(())
}

/// Emit `Type` references with numeric field names (`"0"`, `"1"`, ...) for a
/// Rust tuple struct's `ordered_field_declaration_list`.
///
/// Only runs when the direct parent is `struct_item`, so enum tuple variants
/// (`enum E { A(Inner) }`) never emit fields onto the enclosing `enum_item`.
fn extract_rust_tuple_struct_fields(
    node: Node,
    source: &str,
    file_symbol_name: &str,
    references: &mut Vec<ExtractedReference>,
) -> Option<()> {
    if !bounded_parent(node).is_some_and(|parent| parent.kind() == "struct_item") {
        return None;
    }
    let owner = owning_type_name(node, source)?;
    let enclosing = format!("{file_symbol_name}::{owner}");
    let mut cursor = node.walk();
    let mut field_index = 0usize;
    for child in node.named_children(&mut cursor) {
        if child.is_extra() || matches!(child.kind(), "attribute_item" | "visibility_modifier") {
            continue;
        }
        let field_name = field_index.to_string();
        field_index += 1;
        let span = node_span(child);
        if let Some((slot, held)) = crate::treesitter::rust_container_target(child, source) {
            references.push(ExtractedReference {
                name: held,
                kind: ReferenceKind::Type,
                span: span.clone(),
                enclosing_symbol: Some(enclosing.clone()),
                assigned_to: Some(format!("{field_name}{slot}")),
                receiver_expr: None,
                access_mode: None,
            });
        }
        let raw_ty = get_node_text(child, source);
        if let Some(elem) = crate::rustsig::peel_collection_element(&raw_ty) {
            references.push(ExtractedReference {
                name: elem.to_string(),
                kind: ReferenceKind::Type,
                span: span.clone(),
                enclosing_symbol: Some(enclosing.clone()),
                assigned_to: Some(format!("{field_name}{}", crate::model::RUST_ELEMENT_SLOT)),
                receiver_expr: None,
                access_mode: None,
            });
        }
        let Some(type_name) = crate::treesitter::rust_type_name(child, source, 0)
            .filter(|name| !crate::treesitter::is_rust_primitive_or_slice_type(name))
            .filter(|name| !name.is_empty())
        else {
            continue;
        };
        let qualifier =
            crate::treesitter::rust_type_qualifier(child, source, 0).filter(|q| !q.is_empty());
        let has_qualifier = qualifier.is_some();
        if let Some(qualifier) = qualifier {
            references.push(ExtractedReference {
                name: qualifier,
                kind: ReferenceKind::TypeQualifier,
                span: span.clone(),
                enclosing_symbol: Some(enclosing.clone()),
                assigned_to: Some(field_name.clone()),
                receiver_expr: None,
                access_mode: None,
            });
        }
        if let Some(wrapper) = crate::treesitter::rust_holding_wrapper(child, source) {
            references.push(ExtractedReference {
                name: wrapper,
                kind: ReferenceKind::Type,
                span: span.clone(),
                enclosing_symbol: Some(enclosing.clone()),
                assigned_to: Some(format!("{field_name}{}", crate::model::RUST_HELD_BY)),
                receiver_expr: None,
                access_mode: None,
            });
        }
        if let Some(target) = crate::treesitter::rust_weak_target(child, source).filter(|target| {
            !crate::treesitter::rust_is_enclosing_type_parameter(node, source, target)
        }) {
            references.push(ExtractedReference {
                name: target,
                kind: ReferenceKind::Type,
                span: span.clone(),
                enclosing_symbol: Some(enclosing.clone()),
                assigned_to: Some(format!("{field_name}{}", crate::model::RUST_UPGRADE_SLOT)),
                receiver_expr: None,
                access_mode: None,
            });
        }
        if !has_qualifier
            && crate::treesitter::rust_is_enclosing_type_parameter(node, source, &type_name)
        {
            continue;
        }
        references.push(ExtractedReference {
            name: type_name,
            kind: ReferenceKind::Type,
            span,
            enclosing_symbol: Some(enclosing.clone()),
            assigned_to: Some(field_name),
            receiver_expr: None,
            access_mode: None,
        });
    }
    Some(())
}

/// Whether this build reads field types for `lang`, asked of the dispatcher.
///
/// The derivation, in `langimports`' sense: `FIELD_TYPE_LANGUAGES` is checked
/// against *this*, so an arm without an entry or an entry without an arm fails
/// the build rather than being noticed by a corpus probe later.
pub fn extracts_field_types(lang: &str) -> bool {
    field_node_kinds(lang).is_some()
}

/// The language keys this module reads field types for.
///
/// Hand-written only in the sense that the registry test wants a `&[&str]` to
/// iterate; [`extracts_field_types`] is the derivation it is checked against.
pub const FIELD_TYPE_LANGUAGES: &[&str] = &[
    "c",
    "cpp",
    "csharp",
    "cuda",
    "dart",
    "go",
    "java",
    "kotlin",
    "objc",
    "pascal",
    "php",
    "python",
    "rust",
    "scala",
    "solidity",
    "swift",
    "tsx",
    "typescript",
];

/// One field declaration, reduced to what `declared_types` is keyed by.
struct FieldType {
    name: String,
    type_name: Option<String>,
    /// Go only: the package a foreign type is named through.
    qualifier: Option<String>,
}

/// The node kind a field declaration has in `lang`, or `None` for a grammar
/// with no typed field to read.
///
/// Six grammars spell it `field_declaration` and mean six different interior
/// shapes, and three spell a property `property_declaration` and likewise, so
/// this cannot be a match on kind alone: the language key selects the reader,
/// and the kind only gets it to the right one quickly.
///
/// A `match` rather than a table scan, and for the reason `langimports` gives
/// its own dispatcher — this runs per AST node in `treesitter`'s walk, the
/// hottest loop in the workspace, and the compiler turns a string match into a
/// length-and-prefix switch where a `&[(&str, _)]` scan stays eighteen
/// comparisons. [`extracts_field_types`] asks it, so the published list cannot
/// drift from the arms.
pub(crate) fn field_node_kinds(lang: &str) -> Option<&'static [&'static str]> {
    Some(match lang {
        // Metal borrows the `cpp` grammar and arrives here as `cpp`, exactly as
        // it does in `langimports`.
        "c" | "cpp" | "cuda" => &["field_declaration", "declaration"],
        "go" => &["field_declaration"],
        "rust" => &["field_declaration", "ordered_field_declaration_list"],
        // A Java binding is typed where it is written: a field, a method
        // parameter (which is also a record component when it sits in a record
        // header), a typed local, a loop variable and a type pattern.
        "java" => &[
            "field_declaration",
            "formal_parameter",
            "local_variable_declaration",
            "enhanced_for_statement",
            "instanceof_expression",
            "type_pattern",
        ],
        "csharp" => &[
            "field_declaration",
            "property_declaration",
            "parameter",
            "local_declaration_statement",
            "foreach_statement",
            "declaration_pattern",
        ],
        "dart" => &["declaration"],
        "kotlin" => &["property_declaration", "class_parameter", "parameter"],
        "php" => &[
            "property_declaration",
            "simple_parameter",
            "property_promotion_parameter",
        ],
        "swift" => &["property_declaration"],
        "objc" => &["struct_declaration"],
        "pascal" => &["declField"],
        // Python has no field declaration; an annotated assignment is one.
        "python" => &["assignment"],
        "scala" => &["val_definition", "var_definition"],
        "solidity" => &["state_variable_declaration"],
        // ArkTS routes to `typescript`; TSX is its own grammar key.
        "tsx" | "typescript" => &[
            "public_field_definition",
            "property_signature",
            "required_parameter",
            "optional_parameter",
        ],
        _ => return None,
    })
}

/// Read `node` as a field declaration in `lang`, or `None` when it is not one.
fn field_of(lang: &str, node: Node, source: &str) -> Option<FieldType> {
    let kinds = field_node_kinds(lang)?;
    let kind = node.kind();
    if !kinds.contains(&kind) {
        return None;
    }
    let plain = |name: Option<String>, type_node: Option<Node>| {
        Some(FieldType {
            name: name?,
            type_name: type_node.and_then(|ty| nominal_type_name(ty, source, 0)),
            qualifier: None,
        })
    };
    match lang {
        // `name:` and `type:` are both direct fields.
        "java" => java_field(node, source),
        // Rust reads a field's written type exactly as it reads a parameter's
        // (`rust_type_name`): `Arc<Runtime>`, `Rc<T>` and `Box<T>` are their
        // operand, because a method call sees through them (`crate::deref`).
        // Read as "a generic is its head", every `self.rt.run()` on an
        // `rt: Arc<Runtime>` field was typed `Arc` and bound to nothing —
        // measured on tessl and ojas, 2026-12-01 — while the same call on a
        // parameter of the same type resolved.
        "rust" => Some(FieldType {
            name: get_child_text(node, "name", source)?,
            type_name: node
                .child_by_field_name("type")
                .and_then(|ty| crate::treesitter::rust_type_name(ty, source, 0))
                .filter(|name| !crate::treesitter::is_rust_primitive_or_slice_type(name)),
            qualifier: node
                .child_by_field_name("type")
                .and_then(|ty| crate::treesitter::rust_type_qualifier(ty, source, 0)),
        }),
        "solidity" => plain(
            get_child_text(node, "name", source).or_else(|| {
                // Java puts the name one level down, on the declarator.
                let declarator = node.child_by_field_name("declarator")?;
                get_child_text(declarator, "name", source)
            }),
            node.child_by_field_name("type"),
        ),
        // Go additionally records the package a foreign type is named through.
        "go" => {
            let type_node = node.child_by_field_name("type");
            Some(FieldType {
                name: get_child_text(node, "name", source)?,
                type_name: type_node.and_then(|ty| nominal_type_name(ty, source, 0)),
                qualifier: type_node.and_then(|ty| go_type_qualifier(ty, source, 0)),
            })
        }
        // C/C++/CUDA fields and function-scoped local declarations; smart
        // pointers unwrap through `CPP_DEREF_TRANSPARENT` via `c_type_name`.
        "c" | "cpp" | "cuda" => c_field(node, source),
        // C# bindings: fields, properties, parameters, typed locals (skipping
        // `var`), `foreach` variables, and declaration patterns.
        "csharp" => csharp_field(node, source),
        // Swift's `name:` is a pattern wrapping the binding; the type sits in a
        // sibling `type_annotation` rather than on a `type:` field. A property
        // wrapper with no annotation states its type on `wrappedValue`.
        "swift" => {
            let name = node
                .child_by_field_name("name")
                .and_then(|pattern| declarator_name(pattern, source, 0));
            let annotation = node
                .named_children(&mut node.walk())
                .find(|child| child.kind() == "type_annotation");
            let type_name = if let Some(annotation) = annotation {
                nominal_type_name(annotation, source, 0)
            } else {
                crate::swiftscope::property_wrapper_wrapped_type(node, source)
            };
            Some(FieldType {
                name: name?,
                type_name,
                qualifier: None,
            })
        }
        // Kotlin pairs them positionally inside `variable_declaration`, and a
        // parameter pairs its name and type as two bare siblings.
        "kotlin" => kotlin_field(node, source),
        // PHP's name is a `$`-sigil variable inside a `property_element`,
        // `simple_parameter`, or PHP 8 `property_promotion_parameter`, and the
        // sigil is part of how every variable receiver in the language is spelled.
        "php" => match kind {
            "property_declaration" => {
                let element = node
                    .named_children(&mut node.walk())
                    .find(|child| child.kind() == "property_element")?;
                plain(
                    get_child_text(element, "name", source),
                    node.child_by_field_name("type"),
                )
            }
            "simple_parameter" | "property_promotion_parameter" => {
                let name = node.child_by_field_name("name").and_then(|name_node| {
                    if name_node.kind() == "variable_name" {
                        Some(get_node_text(name_node, source))
                    } else {
                        name_node
                            .named_children(&mut name_node.walk())
                            .find(|child| child.kind() == "variable_name")
                            .map(|child| get_node_text(child, source))
                    }
                });
                plain(name, node.child_by_field_name("type"))
            }
            _ => None,
        },
        "scala" => plain(
            get_child_text(node, "pattern", source),
            node.child_by_field_name("type"),
        ),
        "typescript" | "tsx" => ts_field(node, source),
        // Dart lists the names a single type declares.
        "dart" => {
            let list = node
                .named_children(&mut node.walk())
                .find(|child| child.kind() == "initialized_identifier_list")?;
            let first = list
                .named_children(&mut list.walk())
                .find(|child| child.kind() == "initialized_identifier")?;
            plain(
                get_child_text(first, "name", source),
                node.named_children(&mut node.walk())
                    .find(|child| child.kind() == "type"),
            )
        }
        // Objective-C states the type and the declarator as bare siblings.
        "objc" => {
            let declarator = node
                .named_children(&mut node.walk())
                .find(|child| child.kind() == "struct_declarator")?;
            plain(
                declarator_name(declarator, source, 0),
                node.named_children(&mut node.walk())
                    .find(|child| is_type_bearing(child.kind())),
            )
        }
        "pascal" => plain(
            get_child_text(node, "name", source),
            node.child_by_field_name("type"),
        ),
        // Python has no field declaration: an annotated assignment is one,
        // whether written in the class body (`lease: Lease`) or against `self`
        // in a method (`self.lease: Lease = …`), which is the common idiom.
        "python" => {
            let type_node = node.child_by_field_name("type")?;
            let target = node.child_by_field_name("left")?;
            let name = match target.kind() {
                "identifier" => get_node_text(target, source),
                // `self.lease` — the attribute is the field, the receiver is not.
                "attribute" => get_child_text(target, "attribute", source)?,
                _ => return None,
            };
            plain(Some(name), Some(type_node))
        }
        _ => None,
    }
}

/// A C/C++/CUDA field or function-scoped local declaration.
///
/// Smart pointers in `crate::deref::CPP_DEREF_TRANSPARENT` (`unique_ptr`,
/// `shared_ptr`) unwrap to their inner type via `c_type_name`, while
/// non-transparent templates (`std::vector<T>`, `std::weak_ptr<T>`) keep their
/// head. Primitives, `auto`, arrays, and function prototypes are refused.
fn c_field(node: Node, source: &str) -> Option<FieldType> {
    let name = node
        .child_by_field_name("declarator")
        .and_then(|d| c_declarator_name(d, source, 0))?;
    let type_node = node.child_by_field_name("type")?;
    if c_type_is_refused(type_node, source) {
        return None;
    }
    Some(FieldType {
        name,
        type_name: crate::treesitter::c_type_name(type_node, source, 0),
        qualifier: None,
    })
}

/// Whether a C/C++/CUDA type node names no nominal user type: builtins,
/// `auto`, anonymous aggregates, or a deref-transparent wrapper around one.
pub(crate) fn c_type_is_refused(ty: Node, source: &str) -> bool {
    match ty.kind() {
        "primitive_type" | "sized_type_specifier" | "placeholder_type_specifier" => true,
        "struct_specifier" | "union_specifier" | "enum_specifier" | "class_specifier" => {
            ty.child_by_field_name("name").is_none()
        }
        "qualified_identifier" | "scoped_type_identifier" => ty
            .child_by_field_name("name")
            .is_some_and(|name| c_type_is_refused(name, source)),
        "template_type" => {
            let is_transparent = ty
                .child_by_field_name("name")
                .map(|name| get_node_text(name, source))
                .map(|text| text.rsplit("::").next().unwrap_or(&text).trim().to_string())
                .is_some_and(|bare| crate::deref::CPP_DEREF_TRANSPARENT.contains(&bare.as_str()));
            if !is_transparent {
                return false;
            }
            let Some(args) = ty.child_by_field_name("arguments") else {
                return false;
            };
            let mut cursor = args.walk();
            let named: Vec<Node> = args.named_children(&mut cursor).collect();
            match named.as_slice() {
                [only] => {
                    let inner = only.child_by_field_name("type").unwrap_or(*only);
                    c_type_is_refused(inner, source)
                }
                _ => false,
            }
        }
        _ => false,
    }
}

/// Bare name of a C/C++/CUDA declarator, refusing array and function
/// declarators so arrays and forward prototypes emit no receiver type.
fn c_declarator_name(node: Node, source: &str, depth: usize) -> Option<String> {
    if depth > 8 {
        return None;
    }
    match node.kind() {
        "array_declarator" | "function_declarator" => None,
        "identifier" | "field_identifier" | "type_identifier" => {
            let text = get_node_text(node, source);
            (!text.is_empty()).then_some(text)
        }
        "init_declarator" => node
            .child_by_field_name("declarator")
            .and_then(|inner| c_declarator_name(inner, source, depth + 1)),
        "pointer_declarator" | "reference_declarator" | "attributed_declarator" => {
            if let Some(inner) = node.child_by_field_name("declarator") {
                c_declarator_name(inner, source, depth + 1)
            } else {
                node.named_children(&mut node.walk())
                    .find_map(|child| c_declarator_name(child, source, depth + 1))
            }
        }
        "parenthesized_declarator" => node
            .named_children(&mut node.walk())
            .find_map(|child| c_declarator_name(child, source, depth + 1)),
        _ => None,
    }
}

/// Whether a C/C++/CUDA `declaration` sits inside a `function_definition`
/// rather than at file or namespace scope.
fn c_is_in_function(node: Node) -> bool {
    let mut ancestor = bounded_parent(node);
    while let Some(parent) = ancestor {
        match parent.kind() {
            "function_definition" => return true,
            "translation_unit" => return false,
            _ => ancestor = bounded_parent(parent),
        }
    }
    false
}

/// A Java binding and the type it is written with: a field, a parameter, a typed
/// local, an enhanced-`for` variable, or the name an `instanceof` or a `case`
/// type pattern introduces.
///
/// `var` states no type, so it yields none: typing `var p = make()` as a class
/// called `var` would hand the resolver a name it can never match, and the
/// initializer shape is what types such a local. A declaration of several
/// variables (`Point a, b;`) is typed by its first, which is the whole
/// declaration's type.
fn java_field(node: Node, source: &str) -> Option<FieldType> {
    let typed = |name: Option<String>, type_node: Option<Node>| {
        let type_node = type_node.filter(|ty| get_node_text(*ty, source) != "var")?;
        Some(FieldType {
            name: name?,
            type_name: nominal_type_name(type_node, source, 0),
            qualifier: None,
        })
    };
    match node.kind() {
        "field_declaration" | "local_variable_declaration" => typed(
            node.child_by_field_name("declarator")
                .and_then(|declarator| get_child_text(declarator, "name", source)),
            node.child_by_field_name("type"),
        ),
        "formal_parameter" | "enhanced_for_statement" => typed(
            get_child_text(node, "name", source),
            node.child_by_field_name("type"),
        ),
        "instanceof_expression" => typed(
            get_child_text(node, "name", source),
            node.child_by_field_name("right"),
        ),
        // `case Circle c ->`: the type and the binding are two bare children.
        "type_pattern" => {
            let mut cursor = node.walk();
            let mut named = node.named_children(&mut cursor);
            let type_node = named.next()?;
            let binding = named.next().filter(|name| name.kind() == "identifier")?;
            typed(Some(get_node_text(binding, source)), Some(type_node))
        }
        _ => None,
    }
}

/// Whether `node` is a component in a record's header: `x` in `record P(int x)`.
fn java_is_record_component(node: Node) -> bool {
    node.kind() == "formal_parameter"
        && bounded_parent(node)
            .and_then(bounded_parent)
            .is_some_and(|record| record.kind() == "record_declaration")
}

/// Whether a Java binding is written inside a method or constructor body (or a
/// lambda in one), as opposed to at a type's own level.
///
/// The walk ends at the first declaration boundary: a callable means the
/// binding is its own, a type body means it is not.
fn java_binding_is_in_a_callable(node: Node) -> bool {
    let mut ancestor = bounded_parent(node);
    while let Some(parent) = ancestor {
        match parent.kind() {
            "method_declaration"
            | "constructor_declaration"
            | "compact_constructor_declaration" => return true,
            "class_body"
            | "interface_body"
            | "enum_body"
            | "annotation_type_body"
            | "record_declaration"
            | "program" => return false,
            _ => ancestor = bounded_parent(parent),
        }
    }
    false
}

/// A C# binding and the type it is written with: a field, property, parameter
/// (including record primary-constructor parameters), typed local (skipping
/// `var`), `foreach` loop variable, or `declaration_pattern` (`x is Order o`).
fn csharp_field(node: Node, source: &str) -> Option<FieldType> {
    let typed = |name: Option<String>, type_node: Option<Node>| {
        let type_node = type_node
            .filter(|ty| ty.kind() != "implicit_type" && get_node_text(*ty, source) != "var")?;
        Some(FieldType {
            name: name?,
            type_name: nominal_type_name(type_node, source, 0),
            qualifier: None,
        })
    };
    match node.kind() {
        "property_declaration" | "parameter" => typed(
            get_child_text(node, "name", source),
            node.child_by_field_name("type"),
        ),
        "field_declaration" | "local_declaration_statement" => {
            let declaration = node
                .named_children(&mut node.walk())
                .find(|child| child.kind() == "variable_declaration")?;
            let declarator = declaration
                .named_children(&mut declaration.walk())
                .find(|child| child.kind() == "variable_declarator")?;
            typed(
                get_child_text(declarator, "name", source),
                declaration.child_by_field_name("type"),
            )
        }
        "foreach_statement" => typed(
            get_child_text(node, "left", source),
            node.child_by_field_name("type"),
        ),
        "declaration_pattern" => {
            let type_node = node.child_by_field_name("type").or_else(|| {
                node.named_children(&mut node.walk())
                    .find(|child| child.kind() != "single_variable_designation")
            });
            let name = get_child_text(node, "name", source).or_else(|| {
                let mut cursor = node.walk();
                let found = node
                    .named_children(&mut cursor)
                    .find(|child| {
                        matches!(child.kind(), "identifier" | "single_variable_designation")
                    })
                    .and_then(|child| declarator_name(child, source, 0));
                found
            });
            typed(name, type_node)
        }
        _ => None,
    }
}

/// Whether `node` is a positional parameter in a C# record header:
/// `OrderRepo repo` in `public record Service(OrderRepo repo)`.
fn csharp_is_record_component(node: Node) -> bool {
    node.kind() == "parameter"
        && bounded_parent(node)
            .and_then(bounded_parent)
            .is_some_and(|record| record.kind() == "record_declaration")
}

/// Whether a C# binding sits inside a callable body/signature rather than at
/// type level.
fn csharp_binding_is_in_a_callable(node: Node) -> bool {
    let mut ancestor = bounded_parent(node);
    while let Some(parent) = ancestor {
        match parent.kind() {
            "method_declaration"
            | "constructor_declaration"
            | "local_function_statement"
            | "accessor_declaration"
            | "operator_declaration"
            | "conversion_operator_declaration"
            | "destructor_declaration" => return true,
            "class_declaration"
            | "struct_declaration"
            | "record_declaration"
            | "interface_declaration"
            | "enum_declaration"
            | "namespace_declaration"
            | "file_scoped_namespace_declaration"
            | "compilation_unit" => return false,
            _ => ancestor = bounded_parent(parent),
        }
    }
    false
}

/// A Kotlin typed binding: a property, a function parameter, or a primary
/// constructor `val`/`var` parameter (which is a property of the class).
///
/// A constructor parameter without `val`/`var` is not a member, so it is not a
/// field and is refused here rather than typed as one.
fn kotlin_field(node: Node, source: &str) -> Option<FieldType> {
    let plain = |name: Node, type_node: Option<Node>| {
        Some(FieldType {
            name: get_node_text(name, source),
            type_name: type_node.and_then(|ty| nominal_type_name(ty, source, 0)),
            qualifier: None,
        })
    };
    match node.kind() {
        "property_declaration" => {
            let declaration = node
                .named_children(&mut node.walk())
                .find(|child| child.kind() == "variable_declaration")?;
            let mut cursor = declaration.walk();
            let mut children = declaration.named_children(&mut cursor);
            let name_node = children.next()?;
            plain(
                name_node,
                children.find(|child| child.kind() != "modifiers"),
            )
        }
        "class_parameter" | "parameter" => {
            if node.kind() == "class_parameter"
                && !node
                    .children(&mut node.walk())
                    .any(|child| matches!(child.kind(), "val" | "var"))
            {
                return None;
            }
            let mut cursor = node.walk();
            let mut children = node
                .named_children(&mut cursor)
                .filter(|child| child.kind() != "modifiers");
            let name_node = children
                .next()
                .filter(|child| child.kind() == "identifier")?;
            plain(name_node, children.next())
        }
        _ => None,
    }
}

/// Read a TypeScript or TSX field declaration:
/// - `public_field_definition`: class field (`private svc: Service;`)
/// - `property_signature`: direct member of an `interface_body` (`svc: Service;`)
///   or of an `object_type` directly inside a `type_alias_declaration`
///   (`type Foo = { svc: Service };`)
/// - `required_parameter` / `optional_parameter`: constructor parameter property
///   carrying an accessibility, `readonly`, or `override` modifier inside a
///   `constructor(...)` parameter list.
fn ts_field(node: Node, source: &str) -> Option<FieldType> {
    let (name, type_node) = match node.kind() {
        "public_field_definition" => (
            get_child_text(node, "name", source),
            node.child_by_field_name("type"),
        ),
        "property_signature" => {
            let in_named_owner = bounded_parent(node).is_some_and(|parent| {
                parent.kind() == "interface_body"
                    || (parent.kind() == "object_type"
                        && bounded_parent(parent)
                            .is_some_and(|grand| grand.kind() == "type_alias_declaration"))
            });
            if !in_named_owner {
                return None;
            }
            (
                get_child_text(node, "name", source),
                node.child_by_field_name("type"),
            )
        }
        "required_parameter" | "optional_parameter" => {
            let has_property_modifier = node.children(&mut node.walk()).any(|child| {
                matches!(
                    child.kind(),
                    "accessibility_modifier" | "readonly" | "override_modifier"
                )
            });
            if !has_property_modifier {
                return None;
            }
            let params = bounded_parent(node).filter(|p| p.kind() == "formal_parameters")?;
            let method = bounded_parent(params).filter(|p| {
                p.kind() == "method_definition"
                    && get_child_text(*p, "name", source).as_deref() == Some("constructor")
            })?;
            let _ = method;
            let pattern = node
                .child_by_field_name("pattern")
                .filter(|p| p.kind() == "identifier")?;
            let name = get_node_text(pattern, source);
            (
                (!name.is_empty()).then_some(name),
                node.child_by_field_name("type"),
            )
        }
        _ => return None,
    };
    Some(FieldType {
        name: name?,
        type_name: type_node.and_then(|ty| ts_nominal_type_name(ty, source, 0)),
        qualifier: None,
    })
}

/// TypeScript nominal type reducer: unwraps `type_annotation`, `parenthesized_type`,
/// `Readonly<T>`, and single-nominal nullable unions (`T | null`, `T | undefined`),
/// while refusing multi-type unions (`A | B`) and container generics.
fn ts_nominal_type_name(node: Node, source: &str, depth: usize) -> Option<String> {
    if depth > 16 {
        return None;
    }
    match node.kind() {
        "type_annotation" | "parenthesized_type" => node
            .named_children(&mut node.walk())
            .find_map(|child| ts_nominal_type_name(child, source, depth + 1)),
        "union_type" => {
            let mut branches = Vec::new();
            collect_ts_union_branches(node, &mut branches, depth);
            let mut non_nullish = branches
                .into_iter()
                .filter(|branch| !ts_is_nullish_type(*branch, source));
            let only = non_nullish.next()?;
            if non_nullish.next().is_some() {
                return None;
            }
            ts_nominal_type_name(only, source, depth + 1)
        }
        "generic_type" => {
            let head = node
                .child_by_field_name("name")
                .or_else(|| node.named_child(0))?;
            if get_node_text(head, source) == "Readonly" {
                let args = node.child_by_field_name("type_arguments")?;
                let mut cursor = args.walk();
                let mut named = args.named_children(&mut cursor);
                let only = named.next()?;
                if named.next().is_some() {
                    return None;
                }
                return ts_nominal_type_name(only, source, depth + 1);
            }
            nominal_type_name(node, source, depth)
        }
        _ => nominal_type_name(node, source, depth),
    }
}

fn collect_ts_union_branches<'a>(node: Node<'a>, out: &mut Vec<Node<'a>>, depth: usize) {
    if depth > 16 {
        return;
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "union_type" | "parenthesized_type" => {
                collect_ts_union_branches(child, out, depth + 1);
            }
            _ => out.push(child),
        }
    }
}

fn ts_is_nullish_type(node: Node, source: &str) -> bool {
    let text = get_node_text(node, source);
    let trimmed = text.trim();
    trimmed == "null" || trimmed == "undefined"
}

/// Whether a node of this kind can carry a type rather than a name.
///
/// Objective-C states a field's type and declarator as bare siblings with no
/// field names, so the type has to be recognised by its own kind.
///
/// Not observable on the shapes tree-sitter-objc produces: the type is always
/// the first named child, so a stub returning `true` gives the same answer for
/// a plain field, a qualified one, a struct tag and a two-field interface —
/// all four measured. Kept rather than reduced to `named_child(0)` because the
/// predicate is what makes an attribute-first shape skip to the type instead of
/// reading the attribute as one; that the current grammar never produces such a
/// shape is a fact about this grammar, not a licence to drop the check.
fn is_type_bearing(kind: &str) -> bool {
    matches!(
        kind,
        "type_identifier"
            | "primitive_type"
            | "sized_type_specifier"
            | "struct_specifier"
            | "union_specifier"
            | "enum_specifier"
            | "qualified_identifier"
            | "template_type"
    )
}

/// The bare name a declarator declares, past any pointer or pattern wrapping.
fn declarator_name(node: Node, source: &str, depth: usize) -> Option<String> {
    if depth > 8 {
        return None;
    }
    match node.kind() {
        "identifier" | "field_identifier" | "simple_identifier" | "type_identifier" => {
            let text = get_node_text(node, source);
            (!text.is_empty()).then_some(text)
        }
        _ => node
            .named_children(&mut node.walk())
            .find_map(|child| declarator_name(child, source, depth + 1)),
    }
}

/// A type expression reduced to the nominal name a receiver dispatches on.
///
/// One reducer for every grammar, because the shapes fall into three classes
/// and the class is legible from the node kind: a wrapper that denotes the same
/// value is unwrapped, a generic reduces to its head, and a leaf is the answer.
/// A collection is none of those and is refused — see the module doc.
fn nominal_type_name(node: Node, source: &str, depth: usize) -> Option<String> {
    if depth > 16 {
        return None;
    }
    let recurse = |child: Node| nominal_type_name(child, source, depth + 1);
    match node.kind() {
        // A collection is not its element. Answering here would type
        // `many.first()` as a call on `Lease` when it is a call on `Array`.
        //
        // Redundant with `_ => None` *today*, and deliberately kept: deleting
        // it is an equivalent mutation, which is exactly what makes it worth
        // writing down. The refusal is the module's headline claim, and a later
        // edit that adds `array_type` to the wrapper arm above would otherwise
        // reverse it with nothing on the page saying it had been decided.
        "array_type" | "slice_type" | "map_type" | "dictionary_type" | "tuple_type"
        | "function_type" | "lambda_type" | "channel_type" => None,
        // Kotlin spells a qualified type as bare `identifier` children —
        // `android.content.SharedPreferences.Editor` — and the last names it.
        "user_type"
            if node
                .named_children(&mut node.walk())
                .any(|child| child.kind() == "identifier") =>
        {
            node.named_children(&mut node.walk())
                .filter(|child| child.kind() == "identifier")
                .last()
                .and_then(recurse)
        }
        // Wrappers denoting the same value as their operand.
        "reference_type" | "pointer_type" | "optional_type" | "nullable_type"
        | "type_annotation" | "type" | "type_name" | "named_type" | "user_type"
        | "user_defined_type" | "typeref" | "type_descriptor" | "parenthesized_type"
        | "annotated_type" | "nullable" => node
            .child_by_field_name("type")
            .or_else(|| node.child_by_field_name("name"))
            .or_else(|| node.child_by_field_name("wrapped"))
            .and_then(recurse)
            .or_else(|| node.named_children(&mut node.walk()).find_map(recurse)),
        // A generic is its head: `Box<Lease>` is a `Box`.
        "generic_type" | "template_type" | "generic_name" => node
            .child_by_field_name("type")
            .or_else(|| node.child_by_field_name("name"))
            .and_then(recurse)
            .or_else(|| {
                node.named_children(&mut node.walk())
                    .find(|child| {
                        !matches!(
                            child.kind(),
                            "type_arguments" | "template_argument_list" | "type_argument_list"
                        )
                    })
                    .and_then(recurse)
            }),
        // `std::vector<Lease>`, `MyNs.Order`, `\App\Foo\Bar` — the scope/namespace is not
        // the type, the name is.
        "qualified_identifier"
        | "scoped_type_identifier"
        | "scoped_identifier"
        | "qualified_name" => node
            .child_by_field_name("name")
            .and_then(recurse)
            .or_else(|| bare_leaf(node, source)),
        // C spells `struct Lease lease;` with the tag inside the specifier.
        "struct_specifier" | "union_specifier" | "enum_specifier" | "class_specifier" => {
            get_child_text(node, "name", source).filter(|name| !name.is_empty())
        }
        // Go's `pkg.Lease`.
        //
        // Dropping the emptiness check is an equivalent mutation: a name that
        // fails it falls to `bare_leaf`, which reduces the whole `pkg.Lease`
        // text past its dot to the same answer the `name` child would have
        // given. It is kept so an absent or empty `name` reaches the fallback
        // by intent rather than by that coincidence continuing to hold.
        "qualified_type" => get_child_text(node, "name", source)
            .filter(|name| !name.is_empty())
            .or_else(|| bare_leaf(node, source)),
        // A builtin is spelled by its own node kind in every grammar that has
        // one — `u64`, `number`, `uint256`, `unsigned int` — and no corpus
        // symbol can ever bear that name, so typing a field as one buys no
        // method and costs a real answer: `receiver_type_for` returns at the
        // first `Some`, so `u64` would pre-empt whatever evidence came next.
        // Measured: admitting them added 696 rows on this repository alone, all
        // of them `bool`, `u32` and `u64`, and the Rust arm this module
        // replaces had always refused them by simply not matching the kind.
        //
        // Redundant with `_ => None` *today*, and kept for the reason the
        // collection arm above is: deleting it is an equivalent mutation, so
        // nothing fails when a later edit moves these kinds into the leaf arm
        // instead — and that edit is the one that costs 696 wrong rows.
        "primitive_type" | "predefined_type" | "sized_type_specifier" => None,
        "type_identifier" | "identifier" | "simple_identifier" | "name" | "field_identifier" => {
            bare_leaf(node, source)
        }
        _ => None,
    }
}

/// A leaf type's own text, reduced past any path qualification and generics.
fn bare_leaf(node: Node, source: &str) -> Option<String> {
    let text = get_node_text(node, source);
    let bare = text.rsplit("::").next().unwrap_or(&text);
    let bare = bare.rsplit('\\').next().unwrap_or(bare);
    let bare = bare.rsplit('.').next().unwrap_or(bare);
    let bare = bare.split('<').next().unwrap_or(bare).trim();
    (!bare.is_empty()).then(|| bare.to_string())
}

/// Whether `node` is a PHP 8 promoted constructor parameter with a visibility
/// modifier (`public`/`protected`/`private`) or PHP 8.1 `readonly`, which declares a property on the
/// enclosing class rather than only a parameter on `__construct`.
fn php_is_promoted_parameter(node: Node) -> bool {
    node.kind() == "property_promotion_parameter"
        || (node.kind() == "simple_parameter"
            && node
                .named_children(&mut node.walk())
                .any(|child| matches!(child.kind(), "visibility_modifier" | "readonly_modifier")))
}

/// The type a field is declared inside, or `None` at file level.
///
/// One walk for every grammar. Stops at a callable for the reason
/// `treesitter::enclosing_type_name` does: a binding written inside a method is
/// that method's local, and typing it as a field of the surrounding class would
/// claim a member the class does not have.
fn owning_type_name(node: Node, source: &str) -> Option<String> {
    let mut ancestor = bounded_parent(node);
    while let Some(parent) = ancestor {
        match parent.kind() {
            // Objective-C names the interface with a bare identifier, not a
            // `name:` field, and its second identifier is the superclass.
            "class_interface" | "class_implementation" => {
                return parent
                    .named_children(&mut parent.walk())
                    .find(|child| child.kind() == "identifier")
                    .map(|child| get_node_text(child, source))
                    .filter(|name| !name.is_empty());
            }
            "struct_item"
            | "enum_item"
            | "union_item"
            | "type_spec"
            | "class_declaration"
            | "abstract_class_declaration"
            | "class_definition"
            | "struct_declaration"
            | "record_declaration"
            | "interface_declaration"
            | "type_alias_declaration"
            | "object_declaration"
            | "trait_item"
            | "contract_declaration"
            | "library_declaration"
            | "class_specifier"
            | "struct_specifier"
            | "union_specifier"
            | "declType"
            | "mixin_declaration"
            | "extension_declaration" => {
                return get_child_text(parent, "name", source).filter(|name| !name.is_empty());
            }
            _ if is_callable_node(parent) => {
                // Python's own idiom is a field written inside `__init__`, so a
                // method body is where its evidence lives rather than a place
                // the walk must refuse. The annotation is on `self`, which is
                // what makes it a field and not a local — `field_of` already
                // required that shape before this walk runs.
                //
                // PHP 8 promoted constructor parameters (`public Billing $b`)
                // live inside `__construct`'s parameter list but declare a
                // property on the enclosing class, so they likewise walk out
                // past `method_declaration`.
                if (parent.kind() == "function_definition"
                    && node.kind() == "assignment"
                    && node
                        .child_by_field_name("left")
                        .is_some_and(|left| left.kind() == "attribute"))
                    || (parent.kind() == "method_declaration" && php_is_promoted_parameter(node))
                {
                    ancestor = bounded_parent(parent);
                    continue;
                }
                // TypeScript constructor parameter properties (`constructor(private svc: Svc)`)
                // declare class fields on the enclosing class even though they sit in the
                // constructor's parameter list. `ts_field` already required a parameter-property
                // modifier and verified the enclosing callable is a `constructor`.
                if parent.kind() == "method_definition"
                    && matches!(node.kind(), "required_parameter" | "optional_parameter")
                    && get_child_text(parent, "name", source).as_deref() == Some("constructor")
                {
                    ancestor = bounded_parent(parent);
                    continue;
                }
                return None;
            }
            _ => ancestor = bounded_parent(parent),
        }
    }
    None
}
