//! Java `import`.
//!
//! `import com.foo.Bar;` names `com/foo/Bar.java` by a rule the Java Language
//! Specification fixes — a public type must live in a file named for it, under
//! a directory path matching its package — which is what puts Java inside this
//! module's rule and C# outside it.

use crate::syntax::Node;

use super::{jvm_dotted_specifier, named_import};
use crate::model::ExtractedImport;
use crate::treesitter::{get_node_text, node_span};

pub(crate) fn extract_import(node: Node, source: &str, imports: &mut Vec<ExtractedImport>) {
    if node.kind() != "import_declaration" {
        return;
    }
    let Some(specifier) = jvm_dotted_specifier(node, source) else {
        return;
    };
    imports.push(named_import(
        &get_node_text(node, source),
        specifier,
        static_import_names(node, source),
        node_span(node),
    ));
}

/// The member a Java `import static` names, in `imported_names` (extract-v98 M1).
///
/// `module_specifier` drops the member of a static import (`a.B.m` is `a.B`), so
/// nothing but `raw_import` said which name the import brings into scope, and a
/// bare call to it could not be told from a call to an unrelated namesake. This
/// is the existing field, filled for the one shape that has a member:
///
/// ```text
/// import static a.B.m;   -> ["m"]
/// import static a.B.*;   -> ["*"]     (the resolver's wildcard spelling)
/// import a.B;            -> []        (unchanged: a type import names no member)
/// import a.B.*;          -> []
/// ```
///
/// An empty list on an `import static` therefore means "written by an extractor
/// that did not know this fact", never "no member": the resolver fails closed on
/// it. A member that is not an identifier (a grammar quirk) also yields the
/// empty list rather than a guess.
fn static_import_names(node: Node, source: &str) -> Vec<String> {
    let mut cursor = node.walk();
    let children: Vec<Node> = node.children(&mut cursor).collect();
    if !children.iter().any(|child| child.kind() == "static") {
        return Vec::new();
    }
    if children
        .iter()
        .any(|child| matches!(child.kind(), "asterisk" | "*"))
    {
        return vec!["*".to_string()];
    }
    let mut named = node.walk();
    let Some(dotted) = node
        .named_children(&mut named)
        .find(|child| matches!(child.kind(), "scoped_identifier" | "identifier"))
        .map(|child| get_node_text(child, source))
    else {
        return Vec::new();
    };
    match dotted.trim().rsplit_once('.') {
        Some((_, member))
            if !member.is_empty()
                && member
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '_' || c == '$') =>
        {
            vec![member.to_string()]
        }
        _ => Vec::new(),
    }
}
