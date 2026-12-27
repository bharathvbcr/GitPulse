//! Precomputed per-language `u16` node-kind dispatch tables.
//!
//! `Node::kind()` crosses FFI and validates UTF-8 on every call. Hot walks
//! visit millions of AST nodes per repository where 70–85% of nodes are
//! punctuation, operators, keywords, or wrapper nodes that match no rule.
//!
//! Each linked grammar builds a compact `KindTable` once in a `OnceLock`,
//! indexing a bitflag slice by `node.kind_id()`. Lookups are a single bounds-
//! checked array read with zero string comparisons or UTF-8 decoding.

use crate::syntax::Node;
use std::sync::OnceLock;
use tree_sitter::Language;

use super::entry::grammar_for;

/// Bitflags describing which hot-loop rules a grammar symbol ID participates in.
pub(crate) mod flag {
    /// Handled by `extract_node`'s language arm, `langimports`, or `langfields`.
    pub(crate) const EXTRACT_NODE: u32 = 1 << 0;
    /// Candidate `ReferenceKind::Type` in `maybe_push_name_reference`.
    pub(crate) const NAME_REF_TYPE: u32 = 1 << 1;
    /// Candidate `ReferenceKind::Name` in `maybe_push_name_reference`.
    pub(crate) const NAME_REF_NAME: u32 = 1 << 2;
    /// Candidate container node in `heritage::push_heritage_references`.
    pub(crate) const HERITAGE: u32 = 1 << 3;
    /// Matches `is_callable_node`.
    pub(crate) const CALLABLE: u32 = 1 << 4;
    /// Identifier kind scanned by `collect_non_symbol_locals`.
    pub(crate) const LOCAL_IDENT: u32 = 1 << 5;
    /// `"variable_declarator"` (used by `collect_destructured_call_members`).
    pub(crate) const VARIABLE_DECLARATOR: u32 = 1 << 6;

    // `is_defining_name` / `is_argument_label` / `name_field_holds_a_use` flags:
    pub(crate) const ARG_LABEL_DIRECT: u32 = 1 << 7;
    pub(crate) const ARG_LABEL_NAME_FIELD: u32 = 1 << 8;
    pub(crate) const NAME_FIELD_USE: u32 = 1 << 9;
    pub(crate) const CPP_USING_OR_ALIAS: u32 = 1 << 10;
    pub(crate) const CPP_CLIMB_STOP: u32 = 1 << 11;
    pub(crate) const INVOCATION: u32 = 1 << 12;
    pub(crate) const ENUM_ENTRY: u32 = 1 << 13;
    pub(crate) const VAR_DECL_OR_PARAM: u32 = 1 << 14;
    pub(crate) const CONSTRUCTOR_SIGNATURE: u32 = 1 << 15;
    pub(crate) const SCOPED_PATH: u32 = 1 << 16;
    pub(crate) const GENERIC_TYPE: u32 = 1 << 17;
    pub(crate) const STRUCT_EXPRESSION: u32 = 1 << 18;
    pub(crate) const ASSIGNMENT_PATTERN: u32 = 1 << 19;
    pub(crate) const ASSIGNMENT_LEFT: u32 = 1 << 20;
    pub(crate) const CLOSURE_PARAMETERS: u32 = 1 << 21;
    pub(crate) const PAIR: u32 = 1 << 22;
    pub(crate) const BINDING_WRAPPER: u32 = 1 << 23;
    pub(crate) const PROTO_DECL_NAME: u32 = 1 << 24;
    pub(crate) const MULTI_NAME_SPEC: u32 = 1 << 25;

    /// A loop header whose `left` declares only when the source writes a
    /// declaration token; see `loop_target_may_be_plain`.
    pub(crate) const PLAIN_LOOP_TARGET: u32 = 1 << 26;

    pub(crate) const NAME_REF_ANY: u32 = NAME_REF_TYPE | NAME_REF_NAME;
    pub(crate) const WALK_INTERESTING: u32 = EXTRACT_NODE | NAME_REF_ANY | HERITAGE;
}

/// Whether bare and augmented assignment targets implicitly declare local
/// variables in `lang`.
///
/// Explicit-declaration languages (Go, Rust, TypeScript/JavaScript, Swift,
/// Java, C/C++, C#, Kotlin, etc.) require a declaration keyword (`let`, `var`,
/// `const`, `:=`, parameter, etc.) to bind a local; a bare assignment target
/// mutates an existing variable and must emit a write/read-write reference
/// instead of being suppressed as a local declaration.
pub(crate) fn assignment_declares_local(lang: &str) -> bool {
    matches!(lang, "python" | "ruby" | "php" | "shell" | "powershell")
}

