//! Same-width parse repairs delegated to the shared `dc-parse-repair` crate.

use std::time::Instant;

use tree_sitter::Parser;

use crate::syntax::Tree;

/// What a same-width repair produced. See `dc_parse_repair::Repaired`.
pub(crate) struct Repaired {
    pub(crate) tree: Tree,
    pub(crate) edits: usize,
    pub(crate) kind: &'static str,
}

/// `dc_parse_repair::repair`, over this crate's trees.
pub(crate) fn repair(
    lang: &str,
    parser: &mut Parser,
    first: &Tree,
    source: &str,
    deadline: Instant,
) -> Option<Repaired> {
    let repaired = dc_parse_repair::repair(lang, parser, first.native(), source, deadline)?;
    Some(Repaired {
        tree: Tree::new(repaired.tree),
        edits: repaired.edits,
        kind: repaired.kind,
    })
}
