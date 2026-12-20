//! Python facts (extract-v113): the one seam every Python-only side-table fact
//! is emitted through.
//!
//! `treesitter::entry` makes exactly one call, [`collect`], for every file; it
//! answers for Python and returns an empty [`PyFacts`] for the rest.
//!
//! Emitted side-table facts (all sorted and deduplicated before return):
//! - `local_rebindings` / `multi_bound_locals`: non-import local bindings and
//!   multi-site local bindings inside each Python callable scope (`py.AR1`,
//!   rebind abstentions for `py.Z4`/`py.Z5`/`py.Z6e`).
//! - `attr_assigns`: `target = receiver.attribute` links (`py.Z6e`).
//! - `pytest_fixtures` / `pytest_parametrize`: `@pytest.fixture` declarations
//!   and `@pytest.mark.parametrize` overrides (`py.Z5`, `py.C23b`).
//! - `tuple_unpacks` / `return_shapes`: `a, b = callee(...)` unpack targets and
//!   direct `return`/`yield` expression shapes (`py.Z4`, `py.C23b`).
//!
//! Every walk checks `deadline` and enforces [`MAX_PY_FACTS_PER_FILE`]; hitting
//! either sets `capped = true` and records a diagnostic rather than truncating
//! silently.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use tree_sitter::Node;

use crate::model::{
    DynamicDispatch, DynamicDispatchKind, ExtractedSymbol, PyAttrAssign, PyFixtureFact,
    PyLocalRebind, PyParametrizeFact, PyReturnExpr, PyReturnFact, PyTupleUnpack, PythonFacts,
    SymbolKind, MAX_PY_FACTS_PER_FILE,
};

/// What [`collect`] hands back: `Extraction::dynamic_dispatch`,
/// `Extraction::py_facts`, and any cap/deadline diagnostics.
#[derive(Debug, Default)]
pub(crate) struct PyFacts {
    pub(crate) dynamic_dispatch: Vec<DynamicDispatch>,
    pub(crate) py_facts: Option<PythonFacts>,
    pub(crate) diagnostics: Vec<String>,
}

/// The Python facts of one parsed file.
///
/// `symbols` are the file's emitted symbols, which scope names and decorated
/// declarations join to; `deadline` is the one clock every other stage of the
/// file is checked against.
pub(crate) fn collect(
    root: Node,
    source: &str,
    lang: &str,
    symbols: &[ExtractedSymbol],
    deadline: Instant,
) -> PyFacts {
    if lang != "python" {
        return PyFacts::default();
    }

    let mut collector = PyFactsCollector::new(source, symbols, deadline);
    collector.walk_module(root);
    collector.finish()
}

const MAX_WALK_DEPTH: usize = 256;

struct PyFactsCollector<'a> {
    source: &'a str,
    symbols: &'a [ExtractedSymbol],
    deadline: Instant,
    nodes_visited: usize,
    depth: usize,
    facts: PythonFacts,
    dynamic_dispatch: Vec<DynamicDispatch>,
    diagnostics: Vec<String>,
    /// Per-scope binding site counts (including imports, parameters,
    /// assignments, loops, etc.) used to emit `multi_bound_locals`.
    binding_counts: BTreeMap<(String, String), usize>,
    /// `(scope, name)` pairs an import has bound so far in source order, so a
    /// later `global`/`nonlocal` of the name counts as rebinding that import
    /// while an earlier one only redirects where the import binds.
    imported: BTreeSet<(String, String)>,
}

impl<'a> PyFactsCollector<'a> {
    fn new(source: &'a str, symbols: &'a [ExtractedSymbol], deadline: Instant) -> Self {
        Self {
            source,
            symbols,
            deadline,
            nodes_visited: 0,
            depth: 0,
            facts: PythonFacts::default(),
            dynamic_dispatch: Vec::new(),
            diagnostics: Vec::new(),
            binding_counts: BTreeMap::new(),
            imported: BTreeSet::new(),
        }
    }

