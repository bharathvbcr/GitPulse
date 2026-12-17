//! Deterministic cross-language seam fact extraction and route-path matching.
//!
//! Pure-text helpers (`normalize_route_path`, `paths_match`, `verbs_compatible`)
//! are ungated so `devmap-resolve` and `--no-default-features` builds can share
//! one canonical implementation. Tree-sitter AST extractors are gated behind
//! `#[cfg(feature = "parse")]`.

use std::sync::OnceLock;

use regex::Regex;

use crate::model::{
    EmbeddedAssetSite, ExtractedSymbol, GoBinaryHint, HttpClientCallSite, ProcessInvocationSite,
    SymbolKind,
};

/// Path parameters in every syntax supported frameworks spell them.
fn param_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            r"<[^>]*>",
            r"|:\w+",
            r"|\{[^}]*\}",
            r"|\[[^\]]*\]",
            r"|\$\{[^}]*\}",
        ))
        .expect("static route param regex")
    })
}

/// Strip scheme+authority from an absolute URL (`http://host:port/api/x` -> `/api/x`).
fn strip_url_origin(path: &str) -> &str {
    let trimmed = path.trim();
    if let Some(idx) = trimmed.find("://") {
        let rest = &trimmed[idx + 3..];
        match rest.find('/') {
            Some(slash) => &rest[slash..],
            None => "/",
        }
    } else {
        trimmed
    }
}

/// Rewrite `:id`, `{id}`, `<id>`, `[id]` and `${id}` to a single `*` wildcard.
pub fn normalize_route_path(path: &str) -> String {
    let text = without_query(strip_url_origin(path)).replace('\\', "/");
    let text = text.trim();
    let anchored = if text.starts_with('/') {
        text.to_string()
    } else {
        format!("/{}", text.trim_start_matches('/'))
    };
    param_re().replace_all(&anchored, "*").into_owned()
}

fn without_query(path: &str) -> &str {
    path.split(['?', '#']).next().unwrap_or(path)
}

