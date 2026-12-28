//! PHP `use`, `require`, `include`, and `namespace` scope extraction.
//!
//! Two syntaxes with different standing, both emitted and both documented as
//! what they are:
//!
//! * `require 'lib/util.php'` names a file outright. It is the same claim
//!   `#include` makes and belongs here without qualification.
//! * `use App\Foo\Bar;` names a class in a namespace. PSR-4 maps that to
//!   `src/Foo/Bar.php`, and PSR-4 is a *convention* enforced by Composer's
//!   autoloader rather than a rule of the language — a weaker footing than
//!   Java's, and it is stated rather than glossed. It is still emitted, because
//!   the failure mode is bounded in the safe direction: a specifier that maps
//!   to no indexed file produces no edge at all, so a project that does not
//!   follow PSR-4 loses nothing it had, and one that does gains a real edge.
//!   The resolver asks the corpus-wide `PhpNamespaceIndex` first and falls
//!   back to `composer.json` PSR-4/PSR-0 mappings and then static PHP roots.
//!
//! `collect_php_uses_and_namespaces` additionally records every `use` /
//! `use function` / `use const` directive as a scoped [`PhpUseFact`] and every
//! `namespace` declaration as a [`PhpNamespaceScope`], which feed that index.

use crate::syntax::Node;

use super::{aliased_import, file_import, unquote};
use crate::model::{
    ExtractedImport, PhpNamespaceScope, PhpUseFact, PhpUseKind, TextRange,
    MAX_PHP_NAMESPACE_SCOPES_PER_FILE, MAX_PHP_USES_PER_FILE,
};
use crate::treesitter::{get_node_text, node_span};

pub(crate) fn extract_use_and_require(
    node: Node,
    source: &str,
    imports: &mut Vec<ExtractedImport>,
) {
    match node.kind() {
        "namespace_use_declaration" => extract_namespace_use(node, source, imports),
        "require_expression"
        | "require_once_expression"
        | "include_expression"
        | "include_once_expression" => {
            let Some(arg) = node.named_child(0) else {
                return;
            };
            let Some(specifier) = extract_require_specifier(arg, source) else {
                return;
            };
            imports.push(file_import(
                &get_node_text(node, source),
                specifier,
                node_span(node),
            ));
        }
        _ => {}
    }
}

/// Extract a static path specifier from a `require`/`include` argument.
///
/// Handles plain string literals (`'lib/util.php'`) as well as `__DIR__` and
/// `dirname(__FILE__)` string concatenations (`__DIR__ . '/util.php'`),
/// normalizing the latter into explicit `./`-prefixed relative specifiers so
/// `normalize_rel` resolves them against the importing directory without
/// weakening its leading-slash rejection for true absolute paths.
///
/// Dynamic expressions (`resolve('util.php')`, `$path`, `$dir . '/util.php'`,
/// interpolated `"$dir/util.php"`) return `None`.
fn extract_require_specifier(node: Node, source: &str) -> Option<String> {
    let expr = unwrap_parens(node);
    if let Some(literal) = static_php_string(expr, source) {
        return (!literal.is_empty()).then_some(literal);
    }
    let (prefix, suffix) = dir_concat_suffix(expr, source)?;
    let trimmed = suffix.trim_start_matches(['/', '\\']);
    if trimmed.is_empty() {
        return None;
    }
    if prefix == "./" && (trimmed.starts_with("./") || trimmed.starts_with("../")) {
        Some(trimmed.to_string())
    } else {
        Some(format!("{prefix}{trimmed}"))
    }
}

fn unwrap_parens(mut node: Node) -> Node {
    let mut depth = 0u8;
    while node.kind() == "parenthesized_expression" && depth < 8 {
        let Some(inner) = node.named_child(0) else {
            break;
        };
        node = inner;
        depth += 1;
    }
    node
}

