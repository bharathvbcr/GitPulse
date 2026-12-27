//! PowerShell declarations: `function`, `filter`, `workflow`, `class`, methods, and `enum`.

use crate::syntax::Node;

use crate::model::SymbolKind;
use crate::treesitter::get_node_text;

use super::{enclosing_owner, Declaration};

pub(crate) fn declaration(node: Node, source: &str) -> Option<Declaration> {
    let (kind, name) = shallow(node, source)?;
    let owner = match node.kind() {
        "class_method_definition" => enclosing_owner(node, source, shallow),
        _ => None,
    };
    Declaration::new(kind, owner, name)
}

fn shallow(node: Node, source: &str) -> Option<(SymbolKind, String)> {
    match node.kind() {
        "function_statement" => Some((
            SymbolKind::Function,
            child_text_by_kind(node, "function_name", source)?,
        )),
        "class_statement" => Some((
            SymbolKind::Class,
            child_text_by_kind(node, "simple_name", source)?,
        )),
        "class_method_definition" => Some((
            SymbolKind::Function,
            child_text_by_kind(node, "simple_name", source)?,
        )),
        "enum_statement" => Some((
            SymbolKind::Enum,
            child_text_by_kind(node, "simple_name", source)?,
        )),
        _ => None,
    }
}

fn child_text_by_kind(node: Node, kind: &str, source: &str) -> Option<String> {
    let mut cursor = node.walk();
    let child = node
        .named_children(&mut cursor)
        .find(|child| child.kind() == kind)?;
    let text = get_node_text(child, source).trim().to_string();
    (!text.is_empty()).then_some(text)
}
