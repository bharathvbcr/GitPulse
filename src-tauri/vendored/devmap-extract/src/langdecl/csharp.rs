//! C# declaration identity.
//!
//! Covers C# declarations that [`super::generic`] cannot express on its own:
//! - `record_declaration` (`record Foo`, `record class Foo`, `record struct Foo`):
//!   emitted as `SymbolKind::Struct` when a `struct` token is present and
//!   `SymbolKind::Class` otherwise.
//! - `enclosing_type_name` recognizes `record_declaration` alongside the generic
//!   type declarations (`class_declaration`, `struct_declaration`,
//!   `interface_declaration`, `enum_declaration`, `namespace_declaration`) so
//!   methods and constructors inside `struct`, `record`, `record struct`, and
//!   `interface` declarations receive identical symbol keys from both symbol
//!   emission and `enclosing_emitted_symbol`.

use crate::syntax::Node;

use crate::model::SymbolKind;
use crate::treesitter::{bounded_parent, get_child_text};

use super::Declaration;

/// The declaration `node` is under C#'s rules.
pub(crate) fn declaration(node: Node, source: &str) -> Option<Declaration> {
    let (declared_kind, name) = match node.kind() {
        "record_declaration" => {
            let name = get_child_text(node, "name", source).filter(|name| !name.is_empty())?;
            let is_struct = {
                let mut cursor = node.walk();
                let found = node
                    .children(&mut cursor)
                    .any(|child| child.kind() == "struct");
                found
            };
            let kind = if is_struct {
                SymbolKind::Struct
            } else {
                SymbolKind::Class
            };
            (kind, name)
        }
        _ => crate::treesitter::generic_declaration(node, source)?,
    };
    Declaration::new(declared_kind, enclosing_type_name(node, source), name)
}

/// The nearest enclosing type or namespace for a C# declaration, stopping at
/// callables (`method_declaration`, `constructor_declaration`, etc.).
fn enclosing_type_name(node: Node, source: &str) -> Option<String> {
    let mut ancestor = bounded_parent(node);
    while let Some(parent) = ancestor {
        let kind = parent.kind();
        if kind == "record_declaration" {
            return get_child_text(parent, "name", source).filter(|name| !name.is_empty());
        }
        if kind == "local_function_statement" {
            return None;
        }
        if let Some(declared) = crate::treesitter::generic_symbol_kind(kind) {
            if !matches!(declared, SymbolKind::Function) {
                return get_child_text(parent, "name", source).filter(|name| !name.is_empty());
            }
            return None;
        }
        ancestor = bounded_parent(parent);
    }
    None
}