/// Whether a `kind` loop header of `lang` can assign to a variable that already
/// exists: Go `for i = range xs`, JavaScript/TypeScript `for (x of xs)`.
///
/// CFML shares the `for_in_statement` kind but is left out: its undeclared loop
/// variable stays a binding, as before.
pub(crate) fn loop_target_may_be_plain(lang: &str, kind: &str) -> bool {
    match kind {
        "range_clause" => lang == "go",
        "for_in_statement" => matches!(lang, "javascript" | "typescript" | "tsx"),
        _ => false,
    }
}

pub(crate) struct KindTable {
    flags: Box<[u32]>,
    /// True only for C++, CUDA, and Objective-C++ grammars that contain
    /// `using_declaration` or `namespace_alias_definition`.
    pub(crate) has_cpp_using_climb: bool,
    /// True for grammars where `c_declarator_declaration` / `is_objc_declaring_identifier` /
    /// `is_bodyless_type_specifier_name` can match.
    pub(crate) is_c_family: bool,
    /// True for grammars that can contain `binary_operator` R binding targets.
    pub(crate) is_r: bool,
    /// Cached `u16` kind IDs for `id_for_node_kind` checks.
    pub(crate) has_enum_entry: bool,
    pub(crate) has_var_decl_or_param: bool,
    pub(crate) has_constructor_signature: bool,
}

impl KindTable {
    #[inline]
    pub(crate) fn flags(&self, kind_id: u16) -> u32 {
        self.flags.get(kind_id as usize).copied().unwrap_or(0)
    }

    #[inline]
    pub(crate) fn has(&self, kind_id: u16, mask: u32) -> bool {
        (self.flags(kind_id) & mask) != 0
    }

