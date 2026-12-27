//! Terraform / OpenTofu (`hcl`) call extraction.
//!
//! Records two call shapes:
//!
//! * `function_call` sites (`lower(...)`, `merge(...)`, `format(...)`),
//!   attributed to their enclosing labelled Terraform block address
//!   (`resource.aws_s3_bucket.b`, `output.name`, `module.helper`) or to the
//!   file symbol when outside a labelled block (e.g. `locals`).
//! * `module` block invocations (`module "helper" { source = "./helper" }`)
//!   with a static `source` path. Interpolated `source` paths (`"${...}"` or
//!   `"%{...}"`) are skipped so no synthetic edges are emitted.

use crate::syntax::Node;

use crate::model::{ExtractedCall, ExtractedReference, ReferenceKind};
use crate::treesitter::{get_node_text, hcl_block_address, is_callee_identity, node_span};

/// Record HCL function calls and static `module` block invocations.
pub fn extract_hcl_call(
    node: Node,
    source: &str,
    file_symbol_name: &str,
    calls: &mut Vec<ExtractedCall>,
    references: &mut Vec<ExtractedReference>,
) {
    match node.kind() {
        "function_call" => {
            extract_function_call(node, source, file_symbol_name, calls, references);
        }
        "block" => {
            extract_module_invocation(node, source, file_symbol_name, calls, references);
        }
        _ => {}
    }
}

fn extract_function_call(
    node: Node,
    source: &str,
    file_symbol_name: &str,
    calls: &mut Vec<ExtractedCall>,
    references: &mut Vec<ExtractedReference>,
) {
    let mut cursor = node.walk();
    let callee_node = node
        .named_children(&mut cursor)
        .find(|child| child.kind() == "identifier");
    let Some(callee_node) = callee_node else {
        return;
    };
    let callee_name = get_node_text(callee_node, source);
    let callee_name = callee_name.trim();
    if callee_name.is_empty() || !is_callee_identity(callee_name) {
        return;
    }

    let caller_symbol = enclosing_hcl_block(node, source, file_symbol_name);
    references.push(ExtractedReference {
        name: callee_name.to_string(),
        kind: ReferenceKind::Call,
        span: node_span(callee_node),
        enclosing_symbol: Some(caller_symbol.clone()),
        assigned_to: None,
        receiver_expr: None,
        access_mode: None,
    });
    calls.push(ExtractedCall {
        caller_symbol: Some(caller_symbol),
        callee_name: callee_name.to_string(),
        receiver_expr: None,
        receiver_chain: None,
        receiver_kind: None,
        receiver_dom_type: None,
        span: node_span(node),
    });
}

fn extract_module_invocation(
    node: Node,
    source: &str,
    file_symbol_name: &str,
    calls: &mut Vec<ExtractedCall>,
    references: &mut Vec<ExtractedReference>,
) {
    let mut cursor = node.walk();
    let block_kind = node
        .named_children(&mut cursor)
        .find(|child| child.kind() == "identifier")
        .map(|child| get_node_text(child, source));
    if block_kind.as_deref().map(str::trim) != Some("module") {
        return;
    }

    let mut body_cursor = node.walk();
    let Some(body) = node
        .named_children(&mut body_cursor)
        .find(|child| child.kind() == "body")
    else {
        return;
    };

    let mut attr_cursor = body.walk();
    for attribute in body.named_children(&mut attr_cursor) {
        if attribute.kind() != "attribute" {
            continue;
        }
        let mut child_cursor = attribute.walk();
        let Some(name_node) = attribute.named_children(&mut child_cursor).next() else {
            continue;
        };
        if get_node_text(name_node, source).trim() != "source" {
            continue;
        }
        let Some(literal) = first_static_string_lit(attribute, source) else {
            continue;
        };
        let raw = get_node_text(literal, source);
        let Some(callee_name) = static_module_callee_name(&raw) else {
            continue;
        };
        let caller_symbol = hcl_block_address(node, source)
            .map(|address| format!("{file_symbol_name}::{address}"))
            .unwrap_or_else(|| file_symbol_name.to_string());
        references.push(ExtractedReference {
            name: callee_name.clone(),
            kind: ReferenceKind::Call,
            span: node_span(literal),
            enclosing_symbol: Some(caller_symbol.clone()),
            assigned_to: None,
            receiver_expr: None,
            access_mode: None,
        });
        calls.push(ExtractedCall {
            caller_symbol: Some(caller_symbol),
            callee_name,
            receiver_expr: None,
            receiver_chain: None,
            receiver_kind: None,
            receiver_dom_type: None,
            span: node_span(attribute),
        });
    }
}

fn enclosing_hcl_block(node: Node, source: &str, file_symbol_name: &str) -> String {
    let mut parent = node.parent();
    while let Some(current) = parent {
        if current.kind() == "block" {
            if let Some(address) = hcl_block_address(current, source) {
                return format!("{file_symbol_name}::{address}");
            }
        }
        parent = current.parent();
    }
    file_symbol_name.to_string()
}

fn first_static_string_lit<'a>(node: Node<'a>, source: &str) -> Option<Node<'a>> {
    fn within<'a>(node: Node<'a>, source: &str, depth: u8) -> Option<Node<'a>> {
        if depth == 0 {
            return None;
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if child.kind() == "string_lit" {
                if has_interpolation(child, source, 4) {
                    return None;
                }
                return Some(child);
            }
            if let Some(found) = within(child, source, depth - 1) {
                return Some(found);
            }
        }
        None
    }
    within(node, source, 4)
}

fn has_interpolation(node: Node, source: &str, depth: u8) -> bool {
    let text = get_node_text(node, source);
    if text.contains("${") || text.contains("%{") {
        return true;
    }
    if depth == 0 {
        return false;
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if matches!(
            child.kind(),
            "template_interpolation" | "template_directive"
        ) || has_interpolation(child, source, depth - 1)
        {
            return true;
        }
    }
    false
}

/// Extracts the target module name from a static Terraform `source` string.
///
/// Examples:
/// * `"./helper"` -> `Some("helper")`
/// * `"./modules/vpc/"` -> `Some("vpc")`
/// * `"git::https://example.com/vpc.git//modules/net?ref=v1"` -> `Some("net")`
fn static_module_callee_name(raw_literal: &str) -> Option<String> {
    let unquoted = raw_literal.trim().trim_matches('"').trim();
    if unquoted.is_empty() || unquoted.contains("${") || unquoted.contains("%{") {
        return None;
    }
    let without_query = unquoted.split('?').next().unwrap_or(unquoted);
    let trimmed = without_query.trim_end_matches('/');
    let segment = trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(trimmed)
        .trim_end_matches(".git");
    if is_hcl_module_name(segment) {
        Some(segment.to_string())
    } else {
        None
    }
}

fn is_hcl_module_name(name: &str) -> bool {
    let Some(first) = name.chars().next() else {
        return false;
    };
    (first.is_alphabetic() || first == '_')
        && name
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-'))
}