/// Text of a non-interpolated PHP string literal, or `None` for any other node.
fn static_php_string(node: Node, source: &str) -> Option<String> {
    let node = unwrap_parens(node);
    match node.kind() {
        "string" => {
            let text = unquote(&get_node_text(node, source));
            (!text.is_empty()).then_some(text)
        }
        "encapsed_string" => {
            // Double-quoted strings without variable interpolation only contain
            // `string_content` / `escape_sequence` named children.
            let mut cursor = node.walk();
            let has_dynamic = node
                .named_children(&mut cursor)
                .any(|child| !matches!(child.kind(), "string_content" | "escape_sequence"));
            if has_dynamic {
                return None;
            }
            let text = unquote(&get_node_text(node, source));
            (!text.is_empty()).then_some(text)
        }
        _ => None,
    }
}

/// If `node` is a `.` concatenation rooted at `__DIR__`, `dirname(__FILE__)`
/// or `dirname(__DIR__)` followed solely by static string literals, return the
/// root's relative prefix (`"./"` or `"../"`) and the concatenated suffix.
fn dir_concat_suffix(node: Node, source: &str) -> Option<(&'static str, String)> {
    let mut parts: Vec<String> = Vec::new();
    let mut current = unwrap_parens(node);
    let mut depth = 0u8;
    while current.kind() == "binary_expression" && depth < 16 {
        let operator = current
            .child_by_field_name("operator")
            .map(|op| get_node_text(op, source));
        if operator.as_deref() != Some(".") {
            return None;
        }
        let left = current.child_by_field_name("left")?;
        let right = current.child_by_field_name("right")?;
        parts.push(static_php_string(right, source)?);
        let left = unwrap_parens(left);
        if let Some(prefix) = dir_expr_prefix(left, source) {
            parts.reverse();
            return Some((prefix, parts.concat()));
        }
        current = left;
        depth += 1;
    }
    None
}

/// The relative prefix `node` evaluates to: `"./"` for the importing file's
/// directory (`__DIR__`, `dirname(__FILE__)`), `"../"` for its parent
/// (`dirname(__DIR__)`), `None` for anything else.
fn dir_expr_prefix(node: Node, source: &str) -> Option<&'static str> {
    let node = unwrap_parens(node);
    let text = get_node_text(node, source);
    if text.trim() == "__DIR__" {
        return Some("./");
    }
    if node.kind() == "function_call_expression" {
        let function = node.child_by_field_name("function")?;
        let fn_name = get_node_text(function, source);
        let fn_bare = fn_name.trim().trim_start_matches('\\');
        if !fn_bare.eq_ignore_ascii_case("dirname") {
            return None;
        }
        let args = node.child_by_field_name("arguments")?;
        let mut cursor = args.walk();
        let mut arg_nodes = args.named_children(&mut cursor);
        let first_arg = arg_nodes.next()?;
        // `dirname(__FILE__, 2)` climbs parent directories; only the single-arg
        // form is recognised.
        if arg_nodes.next().is_some() {
            return None;
        }
        return match get_node_text(first_arg, source).trim() {
            "__FILE__" => Some("./"),
            "__DIR__" => Some("../"),
            _ => None,
        };
    }
    None
}

/// `use A\B\C;`, `use A\B\{C, D as AliasD};` and `use function A\B\c;` all reach here.
///
/// Each `namespace_use_clause` names one target, so a grouped declaration emits
/// one import per clause rather than one for the group — the group is sugar,
/// and collapsing it would under-report the file's actual dependencies.
fn extract_namespace_use(node: Node, source: &str, imports: &mut Vec<ExtractedImport>) {
    let raw = get_node_text(node, source);
    let mut cursor = node.walk();
    let mut group_prefix: Option<String> = None;
    let mut emitted = false;
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "namespace_name" => {
                let prefix = get_node_text(child, source)
                    .trim()
                    .trim_matches('\\')
                    .to_string();
                if !prefix.is_empty() {
                    group_prefix = Some(prefix);
                }
            }
            "namespace_use_clause" => {
                emitted |= push_use_clause(child, None, source, &raw, node, imports);
            }
            "namespace_use_group" => {
                let mut group_cursor = child.walk();
                for clause in child.named_children(&mut group_cursor) {
                    if clause.kind() == "namespace_use_clause" {
                        emitted |= push_use_clause(
                            clause,
                            group_prefix.as_deref(),
                            source,
                            &raw,
                            node,
                            imports,
                        );
                    }
                }
            }
            _ => {}
        }
    }
    if !emitted {
        // A grammar release that flattens the clause puts the qualified name
        // directly under the declaration. Falling back keeps this arm from
        // silently extracting nothing, which is the failure mode the whole
        // module exists to remove.
        push_qualified_names(node, group_prefix.as_deref(), source, &raw, node, imports);
    }
}

