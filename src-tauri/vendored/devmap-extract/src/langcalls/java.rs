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
use super::scope::{clamp_receiver, receiver_from};
use crate::model::{
    ExtractedCall, ExtractedReference, ReceiverChain, ReceiverChainKind, ReferenceKind,
};
use crate::treesitter::get_node_text;
use tree_sitter::Node;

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
        // `m()`, `o.m()`, `T.s()`, `o.<T>m()` and every link of a chain: the
        // grammar gives them all one shape with the callee in a `name` field,
        // so none needs its own arm and `<T>` cannot leak into the callee the
        // way SC26's turbofish did.
        "method_invocation" => {
            let name = node.child_by_field_name("name")?;
            let (receiver, receiver_chain) = match node.child_by_field_name("object") {
                // `super.m()` names the *superclass's* `m`, and nothing at the
                // call site says which class that is. Recording callee `m`
                // would let same-file resolution bind it to the override in
                // this very class at DETERMINISTIC confidence — a self-edge
                // that is both wrong and, because it makes every overriding
                // method look called, a silent defeat of dead-code analysis.
                // Refusing it is SC17's rule: no edge beats a confident wrong
                // one.
                Some(object) if object.kind() == "super" => return None,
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

/// The receiver of a Java method invocation, paired with structured chain
/// metadata when the object is a dotted `field_access` chain.
///
/// A `field_access` ending in a capitalized type (`java.util.Collections`,
/// `Outer.Inner`) is tagged `ReceiverChainKind::TypeQualifier` while keeping
/// its last segment as `receiver_expr` (`Collections`) for direct target
/// lookup. A `field_access` rooted at `this` or ending in a lowercase field
/// (`ctx.engine`, `this.engine.clock`) is tagged `ReceiverChainKind::ValueChain`
/// with the full dotted chain preserved so cross-file `field_type_through` can
/// walk every segment.
fn java_receiver(object: Node, source: &str) -> (Option<String>, Option<ReceiverChain>) {
    match object.kind() {
        // A Kotlin `object` is reached from Java as `pkg.Type.INSTANCE` (or
        // `.Companion`): the qualified path is the only evidence of which
        // package's `Type` it is, and the accessor says it is Kotlin's.
        "field_access"
            if object.child_by_field_name("field").is_some_and(|field| {
                matches!(
                    get_node_text(field, source).as_str(),
                    "INSTANCE" | "Companion"
                )
            }) =>
        {
            (receiver_from(object, source), None)
        }
        "field_access" => {
            if let Some(segments) = collect_java_field_chain(object, source) {
                let is_type_qualifier = segments[0] != "this"
                    && segments
                        .last()
                        .is_some_and(|last| last.starts_with(|c: char| c.is_ascii_uppercase()));
                if is_type_qualifier {
                    let receiver = segments.last().cloned();
                    return (
                        receiver,
                        Some(ReceiverChain {
                            kind: ReceiverChainKind::TypeQualifier,
                            segments,
                        }),
                    );
                }
                let receiver = clamp_receiver(&segments.join("."));
                return (
                    receiver,
                    Some(ReceiverChain {
                        kind: ReceiverChainKind::ValueChain,
                        segments,
                    }),
                );
            }
            let receiver = object
                .child_by_field_name("field")
                .and_then(|field| receiver_from(field, source))
                .or_else(|| receiver_from(object, source));
            (receiver, None)
        }
        _ => (receiver_of(object, source, "this"), None),
    }
}

/// Collects plain identifier (or leading `this`) segments of a nested Java
/// `field_access` chain, outermost to innermost, returned in root-to-leaf order.
fn collect_java_field_chain(mut node: Node, source: &str) -> Option<Vec<String>> {
    const MAX_CHAIN_SEGMENTS: usize = 16;
    let mut reversed = Vec::new();
    for _ in 0..MAX_CHAIN_SEGMENTS {
        match node.kind() {
            "field_access" => {
                let field = node.child_by_field_name("field")?;
                if field.kind() != "identifier" {
                    return None;
                }
                let name = get_node_text(field, source);
                if name.is_empty() {
                    return None;
                }
                reversed.push(name);
                node = node.child_by_field_name("object")?;
            }
            "identifier" => {
                let name = get_node_text(node, source);
                if name.is_empty() {
                    return None;
                }
                reversed.push(name);
                reversed.reverse();
                return (reversed.len() >= 2).then_some(reversed);
            }
            "this" => {
                reversed.push("this".to_string());
                reversed.reverse();
                return (reversed.len() >= 2).then_some(reversed);
            }
            _ => return None,
        }
    }
    None
}

/// `(constructor name node, qualifying node)` for the type a `new` expression
/// constructs.
fn java_type_target(type_node: Node) -> Option<(Node, Option<Node>)> {
    match type_node.kind() {
        "type_identifier" => Some((type_node, None)),
        // `new ArrayList<>()`: type arguments are not part of the identity.
        "generic_type" => java_type_target(type_node.named_child(0)?),
        // `new Outer.Inner()`, `new java.util.ArrayList<>()`: nested to the
        // left, so the constructed type is the last segment — the mirror image
        // of C++'s right-nested `qualified_identifier`.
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
        _ => Some(scope),
    }
}
