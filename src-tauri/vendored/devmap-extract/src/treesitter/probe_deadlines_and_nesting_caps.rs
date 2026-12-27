use super::*;
use std::time::{Duration, Instant};

/// A C macro body inside [`C_MACRO_BODY_MAX_BYTES`] whose parse is real
/// work: thousands of calls, so the parser is polled many times before it
/// could finish.
fn c_macro_body() -> String {
    let mut body = String::new();
    while body.len() + 32 < 60 * 1024 {
        body.push_str("helper(a, b); other(c); ");
    }
    assert!(
        body.len() <= C_MACRO_BODY_MAX_BYTES,
        "the byte cap stays the bound"
    );
    body
}

#[test]
fn a_c_probe_stops_at_the_file_deadline_and_refuses_the_file() {
    let body = c_macro_body();
    {
        // The file's deadline has already passed when the probe starts: a
        // parse that ran to completion here returned after its deadline.
        let _armed = BudgetGuard::arm(Instant::now());
        let started = Instant::now();
        assert!(
            parse_c_probe("c", &body).is_none(),
            "a probe past the file's deadline must not hand back a tree"
        );
        assert!(walk_overran(), "the probe's stop must refuse the file");
        assert!(started.elapsed() < Duration::from_secs(2));
    }
    // The reused probe parser was reset by the cancel: the next fragment is
    // parsed from its own start, not appended to the cancelled parse.
    let _armed = BudgetGuard::arm(Instant::now() + Duration::from_secs(30));
    let text = "int f(void) { return g(); }";
    let tree = parse_c_probe("c", text).expect("a probe inside its deadline parses");
    assert!(
        !tree.root_node().has_error(),
        "{}",
        tree.native().root_node().to_sexp()
    );
    assert_eq!(tree.root_node().end_byte(), text.len());
}

#[test]
fn a_cancelled_parse_leaves_its_parser_ready_for_new_text() {
    let (_, language) = grammar_for("c").expect("the C grammar is linked");
    let mut parser = Parser::new();
    parser.set_language(&language).expect("the C grammar loads");
    let (tree, cancelled) = parse_until(&mut parser, &c_macro_body(), Instant::now());
    assert!(
        cancelled && tree.is_none(),
        "the parse must be cancelled mid-way"
    );
    let text = "int f(void) { return g(); }";
    let (tree, cancelled) =
        parse_until(&mut parser, text, Instant::now() + Duration::from_secs(30));
    let tree = tree.expect("the next parse completes");
    assert!(!cancelled);
    assert!(
        !tree.root_node().has_error(),
        "{}",
        tree.native().root_node().to_sexp()
    );
    assert_eq!(tree.root_node().end_byte(), text.len());
}

#[test]
fn a_rust_macro_probe_stops_at_the_file_deadline() {
    let inner = "a.work(), helper(b)";
    let (calls, nested) = {
        let _armed = BudgetGuard::arm(Instant::now() + Duration::from_secs(30));
        probe_macro_body(inner)
    };
    assert!(
        calls.iter().any(|(name, _)| name == "helper"),
        "inside its deadline the probe reads the body: {calls:?}"
    );
    assert!(nested.is_empty());

    let _armed = BudgetGuard::arm(Instant::now());
    let (calls, nested) = probe_macro_body(inner);
    assert!(
        calls.is_empty() && nested.is_empty(),
        "past the deadline the probe neither parses nor falls back to a scan: {calls:?}"
    );
    assert!(walk_overran(), "the probe's stop must refuse the file");
}

/// A body is parsed once however many passes and invocations ask, is asked
/// again for another file, and a probe the clock stopped is not remembered as a
/// body with no calls.
#[test]
fn a_macro_body_is_probed_once_per_file() {
    thread_local!(static STARTS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });
    fn count() {
        STARTS.with(|starts| starts.set(starts.get() + 1));
    }
    let _clear = ClearProbeHook;
    let source = "fn f() { check!(a.work(), helper(b)); check!(a.work(), helper(b)); }";
    let invocation = |tree: &crate::syntax::Tree| {
        let mut cursor = tree.root_node().walk();
        let mut pending = vec![tree.root_node()];
        while let Some(node) = pending.pop() {
            if node.kind() == "macro_invocation" {
                return node.byte_range();
            }
            pending.extend(node.children(&mut cursor));
        }
        panic!("no invocation in {source}");
    };
    let parse = || {
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_rust::LANGUAGE.into())
            .expect("the linked grammar");
        crate::syntax::Tree::new(parser.parse(source, None).expect("a tree"))
    };
    let ask = |tree: &crate::syntax::Tree| {
        PROBE_START_HOOK.with(|hook| hook.set(Some(count)));
        let range = invocation(tree);
        let node = tree
            .root_node()
            .descendant_for_byte_range(range.start, range.end)
            .expect("the invocation");
        rust_macro_calls(node, source, "")
    };
    let expected = vec![
        ("helper".to_string(), None),
        ("work".to_string(), Some("a".to_string())),
    ];
    let first = parse();
    {
        let _armed = BudgetGuard::arm(Instant::now());
        assert!(ask(&first).is_empty(), "past the deadline nothing is read");
    }
    let _armed = BudgetGuard::arm(Instant::now() + Duration::from_secs(30));
    STARTS.with(|starts| starts.set(0));
    assert_eq!(ask(&first), expected, "a stopped probe is not remembered");
    assert_eq!(ask(&first), expected);
    assert_eq!(STARTS.with(|starts| starts.get()), 1, "one body, one probe");
    let second = parse();
    assert_eq!(ask(&second), expected);
    assert_eq!(
        STARTS.with(|starts| starts.get()),
        2,
        "another file asks again"
    );
}

