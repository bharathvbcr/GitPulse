//! Java call extraction.
//!
//! Java reached `extract_node`'s generic arm, which emits declarations only, so
//! **no Java call was ever extracted** — not by this port and not by the Python
//! implementation it replaces, both measured at 0 `Calls` edges on a file whose
//! only statement is one method calling another. This is new capability rather
//! than a restored regression, and it is the difference between `impact`,
//! `trace`, dead code and the PDG answering for Java from a call graph and
//! answering from nothing.

use super::jvm_dotnet::{receiver_of, record, CallSite};
use super::scope::{clamp_receiver, receiver_from, MAX_CHAIN_SEGMENTS};
use crate::model::{
    ExtractedCall, ExtractedReference, ReceiverChain, ReceiverChainStep, ReceiverChainStepKind,
    ReferenceKind,
};
use crate::syntax::Node;
use crate::treesitter::get_node_text;

pub(crate) fn extract_java_call(
    node: Node,
    source: &str,
    file_symbol_name: &str,
    calls: &mut Vec<ExtractedCall>,
    references: &mut Vec<ExtractedReference>,
) {
    if let Some(site) = call_site(node, source) {
        record(site, source, "java", file_symbol_name, calls, references);
    }
}

fn call_site<'tree>(node: Node<'tree>, source: &str) -> Option<CallSite<'tree>> {
    match node.kind() {
        // `m()`, `o.m()`, `T.s()`, `o.<T>m()`, `super.m()`, `Interface.super.m()`
        // and every link of a chain: the grammar gives them all one shape with
        // the callee in a `name` field, so `<T>` cannot leak into the callee
        // the way SC26's turbofish did.
        "method_invocation" => {
            let name = node.child_by_field_name("name")?;
            let (receiver, receiver_chain) = match node.child_by_field_name("object") {
                Some(object) if object.kind() == "super" => (Some("super".to_string()), None),
                Some(object) if has_qualified_super(node, object) => {
                    let chain = super_qualifier_chain(object, source);
                    (Some("super".to_string()), chain)
                }
                Some(object) => java_receiver(object, source),
                None => (None, None),
            };
            Some(CallSite {
                call: node,
                name,
                receiver,
                receiver_chain,
                kind: ReferenceKind::Call,
            })
        }
        // `Type::m`, `pkg.Type::m`, `obj::m`, `this::m`, `super::m`,
        // `Type::<T>m`, and non-array `Type::new`.
        "method_reference" => method_reference_call_site(node, source),
        // `new T()`, `new p.q.T<>()`, `new Outer.Inner()`.
        "object_creation_expression" => {
            let (name, scope) = java_type_target(node.child_by_field_name("type")?)?;
            Some(CallSite {
                call: node,
                name,
                receiver: scope.and_then(|scope| receiver_from(scope, source)),
                receiver_chain: None,
                kind: ReferenceKind::Constructor,
            })
        }
        // Deliberately absent:
        //
        // * `array_creation_expression` (`new int[3]`, `new Foo[3]`) invokes no
        //   constructor, so an edge would name a callee that cannot exist —
        //   SC17's rule for Go composite literals over predeclared types. The
        //   element type still reaches the graph as a `Type` reference.
        // * `explicit_constructor_invocation` (`this(…)`, `super(…)`) names a
        //   constructor *overload* the call site does not identify. Every
        //   constructor of a class shares one name, so `this(1)` could only be
        //   recorded as a call to the class, and `super()` names a superclass
        //   the expression never mentions. Both would add ambiguity without
        //   adding a distinguishable target.
        _ => None,
    }
}

/// Whether `method_invocation` carries a qualified `super` child after `object`
/// (e.g., `Interface.super.m()`, `pkg.Interface.super.m()`, `Outer.super.m()`).
fn has_qualified_super(invocation: Node, object: Node) -> bool {
    let mut cursor = invocation.walk();
    let found = invocation
        .named_children(&mut cursor)
        .any(|child| child.kind() == "super" && child.id() != object.id());
    found
}