fn push_use_clause(
    clause: Node,
    prefix: Option<&str>,
    source: &str,
    raw: &str,
    span_node: Node,
    imports: &mut Vec<ExtractedImport>,
) -> bool {
    let alias = clause
        .child_by_field_name("alias")
        .map(|node| get_node_text(node, source).trim().to_string())
        .filter(|name| !name.is_empty());

    let mut cursor = clause.walk();
    let target = clause
        .named_children(&mut cursor)
        .find(|child| {
            matches!(child.kind(), "qualified_name" | "namespace_name" | "name")
                && clause.child_by_field_name("alias").map(|a| a.id()) != Some(child.id())
        })
        .map(|child| {
            get_node_text(child, source)
                .trim()
                .trim_start_matches('\\')
                .to_string()
        });

    let Some(target) = target.filter(|t| !t.is_empty()) else {
        return false;
    };
    let specifier = match prefix {
        Some(prefix) if !prefix.is_empty() => format!("{prefix}\\{target}"),
        _ => target,
    };
    let imported_name = specifier
        .rsplit('\\')
        .next()
        .unwrap_or(&specifier)
        .to_string();
    if imported_name.is_empty() {
        return false;
    }
    imports.push(aliased_import(
        raw,
        specifier,
        imported_name,
        alias,
        node_span(span_node),
    ));
    true
}

fn push_qualified_names(
    scope: Node,
    prefix: Option<&str>,
    source: &str,
    raw: &str,
    span_node: Node,
    imports: &mut Vec<ExtractedImport>,
) -> bool {
    let mut cursor = scope.walk();
    let mut emitted = false;
    for child in scope.named_children(&mut cursor) {
        if !matches!(child.kind(), "qualified_name" | "namespace_name" | "name") {
            continue;
        }
        let target = get_node_text(child, source)
            .trim()
            .trim_start_matches('\\')
            .to_string();
        if target.is_empty() {
            continue;
        }
        let specifier = match prefix {
            Some(prefix) if !prefix.is_empty() => format!("{prefix}\\{target}"),
            _ => target,
        };
        let imported_name = specifier
            .rsplit('\\')
            .next()
            .unwrap_or(&specifier)
            .to_string();
        if imported_name.is_empty() {
            continue;
        }
        imports.push(aliased_import(
            raw,
            specifier,
            imported_name,
            None,
            node_span(span_node),
        ));
        emitted = true;
    }
    emitted
}

#[derive(Debug, Default)]
pub(crate) struct PhpUsingExtraction {
    pub(crate) usings: Vec<PhpUseFact>,
    pub(crate) namespace_scopes: Vec<PhpNamespaceScope>,
    pub(crate) capped: bool,
    pub(crate) diagnostics: Vec<String>,
}

/// Normalize a PHP namespace or FQN: strip whitespace and leading/trailing `\`.
pub(crate) fn normalize_php_fqn(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_sep = false;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            continue;
        }
        if ch == '\\' {
            if !out.is_empty() && !prev_sep {
                out.push('\\');
                prev_sep = true;
            }
        } else {
            out.push(ch);
            prev_sep = false;
        }
    }
    if out.ends_with('\\') {
        out.pop();
    }
    out
}

fn clause_use_kind(node: Node, source: &str, default_kind: PhpUseKind) -> PhpUseKind {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.is_named() {
            continue;
        }
        let text = get_node_text(child, source).trim().to_ascii_lowercase();
        match text.as_str() {
            "function" => return PhpUseKind::Function,
            "const" => return PhpUseKind::Const,
            _ => {}
        }
    }
    default_kind
}

