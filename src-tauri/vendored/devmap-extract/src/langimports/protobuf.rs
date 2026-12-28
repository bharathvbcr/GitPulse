//! Protocol Buffers `import [weak | public | option] "path.proto";`.

use crate::syntax::Node;

use super::{file_import, unquote};
use crate::model::ExtractedImport;
use crate::treesitter::{get_node_text, node_span};

pub(crate) fn extract_import(node: Node, source: &str, imports: &mut Vec<ExtractedImport>) {
    if node.kind() != "import" {
        return;
    }
    let Some(path_node) = node.child_by_field_name("path") else {
        return;
    };
    let specifier = unquote(&get_node_text(path_node, source));
    if specifier.is_empty() {
        return;
    }
    imports.push(file_import(
        &get_node_text(node, source),
        specifier,
        node_span(node),
    ));
}