fn route_segments(path: &str) -> Vec<String> {
    normalize_route_path(without_query(path))
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Segment-wise match after parameter normalization.
///
/// Requires at least one path segment (so `/` alone never speculatively matches
/// unrelated root URLs unless both are explicitly `/`, and empty strings never
/// match).
pub fn paths_match(route_path: &str, client_url: &str) -> bool {
    let route_trimmed = route_path.trim();
    let client_trimmed = client_url.trim();
    if route_trimmed.is_empty() || client_trimmed.is_empty() {
        return false;
    }
    let a = route_segments(route_trimmed);
    let b = route_segments(client_trimmed);
    if a.len() != b.len() {
        return false;
    }
    if a.is_empty() {
        return without_query(strip_url_origin(route_trimmed)).trim() == "/"
            && without_query(strip_url_origin(client_trimmed)).trim() == "/";
    }
    a.iter()
        .zip(&b)
        .all(|(left, right)| left == "*" || right == "*" || left == right)
}

/// Whether an HTTP client verb is compatible with a declared route verb.
pub fn verbs_compatible(route_verb: &str, client_verb: &str) -> bool {
    let rv = if route_verb.is_empty() {
        "ANY".to_string()
    } else {
        route_verb.to_ascii_uppercase()
    };
    let cv = if client_verb.is_empty() {
        "GET".to_string()
    } else {
        client_verb.to_ascii_uppercase()
    };
    if cv == "ANY" || matches!(rv.as_str(), "ANY" | "FILE" | "ROUTE") {
        return true;
    }
    if cv == "GET" && matches!(rv.as_str(), "GET" | "HEAD") {
        return true;
    }
    rv == cv
}

/// Innermost callable (`Function` or `Method`) enclosing `byte_offset`.
fn enclosing_callable(symbols: &[ExtractedSymbol], byte_offset: usize) -> Option<String> {
    symbols
        .iter()
        .filter(|sym| {
            matches!(sym.kind, SymbolKind::Function | SymbolKind::Method)
                && sym.span.start_byte <= byte_offset
                && byte_offset < sym.span.end_byte
        })
        .min_by(|a, b| {
            let a_len = a.span.end_byte.saturating_sub(a.span.start_byte);
            let b_len = b.span.end_byte.saturating_sub(b.span.start_byte);
            a_len
                .cmp(&b_len)
                .then_with(|| a.qualified_name.cmp(&b.qualified_name))
        })
        .map(|sym| sym.qualified_name.clone())
}

/// Collected seam facts for one extracted file.
#[derive(Debug, Default)]
pub struct ExtractedSeams {
    pub process_invocations: Vec<ProcessInvocationSite>,
    pub go_binary_hints: Vec<GoBinaryHint>,
    pub embedded_assets: Vec<EmbeddedAssetSite>,
    pub http_client_calls: Vec<HttpClientCallSite>,
}

/// Extract all durable cross-language seam facts from a parsed file.
#[cfg(feature = "parse")]
pub fn extract_seams(
    root: tree_sitter::Node<'_>,
    source: &str,
    lang: &str,
    symbols: &[ExtractedSymbol],
) -> ExtractedSeams {
    let mut out = ExtractedSeams::default();
    match lang {
        "go" => {
            extract_go_seams(root, source, symbols, &mut out);
        }
        "rust" => {
            extract_rust_seams(root, source, symbols, &mut out);
        }
        "javascript" | "typescript" | "tsx" | "jsx" => {
            extract_js_process_seams(root, source, symbols, &mut out);
        }
        "python" => {
            extract_python_process_seams(root, source, symbols, &mut out);
        }
        _ => {}
    }

    if is_http_client_language(lang) {
        out.http_client_calls = extract_http_client_calls(source, lang, symbols);
    }

    out.process_invocations.sort();
    out.process_invocations.dedup();
    out.go_binary_hints.sort();
    out.go_binary_hints.dedup();
    out.embedded_assets.sort();
    out.embedded_assets.dedup();
    out.http_client_calls.sort();
    out.http_client_calls.dedup();
    out
}

#[cfg(feature = "parse")]
fn is_http_client_language(lang: &str) -> bool {
    matches!(
        lang,
        "javascript" | "typescript" | "tsx" | "jsx" | "svelte" | "vue" | "astro" | "python" | "go"
    )
}

#[cfg(feature = "parse")]
fn unquote_string_literal(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\''))
            || (trimmed.starts_with('`') && trimmed.ends_with('`')))
    {
        return Some(trimmed[1..trimmed.len() - 1].to_string());
    }
    // Rust raw strings: r"...", r#"..."#, etc.
    if let Some(rest) = trimmed.strip_prefix('r') {
        let hashes = rest.bytes().take_while(|&b| b == b'#').count();
        let after_hashes = &rest[hashes..];
        let suffix = format!("\"{}", "#".repeat(hashes));
        if after_hashes.starts_with('"') && after_hashes.ends_with(&suffix) {
            let inner = &after_hashes[1..after_hashes.len() - suffix.len()];
            return Some(inner.to_string());
        }
    }
    None
}

#[cfg(feature = "parse")]
fn is_plausible_binary_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && !value
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '/' | '\\' | ':' | '\0'))
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

#[cfg(feature = "parse")]
fn go_exec_package_alias(root: tree_sitter::Node<'_>, source: &str) -> Option<String> {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "import_spec" {
            let path_text = node
                .child_by_field_name("path")
                .and_then(|n| n.utf8_text(source.as_bytes()).ok())
                .and_then(unquote_string_literal);
            if path_text.as_deref() == Some("os/exec") {
                if let Some(name) = node
                    .child_by_field_name("name")
                    .and_then(|n| n.utf8_text(source.as_bytes()).ok())
                {
                    let alias = name.trim();
                    if alias != "." && alias != "_" && !alias.is_empty() {
                        return Some(alias.to_string());
                    }
                }
                return Some("exec".to_string());
            }
            continue;
        }
        let mut cursor = node.walk();
        if cursor.goto_first_child() {
            let mut children = Vec::new();
            loop {
                children.push(cursor.node());
                if !cursor.goto_next_sibling() {
                    break;
                }
            }
            for child in children.into_iter().rev() {
                stack.push(child);
            }
        }
    }
    None
}