    fn build(lang: &str, ts_lang: &Language) -> Self {
        let count = ts_lang.node_kind_count();
        let mut flags = vec![0u32; count];

        let specialized = specialized_extract_kinds(lang);
        let field_kinds = crate::langfields::field_node_kinds(lang);
        let heritage_kinds = heritage_container_kinds(lang);
        let is_c_family = matches!(lang, "c" | "cpp" | "objc" | "cuda");
        let is_r = lang == "r";

        for (id, slot) in flags.iter_mut().enumerate() {
            let Some(kind) = ts_lang.node_kind_for_id(id as u16) else {
                continue;
            };
            let is_named = ts_lang.node_kind_is_named(id as u16);
            let mut f = 0u32;

            // 1. `extract_node` + `langimports` + `langfields`
            let in_extract = match specialized {
                Some(kinds) => {
                    kinds.contains(&kind)
                        || (lang == "rust" && kind == "mod_item")
                        || field_kinds.is_some_and(|fk| fk.contains(&kind))
                }
                // Generic `_ =>` arm in `extract_node`: every language module
                // (`langcalls`, `langdecl`, `langimports`, `langfields`,
                // `cfamily`) matches named syntax nodes, never punctuation or
                // keyword tokens.
                None => is_named,
            };
            if in_extract {
                f |= flag::EXTRACT_NODE;
            }

            // 2. `maybe_push_name_reference`
            match kind {
                "type_identifier" | "nested_type_identifier" | "namespace_identifier" => {
                    f |= flag::NAME_REF_TYPE;
                }
                "identifier"
                | "shorthand_property_identifier"
                | "property_identifier"
                | "private_property_identifier"
                | "field_identifier"
                | "simple_identifier"
                // Emitted only as an assignment target; every declaring use is
                // refused in `maybe_push_name_reference_inner`.
                | "shorthand_property_identifier_pattern" => {
                    f |= flag::NAME_REF_NAME;
                }
                _ => {}
            }

            // 3. `heritage::push_heritage_references`
            if heritage_kinds.contains(&kind) {
                f |= flag::HERITAGE;
            }

            // 4. `scope_locals`
            if matches!(
                kind,
                "function_definition"
                    | "function_declaration"
                    | "method_definition"
                    | "function_item"
                    | "function_signature_item"
                    | "method_declaration"
                    | "generator_function_declaration"
                    | "generator_function"
                    | "arrow_function"
                    | "function_expression"
                    | "lambda"
                    | "closure_expression"
                    | "lambda_literal"
            ) {
                f |= flag::CALLABLE;
            }
            if matches!(
                kind,
                "identifier"
                    | "simple_identifier"
                    | "shorthand_property_identifier"
                    | "shorthand_property_identifier_pattern"
            ) {
                f |= flag::LOCAL_IDENT;
            }
            if kind == "variable_declarator" {
                f |= flag::VARIABLE_DECLARATOR;
            }

            // 5. `is_defining_name`, `is_argument_label`, `name_field_holds_a_use`
            if kind == "value_argument_label" {
                f |= flag::ARG_LABEL_DIRECT;
            }
            if matches!(
                kind,
                "keyword_argument"
                    | "argument"
                    | "attribute_argument"
                    | "call_struct_argument"
                    | "named_type_argument"
            ) {
                f |= flag::ARG_LABEL_NAME_FIELD;
            }
            if matches!(
                kind,
                "jsx_opening_element"
                    | "jsx_closing_element"
                    | "jsx_self_closing_element"
                    | "member_access_expression"
                    | "member_binding_expression"
                    | "annotation"
                    | "marker_annotation"
                    | "attribute"
                    | "macro_type_specifier"
                    | "preproc_ifdef"
                    | "preproc_elifdef"
                    | "preproc_undef"
            ) {
                f |= flag::NAME_FIELD_USE;
            }
            if matches!(kind, "using_declaration" | "namespace_alias_definition") {
                f |= flag::CPP_USING_OR_ALIAS;
            }
            if matches!(
                kind,
                "compound_statement"
                    | "function_definition"
                    | "declaration_list"
                    | "field_declaration_list"
                    | "translation_unit"
            ) {
                f |= flag::CPP_CLIMB_STOP;
            }
            if matches!(
                kind,
                "method_invocation"
                    | "function_call"
                    | "call"
                    | "call_expression"
                    | "invocation_expression"
            ) {
                f |= flag::INVOCATION;
            }
            if matches!(
                kind,
                "message_name" | "enum_name" | "service_name" | "rpc_name"
            ) {
                f |= flag::PROTO_DECL_NAME;
            }
            if kind == "enum_entry" {
                f |= flag::ENUM_ENTRY;
            }
            if matches!(kind, "variable_declaration" | "parameter")
                || (lang == "python" && kind == "typed_parameter")
            {
                f |= flag::VAR_DECL_OR_PARAM;
            }
            if kind == "constructor_signature" {
                f |= flag::CONSTRUCTOR_SIGNATURE;
            }
            if matches!(
                kind,
                "scoped_identifier" | "scoped_type_identifier" | "qualified_identifier"
            ) {
                f |= flag::SCOPED_PATH;
            }
            if kind == "generic_type" {
                f |= flag::GENERIC_TYPE;
            }
            if kind == "struct_expression" {
                f |= flag::STRUCT_EXPRESSION;
            }
            if matches!(kind, "assignment_pattern" | "object_assignment_pattern") {
                f |= flag::ASSIGNMENT_PATTERN;
            }
            if matches!(kind, "var_spec" | "const_spec") {
                f |= flag::MULTI_NAME_SPEC;
            }
            let is_assignment_left = matches!(
                kind,
                "short_var_declaration"
                    | "range_clause"
                    | "for_statement"
                    | "for_in_statement"
                    | "for_of_statement"
                    | "for_in_clause"
                    | "for_of_clause"
                    | "var_spec"
                    | "const_spec"
            ) || (assignment_declares_local(lang)
                && matches!(
                    kind,
                    "assignment"
                        | "assignment_expression"
                        | "assignment_statement"
                        | "augmented_assignment"
                        | "augmented_assignment_expression"
                ));
            if is_assignment_left {
                f |= flag::ASSIGNMENT_LEFT;
            }
            if loop_target_may_be_plain(lang, kind) {
                f |= flag::PLAIN_LOOP_TARGET;
            }
            if kind == "closure_parameters" {
                f |= flag::CLOSURE_PARAMETERS;
            }
            if kind == "pair" {
                f |= flag::PAIR;
            }
            if matches!(
                kind,
                "expression_list"
                    | "identifier_list"
                    | "pattern_list"
                    | "parenthesized_expression"
                    | "spread_element"
                    | "list_splat_pattern"
                    | "pattern"
            ) || kind.ends_with("_pattern")
                || kind.ends_with("_target")
            {
                f |= flag::BINDING_WRAPPER;
            }

            *slot = f;
        }

        let has_using = ts_lang.id_for_node_kind("using_declaration", true) != 0;
        let has_ns_alias = ts_lang.id_for_node_kind("namespace_alias_definition", true) != 0;
        let has_cpp_using_climb =
            matches!(lang, "cpp" | "cuda" | "objc") && (has_using || has_ns_alias);

        let has_enum_entry = ts_lang.id_for_node_kind("enum_entry", true) != 0;
        let has_var_decl_or_param = ts_lang.id_for_node_kind("variable_declaration", true) != 0
            || ts_lang.id_for_node_kind("parameter", true) != 0
            || (lang == "python" && ts_lang.id_for_node_kind("typed_parameter", true) != 0);
        let has_constructor_signature =
            ts_lang.id_for_node_kind("constructor_signature", true) != 0;

        Self {
            flags: flags.into_boxed_slice(),
            has_cpp_using_climb,
            is_c_family,
            is_r,
            has_enum_entry,
            has_var_decl_or_param,
            has_constructor_signature,
        }
    }
}

