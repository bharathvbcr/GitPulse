//! PowerShell dot-sourcing (`. ./helper.ps1`) and `Import-Module` statements.
//!
//! Dynamic paths containing variables (`$PSScriptRoot`, `$path`) or
//! sub-expressions are skipped so no synthetic import edges are emitted.

use crate::syntax::Node;

use super::{file_import, unquote};
use crate::model::ExtractedImport;
use crate::treesitter::{get_node_text, node_span};

pub(crate) fn extract_import(node: Node, source: &str, imports: &mut Vec<ExtractedImport>) {
    if node.kind() != "command" {
        return;
    }

    let mut op_cursor = node.walk();
    let is_dot_source = node.named_children(&mut op_cursor).any(|child| {
        child.kind() == "command_invokation_operator" && get_node_text(child, source).trim() == "."
    });

    let Some(name_node) = node.child_by_field_name("command_name") else {
        return;
    };

    if is_dot_source {
        if has_dynamic_expansion(name_node, source, 6) {
            return;
        }
        let specifier = unquote(&get_node_text(name_node, source));
        if specifier.is_empty() || specifier.contains('$') {
            return;
        }
        let mut import = file_import(&get_node_text(node, source), specifier, node_span(node));
        import.alias = Some(".".to_string());
        imports.push(import);
        return;
    }

    let cmd_name = get_node_text(name_node, source);
    if !cmd_name.trim().eq_ignore_ascii_case("Import-Module") {
        return;
    }

    let Some(elements) = node.child_by_field_name("command_elements") else {
        return;
    };
    let mut cursor = elements.walk();
    for child in elements.named_children(&mut cursor) {
        if matches!(
            child.kind(),
            "command_parameter" | "command_argument_sep" | "redirection" | "stop_parsing"
        ) {
            continue;
        }
        if has_dynamic_expansion(child, source, 6) {
            return;
        }
        let specifier = unquote(&get_node_text(child, source));
        if specifier.is_empty() || specifier.starts_with('-') || specifier.contains('$') {
            continue;
        }
        imports.push(file_import(
            &get_node_text(node, source),
            specifier,
            node_span(node),
        ));
        break;
    }
}

fn has_dynamic_expansion(node: Node, source: &str, depth: u8) -> bool {
    if matches!(
        node.kind(),
        "variable"
            | "sub_expression"
            | "expandable_string_literal"
            | "expandable_here_string_literal"
            | "parenthesized_expression"
    ) {
        let text = get_node_text(node, source);
        if node.kind() != "expandable_string_literal" || text.contains('$') {
            return true;
        }
    }
    if depth == 0 {
        return false;
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if has_dynamic_expansion(child, source, depth - 1) {
            return true;
        }
    }
    false
}