/// Builds a `TypeQualifier` chain from the `object` before `.super.m()`.
fn super_qualifier_chain(object: Node, source: &str) -> Option<ReceiverChain> {
    let segments = match object.kind() {
        "identifier" | "type_identifier" => {
            let name = get_node_text(object, source);
            (!name.is_empty()).then(|| vec![name])
        }
        // `pkg.Interface.super.m()`: only a dotted chain of plain fields
        // names a type; a method call or constructor in it does not.
        "field_access" => collect_java_receiver_chain(object, source).and_then(|steps| {
            steps[1..]
                .iter()
                .all(|step| step.kind == ReceiverChainStepKind::Field)
                .then(|| steps.into_iter().map(|step| step.name).collect())
        }),
        "scoped_type_identifier" => collect_java_type_chain(object, source),
        _ => None,
    }?;
    Some(ReceiverChain::type_qualifier(segments))
}

/// Extracts a `CallSite` from a Java 8+ `method_reference` node.
///
/// Grammar shape: `(_type | primary_expression | super) "::" [type_arguments] ("new" | identifier)`.
fn method_reference_call_site<'tree>(node: Node<'tree>, source: &str) -> Option<CallSite<'tree>> {
    let target = node.named_child(0)?;
    let last_child = node.child(u32::try_from(node.child_count().checked_sub(1)?).ok()?)?;

    // Constructor reference (`Type::new`, `pkg.Type::new`, `Type<T>::new`).
    // Array constructor references (`int[]::new`, `Foo[]::new`) invoke no
    // constructor and are skipped, matching `array_creation_expression`.
    if last_child.kind() == "new" {
        if target.kind() == "array_type" {
            return None;
        }
        let (name, scope) = java_type_target(target)?;
        return Some(CallSite {
            call: node,
            name,
            receiver: scope.and_then(|scope| receiver_from(scope, source)),
            receiver_chain: None,
            kind: ReferenceKind::Constructor,
        });
    }

    // Method reference (`Type::m`, `pkg.Type::m`, `obj::m`, `this::m`,
    // `super::m`, `Type::<T>m`): the last named child is the method identifier
    // (skipping any optional `type_arguments` node).
    let named_count = u32::try_from(node.named_child_count()).ok()?;
    if named_count < 2 {
        return None;
    }
    let name = node
        .named_child(named_count - 1)
        .filter(|child| child.kind() == "identifier")?;

    let (receiver, receiver_chain) = method_reference_receiver(target, source);
    Some(CallSite {
        call: node,
        name,
        receiver,
        receiver_chain,
        kind: ReferenceKind::Call,
    })
}

/// Extracts `(receiver_expr, receiver_chain)` for the target before `::` in a
/// Java `method_reference`.
fn method_reference_receiver(
    target: Node,
    source: &str,
) -> (Option<String>, Option<ReceiverChain>) {
    match target.kind() {
        "super" => (Some("super".to_string()), None),
        "scoped_type_identifier" | "generic_type" | "annotated_type" => {
            if let Some(segments) = collect_java_type_chain(target, source) {
                if segments.len() >= 2 {
                    let receiver = segments.last().cloned();
                    return (receiver, Some(ReceiverChain::type_qualifier(segments)));
                }
                return (segments.into_iter().next(), None);
            }
            (receiver_from(target, source), None)
        }
        _ => java_receiver(target, source),
    }
}

/// Collects dotted type segments from `scoped_type_identifier`, `generic_type`,
/// `annotated_type`, or `type_identifier` in root-to-leaf order.
fn collect_java_type_chain(node: Node, source: &str) -> Option<Vec<String>> {
    const MAX_CHAIN_SEGMENTS: usize = 16;
    let mut segments = Vec::new();
    let mut stack = vec![node];
    while let Some(current) = stack.pop() {
        if segments.len() >= MAX_CHAIN_SEGMENTS {
            return None;
        }
        match current.kind() {
            "type_identifier" | "identifier" => {
                let text = get_node_text(current, source);
                if text.is_empty() {
                    return None;
                }
                segments.push(text);
            }
            "generic_type" => {
                stack.push(current.named_child(0)?);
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
                })?;
                stack.push(inner);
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
            _ => return None,
        }
    }
    (!segments.is_empty()).then_some(segments)
}