/// Exact node kinds matched by the specialised `match lang` arms in `extract_node`.
/// Returns `None` for languages handled by the generic `_ =>` arm.
fn specialized_extract_kinds(lang: &str) -> Option<&'static [&'static str]> {
    Some(match lang {
        "python" => &[
            "assignment",
            "type_alias_statement",
            "function_definition",
            "class_definition",
            "import_statement",
            "import_from_statement",
            "call",
            "with_item",
        ],
        "javascript" | "typescript" | "tsx" => &[
            "function_declaration",
            "generator_function_declaration",
            "method_definition",
            "arrow_function",
            "public_field_definition",
            "field_definition",
            "pair",
            "variable_declarator",
            "required_parameter",
            "optional_parameter",
            "assignment_pattern",
            "class_declaration",
            "abstract_class_declaration",
            "enum_declaration",
            "method_signature",
            "interface_declaration",
            "type_alias_declaration",
            "internal_module",
            "module",
            "import_statement",
            "export_statement",
            "assignment_expression",
            "jsx_opening_element",
            "jsx_self_closing_element",
            "call_expression",
            "new_expression",
        ],
        "rust" => &[
            "function_item",
            "macro_invocation",
            "function_signature_item",
            "struct_item",
            "enum_item",
            "union_item",
            "trait_item",
            "type_item",
            "const_item",
            "static_item",
            "use_declaration",
            "attribute_item",
            "call_expression",
            "let_declaration",
            "struct_expression",
            "struct_pattern",
        ],
        "go" => &[
            "function_declaration",
            "method_declaration",
            "type_declaration",
            "type_spec",
            "const_spec",
            "var_spec",
            "type_alias",
            "import_spec",
            "call_expression",
            "composite_literal",
            "type_conversion_expression",
        ],
        "hcl" => &["function_call", "block"],
        _ => return None,
    })
}

/// Container node kinds handled by `heritage::heritage_clauses`.
fn heritage_container_kinds(lang: &str) -> &'static [&'static str] {
    match lang {
        "typescript" | "tsx" => &[
            "class_declaration",
            "class",
            "abstract_class_declaration",
            "interface_declaration",
        ],
        "javascript" => &["class_declaration", "class"],
        "python" => &["class_definition"],
        "java" => &[
            "class_declaration",
            "interface_declaration",
            "record_declaration",
            "enum_declaration",
        ],
        "csharp" => &[
            "class_declaration",
            "struct_declaration",
            "interface_declaration",
        ],
        "cpp" | "cuda" => &["class_specifier", "struct_specifier"],
        "ruby" => &["class", "module"],
        "php" => &["class_declaration", "interface_declaration"],
        "swift" => &["class_declaration", "protocol_declaration"],
        "kotlin" => &["class_declaration", "object_declaration"],
        "scala" => &["class_definition", "object_definition", "trait_definition"],
        "dart" => &["class_declaration"],
        "rust" => &["impl_item", "trait_item"],
        "objc" => &["class_interface", "class_implementation"],
        "solidity" => &["contract_declaration", "interface_declaration"],
        "go" => &["type_spec"],
        _ => &[],
    }
}

macro_rules! cached_table {
    ($lang:literal) => {{
        static TABLE: OnceLock<KindTable> = OnceLock::new();
        TABLE.get_or_init(|| {
            let (_, ts_lang) = grammar_for($lang).expect("linked grammar for kind table");
            KindTable::build($lang, &ts_lang)
        })
    }};
}

