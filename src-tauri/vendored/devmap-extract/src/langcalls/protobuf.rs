//! Protocol Buffers (`protobuf`) RPC service call and message reference extraction.
//!
//! Each `rpc` declaration inside a `service` invokes its request and response
//! message types (`rpc Draw(Widget) returns (Widget);`). Recording those
//! message types as call edges and call references connects services and RPCs
//! to the message definitions they exchange. Protobuf files without `rpc`
//! blocks emit their `message` and `enum` declarations cleanly with no
//! synthetic call edges.

use crate::syntax::Node;

use crate::model::{ExtractedCall, ExtractedReference, ReferenceKind};
use crate::treesitter::{get_node_text, is_callee_identity, node_span};

use super::scope::enclosing_emitted_symbol;

/// Record RPC request/response message edges for a Protobuf `rpc` node.
pub fn extract_protobuf_call(
    node: Node,
    source: &str,
    file_symbol_name: &str,
    calls: &mut Vec<ExtractedCall>,
    references: &mut Vec<ExtractedReference>,
) {
    if node.kind() != "rpc" {
        return;
    }

    let caller_symbol = crate::langdecl::declaration_of("protobuf", node, source)
        .map(|decl| decl.qualified(file_symbol_name))
        .or_else(|| enclosing_emitted_symbol(node, source, "protobuf", file_symbol_name));

    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() != "message_or_enum_type" {
            continue;
        }
        let raw = get_node_text(child, source);
        let Some((callee_name, receiver_expr)) = split_proto_type(&raw) else {
            continue;
        };
        references.push(ExtractedReference {
            name: callee_name.clone(),
            kind: ReferenceKind::Call,
            span: node_span(child),
            enclosing_symbol: caller_symbol.clone(),
            assigned_to: None,
            receiver_expr: None,
            access_mode: None,
        });
        calls.push(ExtractedCall {
            caller_symbol: caller_symbol.clone(),
            callee_name,
            receiver_expr,
            receiver_chain: None,
            receiver_kind: None,
            receiver_dom_type: None,
            span: node_span(node),
        });
    }
}

/// Split a protobuf `message_or_enum_type` into `(leaf_name, optional_qualifier)`.
///
/// * `Widget` -> `("Widget", None)`
/// * `.pkg.v1.Widget` -> `("Widget", Some("pkg.v1"))`
fn split_proto_type(raw: &str) -> Option<(String, Option<String>)> {
    let trimmed = raw.trim().trim_start_matches('.').trim();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.rsplit_once('.') {
        Some((qualifier, leaf)) => {
            let leaf = leaf.trim();
            let qualifier = qualifier.trim();
            if !is_callee_identity(leaf) {
                return None;
            }
            let receiver = (!qualifier.is_empty()).then(|| qualifier.to_string());
            Some((leaf.to_string(), receiver))
        }
        None => {
            if !is_callee_identity(trimmed) {
                return None;
            }
            Some((trimmed.to_string(), None))
        }
    }
}
