//! Protocol Buffers (`protobuf`) declarations: `message`, `enum`, `service`, and `rpc`.

use crate::syntax::Node;

use crate::model::SymbolKind;
use crate::treesitter::get_node_text;

use super::{enclosing_owner, Declaration};

pub(crate) fn declaration(node: Node, source: &str) -> Option<Declaration> {
    let (kind, name) = shallow(node, source)?;
    let owner = match node.kind() {
        "service" => None,
        _ => enclosing_owner(node, source, shallow),
    };
    Declaration::new(kind, owner, name)
}

fn shallow(node: Node, source: &str) -> Option<(SymbolKind, String)> {
    match node.kind() {
        "message" => Some((
            SymbolKind::Struct,
            child_text_by_kind(node, "message_name", source)?,
        )),
        "enum" => Some((
            SymbolKind::Enum,
            child_text_by_kind(node, "enum_name", source)?,
        )),
        "service" => Some((
            SymbolKind::Interface,
            child_text_by_kind(node, "service_name", source)?,
        )),
        "rpc" => Some((
            SymbolKind::Function,
            child_text_by_kind(node, "rpc_name", source)?,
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
