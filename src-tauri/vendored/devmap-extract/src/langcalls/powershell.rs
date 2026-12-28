//! Function, cmdlet, and method invocations in PowerShell scripts.
//!
//! Mirrors `langcalls::shell`: PowerShell does not distinguish calling a
//! user-defined function from invoking a cmdlet or external command, so every
//! static command word is recorded and resolution decides which ones name a
//! declared function in the corpus.
//!
//! Dynamic command expansions (`& $cmd`, `"$cmd" arg`, `& (Get-Command ...)`)
//! and file paths (`./script.ps1`, `C:\tool.exe`) are skipped so no synthetic
//! edges are emitted. Dot-sourcing (`. ./helper.ps1`) is handled as an import
//! in `langimports::powershell`.

use crate::syntax::Node;

use crate::model::{ExtractedCall, ExtractedReference, ReferenceKind};
use crate::treesitter::{get_node_text, is_callee_identity, node_span};

use super::scope::{clamp_receiver, enclosing_emitted_symbol};

/// Record a PowerShell command or method invocation at `node`.
pub fn extract_powershell_call(
    node: Node,
    source: &str,
    file_symbol_name: &str,
    calls: &mut Vec<ExtractedCall>,
    references: &mut Vec<ExtractedReference>,
) {
    match node.kind() {
        "command" => {
            extract_command_call(node, source, file_symbol_name, calls, references);
        }
        "invokation_expression" => {
            extract_method_invocation(node, source, file_symbol_name, calls, references);
        }
        _ => {}
    }
}

fn extract_command_call(
    node: Node,
    source: &str,
    file_symbol_name: &str,
    calls: &mut Vec<ExtractedCall>,
    references: &mut Vec<ExtractedReference>,
) {
    // Dot-sourcing (`. ./helper.ps1`) is an import, not a function call.
    let mut op_cursor = node.walk();
    for child in node.named_children(&mut op_cursor) {
        if child.kind() == "command_invokation_operator"
            && get_node_text(child, source).trim() == "."
        {
            return;
        }
    }

    let Some(name_node) = node.child_by_field_name("command_name") else {
        return;
    };
    if is_dynamic_command_target(name_node, 6) {
        return;
    }

    let raw = get_node_text(name_node, source);
    let callee_name = raw.trim();
    if !is_powershell_callee_name(callee_name) {
        return;
    }

    let caller_symbol = enclosing_emitted_symbol(node, source, "powershell", file_symbol_name);
    references.push(ExtractedReference {
        name: callee_name.to_string(),
        kind: ReferenceKind::Call,
        span: node_span(name_node),
        enclosing_symbol: caller_symbol.clone(),
        assigned_to: None,
        receiver_expr: None,
        access_mode: None,
    });
    calls.push(ExtractedCall {
        caller_symbol,
        callee_name: callee_name.to_string(),
        receiver_expr: None,
        receiver_chain: None,
        receiver_kind: None,
        receiver_dom_type: None,
        span: node_span(node),
    });
}

fn extract_method_invocation(
    node: Node,
    source: &str,
    file_symbol_name: &str,
    calls: &mut Vec<ExtractedCall>,
    references: &mut Vec<ExtractedReference>,
) {
    let mut cursor = node.walk();
    let named: Vec<Node> = node.named_children(&mut cursor).collect();
    let Some(receiver_node) = named.first().copied() else {
        return;
    };
    let Some(member_node) = named.iter().copied().find(|n| n.kind() == "member_name") else {
        return;
    };
    if is_dynamic_command_target(member_node, 4) {
        return;
    }

    let member_raw = get_node_text(member_node, source);
    let callee_name = member_raw.trim();
    if !is_callee_identity(callee_name) {
        return;
    }

    let receiver_expr = clamp_receiver(&get_node_text(receiver_node, source));
    let caller_symbol = enclosing_emitted_symbol(node, source, "powershell", file_symbol_name);
    references.push(ExtractedReference {
        name: callee_name.to_string(),
        kind: ReferenceKind::Call,
        span: node_span(member_node),
        enclosing_symbol: caller_symbol.clone(),
        assigned_to: None,
        receiver_expr: None,
        access_mode: None,
    });
    calls.push(ExtractedCall {
        caller_symbol,
        callee_name: callee_name.to_string(),
        receiver_expr,
        receiver_chain: None,
        receiver_kind: None,
        receiver_dom_type: None,
        span: node_span(node),
    });
}

fn is_dynamic_command_target(node: Node, depth: u8) -> bool {
    if matches!(
        node.kind(),
        "variable"
            | "sub_expression"
            | "expandable_string_literal"
            | "expandable_here_string_literal"
            | "parenthesized_expression"
            | "script_block_expression"
            | "path_command_name"
    ) {
        return true;
    }
    if depth == 0 {
        return false;
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if is_dynamic_command_target(child, depth - 1) {
            return true;
        }
    }
    false
}

/// PowerShell function and cmdlet names follow Verb-Noun (`Get-Widget`) or
/// simple identifier shapes. Reject paths, dynamic expansions, and switches.
fn is_powershell_callee_name(name: &str) -> bool {
    let Some(first) = name.chars().next() else {
        return false;
    };
    if !(first.is_alphabetic() || first == '_') || name.ends_with('-') {
        return false;
    }
    name.chars()
        .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-'))
}