/// The receiver of a Java method invocation, paired with structured chain
/// metadata when the object is a chained field access, method call, or
/// constructor expression.
///
/// A pure `field_access` chain ending in a capitalized type
/// (`java.util.Collections`, `Outer.Inner`) is tagged
/// `ReceiverChainKind::TypeQualifier` while keeping its last segment as
/// `receiver_expr` (`Collections`) for direct target lookup. A value chain
/// (`ctx.engine`, `this.engine.clock`, `new ServiceBuilder().client.getStore()`)
/// is tagged `ReceiverChainKind::ValueChain` with typed steps so the resolver
/// walks fields, method returns, and constructors without string re-parsing.
fn java_receiver(object: Node, source: &str) -> (Option<String>, Option<ReceiverChain>) {
    // A Kotlin `object` is reached from Java as `pkg.Type.INSTANCE` (or
    // `.Companion`): the qualified path is the only evidence of which
    // package's `Type` it is, and the accessor says it is Kotlin's.
    if object.kind() == "field_access"
        && object.child_by_field_name("field").is_some_and(|field| {
            matches!(
                get_node_text(field, source).as_str(),
                "INSTANCE" | "Companion"
            )
        })
    {
        return (receiver_from(object, source), None);
    }

    if let Some(steps) = collect_java_receiver_chain(object, source) {
        let is_pure_field_chain = steps.len() >= 2
            && steps[0].kind == ReceiverChainStepKind::Root
            && steps[1..]
                .iter()
                .all(|step| step.kind == ReceiverChainStepKind::Field);
        let is_type_qualifier = is_pure_field_chain
            && steps[0].name != "this"
            && steps
                .last()
                .is_some_and(|last| last.name.starts_with(|c: char| c.is_ascii_uppercase()));
        if is_type_qualifier {
            let segments: Vec<String> = steps.into_iter().map(|step| step.name).collect();
            let receiver = segments.last().cloned();
            return (receiver, Some(ReceiverChain::type_qualifier(segments)));
        }
        let chain = ReceiverChain::value_chain(steps);
        let receiver = if is_pure_field_chain {
            clamp_receiver(&chain.segments.join("."))
        } else {
            receiver_of(object, source, "this")
        };
        return (receiver, Some(chain));
    }

    if object.kind() == "field_access" {
        let receiver = object
            .child_by_field_name("field")
            .and_then(|field| receiver_from(field, source))
            .or_else(|| receiver_from(object, source));
        return (receiver, None);
    }

    (receiver_of(object, source, "this"), None)
}