/// Return the lazily initialized `KindTable` for a grammar language key.
pub(crate) fn kind_table_for(lang: &str) -> Option<&'static KindTable> {
    Some(match lang {
        "python" => cached_table!("python"),
        "javascript" => cached_table!("javascript"),
        "typescript" => cached_table!("typescript"),
        "tsx" => cached_table!("tsx"),
        "rust" => cached_table!("rust"),
        "go" => cached_table!("go"),
        "hcl" => cached_table!("hcl"),
        #[cfg(devmap_has_vendored_grammars)]
        "vue" => cached_table!("vue"),
        #[cfg(devmap_has_vendored_grammars)]
        "liquid" => cached_table!("liquid"),
        "astro" => cached_table!("astro"),
        "kotlin" => cached_table!("kotlin"),
        "svelte" => cached_table!("svelte"),
        "java" => cached_table!("java"),
        "csharp" => cached_table!("csharp"),
        "php" => cached_table!("php"),
        "ruby" => cached_table!("ruby"),
        "c" => cached_table!("c"),
        "cpp" => cached_table!("cpp"),
        "objc" => cached_table!("objc"),
        "cuda" => cached_table!("cuda"),
        "swift" => cached_table!("swift"),
        "scala" => cached_table!("scala"),
        "dart" => cached_table!("dart"),
        "pascal" => cached_table!("pascal"),
        "lua" => cached_table!("lua"),
        "luau" => cached_table!("luau"),
        "r" => cached_table!("r"),
        "cfml" => cached_table!("cfml"),
        "erlang" => cached_table!("erlang"),
        "solidity" => cached_table!("solidity"),
        "nix" => cached_table!("nix"),
        "shell" => cached_table!("shell"),
        "sql" => cached_table!("sql"),
        "protobuf" => cached_table!("protobuf"),
        "powershell" => cached_table!("powershell"),
        _ => return None,
    })
}