    fn text(&self, node: Node) -> &'a str {
        node.utf8_text(self.source.as_bytes()).unwrap_or("")
    }

    fn check_limits(&mut self) -> bool {
        if self.facts.capped {
            return false;
        }
        self.nodes_visited += 1;
        if self.nodes_visited.is_multiple_of(64) && Instant::now() >= self.deadline {
            self.facts.capped = true;
            self.diagnostics.push(
                "pyfacts: extraction stopped at per-file deadline; Python side-table facts marked capped"
                    .to_string(),
            );
            return false;
        }
        let total = self.facts.local_rebindings.len()
            + self.facts.attr_assigns.len()
            + self.facts.pytest_fixtures.len()
            + self.facts.pytest_parametrize.len()
            + self.facts.tuple_unpacks.len()
            + self.facts.return_shapes.len()
            + self.dynamic_dispatch.len();
        if total >= MAX_PY_FACTS_PER_FILE {
            self.facts.capped = true;
            self.diagnostics.push(format!(
                "pyfacts: reached cap of {MAX_PY_FACTS_PER_FILE} facts; Python side-table facts marked capped"
            ));
            return false;
        }
        true
    }

    fn symbol_qname_for(&self, def_node: Node, outer_node: Option<Node>) -> Option<String> {
        let name_node = def_node.child_by_field_name("name")?;
        let name = self.text(name_node);
        let def_start = def_node.start_byte();
        let outer_start = outer_node.map(|n| n.start_byte());
        let expected_kinds = match def_node.kind() {
            "function_definition" => [SymbolKind::Function, SymbolKind::Method].as_slice(),
            "class_definition" => [SymbolKind::Class].as_slice(),
            _ => return None,
        };
        self.symbols
            .iter()
            .find(|sym| {
                expected_kinds.contains(&sym.kind)
                    && sym.name == name
                    && (sym.span.start_byte == def_start
                        || outer_start.is_some_and(|s| sym.span.start_byte == s))
            })
            .map(|sym| sym.qualified_name.clone())
    }

    /// Count a binding site of `name` in `scope` without recording it as a
    /// non-import rebinding.
    fn note_binding_site(&mut self, scope: Option<&str>, name: &str) {
        let Some(scope) = scope else {
            return;
        };
        if name.is_empty() || !is_plain_ident(name) {
            return;
        }
        *self
            .binding_counts
            .entry((scope.to_string(), name.to_string()))
            .or_insert(0) += 1;
    }

    fn note_binding(&mut self, scope: Option<&str>, name: &str, is_import: bool) {
        let Some(scope) = scope else {
            return;
        };
        if name.is_empty() || !is_plain_ident(name) {
            return;
        }
        let key = (scope.to_string(), name.to_string());
        *self.binding_counts.entry(key.clone()).or_insert(0) += 1;
        if is_import {
            self.imported.insert(key);
        } else {
            self.facts.local_rebindings.push(PyLocalRebind {
                scope: scope.to_string(),
                name: name.to_string(),
            });
        }
    }

    fn walk_module(&mut self, root: Node) {
        self.walk_children(root, None);
    }

    fn walk_children(&mut self, node: Node, scope: Option<&str>) {
        if self.depth >= MAX_WALK_DEPTH {
            if !self.facts.capped {
                self.facts.capped = true;
                self.diagnostics.push(
                    "pyfacts: recursion depth limit reached; Python side-table facts marked capped"
                        .to_string(),
                );
            }
            return;
        }
        self.depth += 1;
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if !self.check_limits() {
                break;
            }
            self.visit_node(child, scope);
        }
        self.depth -= 1;
    }

    fn visit_node(&mut self, node: Node, scope: Option<&str>) {
        if !self.check_limits() {
            return;
        }
        if self.depth >= MAX_WALK_DEPTH {
            if !self.facts.capped {
                self.facts.capped = true;
                self.diagnostics.push(
                    "pyfacts: recursion depth limit reached; Python side-table facts marked capped"
                        .to_string(),
                );
            }
            return;
        }
        self.depth += 1;
        self.visit_node_inner(node, scope);
        self.depth -= 1;
    }

    fn visit_node_inner(&mut self, node: Node, scope: Option<&str>) {
        match node.kind() {
            "decorated_definition" => {
                self.visit_decorated_definition(node, scope);
            }
            "function_definition" => {
                self.visit_function_definition(node, None, scope);
            }
            "class_definition" => {
                self.visit_class_definition(node, None, scope);
            }
            "lambda" => {
                // References inside a lambda are attributed to the enclosing
                // callable by the extractor, so a lambda parameter shadows an
                // enclosing import alias or local name. Do not walk the body
                // for return_shapes.
                if let Some(params) = node.child_by_field_name("parameters") {
                    self.collect_param_rebindings(params, scope);
                }
            }
            "for_in_clause" => {
                if let Some(left) = node.child_by_field_name("left") {
                    self.collect_pattern_bindings(left, scope);
                }
                if let Some(right) = node.child_by_field_name("right") {
                    self.visit_node(right, scope);
                }
            }
            "case_clause" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if child.kind() == "case_pattern" {
                        self.collect_case_pattern_bindings(child, scope);
                    } else {
                        self.visit_node(child, scope);
                    }
                }
            }
            "global_statement" | "nonlocal_statement" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if child.kind() == "identifier" {
                        let name = self.text(child);
                        // `import x` then `global x` rebinds the import, but
                        // `global x` then `import x` makes the import bind the
                        // outer name: the scope still reads what it imported.
                        // Either way it is a binding site of the name.
                        let before_import = scope.is_some_and(|s| {
                            !self.imported.contains(&(s.to_string(), name.to_string()))
                        });
                        if before_import {
                            self.note_binding_site(scope, name);
                        } else {
                            self.note_binding(scope, name, false);
                        }
                    }
                }
            }
            "assignment" => {
                self.visit_assignment(node, scope);
            }
            "augmented_assignment" => {
                if let Some(left) = node.child_by_field_name("left") {
                    if left.kind() == "identifier" {
                        self.note_binding(scope, self.text(left), false);
                    }
                }
                if let Some(right) = node.child_by_field_name("right") {
                    self.visit_node(right, scope);
                }
            }
            "named_expression" => {
                if let Some(name) = node.child_by_field_name("name") {
                    if name.kind() == "identifier" {
                        self.note_binding(scope, self.text(name), false);
                    }
                }
                if let Some(value) = node.child_by_field_name("value") {
                    self.visit_node(value, scope);
                }
            }
            "for_statement" => {
                if let Some(left) = node.child_by_field_name("left") {
                    self.collect_pattern_bindings(left, scope);
                }
                if let Some(right) = node.child_by_field_name("right") {
                    self.visit_node(right, scope);
                }
                if let Some(body) = node.child_by_field_name("body") {
                    self.walk_children(body, scope);
                }
                if let Some(alt) = node.child_by_field_name("alternative") {
                    self.walk_children(alt, scope);
                }
            }
            "with_statement" => {
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    if child.kind() == "with_clause" {
                        self.collect_with_clause_bindings(child, scope);
                    } else {
                        self.visit_node(child, scope);
                    }
                }
            }
            "except_clause" | "except_group_clause" => {
                self.collect_except_bindings(node, scope);
                self.walk_children(node, scope);
            }
            "delete_statement" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if child.kind() == "identifier" {
                        self.note_binding(scope, self.text(child), false);
                    }
                }
            }
            "import_statement" | "import_from_statement" => {
                self.collect_import_bindings(node, scope);
            }
            "return_statement" => {
                if let Some(fn_qname) = scope {
                    self.record_return_or_yield(node, fn_qname, false);
                }
                self.walk_children(node, scope);
            }
            "yield" => {
                if let Some(fn_qname) = scope {
                    self.record_return_or_yield(node, fn_qname, true);
                }
                self.walk_children(node, scope);
            }
            "call" => {
                self.record_dynamic_dispatch(node, scope);
                self.walk_children(node, scope);
            }
            _ => {
                self.walk_children(node, scope);
            }
        }
    }

    fn visit_decorated_definition(&mut self, node: Node, enclosing_scope: Option<&str>) {
        let Some(def) = node.child_by_field_name("definition") else {
            return;
        };
        let target_qname = self.symbol_qname_for(def, Some(node));
        if let Some(qname) = &target_qname {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if child.kind() == "decorator" {
                    self.visit_decorator(child, def, qname);
                }
            }
        }
        match def.kind() {
            "function_definition" => {
                self.visit_function_definition(def, Some(node), enclosing_scope)
            }
            "class_definition" => self.visit_class_definition(def, Some(node), enclosing_scope),
            _ => self.walk_children(def, enclosing_scope),
        }
    }

    fn visit_function_definition(
        &mut self,
        node: Node,
        outer: Option<Node>,
        enclosing_scope: Option<&str>,
    ) {
        if let Some(name_node) = node.child_by_field_name("name") {
            self.note_binding(enclosing_scope, self.text(name_node), false);
        }
        let fn_qname = self.symbol_qname_for(node, outer);
        if let Some(params) = node.child_by_field_name("parameters") {
            self.collect_parameter_bindings(params, fn_qname.as_deref());
        }
        if let Some(body) = node.child_by_field_name("body") {
            self.walk_children(body, fn_qname.as_deref());
        }
    }

    fn visit_class_definition(
        &mut self,
        node: Node,
        outer: Option<Node>,
        enclosing_scope: Option<&str>,
    ) {
        if let Some(name_node) = node.child_by_field_name("name") {
            self.note_binding(enclosing_scope, self.text(name_node), false);
        }
        // Methods inside a class look up their own symbol_qname_for; statements
        // directly in the class body have no callable scope.
        let _ = outer;
        if let Some(body) = node.child_by_field_name("body") {
            self.walk_children(body, None);
        }
    }

    fn visit_decorator(&mut self, decorator: Node, def_node: Node, target_qname: &str) {
        let mut cursor = decorator.walk();
        let Some(expr) = decorator.named_children(&mut cursor).next() else {
            return;
        };
        let fn_name = def_node
            .child_by_field_name("name")
            .map(|n| self.text(n))
            .unwrap_or("");

        // 1. @pytest.fixture / @pytest.fixture(...) / @fixture / @fixture(...)
        if def_node.kind() == "function_definition" {
            let (is_fixture, call_args) = match expr.kind() {
                "identifier" => (self.text(expr) == "fixture", None),
                "attribute" => (
                    dotted_chain(expr, self.source)
                        .is_some_and(|c| c == "pytest.fixture" || c.ends_with(".fixture")),
                    None,
                ),
                "call" => {
                    let callee = expr
                        .child_by_field_name("function")
                        .and_then(|f| dotted_chain(f, self.source));
                    let matched = callee.as_deref().is_some_and(|c| {
                        c == "fixture" || c == "pytest.fixture" || c.ends_with(".fixture")
                    });
                    (matched, expr.child_by_field_name("arguments"))
                }
                _ => (false, None),
            };
            if is_fixture && !fn_name.is_empty() {
                let fixture_name = call_args
                    .and_then(|args| self.keyword_string_arg(args, "name"))
                    .unwrap_or_else(|| fn_name.to_string());
                self.facts.pytest_fixtures.push(PyFixtureFact {
                    function_qname: target_qname.to_string(),
                    fixture_name,
                    start_byte: decorator.start_byte(),
                });
                return;
            }
        }

        // 2. @pytest.mark.parametrize(...) / @mark.parametrize(...) / @parametrize(...)
        if expr.kind() == "call" {
            let callee = expr
                .child_by_field_name("function")
                .and_then(|f| dotted_chain(f, self.source));
            let is_parametrize = callee.as_deref().is_some_and(|c| {
                c == "parametrize" || c == "mark.parametrize" || c.ends_with(".mark.parametrize")
            });
            if is_parametrize {
                if let Some(args) = expr.child_by_field_name("arguments") {
                    let (param_names, opaque) = self.extract_parametrize_names(args);
                    self.facts.pytest_parametrize.push(PyParametrizeFact {
                        target_qname: target_qname.to_string(),
                        param_names,
                        opaque,
                        start_byte: decorator.start_byte(),
                    });
                }
            }
        }
    }

    fn keyword_string_arg(&self, args: Node, kw_name: &str) -> Option<String> {
        let mut cursor = args.walk();
        for child in args.named_children(&mut cursor) {
            if child.kind() == "keyword_argument" {
                let name = child.child_by_field_name("name").map(|n| self.text(n));
                if name == Some(kw_name) {
                    if let Some(val) = child.child_by_field_name("value") {
                        return extract_string_literal(val, self.source);
                    }
                }
            }
        }
        None
    }

    fn extract_parametrize_names(&self, args: Node) -> (Vec<String>, bool) {
        let mut cursor = args.walk();
        let mut first_arg: Option<Node> = None;
        for child in args.named_children(&mut cursor) {
            if child.kind() == "keyword_argument" {
                if child.child_by_field_name("name").map(|n| self.text(n)) == Some("argnames") {
                    first_arg = child.child_by_field_name("value");
                    break;
                }
            } else if first_arg.is_none() {
                first_arg = Some(child);
                break;
            }
        }
        let Some(arg) = first_arg else {
            return (Vec::new(), true);
        };
        if let Some(s) = extract_string_literal(arg, self.source) {
            let mut names: Vec<String> = s
                .split(',')
                .map(str::trim)
                .filter(|part| is_plain_ident(part))
                .map(str::to_string)
                .collect();
            names.sort();
            names.dedup();
            return (names, false);
        }
        if matches!(arg.kind(), "tuple" | "list") {
            let mut names = Vec::new();
            let mut c = arg.walk();
            for item in arg.named_children(&mut c) {
                match extract_string_literal(item, self.source) {
                    Some(s) if is_plain_ident(s.trim()) => names.push(s.trim().to_string()),
                    _ => return (Vec::new(), true),
                }
            }
            names.sort();
            names.dedup();
            return (names, false);
        }
        (Vec::new(), true)
    }

    fn visit_assignment(&mut self, node: Node, scope: Option<&str>) {
        if let Some(left) = node.child_by_field_name("left") {
            self.collect_pattern_bindings(left, scope);

            if let Some(right) = node.child_by_field_name("right") {
                // 1. Attribute-read assignment: `log = result.loss_log` (`py.Z6e`)
                if left.kind() == "identifier" && right.kind() == "attribute" {
                    if let (Some(obj), Some(attr)) = (
                        right.child_by_field_name("object"),
                        right.child_by_field_name("attribute"),
                    ) {
                        if let Some(receiver) = dotted_chain(obj, self.source) {
                            let attribute = self.text(attr);
                            if is_plain_ident(attribute) {
                                self.facts.attr_assigns.push(PyAttrAssign {
                                    scope: scope.map(str::to_string),
                                    target: self.text(left).to_string(),
                                    receiver,
                                    attribute: attribute.to_string(),
                                    start_byte: node.start_byte(),
                                });
                            }
                        }
                    }
                }

                // 2. Tuple-unpack assignment: `table, other = unannotated_pair()` (`py.Z4`)
                if matches!(
                    left.kind(),
                    "pattern_list" | "tuple_pattern" | "list_pattern"
                ) && right.kind() == "call"
                {
                    if let Some(targets) = self.plain_unpack_targets(left) {
                        if targets.len() >= 2 {
                            if let Some(callee) = right
                                .child_by_field_name("function")
                                .and_then(|f| dotted_chain(f, self.source))
                            {
                                self.facts.tuple_unpacks.push(PyTupleUnpack {
                                    scope: scope.map(str::to_string),
                                    targets,
                                    callee,
                                    start_byte: node.start_byte(),
                                });
                            }
                        }
                    }
                }

                self.visit_node(right, scope);
            }
        }
    }

    fn plain_unpack_targets(&self, node: Node) -> Option<Vec<String>> {
        let mut targets = Vec::new();
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if child.kind() == "identifier" {
                let name = self.text(child);
                if is_plain_ident(name) {
                    targets.push(name.to_string());
                } else {
                    return None;
                }
            } else {
                return None;
            }
        }
        Some(targets)
    }

    fn note_param(&mut self, scope: Option<&str>, name: &str) {
        self.note_binding(scope, name, false);
        if let Some(scope) = scope {
            if !name.is_empty() && is_plain_ident(name) {
                self.facts.callable_params.push(PyLocalRebind {
                    scope: scope.to_string(),
                    name: name.to_string(),
                });
            }
        }
    }

    fn collect_parameter_bindings(&mut self, params: Node, scope: Option<&str>) {
        let mut cursor = params.walk();
        for child in params.named_children(&mut cursor) {
            match child.kind() {
                "identifier" => self.note_param(scope, self.text(child)),
                "typed_parameter" => {
                    let mut c = child.walk();
                    let ident = child
                        .named_children(&mut c)
                        .find(|n| n.kind() == "identifier");
                    if let Some(ident) = ident {
                        self.note_param(scope, self.text(ident));
                    }
                }
                "default_parameter" | "typed_default_parameter" => {
                    if let Some(name) = child.child_by_field_name("name") {
                        if name.kind() == "identifier" {
                            self.note_param(scope, self.text(name));
                        }
                    }
                }
                "list_splat_pattern" | "dictionary_splat_pattern" => {
                    let mut c = child.walk();
                    let ident = child
                        .named_children(&mut c)
                        .find(|n| n.kind() == "identifier");
                    if let Some(ident) = ident {
                        self.note_param(scope, self.text(ident));
                    }
                }
                _ => {}
            }
        }
    }

    fn collect_param_rebindings(&mut self, params: Node, scope: Option<&str>) {
        let mut cursor = params.walk();
        for child in params.named_children(&mut cursor) {
            match child.kind() {
                "identifier" => self.note_binding(scope, self.text(child), false),
                "typed_parameter" | "list_splat_pattern" | "dictionary_splat_pattern" => {
                    let mut c = child.walk();
                    let ident = child
                        .named_children(&mut c)
                        .find(|n| n.kind() == "identifier");
                    if let Some(ident) = ident {
                        self.note_binding(scope, self.text(ident), false);
                    }
                }
                "default_parameter" | "typed_default_parameter" => {
                    if let Some(name) = child.child_by_field_name("name") {
                        if name.kind() == "identifier" {
                            self.note_binding(scope, self.text(name), false);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn collect_case_pattern_bindings(&mut self, node: Node, scope: Option<&str>) {
        if self.depth >= MAX_WALK_DEPTH {
            if !self.facts.capped {
                self.facts.capped = true;
                self.diagnostics.push(
                    "pyfacts: recursion depth limit reached; Python side-table facts marked capped"
                        .to_string(),
                );
            }
            return;
        }
        self.depth += 1;
        match node.kind() {
            "identifier" => {
                let text = self.text(node);
                if text != "_" {
                    self.note_binding(scope, text, false);
                }
            }
            "dotted_name" => {
                // A single-identifier `dotted_name` inside `case_pattern` is a
                // capture pattern (`case cr:`); a multi-segment dotted name
                // (`case Color.RED:`) is a value pattern and binds nothing.
                let text = self.text(node);
                if !text.contains('.') && text != "_" {
                    self.note_binding(scope, text, false);
                }
            }
            "as_pattern" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    self.collect_case_pattern_bindings(child, scope);
                }
            }
            "case_pattern" | "union_pattern" | "list_pattern" | "tuple_pattern"
            | "splat_pattern" | "dict_pattern" | "keyword_pattern" | "class_pattern" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    // For `class_pattern`, skip the class name itself (first
                    // `dotted_name` child), only capture argument patterns.
                    if node.kind() == "class_pattern"
                        && child.kind() == "dotted_name"
                        && node.named_child(0).map(|n| n.id()) == Some(child.id())
                    {
                        continue;
                    }
                    self.collect_case_pattern_bindings(child, scope);
                }
            }
            _ => {}
        }
        self.depth -= 1;
    }

    fn collect_pattern_bindings(&mut self, node: Node, scope: Option<&str>) {
        if self.depth >= MAX_WALK_DEPTH {
            if !self.facts.capped {
                self.facts.capped = true;
                self.diagnostics.push(
                    "pyfacts: recursion depth limit reached; Python side-table facts marked capped"
                        .to_string(),
                );
            }
            return;
        }
        self.depth += 1;
        match node.kind() {
            "identifier" => self.note_binding(scope, self.text(node), false),
            "pattern_list" | "tuple_pattern" | "list_pattern" | "list_splat_pattern" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    self.collect_pattern_bindings(child, scope);
                }
            }
            "as_pattern" => {
                if let Some(alias) = node.child_by_field_name("alias") {
                    self.collect_pattern_bindings(alias, scope);
                }
            }
            "as_pattern_target" => {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    self.collect_pattern_bindings(child, scope);
                }
            }
            // `self.x = ...` and `d[k] = ...` mutate attributes/subscripts,
            // they do NOT rebind the variable `self` or `d`.
            "attribute" | "subscript" => {}
            _ => {}
        }
        self.depth -= 1;
    }

    fn collect_with_clause_bindings(&mut self, with_clause: Node, scope: Option<&str>) {
        let mut cursor = with_clause.walk();
        for item in with_clause.named_children(&mut cursor) {
            if item.kind() == "with_item" {
                let mut c = item.walk();
                for child in item.named_children(&mut c) {
                    if child.kind() == "as_pattern" {
                        if let Some(alias) = child.child_by_field_name("alias") {
                            self.collect_pattern_bindings(alias, scope);
                        }
                    }
                }
            }
        }
    }

    fn collect_except_bindings(&mut self, except_node: Node, scope: Option<&str>) {
        let mut cursor = except_node.walk();
        for child in except_node.named_children(&mut cursor) {
            if child.kind() == "as_pattern" {
                if let Some(alias) = child.child_by_field_name("alias") {
                    self.collect_pattern_bindings(alias, scope);
                }
            } else if child.kind() == "identifier" {
                // `except E, e:` or named target child
                if except_node.child_by_field_name("value").map(|n| n.id()) != Some(child.id()) {
                    self.note_binding(scope, self.text(child), false);
                }
            }
        }
    }

    fn collect_import_bindings(&mut self, node: Node, scope: Option<&str>) {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            match child.kind() {
                "aliased_import" => {
                    if let Some(alias) = child.child_by_field_name("alias") {
                        self.note_binding(scope, self.text(alias), true);
                    }
                }
                "dotted_name" => {
                    // For `import a.b`, Python binds `a`; for `from x import y`,
                    // `module_name` is `x` (skip) and imported name is `y`.
                    if node.kind() == "import_from_statement"
                        && node.child_by_field_name("module_name").map(|n| n.id())
                            == Some(child.id())
                    {
                        continue;
                    }
                    let text = self.text(child);
                    let bound = if node.kind() == "import_statement" {
                        text.split('.').next().unwrap_or(text)
                    } else {
                        text
                    };
                    self.note_binding(scope, bound, true);
                }
                _ => {}
            }
        }
    }

    fn record_return_or_yield(&mut self, node: Node, fn_qname: &str, is_yield: bool) {
        let mut cursor = node.walk();
        let value = node.named_children(&mut cursor).next();
        let Some(val) = value else {
            // Bare `return` or `yield` returns `None` -> opaque single value.
            if !is_yield {
                self.facts.return_shapes.push(PyReturnFact {
                    function_qname: fn_qname.to_string(),
                    elements: vec![PyReturnExpr::Opaque],
                    is_tuple: false,
                    start_byte: node.start_byte(),
                });
            }
            return;
        };
        if matches!(val.kind(), "expression_list" | "tuple") {
            let mut elements = Vec::new();
            let mut c = val.walk();
            for elem in val.named_children(&mut c) {
                elements.push(self.classify_return_expr(elem));
            }
            if !elements.is_empty() {
                self.facts.return_shapes.push(PyReturnFact {
                    function_qname: fn_qname.to_string(),
                    elements,
                    is_tuple: true,
                    start_byte: node.start_byte(),
                });
            }
        } else {
            let expr = self.classify_return_expr(val);
            self.facts.return_shapes.push(PyReturnFact {
                function_qname: fn_qname.to_string(),
                elements: vec![expr],
                is_tuple: false,
                start_byte: node.start_byte(),
            });
        }
    }

    fn classify_return_expr(&self, node: Node) -> PyReturnExpr {
        match node.kind() {
            "identifier" => {
                let name = self.text(node);
                if is_plain_ident(name) {
                    PyReturnExpr::Local(name.to_string())
                } else {
                    PyReturnExpr::Opaque
                }
            }
            "call" => node
                .child_by_field_name("function")
                .and_then(|f| dotted_chain(f, self.source))
                .map(PyReturnExpr::Call)
                .unwrap_or(PyReturnExpr::Opaque),
            "parenthesized_expression" => {
                let mut c = node.walk();
                let inner = node.named_children(&mut c).next();
                inner
                    .map(|inner| self.classify_return_expr(inner))
                    .unwrap_or(PyReturnExpr::Opaque)
            }
            _ => PyReturnExpr::Opaque,
        }
    }

    fn finish(mut self) -> PyFacts {
        for ((scope, name), count) in self.binding_counts {
            if count > 1 {
                self.facts
                    .multi_bound_locals
                    .push(PyLocalRebind { scope, name });
            }
        }
        self.facts.local_rebindings.sort();
        self.facts.local_rebindings.dedup();
        self.facts.multi_bound_locals.sort();
        self.facts.multi_bound_locals.dedup();
        self.facts.callable_params.sort();
        self.facts.callable_params.dedup();
        self.facts.attr_assigns.sort();
        self.facts.attr_assigns.dedup();
        self.facts.pytest_fixtures.sort();
        self.facts.pytest_fixtures.dedup();
        self.facts.pytest_parametrize.sort();
        self.facts.pytest_parametrize.dedup();
        self.facts.tuple_unpacks.sort();
        self.facts.tuple_unpacks.dedup();
        self.facts.return_shapes.sort();
        self.facts.return_shapes.dedup();
        self.dynamic_dispatch.sort();
        self.dynamic_dispatch.dedup();

        PyFacts {
            dynamic_dispatch: self.dynamic_dispatch,
            py_facts: Some(self.facts),
            diagnostics: self.diagnostics,
        }
    }

    fn record_dynamic_dispatch(&mut self, call_node: Node, scope: Option<&str>) {
        let Some(callee) = call_node.child_by_field_name("function") else {
            return;
        };
        if callee.kind() != "call" {
            return;
        }
        let Some(inner_fn) = callee.child_by_field_name("function") else {
            return;
        };
        if inner_fn.kind() != "identifier" || self.text(inner_fn) != "getattr" {
            return;
        }
        let Some(args) = callee.child_by_field_name("arguments") else {
            return;
        };
        let mut positional = Vec::new();
        let mut cursor = args.walk();
        for child in args.named_children(&mut cursor) {
            if child.kind() == "keyword_argument" || child.kind() == "comment" {
                continue;
            }
            positional.push(child);
            if positional.len() == 2 {
                break;
            }
        }
        if positional.len() < 2 {
            return;
        }
        let receiver = dotted_chain(positional[0], self.source);
        let (name_prefix, name_is_literal) =
            extract_getattr_name_prefix(positional[1], self.source);
        self.dynamic_dispatch.push(DynamicDispatch {
            caller_symbol: scope.map(str::to_string),
            start_byte: call_node.start_byte(),
            kind: DynamicDispatchKind::Getattr,
            receiver,
            name_prefix,
            name_is_literal,
        });
    }
}