fn extract_clause_target_and_alias(clause: Node, source: &str) -> Option<(String, Option<String>)> {
    let mut target: Option<String> = None;
    let mut alias: Option<String> = None;

    if let Some(alias_node) = clause.child_by_field_name("alias") {
        let text = get_node_text(alias_node, source).trim().to_string();
        if !text.is_empty() {
            alias = Some(text);
        }
    }

    let mut cursor = clause.walk();
    for child in clause.named_children(&mut cursor) {
        match child.kind() {
            "namespace_aliasing_clause" => {
                let mut ac = child.walk();
                let name_node = child.named_children(&mut ac).find(|n| n.kind() == "name");
                if let Some(name_node) = name_node {
                    let text = get_node_text(name_node, source).trim().to_string();
                    if !text.is_empty() {
                        alias = Some(text);
                    }
                }
            }
            "qualified_name" | "namespace_name" | "name" => {
                if target.is_none() {
                    let norm = normalize_php_fqn(&get_node_text(child, source));
                    if !norm.is_empty() {
                        target = Some(norm);
                    }
                } else if alias.is_none() {
                    // Fallback if a grammar puts the alias `name` directly as
                    // a second name child without `namespace_aliasing_clause`.
                    let text = get_node_text(child, source).trim().to_string();
                    if !text.is_empty() {
                        alias = Some(text);
                    }
                }
            }
            _ => {}
        }
    }

    target.map(|t| (t, alias))
}

/// Every `(kind, target FQN, explicit alias)` one `use` declaration names,
/// grouped clauses joined to their prefix.
fn parse_namespace_use_declaration(
    node: Node,
    source: &str,
) -> Vec<(PhpUseKind, String, Option<String>)> {
    let decl_kind = clause_use_kind(node, source, PhpUseKind::Class);
    let mut out = Vec::new();

    // Check for grouped `use Prefix\{A, B as AliasB};`.
    let mut group_node: Option<Node> = None;
    let mut group_prefix: Option<String> = None;
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "namespace_use_group" => {
                group_node = Some(child);
            }
            "namespace_name" | "qualified_name" | "name" => {
                let norm = normalize_php_fqn(&get_node_text(child, source));
                if !norm.is_empty() {
                    group_prefix = Some(norm);
                }
            }
            _ => {}
        }
    }

    if let Some(group) = group_node {
        let mut gcursor = group.walk();
        for clause in group.named_children(&mut gcursor) {
            if !matches!(
                clause.kind(),
                "namespace_use_clause" | "namespace_use_group_clause"
            ) {
                continue;
            }
            let kind = clause_use_kind(clause, source, decl_kind);
            if let Some((suffix, alias)) = extract_clause_target_and_alias(clause, source) {
                let full = match &group_prefix {
                    Some(prefix) if !prefix.is_empty() => format!("{prefix}\\{suffix}"),
                    _ => suffix,
                };
                out.push((kind, normalize_php_fqn(&full), alias));
            }
        }
        return out;
    }

    // Standard `use A\B\C;`, `use A\B\C as Alias;`, `use A\B\C, A\B\D;`.
    let mut ccursor = node.walk();
    for clause in node.named_children(&mut ccursor) {
        if clause.kind() != "namespace_use_clause" {
            continue;
        }
        let kind = clause_use_kind(clause, source, decl_kind);
        if let Some((target, alias)) = extract_clause_target_and_alias(clause, source) {
            out.push((kind, target, alias));
        }
    }

    if out.is_empty() {
        // Grammar fallback: flattened declaration with name directly under node.
        if let Some(prefix) = group_prefix {
            out.push((decl_kind, prefix, None));
        }
    }

    out
}