/// Look up the `KindTable` matching `node.language()`.
///
/// Used by helpers that do not receive `lang` directly (such as `is_callable_node`
/// and `is_defining_name` when called outside the main walk).
pub(crate) fn kind_table_for_node(node: Node<'_>) -> Option<&'static KindTable> {
    let target = node.language();
    static BY_LANG: OnceLock<Vec<(Language, &'static KindTable)>> = OnceLock::new();
    let entries = BY_LANG.get_or_init(|| {
        super::entry::GRAMMAR_LANGUAGE_KEYS
            .iter()
            .filter_map(|&key| {
                let (_, ts_lang) = grammar_for(key)?;
                let table = kind_table_for(key)?;
                Some((ts_lang, table))
            })
            .collect()
    });
    entries
        .iter()
        .find(|(lang, _)| *lang == *target)
        .map(|(_, table)| *table)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::treesitter::{
        is_defining_name_fallback, is_defining_name_with_table, BudgetGuard, PARENT_STEPS,
    };

    #[test]
    fn every_grammar_language_key_has_a_kind_table() {
        for &lang in super::super::entry::GRAMMAR_LANGUAGE_KEYS {
            // `vue` and `liquid` are only linked with vendored grammars.
            if grammar_for(lang).is_none() {
                continue;
            }
            assert!(
                kind_table_for(lang).is_some(),
                "missing kind_table_for arm for grammar key {lang:?}"
            );
        }
    }

    #[test]
    fn cpp_using_climb_is_gated_to_cpp_cuda_and_objc_only() {
        assert!(kind_table_for("cpp").unwrap().has_cpp_using_climb);
        assert!(kind_table_for("cuda").unwrap().has_cpp_using_climb);
        for &lang in super::super::entry::GRAMMAR_LANGUAGE_KEYS {
            if !matches!(lang, "cpp" | "cuda" | "objc") && grammar_for(lang).is_some() {
                assert!(
                    !kind_table_for(lang).unwrap().has_cpp_using_climb,
                    "unexpected has_cpp_using_climb for {lang:?}"
                );
            }
        }
    }

    #[test]
    fn non_cpp_identifiers_do_not_climb_to_root_in_is_defining_name() {
        // Deeply nested identifier expressions in Rust and TypeScript:
        // previously `is_defining_name` climbed all the way to the AST root
        // checking for C++ `using_declaration` / `namespace_alias_definition`.
        let depth = 64;
        let rust_expr = format!("{}leaf{}", "(".repeat(depth), ")".repeat(depth));
        let rust_source = format!("fn f() {{ let _x = {rust_expr}; }}\n");
        let ts_expr = format!("{}leaf{}", "(".repeat(depth), ")".repeat(depth));
        let ts_source = format!("function f() {{ const x = {ts_expr}; }}\n");

        for (lang, source) in [
            ("rust", rust_source.as_str()),
            ("typescript", ts_source.as_str()),
        ] {
            let (_, ts_lang) = grammar_for(lang).expect("grammar");
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&ts_lang).unwrap();
            let tree = crate::syntax::Tree::new(parser.parse(source, None).unwrap());
            let root = tree.root_node();
            let leaf_start = source.find("leaf").expect("leaf in source");
            let leaf = root
                .descendant_for_byte_range(leaf_start, leaf_start + "leaf".len())
                .expect("leaf node");
            assert_eq!(leaf.kind(), "identifier");

            let table = kind_table_for(lang).expect("kind table");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            {
                let _budget_guard = BudgetGuard::arm(deadline);
                PARENT_STEPS.with(|steps| steps.set(0));
                assert!(!is_defining_name_with_table(leaf, table));
                let steps = PARENT_STEPS.with(|steps| steps.get());
                assert!(
                    steps <= 4,
                    "{lang} identifier at nesting depth {depth} climbed {steps} parent steps in is_defining_name"
                );
            }
        }
    }

    #[test]
    fn table_and_fallback_agree_on_rust_pattern_identifiers() {
        let source = r#"
fn f(opt: Option<Result<Wrap, u32>>, s: MyStruct) {
    if let Some(Ok(Wrap(inner))) = opt {
        let _ = inner;
    }
    match opt {
        Some(Err(err_val)) => { let _ = err_val; }
        _ => {}
    }
    let MyStruct { field, other: renamed } = s;
    let _ = (field, renamed);
}
"#;
        let (_, ts_lang) = grammar_for("rust").expect("rust grammar");
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&ts_lang).unwrap();
        let tree = crate::syntax::Tree::new(parser.parse(source, None).unwrap());
        let table = kind_table_for("rust").expect("rust kind table");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);

        {
            let _budget_guard = BudgetGuard::arm(deadline);
            let mut stack = vec![tree.root_node()];
            let mut checked_constructors = Vec::new();
            let mut checked_bindings = Vec::new();
            while let Some(node) = stack.pop() {
                if matches!(
                    node.kind(),
                    "identifier" | "type_identifier" | "shorthand_field_identifier"
                ) {
                    let text = &source[node.start_byte()..node.end_byte()];
                    let with_table = is_defining_name_with_table(node, table);
                    let fallback = is_defining_name_fallback(node, Some("rust"));
                    assert_eq!(
                        with_table,
                        fallback,
                        "table vs fallback mismatch on {text:?} (kind={:?}, parent={:?})",
                        node.kind(),
                        node.parent().map(|p| p.kind())
                    );
                    if node.parent().is_some_and(|p| {
                        matches!(p.kind(), "tuple_struct_pattern" | "struct_pattern")
                    }) {
                        if matches!(text, "Some" | "Ok" | "Err" | "Wrap" | "MyStruct") {
                            assert!(
                                !with_table,
                                "pattern constructor {text:?} must not be a defining name"
                            );
                            checked_constructors.push(text.to_string());
                        } else if matches!(text, "inner" | "err_val" | "field") {
                            assert!(
                                with_table,
                                "pattern binding {text:?} must be a defining name"
                            );
                            checked_bindings.push(text.to_string());
                        }
                    } else if matches!(text, "field" | "renamed")
                        && node.parent().is_some_and(|p| p.kind() == "field_pattern")
                    {
                        assert!(
                            with_table,
                            "struct field pattern binding {text:?} must be a defining name"
                        );
                        checked_bindings.push(text.to_string());
                    }
                }
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    stack.push(child);
                }
            }
            for expected in ["Some", "Ok", "Err", "Wrap", "MyStruct"] {
                assert!(
                    checked_constructors.iter().any(|c| c == expected),
                    "did not visit constructor {expected:?}: {checked_constructors:?}"
                );
            }
            for expected in ["inner", "err_val", "field", "renamed"] {
                assert!(
                    checked_bindings.iter().any(|b| b == expected),
                    "did not visit binding {expected:?}: {checked_bindings:?}"
                );
            }
        }
    }
}