#[cfg(feature = "parse")]
fn call_arguments<'a>(call_node: tree_sitter::Node<'a>) -> Vec<tree_sitter::Node<'a>> {
    let Some(args_node) = call_node.child_by_field_name("arguments") else {
        return Vec::new();
    };
    let mut args = Vec::new();
    let mut cursor = args_node.walk();
    if cursor.goto_first_child() {
        loop {
            let child = cursor.node();
            if child.is_named() {
                args.push(child);
            }
            if !cursor.goto_next_sibling() {
                break;
            }
        }
    }
    args
}

#[cfg(feature = "parse")]
fn extract_go_seams(
    root: tree_sitter::Node<'_>,
    source: &str,
    symbols: &[ExtractedSymbol],
    out: &mut ExtractedSeams,
) {
    let exec_alias = go_exec_package_alias(root, source);

    // 1. Collect package-level const string literals (`const identity = "dc-verify"`).
    let mut same_file_consts: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    let mut top_cursor = root.walk();
    if top_cursor.goto_first_child() {
        loop {
            let top = top_cursor.node();
            if top.kind() == "const_declaration" {
                let mut spec_cursor = top.walk();
                if spec_cursor.goto_first_child() {
                    loop {
                        let spec = spec_cursor.node();
                        if spec.kind() == "const_spec" {
                            let const_name = spec
                                .child_by_field_name("name")
                                .and_then(|n| n.utf8_text(source.as_bytes()).ok())
                                .map(str::trim);
                            if let Some(val_list) = spec.child_by_field_name("value") {
                                let mut vc = val_list.walk();
                                if vc.goto_first_child() {
                                    let mut val_idx = 0usize;
                                    loop {
                                        let expr = vc.node();
                                        if matches!(
                                            expr.kind(),
                                            "interpreted_string_literal" | "raw_string_literal"
                                        ) {
                                            if let Ok(raw) = expr.utf8_text(source.as_bytes()) {
                                                if let Some(val) = unquote_string_literal(raw) {
                                                    if is_plausible_binary_name(&val) {
                                                        if val_idx == 0 {
                                                            if let Some(name) = const_name {
                                                                same_file_consts.insert(
                                                                    name.to_string(),
                                                                    val.clone(),
                                                                );
                                                            }
                                                        }
                                                        out.go_binary_hints.push(GoBinaryHint {
                                                            value: val,
                                                            source_kind: "const".to_string(),
                                                        });
                                                    }
                                                }
                                            }
                                        }
                                        val_idx += 1;
                                        if !vc.goto_next_sibling() {
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                        if !spec_cursor.goto_next_sibling() {
                            break;
                        }
                    }
                }
            }
            if !top_cursor.goto_next_sibling() {
                break;
            }
        }
    }

    // 2. Walk AST for exec.Command/CommandContext, ResolveComponent/LookPath hints, and //go:embed.
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "comment" => {
                if let Ok(text) = node.utf8_text(source.as_bytes()) {
                    if let Some(rest) = text.strip_prefix("//go:embed ") {
                        let line = node.start_position().row + 1;
                        for token in rest.split_whitespace() {
                            let cleaned = token.strip_prefix("all:").unwrap_or(token);
                            if cleaned.is_empty()
                                || cleaned.contains(['*', '?', '['])
                                || cleaned.starts_with("//")
                            {
                                continue;
                            }
                            out.embedded_assets.push(EmbeddedAssetSite {
                                asset_path: cleaned.to_string(),
                                enclosing_symbol: None,
                                line,
                            });
                        }
                    }
                }
            }
            "call_expression" => {
                if let Some(func) = node.child_by_field_name("function") {
                    if func.kind() == "selector_expression" {
                        let operand = func
                            .child_by_field_name("operand")
                            .and_then(|n| n.utf8_text(source.as_bytes()).ok())
                            .map(str::trim);
                        let field = func
                            .child_by_field_name("field")
                            .and_then(|n| n.utf8_text(source.as_bytes()).ok())
                            .map(str::trim);

                        // Process invocation: exec.Command(name, ...) / exec.CommandContext(ctx, name, ...)
                        if let (Some(alias), Some(op), Some(fld)) =
                            (exec_alias.as_deref(), operand, field)
                        {
                            if op == alias && matches!(fld, "Command" | "CommandContext") {
                                let args = call_arguments(node);
                                let bin_idx = if fld == "Command" { 0 } else { 1 };
                                if let Some(bin_arg) = args.get(bin_idx) {
                                    let line = node.start_position().row + 1;
                                    let enclosing_symbol =
                                        enclosing_callable(symbols, node.start_byte());
                                    if matches!(
                                        bin_arg.kind(),
                                        "interpreted_string_literal" | "raw_string_literal"
                                    ) {
                                        if let Some(lit) = bin_arg
                                            .utf8_text(source.as_bytes())
                                            .ok()
                                            .and_then(unquote_string_literal)
                                        {
                                            out.process_invocations.push(ProcessInvocationSite {
                                                command_literal: Some(lit),
                                                command_expr: None,
                                                enclosing_symbol,
                                                line,
                                            });
                                        }
                                    } else if let Ok(expr_text) =
                                        bin_arg.utf8_text(source.as_bytes())
                                    {
                                        let trimmed = expr_text.trim();
                                        if bin_arg.kind() == "identifier" {
                                            if let Some(lit) = same_file_consts.get(trimmed) {
                                                out.process_invocations.push(
                                                    ProcessInvocationSite {
                                                        command_literal: Some(lit.clone()),
                                                        command_expr: None,
                                                        enclosing_symbol,
                                                        line,
                                                    },
                                                );
                                                continue;
                                            }
                                        }
                                        out.process_invocations.push(ProcessInvocationSite {
                                            command_literal: None,
                                            command_expr: Some(trimmed.to_string()),
                                            enclosing_symbol,
                                            line,
                                        });
                                    }
                                }
                            }
                        }

                        // Binary resolver hints: ResolveComponent("devmap", ...), LookPath("devmap"), LookPathOutside("devmap", ...)
                        if matches!(
                            field,
                            Some("ResolveComponent" | "LookPath" | "LookPathOutside")
                        ) {
                            let args = call_arguments(node);
                            if let Some(first) = args.first() {
                                if matches!(
                                    first.kind(),
                                    "interpreted_string_literal" | "raw_string_literal"
                                ) {
                                    if let Some(val) = first
                                        .utf8_text(source.as_bytes())
                                        .ok()
                                        .and_then(unquote_string_literal)
                                    {
                                        if is_plausible_binary_name(&val) {
                                            out.go_binary_hints.push(GoBinaryHint {
                                                value: val,
                                                source_kind: "resolver_call".to_string(),
                                            });
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        let mut cursor = node.walk();
        if cursor.goto_first_child() {
            let mut children = Vec::new();
            loop {
                children.push(cursor.node());
                if !cursor.goto_next_sibling() {
                    break;
                }
            }
            for child in children.into_iter().rev() {
                stack.push(child);
            }
        }
    }
}

#[cfg(feature = "parse")]
fn extract_rust_seams(
    root: tree_sitter::Node<'_>,
    source: &str,
    symbols: &[ExtractedSymbol],
    out: &mut ExtractedSeams,
) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "macro_invocation" => {
                let macro_name = node
                    .child_by_field_name("macro")
                    .and_then(|n| n.utf8_text(source.as_bytes()).ok())
                    .map(str::trim);
                if matches!(
                    macro_name,
                    Some(
                        "include_str" | "include_bytes" | "std::include_str" | "std::include_bytes"
                    )
                ) {
                    // Find the token_tree and extract a single literal path argument.
                    let mut cursor = node.walk();
                    if cursor.goto_first_child() {
                        loop {
                            let child = cursor.node();
                            if child.kind() == "token_tree" {
                                let mut lit_nodes = Vec::new();
                                let mut has_other_named = false;
                                let mut tc = child.walk();
                                if tc.goto_first_child() {
                                    loop {
                                        let tok = tc.node();
                                        if matches!(
                                            tok.kind(),
                                            "string_literal" | "raw_string_literal"
                                        ) {
                                            lit_nodes.push(tok);
                                        } else if tok.is_named() {
                                            has_other_named = true;
                                        }
                                        if !tc.goto_next_sibling() {
                                            break;
                                        }
                                    }
                                }
                                if lit_nodes.len() == 1 && !has_other_named {
                                    if let Some(path) = lit_nodes[0]
                                        .utf8_text(source.as_bytes())
                                        .ok()
                                        .and_then(unquote_string_literal)
                                    {
                                        if !path.is_empty() {
                                            out.embedded_assets.push(EmbeddedAssetSite {
                                                asset_path: path,
                                                enclosing_symbol: enclosing_callable(
                                                    symbols,
                                                    node.start_byte(),
                                                ),
                                                line: node.start_position().row + 1,
                                            });
                                        }
                                    }
                                }
                            }
                            if !cursor.goto_next_sibling() {
                                break;
                            }
                        }
                    }
                }
            }
            "call_expression" => {
                if let Some(func) = node.child_by_field_name("function") {
                    if let Ok(func_text) = func.utf8_text(source.as_bytes()) {
                        let trimmed = func_text.trim();
                        if trimmed == "Command::new" || trimmed.ends_with("::Command::new") {
                            let args = call_arguments(node);
                            if let Some(first) = args.first() {
                                if matches!(first.kind(), "string_literal" | "raw_string_literal") {
                                    if let Some(lit) = first
                                        .utf8_text(source.as_bytes())
                                        .ok()
                                        .and_then(unquote_string_literal)
                                    {
                                        out.process_invocations.push(ProcessInvocationSite {
                                            command_literal: Some(lit),
                                            command_expr: None,
                                            enclosing_symbol: enclosing_callable(
                                                symbols,
                                                node.start_byte(),
                                            ),
                                            line: node.start_position().row + 1,
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        let mut cursor = node.walk();
        if cursor.goto_first_child() {
            let mut children = Vec::new();
            loop {
                children.push(cursor.node());
                if !cursor.goto_next_sibling() {
                    break;
                }
            }
            for child in children.into_iter().rev() {
                stack.push(child);
            }
        }
    }
}

#[cfg(feature = "parse")]
fn extract_js_process_seams(
    root: tree_sitter::Node<'_>,
    source: &str,
    symbols: &[ExtractedSymbol],
    out: &mut ExtractedSeams,
) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "call_expression" {
            if let Some(func) = node.child_by_field_name("function") {
                if let Ok(func_text) = func.utf8_text(source.as_bytes()) {
                    let callee = func_text.trim().rsplit('.').next().unwrap_or("");
                    if matches!(callee, "execFile" | "execFileSync" | "spawn" | "spawnSync") {
                        let args = call_arguments(node);
                        if let Some(first) = args.first() {
                            if first.kind() == "string" {
                                if let Some(lit) = first
                                    .utf8_text(source.as_bytes())
                                    .ok()
                                    .and_then(unquote_string_literal)
                                {
                                    out.process_invocations.push(ProcessInvocationSite {
                                        command_literal: Some(lit),
                                        command_expr: None,
                                        enclosing_symbol: enclosing_callable(
                                            symbols,
                                            node.start_byte(),
                                        ),
                                        line: node.start_position().row + 1,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
        let mut cursor = node.walk();
        if cursor.goto_first_child() {
            let mut children = Vec::new();
            loop {
                children.push(cursor.node());
                if !cursor.goto_next_sibling() {
                    break;
                }
            }
            for child in children.into_iter().rev() {
                stack.push(child);
            }
        }
    }
}

#[cfg(feature = "parse")]
fn extract_python_process_seams(
    root: tree_sitter::Node<'_>,
    source: &str,
    symbols: &[ExtractedSymbol],
    out: &mut ExtractedSeams,
) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "call" {
            if let Some(func) = node.child_by_field_name("function") {
                if let Ok(func_text) = func.utf8_text(source.as_bytes()) {
                    let trimmed = func_text.trim();
                    if matches!(
                        trimmed,
                        "subprocess.run"
                            | "subprocess.Popen"
                            | "subprocess.call"
                            | "subprocess.check_output"
                            | "subprocess.check_call"
                    ) {
                        let args = call_arguments(node);
                        if let Some(first) = args.first() {
                            let literal_node = if first.kind() == "list" {
                                let mut lc = first.walk();
                                if lc.goto_first_child() {
                                    let mut found = None;
                                    loop {
                                        let item = lc.node();
                                        if item.is_named() {
                                            found = Some(item);
                                            break;
                                        }
                                        if !lc.goto_next_sibling() {
                                            break;
                                        }
                                    }
                                    found
                                } else {
                                    None
                                }
                            } else {
                                Some(*first)
                            };
                            if let Some(lit_node) = literal_node {
                                if lit_node.kind() == "string" {
                                    if let Some(lit) = lit_node
                                        .utf8_text(source.as_bytes())
                                        .ok()
                                        .and_then(unquote_string_literal)
                                    {
                                        out.process_invocations.push(ProcessInvocationSite {
                                            command_literal: Some(lit),
                                            command_expr: None,
                                            enclosing_symbol: enclosing_callable(
                                                symbols,
                                                node.start_byte(),
                                            ),
                                            line: node.start_position().row + 1,
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        let mut cursor = node.walk();
        if cursor.goto_first_child() {
            let mut children = Vec::new();
            loop {
                children.push(cursor.node());
                if !cursor.goto_next_sibling() {
                    break;
                }
            }
            for child in children.into_iter().rev() {
                stack.push(child);
            }
        }
    }
}

struct HttpClientPatterns {
    fetch_open: Regex,
    fetch_method: Regex,
    verbed: Regex,
    wrapper_open: Regex,
    go_http_simple: Regex,
    go_http_new_request: Regex,
}

fn http_patterns() -> &'static HttpClientPatterns {
    static P: OnceLock<HttpClientPatterns> = OnceLock::new();
    P.get_or_init(|| HttpClientPatterns {
        fetch_open: Regex::new(r"(?i)\bfetch\s*\(").expect("static regex"),
        fetch_method: Regex::new(r#"(?i)\bmethod\s*:\s*(?:(['"`])(\w+)['"`])?"#)
            .expect("static regex"),
        verbed: Regex::new(
            r#"(?i)\b(?:axios(?:\.default)?|requests|httpx)\.(get|post|put|patch|delete)\s*\(\s*['"`]([^'"`]+)['"`]"#,
        )
        .expect("static regex"),
        wrapper_open: Regex::new(
            r"(?i)\b([\w$]*(?:client|api|http|fetcher|requester|request|ky|got|superagent)[\w$]*)\s*\.\s*(get|post|put|patch|delete)\s*(?:<[^()]*>)?\s*\(",
        )
        .expect("static regex"),
        go_http_simple: Regex::new(r#"\bhttp\.(Get|Post|Head)\s*\(\s*"([^"]+)""#)
            .expect("static regex"),
        go_http_new_request: Regex::new(
            r#"\bhttp\.NewRequest(?:WithContext)?\s*\([^)]*?"(GET|POST|PUT|PATCH|DELETE|HEAD)"\s*,\s*"([^"]+)""#,
        )
        .expect("static regex"),
    })
}

fn call_text(lines: &[&str], start_line: usize, start_col: usize) -> String {
    const CALL_LINES: usize = 12;
    let mut out = String::new();
    let mut depth = 1i32;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let end = (start_line + CALL_LINES).min(lines.len());
    for (offset, &line) in lines[start_line..end].iter().enumerate() {
        let slice = if offset == 0 {
            &line[start_col..]
        } else {
            out.push('\n');
            line
        };
        for ch in slice.chars() {
            if let Some(q) = quote {
                out.push(ch);
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == q {
                    quote = None;
                }
                continue;
            }
            match ch {
                '\'' | '"' | '`' => {
                    quote = Some(ch);
                    out.push(ch);
                }
                '(' => {
                    depth += 1;
                    out.push(ch);
                }
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        return out;
                    }
                    out.push(ch);
                }
                _ => out.push(ch),
            }
        }
    }
    out
}

fn first_string_argument(call: &str) -> Option<(String, &str)> {
    let trimmed = call.trim_start();
    let quote = trimmed.chars().next()?;
    if !matches!(quote, '\'' | '"' | '`') {
        return None;
    }
    let mut escaped = false;
    let mut end = None;
    for (idx, ch) in trimmed[1..].char_indices() {
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == quote {
            end = Some(idx + 1);
            break;
        }
    }
    let close = end?;
    let literal = trimmed[1..close].to_string();
    let rest = &trimmed[close + 1..];
    Some((literal, rest))
}

fn fetch_verb(rest: &str) -> String {
    let pat = http_patterns();
    match pat.fetch_method.captures(rest) {
        Some(caps) => match caps.get(2) {
            Some(verb) => verb.as_str().to_ascii_uppercase(),
            None => "ANY".to_string(),
        },
        None => "GET".to_string(),
    }
}

fn is_url_like(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return false;
    }
    trimmed.starts_with('/') || trimmed.contains("://")
}

/// Extract static HTTP client call sites from source text.
pub fn extract_http_client_calls(
    source: &str,
    lang: &str,
    symbols: &[ExtractedSymbol],
) -> Vec<HttpClientCallSite> {
    let pat = http_patterns();
    let lines: Vec<&str> = source.lines().collect();
    let mut line_starts = Vec::with_capacity(lines.len());
    let mut offset = 0usize;
    for line in &lines {
        line_starts.push(offset);
        offset += line.len() + 1;
    }

    let mut sites = Vec::new();
    for (index, &line) in lines.iter().enumerate() {
        if line.len() > 4096 {
            continue;
        }
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") || trimmed.starts_with('#') || trimmed.starts_with('*') {
            continue;
        }
        let line_no = index + 1;
        let line_byte = line_starts[index];

        if lang == "go" {
            for caps in pat.go_http_simple.captures_iter(line) {
                let url = caps[2].to_string();
                if is_url_like(&url) {
                    let col = caps.get(0).map_or(0, |m| m.start());
                    sites.push(HttpClientCallSite {
                        url,
                        verb: caps[1].to_ascii_uppercase(),
                        enclosing_symbol: enclosing_callable(symbols, line_byte + col),
                        line: line_no,
                    });
                }
            }
            for caps in pat.go_http_new_request.captures_iter(line) {
                let url = caps[2].to_string();
                if is_url_like(&url) {
                    let col = caps.get(0).map_or(0, |m| m.start());
                    sites.push(HttpClientCallSite {
                        url,
                        verb: caps[1].to_ascii_uppercase(),
                        enclosing_symbol: enclosing_callable(symbols, line_byte + col),
                        line: line_no,
                    });
                }
            }
            continue;
        }

        for open in pat.fetch_open.find_iter(line) {
            let call = call_text(&lines, index, open.end());
            if let Some((url, rest)) = first_string_argument(&call) {
                if is_url_like(&url) {
                    sites.push(HttpClientCallSite {
                        url,
                        verb: fetch_verb(rest),
                        enclosing_symbol: enclosing_callable(symbols, line_byte + open.start()),
                        line: line_no,
                    });
                }
            }
        }
        for caps in pat.verbed.captures_iter(line) {
            let url = caps[2].to_string();
            if is_url_like(&url) {
                let col = caps.get(0).map_or(0, |m| m.start());
                sites.push(HttpClientCallSite {
                    url,
                    verb: caps[1].to_ascii_uppercase(),
                    enclosing_symbol: enclosing_callable(symbols, line_byte + col),
                    line: line_no,
                });
            }
        }
        for caps in pat.wrapper_open.captures_iter(line) {
            let whole = caps.get(0).expect("group 0");
            if pat.verbed.is_match(&line[whole.start()..]) {
                continue;
            }
            let call = call_text(&lines, index, whole.end());
            if let Some((url, _)) = first_string_argument(&call) {
                if is_url_like(&url) {
                    sites.push(HttpClientCallSite {
                        url,
                        verb: caps[2].to_ascii_uppercase(),
                        enclosing_symbol: enclosing_callable(symbols, line_byte + whole.start()),
                        line: line_no,
                    });
                }
            }
        }
    }
    sites
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_path_normalization_and_matching_handles_params_and_prefixes() {
        assert_eq!(
            normalize_route_path("/api/v1/users/123?foo=1"),
            "/api/v1/users/123"
        );
        assert!(paths_match("/api/users/:id", "/api/users/42"));
        assert!(paths_match("/api/users/{id}", "/api/users/${userId}"));
        assert!(paths_match("/api/users/<int:id>", "/api/users/99"));
        assert!(!paths_match("/api/users/:id", "/api/users/42/posts"));
        assert!(!paths_match("/api/orders/:id", "/api/users/42"));
        assert!(verbs_compatible("GET", "get"));
        assert!(verbs_compatible("ANY", "POST"));
        assert!(verbs_compatible("POST", "ANY"));
        assert!(!verbs_compatible("GET", "POST"));
    }

    #[cfg(feature = "parse")]
    #[test]
    fn go_process_invocations_and_binary_hints_survive_durable_store() {
        let src = r#"package dcverify
import (
    "context"
    "os/exec"
)
const identity = "dc-verify"
const helper = "my-helper"

func run(ctx context.Context, c *Client, shell string) {
    _ = exec.CommandContext(ctx, c.Binary, "check")
    _ = exec.Command(helper, "--flag")
    _ = exec.Command("literal-bin", "arg")
    _ = exec.CommandContext(ctx, shell, "-c", "echo hi")
}
"#;
        let ext = crate::extract_file("backend/dcverify/dcverify.go", src);
        assert!(
            ext.go_binary_hints.iter().any(|h| h.value == "dc-verify"),
            "expected const identity hint, got {:?}",
            ext.go_binary_hints
        );
        assert!(
            ext.process_invocations
                .iter()
                .any(|p| p.command_expr.as_deref() == Some("c.Binary")),
            "expected c.Binary invocation, got {:?}",
            ext.process_invocations
        );
        assert!(
            ext.process_invocations
                .iter()
                .any(|p| p.command_literal.as_deref() == Some("my-helper")),
            "expected same-file const literal resolution, got {:?}",
            ext.process_invocations
        );
        assert!(
            ext.process_invocations
                .iter()
                .any(|p| p.command_literal.as_deref() == Some("literal-bin")),
            "expected direct string literal invocation, got {:?}",
            ext.process_invocations
        );

        let durable = ext.for_durable_store();
        assert_eq!(durable.process_invocations, ext.process_invocations);
        assert_eq!(durable.go_binary_hints, ext.go_binary_hints);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn rust_include_str_and_go_embed_extract_asset_paths() {
        let rs = crate::extract_file(
            "rust/query/src/page.rs",
            r#"const JS: &str = include_str!("../assets/code-map.js.bundle");"#,
        );
        assert!(
            rs.embedded_assets
                .iter()
                .any(|a| a.asset_path == "../assets/code-map.js.bundle"),
            "expected include_str! asset, got {:?}",
            rs.embedded_assets
        );

        let go = crate::extract_file(
            "backend/ui/embed.go",
            "package ui\nimport _ \"embed\"\n//go:embed dist/app.js\nvar appJS string\n",
        );
        assert!(
            go.embedded_assets
                .iter()
                .any(|a| a.asset_path == "dist/app.js"),
            "expected //go:embed asset, got {:?}",
            go.embedded_assets
        );
    }

    #[cfg(feature = "parse")]
    #[test]
    fn http_client_calls_extract_from_ts_and_python() {
        let ts = crate::extract_file(
            "web/api.ts",
            r#"export async function loadUser(id: string) {
                return fetch(`/api/users/${id}`, { method: "POST" });
            }"#,
        );
        assert!(
            ts.http_client_calls
                .iter()
                .any(|c| c.url == "/api/users/${id}" && c.verb == "POST"),
            "expected TS fetch call, got {:?}",
            ts.http_client_calls
        );

        let py = crate::extract_file(
            "client/api.py",
            "import requests\ndef ping():\n    return requests.get('/api/health')\n",
        );
        assert!(
            py.http_client_calls
                .iter()
                .any(|c| c.url == "/api/health" && c.verb == "GET"),
            "expected Python requests.get call, got {:?}",
            py.http_client_calls
        );
    }
}