/// Collect all PHP `namespace_definition` scopes (both statement and bracketed
/// forms) and `namespace_use_declaration` facts from a parsed PHP syntax tree.
pub(crate) fn collect_php_uses_and_namespaces(root: Node, source: &str) -> PhpUsingExtraction {
    let mut out = PhpUsingExtraction::default();

    struct RawScope {
        start_byte: usize,
        end_byte: usize,
        is_bracketed: bool,
        path: String,
    }

    let mut raw_scopes: Vec<RawScope> = Vec::new();
    let mut raw_use_nodes: Vec<Node> = Vec::new();

    let mut stack = vec![root];
    let mut cursor = root.walk();
    while let Some(node) = stack.pop() {
        match node.kind() {
            "namespace_definition" => {
                let name_node = node.child_by_field_name("name").or_else(|| {
                    let mut nc = node.walk();
                    let found = node
                        .named_children(&mut nc)
                        .find(|c| matches!(c.kind(), "namespace_name" | "name"));
                    found
                });
                let path = name_node
                    .map(|n| normalize_php_fqn(&get_node_text(n, source)))
                    .unwrap_or_default();
                let body_node = node.child_by_field_name("body").or_else(|| {
                    let mut bc = node.walk();
                    let found = node
                        .named_children(&mut bc)
                        .find(|c| c.kind() == "compound_statement");
                    found
                });
                if let Some(body) = body_node {
                    raw_scopes.push(RawScope {
                        start_byte: body.start_byte(),
                        end_byte: body.end_byte(),
                        is_bracketed: true,
                        path,
                    });
                } else {
                    raw_scopes.push(RawScope {
                        start_byte: node.start_byte(),
                        end_byte: root.end_byte(),
                        is_bracketed: false,
                        path,
                    });
                }
            }
            "namespace_use_declaration" => {
                raw_use_nodes.push(node);
            }
            _ => {}
        }

        let mut children: Vec<Node> = node.named_children(&mut cursor).collect();
        children.reverse();
        stack.extend(children);
    }

    raw_scopes.sort_by_key(|s| (s.start_byte, s.end_byte));
    // Statement-form namespaces (`namespace A; ... namespace B; ...`) extend
    // until the next namespace_definition starts (or EOF).
    for i in 0..raw_scopes.len() {
        if !raw_scopes[i].is_bracketed {
            if let Some(next) = raw_scopes.get(i + 1) {
                if next.start_byte > raw_scopes[i].start_byte
                    && next.start_byte < raw_scopes[i].end_byte
                {
                    raw_scopes[i].end_byte = next.start_byte;
                }
            }
        }
    }

    for scope in raw_scopes {
        if out.namespace_scopes.len() < MAX_PHP_NAMESPACE_SCOPES_PER_FILE {
            out.namespace_scopes.push(PhpNamespaceScope {
                span: TextRange {
                    start_byte: scope.start_byte,
                    end_byte: scope.end_byte,
                },
                path: scope.path,
            });
        } else if !out.capped {
            out.capped = true;
            out.diagnostics.push(format!(
                "PHP namespace scope cap ({MAX_PHP_NAMESPACE_SCOPES_PER_FILE}) reached"
            ));
        }
    }

    let file_span = TextRange {
        start_byte: 0,
        end_byte: root.end_byte(),
    };

    for use_node in raw_use_nodes {
        let byte = use_node.start_byte();
        let scope_span = out
            .namespace_scopes
            .iter()
            .filter(|s| s.span.start_byte <= byte && byte <= s.span.end_byte)
            .min_by_key(|s| s.span.end_byte - s.span.start_byte)
            .map(|s| s.span.clone())
            .unwrap_or_else(|| file_span.clone());

        for (kind, target, explicit_alias) in parse_namespace_use_declaration(use_node, source) {
            if target.is_empty() {
                continue;
            }
            let alias = explicit_alias
                .unwrap_or_else(|| target.rsplit('\\').next().unwrap_or(&target).to_string());
            if out.usings.len() < MAX_PHP_USES_PER_FILE {
                out.usings.push(PhpUseFact {
                    kind,
                    scope_span: scope_span.clone(),
                    target,
                    alias,
                });
            } else if !out.capped {
                out.capped = true;
                out.diagnostics.push(format!(
                    "PHP use directive cap ({MAX_PHP_USES_PER_FILE}) reached"
                ));
            }
        }
    }

    out.usings.sort();
    out.usings.dedup();
    out.namespace_scopes.sort();
    out.namespace_scopes.dedup();
    out
}