fn is_plain_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn dotted_chain(node: Node, source: &str) -> Option<String> {
    dotted_chain_bounded(node, source, 0)
}

fn dotted_chain_bounded(node: Node, source: &str, depth: usize) -> Option<String> {
    if depth >= 32 {
        return None;
    }
    match node.kind() {
        "identifier" => {
            let text = node.utf8_text(source.as_bytes()).ok()?;
            is_plain_ident(text).then(|| text.to_string())
        }
        "attribute" => {
            let obj = dotted_chain_bounded(node.child_by_field_name("object")?, source, depth + 1)?;
            let attr = node
                .child_by_field_name("attribute")?
                .utf8_text(source.as_bytes())
                .ok()?;
            is_plain_ident(attr).then(|| format!("{obj}.{attr}"))
        }
        _ => None,
    }
}

fn extract_string_literal(node: Node, source: &str) -> Option<String> {
    if node.kind() != "string" {
        return None;
    }
    let raw = node.utf8_text(source.as_bytes()).ok()?;
    // Reject f-strings and byte strings.
    let prefix_end = raw.find(['\'', '"'])?;
    let prefix = &raw[..prefix_end];
    if prefix.contains('f') || prefix.contains('F') || prefix.contains('b') || prefix.contains('B')
    {
        return None;
    }
    let body = &raw[prefix_end..];
    for delim in ["\"\"\"", "'''", "\"", "'"] {
        if body.len() >= delim.len() * 2 && body.starts_with(delim) && body.ends_with(delim) {
            return Some(body[delim.len()..body.len() - delim.len()].to_string());
        }
    }
    None
}

