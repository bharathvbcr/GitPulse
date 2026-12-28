use super::*;

#[test]
fn repeated_ancestor_questions_do_not_reconstruct_the_root_walk() {
    let source: String = (0..500)
        .map(|i| format!("fn f{i}(a: i32) -> i32 {{ external(a) + {i} }}\n"))
        .collect();
    crate::syntax::NATIVE_READS.with(|count| count.set(0));
    let extraction = extract_treesitter("wide.rs", "rust", &source);
    assert_eq!(extraction.parse_outcome, ParseOutcome::Clean);
    assert_eq!(
        extraction
            .symbols
            .iter()
            .filter(|s| s.kind == SymbolKind::Function)
            .count(),
        500
    );
    assert_eq!(
        extraction
            .calls
            .iter()
            .filter(|c| c.callee_name == "external")
            .count(),
        500
    );
    let reads = crate::syntax::NATIVE_READS.with(Cell::get);
    // This bounds work handed back to tree-sitter, independently of CPU speed
    // and debug/release profiles. Every ancestor is an array read.
    assert!(
        reads < 500,
        "asked tree-sitter {reads} questions for 500 functions"
    );
}