/// Collects typed steps of a Java receiver chain (`field_access`,
/// `method_invocation`, `object_creation_expression`, leading `this` or
/// `identifier`) in root-to-leaf order, bounded to [`MAX_CHAIN_SEGMENTS`].
fn collect_java_receiver_chain(mut node: Node, source: &str) -> Option<Vec<ReceiverChainStep>> {
    const MAX_WALK_ITERATIONS: usize = MAX_CHAIN_SEGMENTS * 2;
    let mut reversed = Vec::new();
    for _ in 0..MAX_WALK_ITERATIONS {
        if reversed.len() >= MAX_CHAIN_SEGMENTS {
            return None;
        }
        match node.kind() {
            "parenthesized_expression" => {
                if node.named_child_count() != 1 {
                    return None;
                }
                node = node.named_child(0)?;
            }
            "field_access" => {
                let field = node.child_by_field_name("field")?;
                if field.kind() != "identifier" {
                    return None;
                }
                let name = get_node_text(field, source);
                if name.is_empty() {
                    return None;
                }
                reversed.push(ReceiverChainStep {
                    kind: ReceiverChainStepKind::Field,
                    name,
                });
                node = node.child_by_field_name("object")?;
            }
            "method_invocation" => {
                let name_node = node.child_by_field_name("name")?;
                if name_node.kind() != "identifier" {
                    return None;
                }
                let name = get_node_text(name_node, source);
                if name.is_empty() {
                    return None;
                }
                reversed.push(ReceiverChainStep {
                    kind: ReceiverChainStepKind::MethodCall,
                    name,
                });
                match node.child_by_field_name("object") {
                    Some(obj) if obj.kind() == "super" => return None,
                    Some(obj) => node = obj,
                    None => {
                        reversed.reverse();
                        return Some(reversed);
                    }
                }
            }
            "object_creation_expression" => {
                let (name_node, _) = java_type_target(node.child_by_field_name("type")?)?;
                let name = get_node_text(name_node, source);
                if name.is_empty() {
                    return None;
                }
                reversed.push(ReceiverChainStep {
                    kind: ReceiverChainStepKind::Constructor,
                    name,
                });
                reversed.reverse();
                return Some(reversed);
            }
            "identifier" => {
                let name = get_node_text(node, source);
                if name.is_empty() {
                    return None;
                }
                reversed.push(ReceiverChainStep {
                    kind: ReceiverChainStepKind::Root,
                    name,
                });
                reversed.reverse();
                return (reversed.len() >= 2).then_some(reversed);
            }
            "this" => {
                reversed.push(ReceiverChainStep {
                    kind: ReceiverChainStepKind::Root,
                    name: "this".to_string(),
                });
                reversed.reverse();
                return (reversed.len() >= 2).then_some(reversed);
            }
            _ => return None,
        }
    }
    None
}

/// `(constructor name node, qualifying node)` for the type a `new` expression
/// or `Type::new` constructor reference constructs.
fn java_type_target(type_node: Node) -> Option<(Node, Option<Node>)> {
    match type_node.kind() {
        "type_identifier" | "identifier" => Some((type_node, None)),
        // `new ArrayList<>()`, `ArrayList<String>::new`: type arguments are not
        // part of the identity.
        "generic_type" => java_type_target(type_node.named_child(0)?),
        "annotated_type" => {
            let mut cursor = type_node.walk();
            let inner = type_node.named_children(&mut cursor).find(|child| {
                !matches!(
                    child.kind(),
                    "annotation"
                        | "marker_annotation"
                        | "comment"
                        | "line_comment"
                        | "block_comment"
                )
            })?;
            java_type_target(inner)
        }
        // `new Outer.Inner()`, `new java.util.ArrayList<>()`, `pkg.Type::new`:
        // nested to the left, so the constructed type is the last segment — the
        // mirror image of C++'s right-nested `qualified_identifier`.
        "scoped_type_identifier" => {
            let count = u32::try_from(type_node.named_child_count()).ok()?;
            let last = type_node.named_child(count.checked_sub(1)?)?;
            let scope = count
                .checked_sub(2)
                .and_then(|index| type_node.named_child(index))
                .and_then(scope_tail);
            let (name, inner_scope) = java_type_target(last)?;
            Some((name, inner_scope.or(scope)))
        }
        // `pkg.Type::new` when parsed as a primary `field_access` expression.
        "field_access" => {
            let field = type_node.child_by_field_name("field")?;
            let scope = type_node.child_by_field_name("object").and_then(scope_tail);
            let (name, inner_scope) = java_type_target(field)?;
            Some((name, inner_scope.or(scope)))
        }
        _ => None,
    }
}

/// The last segment of a dotted scope: `util` for `java.util`.
///
/// The whole path would name a scope no binding carries, and it is the same
/// reduction `java_receiver` applies to a `field_access` object and
/// `split_call_target` applies to C++'s `qualified_identifier`.
fn scope_tail(scope: Node) -> Option<Node> {
    match scope.kind() {
        "scoped_type_identifier" => {
            scope.named_child(u32::try_from(scope.named_child_count().checked_sub(1)?).ok()?)
        }
        "field_access" => scope.child_by_field_name("field"),
        _ => Some(scope),
    }
}