fn expire_the_armed_deadline() {
    let deadline = WALK_DEADLINE.with(|slot| slot.get().expect("armed extraction"));
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        std::thread::sleep(remaining);
    }
}

/// Clears the probe hook even when an assertion fails first.
struct ClearProbeHook;
impl Drop for ClearProbeHook {
    fn drop(&mut self) {
        PROBE_START_HOOK.with(|hook| hook.set(None));
    }
}

#[test]
fn a_file_whose_macro_probe_crosses_the_deadline_is_refused_not_published() {
    let _clear = ClearProbeHook;
    let source = format!(
        "#define STAMP(x) {}\nint main(void) {{ return STAMP(1); }}\n",
        c_macro_body()
    );
    PROBE_START_HOOK.with(|hook| hook.set(Some(expire_the_armed_deadline)));
    let started = Instant::now();
    let extraction =
        extract_treesitter_with_budget("stamp.c", "c", &source, Duration::from_millis(300));
    assert!(
        PROBE_START_HOOK.with(|hook| hook.get().is_none()),
        "the macro-body probe must be reached"
    );
    assert!(
        matches!(&extraction.parse_outcome, ParseOutcome::Failed { reason } if reason.contains("budget")),
        "a probe stopped by the deadline must refuse the file, got {:?}",
        extraction.parse_outcome
    );
    assert_eq!(extraction.symbols.len(), 1, "only the File node may remain");
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn a_c_probe_inside_its_deadline_reads_the_macro_body() {
    let extraction = extract_treesitter_with_budget(
        "stamp.c",
        "c",
        "void helper(int);\n#define STAMP(x) helper(x);\nint main(void) { STAMP(1); return 0; }\n",
        Duration::from_secs(5),
    );
    assert_eq!(extraction.parse_outcome, ParseOutcome::Clean);
    assert!(
        extraction
            .calls
            .iter()
            .any(|call| call.callee_name == "helper"
                && call.caller_symbol.as_deref() == Some("stamp.c::STAMP")),
        "{:?}",
        extraction.calls
    );
}

fn implicit_add_receivers(operand: &str) -> (Vec<Option<String>>, Vec<String>) {
    let source = format!("struct V;\nfn f(a: V, b: V) {{ let _ = {operand} + b; }}\n");
    let extraction =
        extract_treesitter_with_budget("ops.rs", "rust", &source, Duration::from_secs(10));
    assert_eq!(extraction.parse_outcome, ParseOutcome::Clean);
    let receivers = extraction
        .rust_implicit_calls
        .iter()
        .filter(|call| call.callee_name == "add")
        .map(|call| call.receiver_expr.clone())
        .collect();
    (receivers, extraction.diagnostics)
}

#[test]
fn shallow_rust_operands_keep_their_receiver_and_say_nothing() {
    for operand in ["a", "(a)", "&a", "(&(a))", "&&a"] {
        let (receivers, diagnostics) = implicit_add_receivers(operand);
        assert_eq!(receivers, vec![Some("a".to_string())], "{operand}");
        assert!(diagnostics.is_empty(), "{operand}: {diagnostics:?}");
    }
}

#[test]
fn a_rust_operand_is_unwrapped_to_the_cap_and_no_further() {
    let at_cap = format!(
        "{}a{}",
        "(".repeat(TYPE_NESTING_MAX_DEPTH),
        ")".repeat(TYPE_NESTING_MAX_DEPTH)
    );
    let (receivers, diagnostics) = implicit_add_receivers(&at_cap);
    assert_eq!(receivers, vec![Some("a".to_string())]);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");

    let past_cap = format!("({at_cap})");
    let (receivers, diagnostics) = implicit_add_receivers(&past_cap);
    assert!(
        receivers.is_empty(),
        "past the cap no receiver is claimed: {receivers:?}"
    );
    assert_eq!(
        diagnostics.len(),
        1,
        "the abstention is recorded once: {diagnostics:?}"
    );
    assert!(
        diagnostics[0].starts_with("rust_typed_operand stopped at 16 levels of nesting 1 time(s)")
    );
}

#[test]
fn a_deep_let_initializer_still_answers_same_name_shadowing() {
    // `let g = ((g()))` calls the item `g`: the binding is not in scope in
    // its own initializer. Asked through `node_contains`, which no longer
    // recurses; shallow and deep answers must agree.
    for depth in [0usize, 3, 40] {
        let source = format!(
            "fn g() -> u8 {{ 1 }}\nfn f() {{ let g = {}g(){}; }}\n",
            "(".repeat(depth),
            ")".repeat(depth)
        );
        let extraction =
            extract_treesitter_with_budget("let.rs", "rust", &source, Duration::from_secs(10));
        assert_eq!(extraction.parse_outcome, ParseOutcome::Clean);
        assert!(
            extraction.calls.iter().any(|call| call.callee_name == "g"
                && call.caller_symbol.as_deref() == Some("let.rs::f")),
            "depth {depth}: {:?}",
            extraction.calls
        );
    }
}

#[test]
fn a_nested_guard_gives_the_outer_files_swift_refusal_counts_back() {
    let deadline = Instant::now() + Duration::from_secs(30);
    let _outer = BudgetGuard::arm(deadline);
    note_swift_unspelled_operator();
    note_swift_unspelled_operator();
    note_swift_bare_cast_member();
    {
        // An extraction run by an extraction starts from zero, as a file does.
        let _inner = BudgetGuard::arm(deadline);
        assert!(take_swift_unspelled_operator_notes().is_empty());
        assert!(take_swift_bare_cast_member_notes().is_empty());
        note_swift_unspelled_operator();
        note_swift_bare_cast_member();
        note_swift_bare_cast_member();
        note_swift_bare_cast_member();
    }
    assert_eq!(
        take_swift_unspelled_operator_notes(),
        vec![
            "swift: refused 2 call(s) on an operator the grammar inserted with no spelling"
                .to_string()
        ],
        "the inner file's count must not replace the outer file's"
    );
    assert_eq!(
        take_swift_bare_cast_member_notes(),
        vec!["swift: refused 1 member reference(s) the grammar read off a bare cast".to_string()]
    );
}

#[test]
fn post_walk_passes_honor_expired_deadline() {
    let (_, rust_lang) = grammar_for("rust").expect("the Rust grammar is linked");
    let mut parser = Parser::new();
    parser.set_language(&rust_lang).expect("loads");
    let text = "pub(crate) fn f() -> u8 { 1 }";
    let tree = crate::syntax::Tree::new(parser.parse(text, None).unwrap());
    let root = tree.root_node();
    let symbols = vec![ExtractedSymbol {
        name: "f".to_string(),
        qualified_name: "test.rs::f".to_string(),
        kind: SymbolKind::Function,
        span: Span {
            start_byte: 0,
            end_byte: text.len(),
        },
        is_exported: true,
        docstring: None,
        signature: None,
        parent_symbol: None,
        body_signature: None,
        declaration_hash: None,
        return_type: None,
        php_namespace: None,
        is_test_scoped: false,
    }];

    // 1. rust_crate_private_scopes stops and latches WALK_OVERRAN when deadline expired
    {
        let _armed = BudgetGuard::arm(Instant::now());
        let mut wiring = Vec::new();
        rust_crate_private_scopes(root, text, &symbols, &mut wiring);
        assert!(
            walk_overran(),
            "rust_crate_private_scopes must latch walk_overran"
        );
    }

    // 2. ts_ambient_exemptions stops and latches WALK_OVERRAN
    {
        let (_, ts_lang) = grammar_for("typescript").expect("the TS grammar is linked");
        let mut ts_parser = Parser::new();
        ts_parser.set_language(&ts_lang).expect("loads");
        let ts_tree = crate::syntax::Tree::new(
            ts_parser
                .parse("declare module 'foo' { export interface Bar {} }", None)
                .unwrap(),
        );
        let _armed = BudgetGuard::arm(Instant::now());
        let mut wiring = Vec::new();
        ts_ambient_exemptions("foo.ts", ts_tree.root_node(), &symbols, &mut wiring);
        assert!(
            walk_overran(),
            "ts_ambient_exemptions must latch walk_overran"
        );
    }

    // 3. clonesig stamps stop and latch WALK_OVERRAN
    {
        let _armed = BudgetGuard::arm(Instant::now());
        let mut syms = symbols.clone();
        let mut bodies = crate::clonesig::BodySignatures::new(root, text);
        crate::clonesig::stamp_signatures(&mut syms, &mut bodies);
        assert!(walk_overran(), "stamp_signatures must latch walk_overran");
    }
    {
        let _armed = BudgetGuard::arm(Instant::now());
        let mut syms = symbols.clone();
        crate::clonesig::stamp_declaration_hashes(&mut syms, root, text);
        assert!(
            walk_overran(),
            "stamp_declaration_hashes must latch walk_overran"
        );
    }

    // 4. returns::stamp_return_types stops and latches WALK_OVERRAN
    {
        let _armed = BudgetGuard::arm(Instant::now());
        let mut syms = symbols.clone();
        crate::returns::stamp_return_types(&mut syms, root, text);
        assert!(walk_overran(), "stamp_return_types must latch walk_overran");
    }
}