fn extract_getattr_name_prefix(node: Node, source: &str) -> (Option<String>, bool) {
    if let Some(lit) = extract_string_literal(node, source) {
        return (Some(lit), true);
    }
    if node.kind() == "binary_operator" {
        let is_add = node
            .child_by_field_name("operator")
            .and_then(|op| op.utf8_text(source.as_bytes()).ok())
            .is_some_and(|op| op == "+");
        if is_add {
            if let Some(left) = node.child_by_field_name("left") {
                if let Some(prefix) = extract_string_literal(left, source) {
                    return (Some(prefix), false);
                }
            }
        }
    }
    if node.kind() == "string" {
        if let Ok(raw) = node.utf8_text(source.as_bytes()) {
            if let Some(prefix_end) = raw.find(['\'', '"']) {
                let prefix = &raw[..prefix_end];
                if prefix.contains('f') || prefix.contains('F') {
                    let mut cursor = node.walk();
                    let mut saw_interp = false;
                    let mut leading = String::new();
                    for child in node.named_children(&mut cursor) {
                        match child.kind() {
                            "string_content" if !saw_interp => {
                                if let Ok(text) = child.utf8_text(source.as_bytes()) {
                                    leading.push_str(text);
                                }
                            }
                            "interpolation" => {
                                saw_interp = true;
                            }
                            _ => {}
                        }
                    }
                    if saw_interp && !leading.is_empty() {
                        return (Some(leading), false);
                    }
                }
            }
        }
    }
    (None, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn parse_python(src: &str) -> tree_sitter::Tree {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_python::LANGUAGE.into())
            .expect("python grammar");
        parser.parse(src, None).expect("parse")
    }

    #[test]
    fn collect_emits_sorted_deterministic_facts() {
        let src = r#"
import pytest

@pytest.fixture
def env() -> Env:
    return Env()

@pytest.mark.parametrize("z,a", [(1, 2)])
def test_it(env, z, a):
    b = env.field_b
    a_val = env.field_a
    x, y = make_pair()
    return x, y
"#;
        let ext = crate::extract_file("tests/test_ex.py", src);
        let tree = parse_python(src);
        let deadline = Instant::now() + Duration::from_secs(30);
        let first = collect(tree.root_node(), src, "python", &ext.symbols, deadline);
        let second = collect(tree.root_node(), src, "python", &ext.symbols, deadline);
        assert_eq!(first.py_facts, second.py_facts);
        let facts = first.py_facts.expect("py_facts present");
        assert!(!facts.capped);
        assert!(first.diagnostics.is_empty());
        assert_eq!(facts.pytest_fixtures.len(), 1);
        assert_eq!(facts.pytest_fixtures[0].fixture_name, "env");
        assert_eq!(facts.pytest_parametrize.len(), 1);
        assert_eq!(facts.pytest_parametrize[0].param_names, vec!["a", "z"]);
        assert_eq!(facts.attr_assigns.len(), 2);
        assert!(facts.attr_assigns.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(facts.tuple_unpacks.len(), 1);
        assert_eq!(
            facts.tuple_unpacks[0].targets,
            vec!["x".to_string(), "y".to_string()]
        );
    }

    #[test]
    fn collect_records_diagnostic_and_caps_on_expired_deadline() {
        // Generate > 64 AST nodes so the periodic deadline check fires.
        let mut src = String::from("def big(x):\n");
        for i in 0..40 {
            src.push_str(&format!("    v{i} = x.a{i}\n"));
        }
        let ext = crate::extract_file("pkg/big.py", &src);
        let tree = parse_python(&src);
        let expired = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        let out = collect(tree.root_node(), &src, "python", &ext.symbols, expired);
        let facts = out.py_facts.expect("py_facts present");
        assert!(facts.capped, "expired deadline must set capped = true");
        assert!(
            !out.diagnostics.is_empty(),
            "expired deadline must emit a diagnostic"
        );
    }

    #[test]
    fn collect_extracts_getattr_dynamic_dispatch_facts() {
        let src = r#"
class RpcServer:
    def dispatch(self, method, p):
        getattr(self, "_op_" + method)(p)
        getattr(self, f"cmd_{method}")(p)
        getattr(self, "exact_handler")(p)

def unbounded(util, name):
    return getattr(util, name)(1)
"#;
        let ext = crate::extract_file("bench/mh/rpc.py", src);
        assert_eq!(ext.dynamic_dispatch.len(), 4);
        assert!(ext.dynamic_dispatch.iter().any(|d| {
            d.receiver.as_deref() == Some("self")
                && d.name_prefix.as_deref() == Some("_op_")
                && !d.name_is_literal
                && d.caller_symbol
                    .as_deref()
                    .is_some_and(|s| s.ends_with("RpcServer.dispatch"))
        }));
        assert!(ext.dynamic_dispatch.iter().any(|d| {
            d.receiver.as_deref() == Some("self")
                && d.name_prefix.as_deref() == Some("cmd_")
                && !d.name_is_literal
        }));
        assert!(ext.dynamic_dispatch.iter().any(|d| {
            d.receiver.as_deref() == Some("self")
                && d.name_prefix.as_deref() == Some("exact_handler")
                && d.name_is_literal
        }));
        assert!(ext.dynamic_dispatch.iter().any(|d| {
            d.receiver.as_deref() == Some("util") && d.name_prefix.is_none() && !d.name_is_literal
        }));
    }
}
