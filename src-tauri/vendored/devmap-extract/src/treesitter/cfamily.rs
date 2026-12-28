use super::*;

/// Grammar keys that parse the C family.
///
/// Metal has no grammar of its own — its spec routes it to `cpp` — so `"cpp"`
/// covers both, exactly as `is_metal_path` exists to tell them apart again when
/// a rule holds for one and not the other.
pub(crate) fn is_c_family_grammar(lang: &str) -> bool {
    matches!(lang, "c" | "cpp" | "objc" | "cuda")
}

/// Whether `path` is a `.h` / `.H` header (the ambiguous C/C++ header extension).
pub(super) fn is_dot_h_header(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("h"))
}

/// Whether `source` contains positive syntactic markers of C++ outside
/// comments and string/char literals.
///
/// Used as one half of the `.h` C→C++ re-parse gate: a plain C header must
/// never pay for a second parse, and `#ifdef __cplusplus\nextern "C" {`
/// compatibility guards are deliberately NOT markers.
pub(super) fn source_has_cpp_markers(source: &str) -> bool {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut prev_punct: u8 = 0;
    let mut prev_two_punct: [u8; 2] = [0, 0];

    while i < len {
        let b = bytes[i];
        // Line comment: // ... \n
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment: /* ... */
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        // String literal: "..."
        if b == b'"' {
            i += 1;
            while i < len {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(len);
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            prev_punct = 0;
            prev_two_punct = [0, 0];
            continue;
        }
        // Char literal: '...'
        if b == b'\'' {
            i += 1;
            while i < len {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(len);
                    continue;
                }
                if bytes[i] == b'\'' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            prev_punct = 0;
            prev_two_punct = [0, 0];
            continue;
        }
        // Scope resolution operator `::`
        if b == b':' && bytes.get(i + 1) == Some(&b':') {
            return true;
        }
        // Identifier / keyword (also handles C++ raw string prefixes `R"..."`,
        // `u8R"..."`, `uR"..."`, `UR"..."`, `LR"..."`).
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &source[start..i];
            if matches!(word, "R" | "u8R" | "uR" | "UR" | "LR") && bytes.get(i) == Some(&b'"') {
                // Skip C++ raw string literal: R"delim(...)delim"
                i += 1;
                let delim_start = i;
                while i < len && bytes[i] != b'(' && bytes[i] != b'\n' && (i - delim_start) <= 16 {
                    i += 1;
                }
                if i < len && bytes[i] == b'(' {
                    let delim = &bytes[delim_start..i];
                    i += 1;
                    while i < len {
                        if bytes[i] == b')'
                            && bytes.get(i + 1..i + 1 + delim.len()) == Some(delim)
                            && bytes.get(i + 1 + delim.len()) == Some(&b'"')
                        {
                            i += 2 + delim.len();
                            break;
                        }
                        i += 1;
                    }
                    prev_punct = 0;
                    prev_two_punct = [0, 0];
                    continue;
                }
            }
            let after_member_op = prev_punct == b'.' || prev_two_punct == *b"->";
            if !after_member_op {
                let mut next = i;
                while next < len && bytes[next].is_ascii_whitespace() {
                    next += 1;
                }
                match word {
                    "constexpr" | "nullptr" | "typename" | "noexcept" => return true,
                    "namespace" => {
                        if let Some(&nb) = bytes.get(next) {
                            if nb.is_ascii_alphabetic() || nb == b'_' || nb == b'{' || nb == b'[' {
                                return true;
                            }
                        }
                    }
                    "template" => {
                        if let Some(&nb) = bytes.get(next) {
                            if nb == b'<' || nb.is_ascii_alphabetic() || nb == b'_' {
                                return true;
                            }
                        }
                    }
                    "class" => {
                        if let Some(&nb) = bytes.get(next) {
                            if nb.is_ascii_alphabetic()
                                || nb == b'_'
                                || (nb == b'[' && bytes.get(next + 1) == Some(&b'['))
                            {
                                return true;
                            }
                        }
                    }
                    "public" | "private" | "protected" => {
                        if bytes.get(next) == Some(&b':') {
                            return true;
                        }
                    }
                    "using" => {
                        if let Some(&nb) = bytes.get(next) {
                            if nb.is_ascii_alphabetic() || nb == b'_' {
                                let mut w_end = next + 1;
                                while w_end < len
                                    && (bytes[w_end].is_ascii_alphanumeric()
                                        || bytes[w_end] == b'_')
                                {
                                    w_end += 1;
                                }
                                let next_word = &source[next..w_end];
                                if next_word == "namespace" {
                                    return true;
                                }
                                let mut after_w = w_end;
                                while after_w < len && bytes[after_w].is_ascii_whitespace() {
                                    after_w += 1;
                                }
                                if bytes.get(after_w) == Some(&b'=') {
                                    return true;
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            prev_punct = 0;
            prev_two_punct = [0, 0];
            continue;
        }
        if !b.is_ascii_whitespace() {
            prev_two_punct = [prev_punct, b];
            prev_punct = b;
        }
        i += 1;
    }
    false
}

/// Compute `(merged_bytes, unique_region_count)` from a list of charged
/// `(start_byte, end_byte)` intervals.
fn merge_charged_intervals(mut intervals: Vec<(usize, usize)>) -> (usize, usize) {
    if intervals.is_empty() {
        return (0, 0);
    }
    if intervals.len() == 1 {
        let (start, end) = intervals[0];
        return (end - start, 1);
    }
    intervals.sort_unstable();
    intervals.dedup();
    let region_count = intervals.len();
    let mut total = 0usize;
    let (mut cur_start, mut cur_end) = intervals[0];
    for (start, end) in intervals.into_iter().skip(1) {
        if start <= cur_end {
            cur_end = cur_end.max(end);
        } else {
            total += cur_end - cur_start;
            cur_start = start;
            cur_end = end;
        }
    }
    (total + (cur_end - cur_start), region_count)
}

/// Fast-path `(charged_error_bytes, charged_error_region_count)` directly on a
/// C/C++ syntax tree without constructing `ParseOutcome` / `nameless_ranges` /
/// `LostScan`.
///
/// Matches `charged_error_score(&parse_outcome_of(root, source, false, false, false, &LostScan::default()))`
/// identically for C/C++ `.h` headers (which never contain JSX, Metal, Python,
/// or Kotlin nodes).
pub(super) fn charged_error_score_of_c_tree(root: Node, source: &str) -> (usize, usize) {
    if !root.has_error() {
        return (0, 0);
    }
    let mut first: Option<(usize, usize)> = None;
    let mut intervals: Vec<(usize, usize)> = Vec::new();
    let mut stack = vec![root];
    let mut cursor = root.walk();
    let mut since_check = 0u32;
    while let Some(node) = stack.pop() {
        since_check += 1;
        if since_check >= DEADLINE_CHECK_STRIDE {
            since_check = 0;
            if walk_deadline_passed() {
                return (usize::MAX, usize::MAX);
            }
        }
        if node.is_error() || node.is_missing() {
            let start = node.start_byte();
            let end = node.end_byte();
            if end > start
                && !range_is_nameless(
                    source,
                    &TextRange {
                        start_byte: start,
                        end_byte: end,
                    },
                )
            {
                match first {
                    None => first = Some((start, end)),
                    Some(prev) => {
                        if intervals.is_empty() {
                            intervals.push(prev);
                        }
                        intervals.push((start, end));
                    }
                }
            }
        }
        cursor.reset(node);
        if cursor.goto_first_child() {
            loop {
                let child = cursor.node();
                if child.has_error() {
                    stack.push(child);
                }
                if !cursor.goto_next_sibling() {
                    break;
                }
            }
        }
    }
    if !intervals.is_empty() {
        merge_charged_intervals(intervals)
    } else if let Some((start, end)) = first {
        (end - start, 1)
    } else {
        (0, 0)
    }
}

/// Single-pass `ParseOutcome` + `(charged_error_bytes, charged_error_region_count)`
/// for a C/C++ `.h` syntax tree, avoiding a second tree walk when the winning
/// tree enters final extraction.
pub(super) fn c_header_parse_outcome_and_score(
    root: Node,
    source: &str,
) -> (ParseOutcome, (usize, usize)) {
    if !root.has_error() {
        return (ParseOutcome::Clean, (0, 0));
    }
    let mut error_ranges = Vec::new();
    let mut nameless_ranges = Vec::new();
    let mut charged: Vec<(usize, usize)> = Vec::new();
    let mut stack = vec![root];
    let mut cursor = root.walk();
    let mut since_check = 0u32;
    while let Some(node) = stack.pop() {
        since_check += 1;
        if since_check >= DEADLINE_CHECK_STRIDE {
            since_check = 0;
            if walk_deadline_passed() {
                return (
                    ParseOutcome::Failed {
                        reason: budget_refusal_reason(
                            "parse outcome validation exceeded the extraction budget".to_string(),
                        ),
                    },
                    (usize::MAX, usize::MAX),
                );
            }
        }
        if node.is_error() || node.is_missing() {
            let range = TextRange {
                start_byte: node.start_byte(),
                end_byte: node.end_byte(),
            };
            let is_nameless = range_is_nameless(source, &range);
            if is_nameless {
                nameless_ranges.push(range.clone());
            } else if range.end_byte > range.start_byte {
                charged.push((range.start_byte, range.end_byte));
            }
            error_ranges.push(range);
        }
        cursor.reset(node);
        if cursor.goto_first_child() {
            loop {
                let child = cursor.node();
                if child.has_error() {
                    stack.push(child);
                }
                if !cursor.goto_next_sibling() {
                    break;
                }
            }
        }
    }
    if error_ranges.is_empty() {
        (ParseOutcome::Clean, (0, 0))
    } else {
        let score = merge_charged_intervals(charged);
        (
            ParseOutcome::Partial {
                error_ranges,
                nameless_ranges,
            },
            score,
        )
    }
}

/// `(charged_error_bytes, charged_error_region_count)` for `outcome`, used to
/// compare a C parse against a C++ re-parse on a `.h` file.
///
/// The primary key is the merged byte count of charged (non-empty,
/// non-nameless) error regions. When both parses have a root-spanning `ERROR`
/// node covering the same merged byte span (as happens on C++ headers with
/// multi-line macro definitions like `mlx/primitives.h`), the secondary key
/// breaks the tie by counting distinct charged error regions: a C++ re-parse
/// with fewer error regions strictly improves the parse, while a genuine tie
/// (equal merged bytes AND equal region count) keeps C.
#[allow(dead_code)]
pub(super) fn charged_error_score(outcome: &ParseOutcome) -> (usize, usize) {
    match outcome {
        ParseOutcome::Clean => (0, 0),
        ParseOutcome::Partial {
            error_ranges,
            nameless_ranges,
        } => {
            let intervals: Vec<(usize, usize)> = error_ranges
                .iter()
                .filter(|r| r.end_byte > r.start_byte && !nameless_ranges.contains(r))
                .map(|r| (r.start_byte, r.end_byte))
                .collect();
            merge_charged_intervals(intervals)
        }
        ParseOutcome::Failed { .. }
        | ParseOutcome::Skipped { .. }
        | ParseOutcome::Fallback { .. } => (usize::MAX, usize::MAX),
    }
}

/// Merged byte count of charged (non-empty, non-nameless) error regions in
/// `outcome`.
#[allow(dead_code)]
pub(super) fn charged_error_bytes(outcome: &ParseOutcome) -> usize {
    charged_error_score(outcome).0
}

/// Whether `path` is a C-family header rather than an implementation file.
///
/// In C, C++ and Objective-C the header *is* the declaration surface: a
/// definition in a `.c`/`.cpp`/`.m` is an implementation detail unless a header
/// publishes it. This is the only structural evidence of visibility the family
/// has, and `c_family_is_exported` is its only consumer.
pub(super) fn is_c_header_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    C_HEADER_EXTENSIONS
        .iter()
        .any(|extension| lower.ends_with(extension))
}

/// The C-family header extensions, taken from the frozen `LANGUAGE_SPECS`:
/// `.h` is C's, `.hh`/`.hpp`/`.hxx` are C++'s, `.cuh` is CUDA's. An extension
/// the registry does not list never reaches a C-family grammar, so adding one
/// here would be configuration that can never fire. `devmap-analyze` keeps a
/// mirror of this list, and the two are pinned to agree by
/// `the_two_header_tables_agree_extension_by_extension`.
pub(super) const C_HEADER_EXTENSIONS: &[&str] = &[".h", ".hh", ".hpp", ".hxx", ".cuh"];

/// A declaration's own leading tokens: the text before its declarator, bounded.
///
/// Two C-family facts are absent from the parse tree and can only be read here.
/// tree-sitter-cuda drops `__global__`/`__device__` entirely — probing
/// `__global__ void kern(int*){}` yields a `function_definition` carrying no
/// trace of the qualifier — and Metal's `kernel`/`vertex`/`fragment` are parsed
/// by the C++ grammar, which does not model them either. Stopping at the
/// declarator means a parameter, an attribute on an argument, or a body token
/// can never promote an ordinary helper, and the window bounds the scan on a
/// large declaration.
pub(super) fn c_declaration_head<'a>(node: Node, source: &'a str) -> &'a str {
    const HEAD_WINDOW: usize = 256;
    let start = node.start_byte();
    let end = node
        .child_by_field_name("declarator")
        .map_or_else(|| node.end_byte(), |declarator| declarator.start_byte())
        .min(start + HEAD_WINDOW)
        .max(start);
    // The window edge is an arbitrary byte offset, so it lands mid-character
    // whenever the head contains any multi-byte text — a comment, an identifier
    // in a non-ASCII script. `.get()` then yielded `None` and the whole head
    // became `""`, so `head_has_word("__global__")` answered `false` for a file
    // whose first ten bytes are `__global__`, and the kernel lost the
    // entry-point exemption that keeps it out of the dead-code report.
    let end = crate::langcalls::scope::floor_char_boundary(source, end).max(start);
    source.get(start..end).unwrap_or_default()
}

/// Whether `head` contains `word` as a whole token rather than as a substring.
///
/// `static` must not be found inside `staticAssert`, and `kernel` must not be
/// found inside `kernelSize`.
pub(super) fn head_has_word(head: &str, word: &str) -> bool {
    head.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
        .any(|token| token == word)
}

/// Whether a C-family declaration carries explicit evidence of an external
/// interface.
///
/// Only markers that *say so* count. `extern "C"` exists so another language can
/// call the symbol, and `dllexport`/`visibility` exist so a shared object can;
/// each is direct evidence that a call site may lie outside the indexed corpus.
/// A bare non-`static` definition is deliberately not evidence: it has external
/// linkage, but so does every ordinary helper in every `.c` file, which is
/// exactly why linkage alone cannot serve as the visibility test.
pub(super) fn c_declaration_is_explicitly_external(node: Node, source: &str) -> bool {
    let head = c_declaration_head(node, source);
    if head.contains("dllexport") || head.contains("visibility") {
        return true;
    }
    // `extern "C" { … }` and `extern "C" int f()` both wrap the declaration in a
    // linkage specification. Stop at the first enclosing body so a declaration
    // merely nested somewhere inside one cannot inherit it.
    let mut ancestor = bounded_parent(node);
    while let Some(parent) = ancestor {
        match parent.kind() {
            "linkage_specification" => return true,
            "function_definition" | "compound_statement" | "translation_unit" => return false,
            _ => ancestor = bounded_parent(parent),
        }
    }
    false
}

/// Visibility of a C-family declaration.
///
/// Anything declared in a header is public API and must never become a
/// dead-code candidate. A definition in an implementation file is not itself an
/// export — the header publishes it — so it is visible only on the explicit
/// evidence above. That puts C on the same footing as Python, where a
/// module-level function is likewise not "exported" and an uncalled one is a
/// candidate.
///
/// This replaces `generic_is_exported`, whose fallback is `!name.starts_with('_')`
/// and therefore answered `true` for 1,393 of the 1,464 C-family symbols on the
/// measurement corpus. Every one of them was exempt, so the C family had no
/// dead-code analysis at all: 1,094 reports, all of them at confidence 0.3
/// "Exported or exempt".
pub(crate) fn c_family_is_exported(node: Node, source: &str, path: &str) -> bool {
    is_c_header_path(path) || c_declaration_is_explicitly_external(node, source)
}

/// Whether `node` is a C/C++/ObjC/CUDA translation-unit-private `static` free
/// function (internal linkage in a non-header implementation file).
///
/// Excludes:
/// - headers (`.h`/`.hh`/`.hpp`/`.hxx`/`.cuh`), where `static` / `static inline`
///   helpers are meant to be called by `#include` sites in other files;
/// - member functions (`owner.is_some()`), because C++ `static` class methods
///   have external linkage;
/// - non-`function_definition` nodes (Objective-C methods, `typedef`, macros,
///   local `static` variables inside function bodies).
pub(crate) fn c_function_has_internal_linkage(
    node: Node,
    source: &str,
    path: &str,
    owner: Option<&str>,
) -> bool {
    if node.kind() != "function_definition" || owner.is_some() || is_c_header_path(path) {
        return false;
    }
    let mut cursor = node.walk();
    let has_static = node.named_children(&mut cursor).any(|child| {
        child.kind() == "storage_class_specifier" && get_node_text(child, source) == "static"
    });
    has_static
}

/// The node a C-family declarator chain ultimately names.
///
/// `function_definition -> function_declarator -> identifier` is the common
/// shape; pointer, reference and parenthesized declarators sit in between for
/// anything returning or holding a pointer.
pub(super) fn c_declarator_name_node(declarator: Node) -> Option<Node> {
    let mut current = declarator;
    for _ in 0..16 {
        match current.kind() {
            "identifier"
            | "field_identifier"
            | "type_identifier"
            | "qualified_identifier"
            | "destructor_name"
            | "operator_name" => return Some(current),
            _ => {
                current = current
                    .child_by_field_name("declarator")
                    .or_else(|| current.named_child(0))?;
            }
        }
    }
    None
}

/// Whether a C-family declarator chain declares a parameter list.
///
/// This is what makes a definition a *function* rather than something the
/// grammar could not parse. The walk follows `declarator` links and the
/// parenthesised/pointer wrappers that sit between, so
/// `int (*handler(int))(char)` still answers yes.
pub(super) fn c_declarator_declares_parameters(declarator: Node) -> bool {
    let mut current = declarator;
    for _ in 0..16 {
        if current.kind() == "function_declarator" {
            return true;
        }
        let Some(next) = current
            .child_by_field_name("declarator")
            .or_else(|| current.named_child(0))
        else {
            return false;
        };
        current = next;
    }
    false
}

/// Splits a C++ qualified name into `(scope segments, final name)`.
///
/// tree-sitter-cpp nests these to the right — `a::b::S::m` is `a::(b::(S::m))`
/// — so collecting every `scope` segment preserves outer namespaces (`["a", "b"]`)
/// alongside the innermost owner (`"S"`).
pub(super) fn split_qualified_identifier_parts(node: Node, source: &str) -> (Vec<String>, String) {
    let mut scopes = Vec::new();
    let mut current = node;
    for _ in 0..16 {
        if current.kind() != "qualified_identifier" {
            break;
        }
        let Some(name) = current.child_by_field_name("name") else {
            break;
        };
        if let Some(scope_node) = current.child_by_field_name("scope") {
            let text = get_node_text(scope_node, source);
            for part in text.split("::") {
                let part = part.trim();
                if !part.is_empty() {
                    scopes.push(part.to_string());
                }
            }
        }
        current = name;
    }
    (scopes, get_node_text(current, source))
}

/// Splits a C++ qualified name into `(innermost scope, final name)`.
pub(super) fn split_qualified_identifier(node: Node, source: &str) -> (Option<String>, String) {
    let (mut scopes, name) = split_qualified_identifier_parts(node, source);
    (scopes.pop(), name)
}

/// Enclosing C++ `namespace` segments (outermost first) plus whether any
/// enclosing `namespace` is anonymous (`namespace { ... }`).
///
/// Single canonical namespace walker shared by symbol identity
/// ([`c_enclosing_namespace`]) and M2/M3 `using` & namespace-scope extraction
/// ([`collect_cpp_usings_and_namespaces`]).
pub(crate) fn c_enclosing_namespace_segments(node: Node, source: &str) -> (Vec<String>, bool) {
    let mut parts: Vec<String> = Vec::new();
    let mut is_anonymous = false;
    let mut ancestor = bounded_parent(node);
    while let Some(parent) = ancestor {
        if parent.kind() == "namespace_definition" {
            let mut local: Vec<String> = match get_child_text(parent, "name", source) {
                Some(raw) if !raw.trim().is_empty() => raw
                    .split("::")
                    .map(|seg| {
                        let trimmed = seg.trim();
                        trimmed.strip_prefix("inline ").unwrap_or(trimmed).trim()
                    })
                    .filter(|seg| !seg.is_empty())
                    .map(str::to_string)
                    .collect(),
                _ => {
                    is_anonymous = true;
                    vec!["anon".to_string()]
                }
            };
            local.reverse();
            parts.extend(local);
        }
        ancestor = bounded_parent(parent);
    }
    parts.reverse();
    (parts, is_anonymous)
}

/// Enclosing C++ `namespace` path joined by `.` (outermost first), keeping
/// qualified names strictly to one `::` separator (`<file>::<ns>.<name>`).
///
/// Handles nested `namespace a { namespace b { ... } }`, C++17 nested
/// `namespace mlx::core { ... }`, and anonymous `namespace { ... }` (`"anon"`).
pub(crate) fn c_enclosing_namespace(node: Node, source: &str) -> Option<String> {
    let (parts, _) = c_enclosing_namespace_segments(node, source);
    (!parts.is_empty()).then(|| parts.join("."))
}

/// Output of [`collect_cpp_usings_and_namespaces`].
#[derive(Default)]
pub(super) struct CppUsingExtraction {
    pub usings: Vec<CppUsingFact>,
    pub namespace_scopes: Vec<CppNamespaceScope>,
    pub diagnostics: Vec<String>,
    pub capped: bool,
}

fn cpp_lexical_scope_span(node: Node, source_len: usize) -> (TextRange, bool) {
    let mut ancestor = bounded_parent(node);
    while let Some(parent) = ancestor {
        match parent.kind() {
            "compound_statement" => {
                return (
                    TextRange {
                        start_byte: parent.start_byte(),
                        end_byte: parent.end_byte(),
                    },
                    false,
                );
            }
            "field_declaration_list" => {
                return (
                    TextRange {
                        start_byte: parent.start_byte(),
                        end_byte: parent.end_byte(),
                    },
                    true,
                );
            }
            "declaration_list" => {
                // `extern "C" { ... }` wraps declarations in a `declaration_list`
                // without introducing a new lexical lookup scope.
                if bounded_parent(parent)
                    .is_some_and(|grand| grand.kind() == "linkage_specification")
                {
                    ancestor = bounded_parent(parent);
                    continue;
                }
                return (
                    TextRange {
                        start_byte: parent.start_byte(),
                        end_byte: parent.end_byte(),
                    },
                    false,
                );
            }
            "translation_unit" => {
                return (
                    TextRange {
                        start_byte: 0,
                        end_byte: source_len,
                    },
                    false,
                );
            }
            _ => ancestor = bounded_parent(parent),
        }
    }
    (
        TextRange {
            start_byte: 0,
            end_byte: source_len,
        },
        false,
    )
}

fn parse_cpp_qualified_path(node: Node, source: &str) -> (bool, Vec<String>) {
    let raw = get_node_text(node, source);
    let leading_global = raw.trim_start().starts_with("::");
    if node.kind() == "qualified_identifier" {
        let (mut scopes, name) = split_qualified_identifier_parts(node, source);
        let name = name.trim().to_string();
        if !name.is_empty() {
            scopes.push(name);
        }
        return (leading_global, scopes);
    }
    let segments = raw
        .split("::")
        .map(|seg| {
            let trimmed = seg.trim();
            trimmed.strip_prefix("inline ").unwrap_or(trimmed).trim()
        })
        .filter(|seg| !seg.is_empty())
        .map(str::to_string)
        .collect();
    (leading_global, segments)
}

/// Collect C++ `using` declarations/directives, `namespace alias = ...`
/// definitions (M2), and `namespace` block spans (M3) in one bounded walk.
pub(super) fn collect_cpp_usings_and_namespaces(root: Node, source: &str) -> CppUsingExtraction {
    let mut out = CppUsingExtraction::default();
    let mut walk_cursor = root.walk();
    let mut stack = vec![root];
    let mut since_check = 0u32;

    while let Some(node) = stack.pop() {
        since_check += 1;
        if since_check >= DEADLINE_CHECK_STRIDE {
            since_check = 0;
            if walk_deadline_passed() {
                break;
            }
        }
        if !in_charged_region(node) {
            match node.kind() {
                "namespace_definition" => {
                    if let Some(body) = node.child_by_field_name("body") {
                        let (path, is_anonymous) = c_enclosing_namespace_segments(body, source);
                        let mut cursor = node.walk();
                        let has_inline_kw =
                            node.children(&mut cursor).any(|c| c.kind() == "inline");
                        let name_has_inline =
                            get_child_text(node, "name", source).is_some_and(|raw| {
                                raw.split("::").any(|s| s.trim().starts_with("inline "))
                            });
                        out.namespace_scopes.push(CppNamespaceScope {
                            span: TextRange {
                                start_byte: body.start_byte(),
                                end_byte: body.end_byte(),
                            },
                            path,
                            is_anonymous,
                            is_inline: has_inline_kw || name_has_inline,
                        });
                    }
                }
                "using_declaration" => {
                    let mut cursor = node.walk();
                    let mut is_directive = false;
                    let mut is_enum = false;
                    let mut target: Option<Node> = None;
                    for child in node.children(&mut cursor) {
                        match child.kind() {
                            "namespace" => is_directive = true,
                            "enum" => is_enum = true,
                            "identifier" | "qualified_identifier" => target = Some(child),
                            _ => {}
                        }
                    }
                    if !is_enum {
                        if let Some(target_node) = target {
                            let (leading_global, target_path) =
                                parse_cpp_qualified_path(target_node, source);
                            if !target_path.is_empty() {
                                let (scope_span, in_class_scope) =
                                    cpp_lexical_scope_span(node, source.len());
                                let (enclosing_namespace, _) =
                                    c_enclosing_namespace_segments(node, source);
                                let (kind, local_name) = if is_directive {
                                    (CppUsingKind::Directive, None)
                                } else {
                                    (CppUsingKind::Declaration, target_path.last().cloned())
                                };
                                out.usings.push(CppUsingFact {
                                    kind,
                                    start_byte: node.start_byte(),
                                    scope_span,
                                    enclosing_namespace,
                                    leading_global,
                                    target_path,
                                    local_name,
                                    in_class_scope,
                                });
                            }
                        }
                    }
                }
                "namespace_alias_definition" => {
                    let name_node = node.child_by_field_name("name");
                    let alias_name = name_node
                        .map(|n| get_node_text(n, source).trim().to_string())
                        .filter(|s| !s.is_empty());
                    let mut cursor = node.walk();
                    let target_node = node.named_children(&mut cursor).find(|child| {
                        name_node.is_none_or(|n| n.id() != child.id())
                            && matches!(
                                child.kind(),
                                "namespace_identifier" | "nested_namespace_specifier"
                            )
                    });
                    if let (Some(alias_name), Some(target_node)) = (alias_name, target_node) {
                        let (leading_global, target_path) =
                            parse_cpp_qualified_path(target_node, source);
                        if !target_path.is_empty() {
                            let (scope_span, in_class_scope) =
                                cpp_lexical_scope_span(node, source.len());
                            let (enclosing_namespace, _) =
                                c_enclosing_namespace_segments(node, source);
                            out.usings.push(CppUsingFact {
                                kind: CppUsingKind::NamespaceAlias,
                                start_byte: node.start_byte(),
                                scope_span,
                                enclosing_namespace,
                                leading_global,
                                target_path,
                                local_name: Some(alias_name),
                                in_class_scope,
                            });
                        }
                    }
                }
                _ => {}
            }
        }
        push_children_reversed(node, &mut walk_cursor, &mut stack);
    }

    out.usings.sort();
    out.usings.dedup();
    if out.usings.len() > MAX_CPP_USINGS_PER_FILE {
        let dropped = out.usings.len() - MAX_CPP_USINGS_PER_FILE;
        out.usings.truncate(MAX_CPP_USINGS_PER_FILE);
        out.capped = true;
        out.diagnostics.push(format!(
            "cpp usings dropped at single-file ceiling: {dropped} entry(s) exceeded {MAX_CPP_USINGS_PER_FILE}"
        ));
    }

    out.namespace_scopes.sort();
    out.namespace_scopes.dedup();
    if out.namespace_scopes.len() > MAX_CPP_NAMESPACE_SCOPES_PER_FILE {
        let dropped = out.namespace_scopes.len() - MAX_CPP_NAMESPACE_SCOPES_PER_FILE;
        out.namespace_scopes
            .truncate(MAX_CPP_NAMESPACE_SCOPES_PER_FILE);
        out.capped = true;
        out.diagnostics.push(format!(
            "cpp namespace scopes dropped at single-file ceiling: {dropped} entry(s) exceeded {MAX_CPP_NAMESPACE_SCOPES_PER_FILE}"
        ));
    }

    out
}

fn join_dotted(outer: Option<String>, inner: Option<String>) -> Option<String> {
    match (
        outer.filter(|s| !s.is_empty()),
        inner.filter(|s| !s.is_empty()),
    ) {
        (Some(a), Some(b)) => Some(format!("{a}.{b}")),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

/// Leading `-` (instance) or `+` (class) sigil on an Objective-C
/// `method_definition`.
pub(super) fn objc_method_sigil(node: Node, source: &str) -> &'static str {
    if let Some(first) = node.child(0) {
        match first.kind() {
            "+" => return "+",
            "-" => return "-",
            _ => {}
        }
    }
    if get_node_text(node, source).trim_start().starts_with('+') {
        "+"
    } else {
        "-"
    }
}

/// Category name of an Objective-C `@interface Foo (Cat)` /
/// `@implementation Foo (Cat)`, if present.
pub(super) fn objc_category_name(node: Node, source: &str) -> Option<String> {
    get_child_text(node, "category", source).filter(|cat| !cat.is_empty())
}

/// The full Objective-C selector a method definition declares: `run`, `setX:`,
/// `a:b:`.
///
/// The whole selector, not its first part, is the method's identity — `-a:b:`
/// and `-a:c:` are different methods. The call site is built by the matching
/// rule in `objc_message_selector`, so definition and call join.
pub(super) fn objc_selector(node: Node, source: &str) -> Option<String> {
    let mut cursor = node.walk();
    let children: Vec<Node> = node.named_children(&mut cursor).collect();
    let mut selector = String::new();
    for (index, child) in children.iter().enumerate() {
        if child.kind() != "identifier" {
            continue;
        }
        let text = get_node_text(*child, source);
        if text.is_empty() {
            continue;
        }
        selector.push_str(&text);
        if children
            .get(index + 1)
            .is_some_and(|next| next.kind() == "method_parameter")
        {
            selector.push(':');
        }
    }
    (!selector.is_empty()).then_some(selector)
}

/// The selector a `message_expression` sends: `[self run]` is `run`,
/// `[self a:1 b:2]` is `a:b:`.
///
/// tree-sitter-objc gives a keyword message one `method` field *per* selector
/// part, so `child_by_field_name` sees only the first and would report `a:b:`
/// as `a` — an identity that no two-part method carries.
pub(super) fn objc_message_selector(node: Node, source: &str) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut argument_count = 0usize;
    let mut cursor = node.walk();
    if cursor.goto_first_child() {
        loop {
            let field = cursor.field_name();
            let child = cursor.node();
            match field {
                Some("method") => parts.push(get_node_text(child, source)),
                Some("receiver") => {}
                _ => {
                    // Anything else named, once a selector part has been seen,
                    // is an argument to it.
                    if child.is_named() && !parts.is_empty() {
                        argument_count += 1;
                    }
                }
            }
            if !cursor.goto_next_sibling() {
                break;
            }
        }
    }
    if parts.is_empty() || parts.iter().any(String::is_empty) {
        return None;
    }
    Some(if argument_count == 0 {
        parts.concat()
    } else {
        parts
            .iter()
            .map(|part| format!("{part}:"))
            .collect::<String>()
    })
}

/// Name of an Objective-C `@interface`/`@implementation` container.
///
/// tree-sitter-objc puts the class name in an unnamed `identifier` child rather
/// than in a `name` field, so the generic `name`-field lookup finds nothing.
pub(super) fn objc_container_name(node: Node, source: &str) -> Option<String> {
    get_child_text(node, "name", source)
        .filter(|name| !name.is_empty())
        .or_else(|| {
            let mut cursor = node.walk();
            let found = node
                .named_children(&mut cursor)
                .find(|child| child.kind() == "identifier")
                .map(|child| get_node_text(child, source))
                .filter(|name| !name.is_empty());
            found
        })
}

/// Whether this Objective-C `@interface` is also implemented in the same file.
///
/// `@interface Foo` and `@implementation Foo` are two halves of one class, so
/// emitting a symbol for each puts two nodes carrying one qualified name into
/// the graph — the duplicate-identity defect SC14 tracks, and a broken join key.
/// The implementation wins because it is the definition; a header carrying only
/// the `@interface` still yields the class, and a `.h`/`.m` pair are different
/// files whose qualified names never collided in the first place.
pub(super) fn objc_interface_is_implemented_here(node: Node, source: &str) -> bool {
    let implementation_kind = match node.kind() {
        "class_interface" => "class_implementation",
        "category_interface" => "category_implementation",
        _ => return false,
    };
    let Some(name) = objc_container_name(node, source) else {
        return false;
    };
    let category = objc_category_name(node, source);
    let mut root = node;
    while let Some(parent) = bounded_parent(root) {
        root = parent;
    }
    let mut cursor = root.walk();
    let found = root.named_children(&mut cursor).any(|sibling| {
        sibling.kind() == implementation_kind
            && objc_container_name(sibling, source).as_deref() == Some(name.as_str())
            && objc_category_name(sibling, source) == category
    });
    found
}

/// Whether `node` is the name of a C-family type specifier that has no body,
/// i.e. a *use* of an already-declared type rather than a declaration of one.
///
/// C spells `struct chunk *prev` and `struct chunk { … }` with the same node
/// kind and the same `name` field; only the definition carries a body.
pub(super) fn is_bodyless_type_specifier_name(node: Node) -> bool {
    let Some(parent) = bounded_parent(node) else {
        return false;
    };
    matches!(
        parent.kind(),
        "struct_specifier" | "union_specifier" | "enum_specifier" | "class_specifier"
    ) && parent.child_by_field_name("body").is_none()
        && parent
            .child_by_field_name("name")
            .is_some_and(|name| name.id() == node.id())
}

/// Whether `node` is the identifier an Objective-C declaration names itself
/// with.
///
/// Objective-C hangs both a container's name and a method's selector parts off
/// *unnamed* `identifier` children, so none of them is reachable through the
/// `name`-field tests in `is_defining_name` and every declaration read as a
/// reference to itself — the same shape as the C-family declarator defect, in
/// the one C-family grammar that does not use declarators.
///
/// A superclass or an adopted protocol is deliberately still a reference: only
/// the container's *first* identifier is its own name.
pub(super) fn is_objc_declaring_identifier(node: Node) -> bool {
    if node.kind() != "identifier" {
        return false;
    }
    let Some(parent) = bounded_parent(node) else {
        return false;
    };
    match parent.kind() {
        "class_interface"
        | "class_implementation"
        | "category_interface"
        | "category_implementation"
        | "protocol_declaration" => {
            let mut cursor = parent.walk();
            let first = parent
                .named_children(&mut cursor)
                .find(|child| child.kind() == "identifier")
                .map(|child| child.id());
            first == Some(node.id())
        }
        // Go also spells a method `method_declaration` and JavaScript spells one
        // `method_definition`, but both name it in a `name` field. Requiring the
        // field to be absent keeps this rule to the grammar that has no other
        // way of naming a method.
        "method_definition" | "method_declaration" => parent.child_by_field_name("name").is_none(),
        _ => false,
    }
}

/// Whether `node` is a C-family `function_definition` is really a function-like macro
/// invocation that happens to be followed by a brace-enclosed block.
///
/// `PYBIND11_MODULE(NAME, m) { … }`, `TORCH_LIBRARY(ops, m) { … }` and
/// `CMARK_DEFINE_LOCK(arena)` are macros, but each has a function's *shape*, and
/// the grammar runs no preprocessor, so each is reported as a
/// `function_definition`. The discriminator is the return type: a C or C++
/// function definition carries one, and the only definitions that legitimately
/// do not are constructors, destructors and conversion operators, which either
/// name their type in a qualified declarator or sit inside a class body.
///
/// Suppressed here, in the single canonical owner of C-family identity, rather
/// than at the symbol emitter: a macro that stops being a symbol must also stop
/// being a *call scope*, or the calls inside its block would name a source
/// symbol no node carries — the orphaned-edge failure of SC9/SC10. Attributing
/// them to the file is what the code did before any of this and is truthful.
///
/// Accepted cost: a K&R-era definition relying on implicit `int` is suppressed
/// too. That errs toward omitting a symbol rather than toward inventing one,
/// which is the safe direction for dead-code reporting.
pub(super) fn is_c_macro_invocation(node: Node) -> bool {
    if node.kind() != "function_definition" || node.child_by_field_name("type").is_some() {
        return false;
    }
    let Some(name_node) = node
        .child_by_field_name("declarator")
        .and_then(c_declarator_name_node)
    else {
        return false;
    };
    if name_node.kind() != "identifier" {
        return false;
    }
    // An in-class constructor is a bare `identifier` with no return type too, so
    // anything inside a type body is left alone.
    !matches!(
        bounded_parent(node).map(|parent| parent.kind()),
        Some("field_declaration_list")
    )
}

/// Nearest enclosing Objective-C class container.
pub(super) fn objc_enclosing_container(node: Node, source: &str) -> Option<String> {
    let mut ancestor = bounded_parent(node);
    while let Some(parent) = ancestor {
        if matches!(
            parent.kind(),
            "class_implementation"
                | "class_interface"
                | "category_implementation"
                | "category_interface"
        ) {
            return objc_container_name(parent, source);
        }
        ancestor = bounded_parent(parent);
    }
    None
}

/// Full enclosing C-family type chain (`Outer.W`) whose body contains `node`.
///
/// Stops at Objective-C containers (so C functions between `@implementation`
/// and `@end` stay free functions), at function bodies, and at C++
/// `namespace_definition` (namespaces are carried separately by
/// [`c_enclosing_namespace`]).
pub(crate) fn c_enclosing_type(node: Node, source: &str) -> Option<String> {
    let mut types = Vec::new();
    let mut ancestor = bounded_parent(node);
    while let Some(parent) = ancestor {
        match parent.kind() {
            "struct_specifier" | "class_specifier" | "union_specifier" => {
                if let Some(name) =
                    get_child_text(parent, "name", source).filter(|name| !name.is_empty())
                {
                    types.push(name);
                }
                ancestor = bounded_parent(parent);
            }
            // C syntax written between `@implementation` and `@end` is a C
            // function: it belongs to no class and C code can call it by its
            // bare name. Only a `method_definition` is a member of the
            // container, and that arm reads `objc_enclosing_container`, not
            // this walk.
            "class_implementation"
            | "class_interface"
            | "category_implementation"
            | "category_interface"
            | "function_definition"
            | "compound_statement"
            | "namespace_definition" => break,
            _ => ancestor = bounded_parent(parent),
        }
    }
    if types.is_empty() {
        return None;
    }
    types.reverse();
    Some(types.join("."))
}

/// Declarator names of a C/C++/ObjC `type_definition` (`typedef ...;`),
/// skipping a plain (non-pointer/non-array/non-function) declarator whose name
/// matches the `struct`/`union`/`enum`/`class` tag it wraps — both inline
/// (`typedef struct X { ... } X;`) and forward/separate
/// (`typedef struct X X;`, `struct X { ... }; typedef struct X X;`).
///
/// In C, `typedef struct X X;` only lifts tag `struct X` into the ordinary
/// identifier namespace; the actual definition is `struct X { ... };` (either
/// in the same header or an internal header like `lib/mime.h`). Emitting a
/// second `Struct` node for the self-typedef creates duplicate symbols that
/// break `UniqueGlobal` resolution on `Type` references.
pub(super) fn c_typedef_declarator_names(node: Node, source: &str) -> Vec<String> {
    let tag_name = node
        .child_by_field_name("type")
        .filter(|ty| {
            matches!(
                ty.kind(),
                "struct_specifier" | "union_specifier" | "enum_specifier" | "class_specifier"
            )
        })
        .and_then(|ty| get_child_text(ty, "name", source))
        .filter(|name| !name.is_empty());

    let mut names = Vec::new();
    let mut cursor = node.walk();
    for declarator in node.children_by_field_name("declarator", &mut cursor) {
        let Some(name_node) = c_declarator_name_node(declarator) else {
            continue;
        };
        let name = get_node_text(name_node, source);
        if name.is_empty() {
            continue;
        }
        let is_plain_declarator = matches!(declarator.kind(), "type_identifier" | "identifier");
        if is_plain_declarator && tag_name.as_deref() == Some(name.as_str()) {
            continue;
        }
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// Whether `node` sits inside a C-family attribute.
///
/// `__attribute__((visibility("default")))` parses its contents as a real
/// `call_expression`, so without this guard every such attribute would emit a
/// call to `visibility` — a callee that can never resolve and that names
/// nothing in the program.
pub(super) fn is_inside_c_attribute(node: Node) -> bool {
    let mut ancestor = bounded_parent(node);
    for _ in 0..16 {
        let Some(parent) = ancestor else {
            return false;
        };
        if matches!(
            parent.kind(),
            "attribute_specifier"
                | "attribute_declaration"
                | "attribute"
                | "ms_declspec_modifier"
                | "alignas_qualifier"
        ) {
            return true;
        }
        ancestor = bounded_parent(parent);
    }
    false
}

/// `(kind, owner, name)` for a C-family declaration node.
///
/// Diverges from `generic_declaration` in exactly the places where the C family
/// does: functions take their identity from `c_callable_identity`, Objective-C
/// containers name themselves in an unnamed child, and a bare prototype is not a
/// declaration this graph records.
pub(crate) fn c_family_declaration(
    node: Node,
    source: &str,
) -> Option<crate::langdecl::Declaration> {
    match node.kind() {
        "class_implementation"
        | "class_interface"
        | "category_implementation"
        | "category_interface" => {
            if objc_interface_is_implemented_here(node, source) {
                return None;
            }
            let class_name = objc_container_name(node, source)?;
            let decl = crate::langdecl::Declaration::new(SymbolKind::Class, None, &class_name)?;
            if let Some(cat) = objc_category_name(node, source) {
                Some(decl.with_qualified_leaf(format!("{class_name}({cat})")))
            } else {
                Some(decl)
            }
        }
        "method_definition" => {
            // Objective-C. The JS grammar reuses this node kind but puts the
            // name in a `name` field, so a JS method never reaches the selector
            // rule.
            if node.child_by_field_name("name").is_some() {
                return None;
            }
            let selector = objc_selector(node, source)?;
            let sigil = objc_method_sigil(node, source);
            let owner = objc_enclosing_container(node, source);
            crate::langdecl::Declaration::new(SymbolKind::Function, owner, &selector)
                .map(|decl| decl.with_qualified_leaf(format!("{sigil}{selector}")))
        }
        "function_definition" => {
            if is_c_macro_invocation(node) {
                return None;
            }
            let declarator = node.child_by_field_name("declarator")?;
            // A function definition declares parameters. Anything else that a
            // C-family grammar reports as a `function_definition` is a
            // construct it could not parse (e.g. `namespace at { ... }` or
            // `struct TORCH_API Foo { ... }` in tree-sitter-c).
            if !c_declarator_declares_parameters(declarator) {
                return None;
            }
            let name_node = c_declarator_name_node(declarator)?;
            let lexical_ns = c_enclosing_namespace(node, source);
            let (namespace, owner, name) = if name_node.kind() == "qualified_identifier" {
                let (mut scopes, name) = split_qualified_identifier_parts(name_node, source);
                let owner = scopes.pop();
                let qual_ns = (!scopes.is_empty()).then(|| scopes.join("."));
                (join_dotted(lexical_ns, qual_ns), owner, name)
            } else {
                (
                    lexical_ns,
                    c_enclosing_type(node, source),
                    get_node_text(name_node, source),
                )
            };
            crate::langdecl::Declaration::new(SymbolKind::Function, owner, name)
                .map(|decl| decl.with_namespace(namespace))
        }
        // A function-like macro is a callable in C, and SC31 made that
        // observable: once C-family calls are extracted, `ACTIONS(1)` is
        // recorded as a call, and with no symbol behind the `#define` the graph
        // holds a call whose target it never emitted. On this repository that
        // asymmetry alone put 13,630 rows into the defect tier — 7,372 of them
        // `ACTIONS` inside one generated `parser.c` table — which is precisely
        // the drowning-out that SC18 and SC30 exist to prevent.
        //
        // Only the *function-like* form. `preproc_def` (`#define MAX 10`) is a
        // constant: it carries no `parameters`, it is never the callee of a
        // call, and emitting it would add a node per object-like macro for no
        // resolution benefit. Recording the call while refusing the definition
        // is the asymmetry being fixed here, so the test pins both directions.
        "preproc_function_def" => {
            let name = get_child_text(node, "name", source)?;
            if name.is_empty() || node.child_by_field_name("parameters").is_none() {
                return None;
            }
            crate::langdecl::Declaration::new(SymbolKind::Function, None, name)
        }
        // A prototype declares; it does not define. Emitting it alongside the
        // definition would put two nodes carrying one name into the graph, and
        // an ambiguous resolution downgrades every call to that name to the
        // speculative tier — which `analyze_liveness` reports as
        // `only_ambiguous_callers` rather than as a resolved call. The header
        // stays the visibility evidence (`c_family_is_exported`) without
        // becoming a second symbol.
        //
        // This is also what the code already did, by accident:
        // `generic_declaration_name` looks one level too deep for a declarator
        // that is a bare identifier and returned `None` for every prototype.
        // Making it explicit keeps the new identity rule from silently
        // reversing it.
        "function_declarator" => None,
        // `typedef ... Alias;` in C / C++ / Objective-C. Multi-declarator
        // typedefs (`typedef int A, *B;`) emit their first name here and any
        // additional declarators through `c_family_extra_declarations`.
        "type_definition" => {
            let mut names = c_typedef_declarator_names(node, source);
            if names.is_empty() {
                return None;
            }
            let first = names.remove(0);
            crate::langdecl::Declaration::new(
                SymbolKind::Struct,
                c_enclosing_type(node, source),
                first,
            )
            .map(|decl| decl.with_namespace(c_enclosing_namespace(node, source)))
        }
        // C++ type alias: `using Alias = Type;` (including inside
        // `template_declaration`, `namespace_definition`, and class bodies).
        // Disjoint from `using_declaration` (`using a::b;`) and
        // `using_directive` (`using namespace std;`).
        "alias_declaration" => {
            let name = get_child_text(node, "name", source).filter(|n| !n.is_empty())?;
            crate::langdecl::Declaration::new(
                SymbolKind::Struct,
                c_enclosing_type(node, source),
                name,
            )
            .map(|decl| decl.with_namespace(c_enclosing_namespace(node, source)))
        }
        // `struct arena_chunk *prev` is a *use* of a type, not a declaration of
        // one, and C spells the use with the same node kind as the definition —
        // the difference is that only a definition has a `body`.
        //
        // Without this every mention of an elaborated type emitted another
        // symbol carrying that type's name: `arena.c` alone produced eight
        // `arena_chunk` nodes for one struct. Duplicate qualified names are a
        // broken join key (SC14), and with C-family visibility now meaningful
        // each copy also became its own dead-code candidate.
        "struct_specifier" | "union_specifier" | "enum_specifier" | "class_specifier" => {
            node.child_by_field_name("body")?;
            let kind = generic_symbol_kind(node.kind())?;
            let name = generic_declaration_name(node, source).filter(|name| !name.is_empty())?;
            crate::langdecl::Declaration::new(kind, c_enclosing_type(node, source), name)
                .map(|decl| decl.with_namespace(c_enclosing_namespace(node, source)))
        }
        _ => {
            let kind = generic_symbol_kind(node.kind())?;
            let name = generic_declaration_name(node, source).filter(|name| !name.is_empty())?;
            crate::langdecl::Declaration::new(kind, c_enclosing_type(node, source), name)
                .map(|decl| decl.with_namespace(c_enclosing_namespace(node, source)))
        }
    }
}

/// Additional declarations emitted by a single C-family AST node beyond its
/// primary [`c_family_declaration`] (multi-declarator `typedef int A, *B;`).
pub(crate) fn c_family_extra_declarations(
    node: Node,
    source: &str,
) -> Vec<crate::langdecl::Declaration> {
    if node.kind() != "type_definition" {
        return Vec::new();
    }
    let names = c_typedef_declarator_names(node, source);
    if names.len() <= 1 {
        return Vec::new();
    }
    let owner = c_enclosing_type(node, source);
    let ns = c_enclosing_namespace(node, source);
    names
        .into_iter()
        .skip(1)
        .filter_map(|name| {
            crate::langdecl::Declaration::new(SymbolKind::Struct, owner.clone(), name)
                .map(|decl| decl.with_namespace(ns.clone()))
        })
        .collect()
}

/// Collect `(qualified_name, span)` of every C/C++/ObjC/CUDA translation-unit-private
/// `static` free function in `root`.
pub(super) fn collect_c_tu_private_statics(
    root: Node,
    source: &str,
    path: &str,
    file_symbol_name: &str,
) -> Vec<(String, Span)> {
    if is_c_header_path(path) {
        return Vec::new();
    }
    let mut found = Vec::new();
    let mut cursor = root.walk();
    let mut stack = vec![root];
    let mut since_check = 0u32;
    while let Some(node) = stack.pop() {
        since_check += 1;
        if since_check >= DEADLINE_CHECK_STRIDE {
            since_check = 0;
            if walk_deadline_passed() {
                break;
            }
        }
        if node.kind() == "function_definition" && !in_charged_region(node) {
            if let Some(decl) = c_family_declaration(node, source) {
                if c_function_has_internal_linkage(node, source, path, decl.owner.as_deref()) {
                    found.push((decl.qualified(file_symbol_name), node_span(node)));
                }
            }
        }
        push_children_reversed(node, &mut cursor, &mut stack);
    }
    found
}

/// Deduplicate same-file C-family type symbols sharing an exact `qualified_name`
/// where a `typedef` (`type_definition`) coexists with a `struct`/`union`/
/// `enum`/`class` definition (keeping the definition and dropping the duplicate
/// `typedef` twin while preserving `is_exported`).
pub(super) fn dedup_c_family_typedef_twins(extraction: &mut Extraction, source: &str) {
    let is_type_sym = |kind: SymbolKind| {
        matches!(
            kind,
            SymbolKind::Struct | SymbolKind::Class | SymbolKind::Enum | SymbolKind::Interface
        )
    };
    let is_typedef_sym = |sym: &ExtractedSymbol| {
        source
            .get(sym.span.start_byte..sym.span.end_byte.min(sym.span.start_byte + 32))
            .unwrap_or("")
            .trim_start()
            .starts_with("typedef")
    };
    let mut non_typedef_type_ids: HashSet<String> = HashSet::new();
    for sym in &extraction.symbols {
        if is_type_sym(sym.kind) && !is_typedef_sym(sym) {
            non_typedef_type_ids.insert(sym.qualified_name.clone());
        }
    }
    if non_typedef_type_ids.is_empty() {
        return;
    }
    let mut promoted_exported: HashSet<String> = HashSet::new();
    extraction.symbols.retain(|sym| {
        if is_type_sym(sym.kind)
            && is_typedef_sym(sym)
            && non_typedef_type_ids.contains(&sym.qualified_name)
        {
            if sym.is_exported {
                promoted_exported.insert(sym.qualified_name.clone());
            }
            return false;
        }
        true
    });
    if !promoted_exported.is_empty() {
        for sym in &mut extraction.symbols {
            if is_type_sym(sym.kind) && promoted_exported.contains(&sym.qualified_name) {
                sym.is_exported = true;
            }
        }
    }
}

/// Disambiguate C-family type-vs-callable qualified-name collisions in place
/// (e.g. `struct X { ... }; int X() {}` in one C file).
///
/// Leaves all non-colliding IDs untouched. When a type (`Struct`/`Class`/`Enum`)
/// and a callable (`Function`/`Method`) share `file::X` (or `file::ns.X`), the
/// type is renamed with a dot-prefix (`file::struct.X`, `file::union.X`,
/// `file::enum.X`, `file::typedef.X`, `file::class.X`) so `tail.rsplit('.').next()`
/// still yields `"X"`, and references/wiring/children inside the type's span are
/// retargeted to match.
pub(super) fn settle_c_family_type_collisions(extraction: &mut Extraction, source: &str) {
    let callable_ids: HashSet<String> = extraction
        .symbols
        .iter()
        .filter(|sym| matches!(sym.kind, SymbolKind::Function | SymbolKind::Method))
        .map(|sym| sym.qualified_name.clone())
        .collect();
    if callable_ids.is_empty() {
        return;
    }
    let mut taken: HashSet<String> = extraction
        .symbols
        .iter()
        .map(|sym| sym.qualified_name.clone())
        .collect();
    // Conditional-compilation siblings (`#if` / `#elif` / `#else` copies of the
    // same `(old_qname, kind_tag)`) must all move to the same disambiguated name
    // so `split_cfg_copies` splits them into canonical `typedef.X` + `typedef.X@<byte>`
    // copies rather than leaving copies #2..N colliding with the callable.
    let mut claimed_groups: HashMap<(String, &'static str), String> = HashMap::new();

    struct TypeRename {
        old: String,
        new_name: String,
        start: usize,
        end: usize,
        index: usize,
    }

    let mut renames = Vec::new();
    for (index, sym) in extraction.symbols.iter().enumerate() {
        if !matches!(
            sym.kind,
            SymbolKind::Struct | SymbolKind::Class | SymbolKind::Enum | SymbolKind::Interface
        ) {
            continue;
        }
        if !callable_ids.contains(&sym.qualified_name) {
            continue;
        }
        let snippet = source
            .get(sym.span.start_byte..sym.span.end_byte.min(sym.span.start_byte + 32))
            .unwrap_or("")
            .trim_start();
        let kind_tag = if snippet.starts_with("typedef") {
            "typedef"
        } else if snippet.starts_with("union") {
            "union"
        } else if sym.kind == SymbolKind::Enum {
            "enum"
        } else if sym.kind == SymbolKind::Class {
            "class"
        } else {
            "struct"
        };
        let Some((file_part, tail)) = sym.qualified_name.split_once("::") else {
            continue;
        };
        let candidate = match tail.rsplit_once('.') {
            Some((prefix, leaf)) => format!("{file_part}::{prefix}.{kind_tag}.{leaf}"),
            None => format!("{file_part}::{kind_tag}.{tail}"),
        };
        let group_key = (sym.qualified_name.clone(), kind_tag);
        let allowed = if claimed_groups.get(&group_key) == Some(&candidate) {
            true
        } else if taken.insert(candidate.clone()) {
            claimed_groups.insert(group_key, candidate.clone());
            true
        } else {
            false
        };
        if allowed {
            renames.push(TypeRename {
                old: sym.qualified_name.clone(),
                new_name: candidate,
                start: sym.span.start_byte,
                end: sym.span.end_byte,
                index,
            });
        }
    }
    if renames.is_empty() {
        return;
    }
    for rename in &renames {
        extraction.symbols[rename.index]
            .qualified_name
            .clone_from(&rename.new_name);
    }
    for sym in &mut extraction.symbols {
        if let Some(parent) = sym.parent_symbol.as_mut() {
            if let Some(rename) = renames.iter().find(|r| {
                *parent == r.old && r.start <= sym.span.start_byte && sym.span.end_byte <= r.end
            }) {
                parent.clone_from(&rename.new_name);
            }
        }
    }
    for reference in &mut extraction.references {
        if let Some(enclosing) = reference.enclosing_symbol.as_mut() {
            if let Some(rename) = renames.iter().find(|r| {
                *enclosing == r.old
                    && r.start <= reference.span.start_byte
                    && reference.span.end_byte <= r.end
            }) {
                enclosing.clone_from(&rename.new_name);
            }
        }
    }
}

/// Why a C-family function is reached without an observable call site.
///
/// Each is evidence from the declaration itself, never a guess from the name
/// alone: `main` is the program entry point the C standard names, a CUDA
/// `__global__` function is launched from host code by name, and an
/// Objective-C method is reachable through the runtime's selector dispatch —
/// delegates, target/action and protocol conformance all invoke methods that no
/// call expression in the corpus mentions. Metal's shader qualifiers are handled
/// by `metal_shader_entry_reason_of`, which already owns that rule.
pub(crate) fn c_family_entry_point_reason(
    node: Node,
    source: &str,
    path: &str,
    name: &str,
) -> Option<&'static str> {
    if node.kind() == "method_definition" {
        return Some("Objective-C method reachable by runtime selector dispatch");
    }
    if name == "main" && !is_c_header_path(path) {
        return Some("Program entry point");
    }
    // libFuzzer defines these two names as the harness's entry points and calls
    // them by name from its own driver, exactly as the C standard defines
    // `main`. Neither is ever called from the corpus that declares it.
    if matches!(name, "LLVMFuzzerTestOneInput" | "LLVMFuzzerInitialize") {
        return Some("libFuzzer harness entry point");
    }
    if head_has_word(c_declaration_head(node, source), "__global__") {
        return Some("CUDA kernel launched by name from host code");
    }
    None
}

/// The interface a C-family header publishes.
///
/// A prototype in a header is precisely an export declaration: it says this
/// unit's interface contains this name, and it is the only place C, C++ and
/// Objective-C state that. `analyze_liveness` joins these against definitions in
/// implementation files, which is the cross-file half of C-family visibility —
/// the same split SC6a used for Go interfaces, where extraction records the
/// per-file evidence and analysis performs the join because only it holds every
/// file at once.
///
/// Recorded as an *export* rather than as a symbol deliberately. A prototype and
/// its definition are one function, so emitting a symbol for each would put two
/// nodes carrying one name into the graph and make every call to that name
/// resolve ambiguously — measured on this corpus as the difference between one
/// `cmark_node` node and nine, where the nine made 841 real type references
/// unresolvable. `Extraction::exports` feeds no edge and no symbol index, so
/// this adds evidence without adding graph.
pub(super) fn extract_c_header_export(
    node: Node,
    source: &str,
    path: &str,
    exports: &mut Vec<ExtractedExport>,
) {
    if !is_c_header_path(path) {
        return;
    }
    let exported_name = match node.kind() {
        // C and C++: `int yaml_emitter_delete(yaml_emitter_t *emitter);`
        "function_declarator" => {
            // A definition's own declarator is not a declaration of an
            // interface; the definition is already the symbol.
            if bounded_parent(node).is_some_and(|parent| parent.kind() == "function_definition") {
                return;
            }
            let Some(name_node) = c_declarator_name_node(node) else {
                return;
            };
            if name_node.kind() == "qualified_identifier" {
                split_qualified_identifier(name_node, source).1
            } else {
                get_node_text(name_node, source)
            }
        }
        // Objective-C: a method spec inside `@interface`/`@protocol`.
        "method_declaration" => match objc_selector(node, source) {
            Some(selector) => selector,
            None => return,
        },
        _ => return,
    };
    if exported_name.is_empty() {
        return;
    }
    exports.push(ExtractedExport {
        exported_name,
        local_name: None,
        module_specifier: None,
        span: node_span(node),
    });
}

/// Calls made by C, C++, Objective-C, CUDA and Metal code.
///
/// The C family reached `extract_node`'s generic arm, which emits declarations
/// and nothing else, so **not one C-family call was extracted** — measured as 0
/// `Calls` edges across 183 real C-family files and 9,082 C++ headers. Every
/// consumer that reads the call graph (`impact`, `trace`, dead code, the PDG)
/// was answering for the whole family from nothing.
///
/// The shapes are taken from each grammar's own parse tree rather than assumed:
/// a plain call, a call through a function pointer and a CUDA `<<<…>>>` launch
/// are all `call_expression` with a `function` field, so they need no separate
/// handling, while `new` and Objective-C messages are distinct node kinds.
pub(super) fn extract_c_family_call(
    lang: &str,
    node: Node,
    source: &str,
    file_symbol_name: &str,
    calls: &mut Vec<ExtractedCall>,
    references: &mut Vec<ExtractedReference>,
) {
    if is_inside_c_attribute(node) {
        return;
    }
    if matches!(node.kind(), "preproc_function_def" | "preproc_def") {
        extract_c_macro_body_calls(lang, node, source, file_symbol_name, calls, references);
        return;
    }
    if node.kind() == "declaration" {
        extract_c_stack_constructors(node, source, file_symbol_name, calls, references);
        return;
    }
    let span = node_span(node);
    let (callee_name, receiver_expr, target, reference_kind) = match node.kind() {
        "call_expression" => {
            let Some(function) = node.child_by_field_name("function") else {
                return;
            };
            if is_anonymous_callable(function.kind()) {
                return;
            }
            let Some((callee, receiver)) = split_call_target(function, source) else {
                return;
            };
            (callee, receiver, function, ReferenceKind::Call)
        }
        // `new S(…)` constructs `S`. Fail closed on `new int[10]`: a predeclared
        // type names no user symbol, so recording it would manufacture a callee
        // that can never resolve — the rule SC17 established for Go composite
        // literals.
        "new_expression" => {
            let Some(type_node) = node.child_by_field_name("type") else {
                return;
            };
            if type_node.kind() == "primitive_type" {
                return;
            }
            let Some((callee, receiver)) = split_call_target(type_node, source) else {
                return;
            };
            (callee, receiver, type_node, ReferenceKind::Constructor)
        }
        // C++ brace temporary (`Service{1}`, `auto s = Service{1}`,
        // `return Service{1}`) and C compound literal (`(struct S){1}`).
        // Refuse primitives, `auto`, anonymous aggregates, arrays, and pointers.
        "compound_literal_expression" => {
            let Some(raw_type) = node.child_by_field_name("type") else {
                return;
            };
            let type_node = if raw_type.kind() == "type_descriptor" {
                if raw_type.child_by_field_name("declarator").is_some() {
                    return;
                }
                let Some(inner) = raw_type.child_by_field_name("type") else {
                    return;
                };
                inner
            } else {
                raw_type
            };
            if crate::langfields::c_type_is_refused(type_node, source) {
                return;
            }
            let Some((callee, receiver)) = split_call_target(type_node, source) else {
                return;
            };
            (callee, receiver, type_node, ReferenceKind::Constructor)
        }
        "message_expression" => {
            let Some(selector) = objc_message_selector(node, source) else {
                return;
            };
            let receiver = node
                .child_by_field_name("receiver")
                .map(|receiver| get_node_text(receiver, source))
                .filter(|text| is_user_ident(text));
            (selector, receiver, node, ReferenceKind::Call)
        }
        _ => return,
    };
    if callee_name.is_empty() || !is_user_ident(&callee_name.replace(':', "")) {
        return;
    }
    let mut reference = extracted_reference(
        target,
        source,
        file_symbol_name,
        callee_name.clone(),
        reference_kind,
        assignment_binding(node, source),
    );
    if reference.receiver_expr.is_none() {
        reference.receiver_expr = receiver_expr.clone();
    }
    references.push(reference);
    calls.push(ExtractedCall {
        caller_symbol: enclosing_callable_qualified(node, source, file_symbol_name),
        callee_name,
        receiver_expr,
        receiver_chain: None,
        receiver_kind: None,
        receiver_dom_type: None,
        span,
    });
}

/// Emit `ReferenceKind::Constructor` and `ExtractedCall` for C++ stack direct
/// and brace initializers (`Service s(1)`, `Service s{1}`, `ns::Service s{1}`).
///
/// Refuses primitive types, `auto`, anonymous aggregates (via
/// `c_type_is_refused`), arrays (`array_declarator`), function prototypes
/// (`function_declarator`), pointers/references, and copy-initializations from
/// calls or brace temporaries (`Service s = Service{1}`, `Service s = make()`).
fn extract_c_stack_constructors(
    node: Node,
    source: &str,
    file_symbol_name: &str,
    calls: &mut Vec<ExtractedCall>,
    references: &mut Vec<ExtractedReference>,
) {
    let Some(type_node) = node.child_by_field_name("type") else {
        return;
    };
    if crate::langfields::c_type_is_refused(type_node, source) {
        return;
    }
    let Some((callee_name, receiver_expr)) = split_call_target(type_node, source) else {
        return;
    };
    if callee_name.is_empty() || !is_user_ident(&callee_name.replace(':', "")) {
        return;
    }
    let caller_symbol = enclosing_callable_qualified(node, source, file_symbol_name);
    let mut cursor = node.walk();
    for decl in node.children_by_field_name("declarator", &mut cursor) {
        if decl.kind() != "init_declarator" {
            continue;
        }
        let Some(inner_decl) = decl.child_by_field_name("declarator") else {
            continue;
        };
        if inner_decl.kind() != "identifier" {
            continue;
        }
        let Some(value) = decl.child_by_field_name("value") else {
            continue;
        };
        if !matches!(value.kind(), "argument_list" | "initializer_list") {
            continue;
        }
        let var_name = get_node_text(inner_decl, source);
        let assigned = (!var_name.is_empty()).then_some(var_name);
        let mut reference = extracted_reference(
            type_node,
            source,
            file_symbol_name,
            callee_name.clone(),
            ReferenceKind::Constructor,
            assigned,
        );
        if reference.receiver_expr.is_none() {
            reference.receiver_expr = receiver_expr.clone();
        }
        references.push(reference);
        calls.push(ExtractedCall {
            caller_symbol: caller_symbol.clone(),
            callee_name: callee_name.clone(),
            receiver_expr: receiver_expr.clone(),
            receiver_chain: None,
            receiver_kind: None,
            receiver_dom_type: None,
            span: node_span(decl),
        });
    }
}

/// Collect template type-parameter lists for C++ template function and method
/// definitions (`template <typename T, class U> ...`).
///
/// Abstains on explicit/partial specializations (`template <>` or a declarator
/// carrying `template_function`), variadic parameter packs (`typename...`),
/// non-type template parameters (`int N`), and template-template parameters.
pub(super) fn collect_cpp_template_fn_facts(
    symbols: &[ExtractedSymbol],
    root: Node,
    source: &str,
) -> Vec<CppTemplateFnFact> {
    let mut out = Vec::new();
    for sym in symbols {
        if walk_deadline_passed() {
            break;
        }
        if !matches!(sym.kind, SymbolKind::Function | SymbolKind::Method) {
            continue;
        }
        let start = sym.span.start_byte;
        let end = sym.span.end_byte;
        if end <= start || end > source.len() {
            continue;
        }
        let Some(node) = root.descendant_for_byte_range(start, end) else {
            continue;
        };
        if node.kind() != "function_definition" || in_charged_region(node) {
            continue;
        }
        let Some(parent) = bounded_parent(node) else {
            continue;
        };
        if parent.kind() != "template_declaration" {
            continue;
        }
        // Abstain on explicit/partial function specializations (`void f<int>()`).
        if let Some(declarator) = node.child_by_field_name("declarator") {
            if c_declarator_has_template_specialization(declarator) {
                continue;
            }
        }
        let Some(params) = parent.child_by_field_name("parameters") else {
            continue;
        };
        if params.kind() != "template_parameter_list" {
            continue;
        }
        let mut type_params = Vec::new();
        let mut valid = true;
        let mut cursor = params.walk();
        for child in params.named_children(&mut cursor) {
            match child.kind() {
                "comment" => continue,
                "type_parameter_declaration" => {
                    let mut inner = child.walk();
                    let name = child
                        .named_children(&mut inner)
                        .find(|n| n.kind() == "type_identifier")
                        .map(|n| get_node_text(n, source))
                        .filter(|s| !s.is_empty());
                    if let Some(name) = name {
                        type_params.push(name);
                    } else {
                        valid = false;
                        break;
                    }
                }
                "optional_type_parameter_declaration" => {
                    let name = child
                        .child_by_field_name("name")
                        .map(|n| get_node_text(n, source))
                        .filter(|s| !s.is_empty());
                    if let Some(name) = name {
                        type_params.push(name);
                    } else {
                        valid = false;
                        break;
                    }
                }
                // Variadic packs, non-type parameters, template-template
                // parameters, or anything unrecognized: abstain.
                _ => {
                    valid = false;
                    break;
                }
            }
        }
        if valid && !type_params.is_empty() {
            out.push(CppTemplateFnFact {
                symbol: sym.qualified_name.clone(),
                type_params,
            });
        }
    }
    out.sort();
    out.dedup();
    out
}

fn c_declarator_has_template_specialization(mut node: Node) -> bool {
    for _ in 0..8 {
        match node.kind() {
            "template_function" | "template_method" => return true,
            "function_declarator"
            | "pointer_declarator"
            | "reference_declarator"
            | "parenthesized_declarator" => {
                let Some(inner) = node.child_by_field_name("declarator") else {
                    return false;
                };
                node = inner;
            }
            "qualified_identifier" => {
                let Some(inner) = node.child_by_field_name("name") else {
                    return false;
                };
                node = inner;
            }
            _ => return false,
        }
    }
    false
}

/// Collect explicit template type arguments at C++ call sites
/// (`std::make_unique<Service>(1)`, `build<Service>()`, `obj.build<Service>()`).
///
/// Abstains on empty argument lists, non-type template arguments (anything
/// other than `type_descriptor`), and variadic pack expansions (`...`).
pub(super) fn collect_cpp_call_type_args(root: Node, source: &str) -> Vec<CppCallTypeArg> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    let mut cursor = root.walk();
    let mut since_check = 0u32;
    while let Some(node) = stack.pop() {
        since_check += 1;
        if since_check >= DEADLINE_CHECK_STRIDE {
            since_check = 0;
            if walk_deadline_passed() {
                break;
            }
        }
        if in_charged_region(node) {
            continue;
        }
        if node.kind() == "call_expression" && !is_inside_c_attribute(node) {
            if let Some(function) = node.child_by_field_name("function") {
                if let Some(tmpl) = cpp_call_template_node(function) {
                    if let Some(args) = tmpl.child_by_field_name("arguments") {
                        if let Some(type_args) = cpp_template_type_args(args, source) {
                            out.push(CppCallTypeArg {
                                start_byte: node.start_byte(),
                                type_args,
                            });
                        }
                    }
                }
            }
        }
        push_children_reversed(node, &mut cursor, &mut stack);
    }
    out.sort();
    out.dedup();
    out
}

fn cpp_call_template_node(mut node: Node) -> Option<Node> {
    for _ in 0..8 {
        match node.kind() {
            "template_function" | "template_method" => return Some(node),
            "qualified_identifier" => {
                node = node.child_by_field_name("name")?;
            }
            "field_expression" => {
                node = node.child_by_field_name("field")?;
            }
            "parenthesized_expression" => {
                node = node.named_child(0)?;
            }
            "pointer_expression" => {
                node = node.child_by_field_name("argument")?;
            }
            _ => return None,
        }
    }
    None
}

fn cpp_template_type_args(args: Node, source: &str) -> Option<Vec<String>> {
    if args.kind() != "template_argument_list" {
        return None;
    }
    let mut type_args = Vec::new();
    let mut cursor = args.walk();
    for child in args.named_children(&mut cursor) {
        if child.kind() == "comment" {
            continue;
        }
        if child.kind() != "type_descriptor" {
            return None;
        }
        let text = get_node_text(child, source);
        let text = text.trim();
        if text.is_empty() || text.contains("...") {
            return None;
        }
        type_args.push(text.to_string());
    }
    (!type_args.is_empty()).then_some(type_args)
}

thread_local! {
    /// One parser per grammar, reused for C-family macro-body probes — the
    /// same economy as `MACRO_PROBE_PARSER`, keyed by grammar because a Metal
    /// body is C++ and a CUDA body is CUDA.
    pub(super) static C_MACRO_PROBE_PARSER: RefCell<Option<(&'static str, Parser)>> =
        const { RefCell::new(None) };
}

/// Longest `#define` body the probe parses.
///
/// Past it the macro is simply not read, which is the fail-open direction for
/// this rule: a missing edge is one more finding a reader sees, never a hidden
/// one. No function-like macro in any corpus measured here comes within two
/// orders of magnitude of it.
pub(crate) const C_MACRO_BODY_MAX_BYTES: usize = 64 * 1024;

/// Parse a C-family fragment that exists only in memory — a macro body, or a
/// macro invocation's expansion — with `lang`'s grammar, on this thread's
/// reused probe parser, against the file's deadline ([`parse_probe`]).
pub(crate) fn parse_c_probe(lang: &str, text: &str) -> Option<crate::syntax::Tree> {
    let (grammar, language) = grammar_for(lang)?;
    C_MACRO_PROBE_PARSER.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.as_ref().is_none_or(|(held, _)| *held != grammar) {
            let mut parser = Parser::new();
            if parser.set_language(&language).is_err() {
                return None;
            }
            *slot = Some((grammar, parser));
        }
        slot.as_mut()
            .and_then(|(_, parser)| parse_probe(parser, text))
    })
}

/// Most probe-tree nodes one macro body is walked for.
pub(super) const C_MACRO_PROBE_MAX_NODES: usize = 50_000;

/// The name the statement-shaped probe wraps a body in, and never a callee.
pub(super) const C_MACRO_PROBE: &str = "__devmap_macro_probe";

/// Calls written inside a function-like macro's body, attributed to the macro.
///
/// The grammar leaves a `#define` body as one `preproc_arg` token, so nothing
/// inside it is a node and no call in it was ever recorded. The macro itself is
/// a symbol (`c_family_declaration` emits `preproc_function_def` as a
/// function), and every use of it is recorded as a call, so a helper the macro
/// body calls had a live caller with no edge to it. Measured on MLSystemsLab:
/// nine Metal `inline` template helpers, each stamped into a kernel by a
/// `KERNEL(...)` macro and each published confidently dead.
///
/// The body is parsed, not scanned — the way [`probe_macro_body`] treats a
/// Rust macro invocation — by the file's own grammar, twice: bare, for a
/// declaration-shaped body (`kernel void NAME(…) { … }`), and wrapped in a
/// function, for a statement-shaped one. A `call_expression` outside any
/// `ERROR` subtree in either parse is a syntactic call; a name inside a comment
/// or a string, a keyword before `(`, and a token the grammar could not place
/// are not. The macro's own parameters are excluded: `NAME(float *p)` is the
/// stamped kernel's declarator, not a call to `NAME`.
///
/// Line continuations are removed and `##` is pasted first, which is exactly
/// what the preprocessor does with them. Stringification (`#x`) is left as
/// written and parses as an error around the one token, costing at most the
/// calls in that statement.
pub(super) fn extract_c_macro_body_calls(
    lang: &str,
    node: Node,
    source: &str,
    file_symbol_name: &str,
    calls: &mut Vec<ExtractedCall>,
    references: &mut Vec<ExtractedReference>,
) {
    let Some(name) = get_child_text(node, "name", source).filter(|name| is_user_ident(name)) else {
        return;
    };
    let Some(value) = node.child_by_field_name("value") else {
        return;
    };
    let raw = get_node_text(value, source);
    if raw.len() > C_MACRO_BODY_MAX_BYTES {
        return;
    }
    let mut parameters = BTreeSet::new();
    if let Some(params) = node.child_by_field_name("parameters") {
        let mut cursor = params.walk();
        for child in params.named_children(&mut cursor) {
            if child.kind() == "identifier" {
                parameters.insert(get_node_text(child, source));
            }
        }
    }
    let body = raw
        .replace("\\\r\n", "\n")
        .replace("\\\n", "\n")
        .replace("##", "");
    let mut found: BTreeSet<(String, Option<String>)> = BTreeSet::new();
    for (probe, require_error_free) in [
        (body.clone(), false),
        (format!("void {C_MACRO_PROBE}() {{\n{body}\n}}\n"), false),
        (format!("void {C_MACRO_PROBE}() {{\n{body};\n}}\n"), true),
    ] {
        let Some(tree) = parse_c_probe(lang, &probe) else {
            continue;
        };
        if require_error_free && tree.root_node().has_error() {
            continue;
        }
        collect_c_probe_calls(tree.root_node(), &probe, &parameters, &mut found);
    }
    let caller = if node.kind() == "preproc_def" {
        file_symbol_name.to_string()
    } else {
        format!("{file_symbol_name}::{name}")
    };
    let span = node_span(value);
    for (callee, receiver) in found {
        references.push(ExtractedReference {
            name: callee.clone(),
            kind: ReferenceKind::Call,
            span: span.clone(),
            enclosing_symbol: Some(caller.clone()),
            assigned_to: None,
            receiver_expr: receiver.clone(),
            access_mode: None,
        });
        calls.push(ExtractedCall {
            caller_symbol: Some(caller.clone()),
            callee_name: callee,
            receiver_expr: receiver,
            receiver_chain: None,
            receiver_kind: None,
            receiver_dom_type: None,
            span: span.clone(),
        });
    }
}

/// Every `call_expression` in a probe tree that sits outside an `ERROR`
/// subtree and names something other than a macro parameter or the probe
/// wrapper itself.
pub(super) fn collect_c_probe_calls(
    root: Node,
    probe: &str,
    parameters: &BTreeSet<String>,
    found: &mut BTreeSet<(String, Option<String>)>,
) {
    let mut walk_cursor = root.walk();
    let mut stack = vec![root];
    let mut visited = 0usize;
    while let Some(current) = stack.pop() {
        visited += 1;
        if visited > C_MACRO_PROBE_MAX_NODES {
            break;
        }
        // Nothing under a node the grammar could not place is a syntactic
        // fact; a fabricated call is worse than a missing one.
        if current.is_error() {
            continue;
        }
        if current.kind() == "call_expression" {
            if let Some(function) = current.child_by_field_name("function") {
                if let Some((callee, receiver)) = split_call_target(function, probe) {
                    if is_user_ident(&callee)
                        && callee != C_MACRO_PROBE
                        && !parameters.contains(&callee)
                    {
                        found.insert((callee, receiver));
                    }
                }
            }
        }
        push_named_children(current, &mut walk_cursor, &mut stack);
    }
}

/// The callee's identity — its name, and the receiver expression it is reached
/// through — or `None` when the target names nothing.
///
/// **Returning `None` is the point of this signature.** Every arm below can fail
/// to find a name, and the historical answer was to record the target's own
/// source text instead. That is the SC26 defect class, and the original fix
/// reached five of its shapes while the same text fallback survived in every
/// other arm. Measured on the DevCouncil repository, it was still recording a
/// Python curried call (`app.command(name="apply-patch")(fn)`), a minified JS
/// immediately-invoked literal (`(function(t){…})(x)`) and a Rust
/// immediately-invoked closure as callee *names* — rows that can never join to
/// a symbol, crowding the one tier reserved for genuine resolution defects.
///
/// Two rungs, structural then lexical. An inline function literal has no callee
/// identity by construction. Anything else must be identifier-shaped: every
/// grammar that reaches here names a callee with a single identifier token, so
/// text carrying an argument list, an operator or a brace is an *expression*
/// that fell through to the catch-all below.
///
/// Nothing real is lost by refusing them. The inner call of a curried
/// expression is itself a call node extracted on its own — `command` and
/// `_default_runner` keep the edges they always had — and an inline literal has
/// no symbol to point at. The rule is fail-closed in the direction that
/// matters: it can only drop a name no symbol could carry.
pub(crate) fn split_call_target(
    function_node: Node,
    source: &str,
) -> Option<(String, Option<String>)> {
    if is_anonymous_callable(function_node.kind()) {
        return None;
    }
    let (name, receiver) = split_call_target_inner(function_node, source, 0);
    is_callee_identity(&name).then_some((name, receiver))
}

/// Whether text can be the *name* of a callee, as opposed to an expression.
///
/// Deliberately not `is_user_ident`, which is ASCII-only and rejects `#`. Both
/// would cost real edges here: Python, Go and Rust all admit non-ASCII
/// identifiers, and a JavaScript private method is declared *and* called as
/// `#name`, so the symbol and the callee agree and the edge resolves. Rust raw
/// identifiers (`r#type`) carry the same character for the same reason.
///
/// What it excludes is everything an expression brings with it — whitespace,
/// brackets, operators, quotes, `.`, `,`, `;` — which is the signature of source
/// text that reached a fallback instead of a name.
pub(crate) fn is_callee_identity(name: &str) -> bool {
    let Some(first) = name.chars().next() else {
        return false;
    };
    (first.is_alphabetic() || matches!(first, '_' | '$' | '#'))
        && name
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '$' | '#'))
}

/// Whether a call target is an inline function literal rather than a name.
///
/// An immediately-invoked literal is a call with no callee *identity*: there is
/// no symbol to join to, and recording its source text as a callee name — which
/// is what a text fallback does — manufactures a row that can never match.
pub(crate) fn is_anonymous_callable(kind: &str) -> bool {
    matches!(
        kind,
        "func_literal" | "closure_expression" | "function_expression" | "arrow_function" | "lambda"
    )
}

/// Whether `path` is an Objective-C++ translation unit (`.mm`).
pub(super) fn is_objcpp_path(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mm"))
}

/// Targeted `tree-sitter-cpp` recovery for C++ fragments inside `.mm`
/// Objective-C++ files (such as `struct W { int inl() {} };` or out-of-line
/// `int W::inl2() {}` inside `@implementation T ... @end`).
///
/// `tree-sitter-objc` has no C++ `qualified_identifier`, `class_specifier`, or
/// in-struct `function_definition` productions, so those fragments land in
/// error-bearing `implementation_definition` (or top-level) nodes while
/// Objective-C methods and plain C functions beside them parse cleanly.
/// Re-parsing only those error-bearing fragments with `tree-sitter-cpp` keeps
/// `@implementation` / `-x` / `+x` intact while recovering C++ `Struct` and
/// `Method` (`file::W.inl`, `file::W.inl2`) symbols, calls, and references.
#[allow(clippy::too_many_arguments)]
pub(super) fn recover_objcpp_cpp_fragments(
    root: Node,
    source: &str,
    path: &str,
    file_symbol_name: &str,
    parse_outcome: &mut ParseOutcome,
    symbols: &mut Vec<ExtractedSymbol>,
    imports: &mut Vec<ExtractedImport>,
    calls: &mut Vec<ExtractedCall>,
    exports: &mut Vec<ExtractedExport>,
    references: &mut Vec<ExtractedReference>,
    wiring: &mut Vec<WiringAnnotation>,
    tu_private_static_spans: &mut Vec<(String, Span)>,
    cpp_usings: &mut Vec<CppUsingFact>,
    cpp_namespace_scopes: &mut Vec<CppNamespaceScope>,
    deadline: std::time::Instant,
) {
    if !is_objcpp_path(path) || !root.has_error() {
        return;
    }
    let mut fragments: Vec<(usize, usize)> = Vec::new();
    let mut cursor = root.walk();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if walk_deadline_passed() {
            break;
        }
        let candidate = match node.kind() {
            "implementation_definition" => node.has_error(),
            _ if bounded_parent(node).is_some_and(|p| p.kind() == "translation_unit")
                && !matches!(
                    node.kind(),
                    "class_implementation"
                        | "class_interface"
                        | "category_implementation"
                        | "category_interface"
                        | "protocol_declaration"
                ) =>
            {
                node.has_error()
            }
            _ => false,
        };
        if candidate {
            let start = node.start_byte();
            let end = node.end_byte();
            if end > start && (end - start) <= C_MACRO_BODY_MAX_BYTES {
                let text = source.get(start..end).unwrap_or("");
                let trimmed = text.trim_start();
                if !trimmed.starts_with('@')
                    && !trimmed.starts_with('-')
                    && !trimmed.starts_with('+')
                {
                    fragments.push((start, end));
                    continue;
                }
            }
        }
        if node.has_error() {
            push_children_reversed(node, &mut cursor, &mut stack);
        }
    }
    if fragments.is_empty() {
        return;
    }
    fragments.sort_unstable();
    fragments.dedup();

    let mut cleanly_recovered: Vec<(usize, usize)> = Vec::new();
    for (frag_start, frag_end) in fragments {
        if walk_deadline_passed() {
            break;
        }
        let Some(slice) = source.get(frag_start..frag_end) else {
            continue;
        };
        let Some(cpp_tree) = parse_c_probe("cpp", slice) else {
            continue;
        };
        let cpp_outcome = parse_outcome_of(
            cpp_tree.root_node(),
            slice,
            false,
            false,
            false,
            &crate::kotlinloss::LostScan::default(),
        );
        let cpp_charged = charged_error_bytes(&cpp_outcome);
        let objc_charged = match parse_outcome {
            ParseOutcome::Partial {
                error_ranges,
                nameless_ranges,
            } => {
                let mut total = 0usize;
                for r in error_ranges.iter() {
                    if r.start_byte >= frag_start
                        && r.end_byte <= frag_end
                        && r.end_byte > r.start_byte
                        && !nameless_ranges.contains(r)
                    {
                        total += r.end_byte - r.start_byte;
                    }
                }
                total
            }
            _ => 0,
        };
        if cpp_charged >= objc_charged {
            continue;
        }

        // Drop mangled ObjC items inside this fragment before inserting the
        // clean C++ parse of the exact same bytes.
        let in_frag = |span: &Span| span.start_byte >= frag_start && span.end_byte <= frag_end;
        let dropped_ids: HashSet<String> = symbols
            .iter()
            .filter(|s| s.kind != SymbolKind::File && in_frag(&s.span))
            .map(|s| s.qualified_name.clone())
            .collect();
        symbols.retain(|s| s.kind == SymbolKind::File || !in_frag(&s.span));
        calls.retain(|c| !in_frag(&c.span));
        references.retain(|r| !in_frag(&r.span));
        imports.retain(|i| !in_frag(&i.span));
        exports.retain(|e| !in_frag(&e.span));
        tu_private_static_spans.retain(|(_, sp)| !in_frag(sp));
        if !dropped_ids.is_empty() {
            wiring.retain(|w| !dropped_ids.contains(&w.target_symbol));
        }

        let mut sub_symbols = Vec::new();
        let mut sub_imports = Vec::new();
        let mut sub_calls = Vec::new();
        let mut sub_exports = Vec::new();
        let mut sub_references = Vec::new();
        let mut sub_wiring = Vec::new();
        let mut sub_statics = Vec::new();
        let mut sub_cpp_facts = CppUsingExtraction::default();

        let ok = {
            let completed = walk_tree(
                cpp_tree.root_node(),
                slice,
                "cpp",
                file_symbol_name,
                &mut sub_symbols,
                &mut sub_imports,
                &mut sub_calls,
                &mut sub_exports,
                &mut sub_references,
                &mut sub_wiring,
                None,
                deadline,
            );
            if completed {
                sub_statics = collect_c_tu_private_statics(
                    cpp_tree.root_node(),
                    slice,
                    path,
                    file_symbol_name,
                );
                sub_cpp_facts = collect_cpp_usings_and_namespaces(cpp_tree.root_node(), slice);
            }
            completed
        };
        SCOPE_LOCALS.with(|cache| cache.borrow_mut().clear());
        if !ok {
            continue;
        }

        let shift_span = |span: &mut Span| {
            span.start_byte += frag_start;
            span.end_byte += frag_start;
        };
        for s in &mut sub_symbols {
            shift_span(&mut s.span);
        }
        for i in &mut sub_imports {
            shift_span(&mut i.span);
        }
        for c in &mut sub_calls {
            shift_span(&mut c.span);
        }
        for e in &mut sub_exports {
            shift_span(&mut e.span);
        }
        for r in &mut sub_references {
            shift_span(&mut r.span);
        }
        for (_, sp) in &mut sub_statics {
            shift_span(sp);
        }
        for u in &mut sub_cpp_facts.usings {
            u.start_byte += frag_start;
            u.scope_span.start_byte += frag_start;
            u.scope_span.end_byte += frag_start;
        }
        for ns in &mut sub_cpp_facts.namespace_scopes {
            ns.span.start_byte += frag_start;
            ns.span.end_byte += frag_start;
        }

        symbols.extend(sub_symbols);
        imports.extend(sub_imports);
        calls.extend(sub_calls);
        exports.extend(sub_exports);
        references.extend(sub_references);
        wiring.extend(sub_wiring);
        tu_private_static_spans.extend(sub_statics);
        cpp_usings.extend(sub_cpp_facts.usings);
        cpp_namespace_scopes.extend(sub_cpp_facts.namespace_scopes);

        if cpp_charged == 0 {
            cleanly_recovered.push((frag_start, frag_end));
        }
    }

    if !cleanly_recovered.is_empty() {
        if let ParseOutcome::Partial {
            error_ranges,
            nameless_ranges,
        } = parse_outcome
        {
            let covered = |r: &TextRange| {
                cleanly_recovered
                    .iter()
                    .any(|&(s, e)| r.start_byte >= s && r.end_byte <= e)
            };
            error_ranges.retain(|r| !covered(r));
            nameless_ranges.retain(|r| !covered(r));
            if error_ranges.is_empty() {
                *parse_outcome = ParseOutcome::Clean;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(start_byte: usize, end_byte: usize) -> TextRange {
        TextRange {
            start_byte,
            end_byte,
        }
    }

    #[test]
    fn charged_error_score_breaks_root_error_byte_ties_by_region_count_and_keeps_genuine_ties() {
        // Root-spanning ERROR (0..1000) in both C and C++, with C having more
        // nested error regions than C++ (as observed on `mlx/primitives.h`).
        let c_outcome = ParseOutcome::Partial {
            error_ranges: vec![
                range(0, 1000),
                range(100, 150),
                range(200, 260),
                range(300, 340),
                range(400, 450),
            ],
            nameless_ranges: vec![],
        };
        let cpp_outcome = ParseOutcome::Partial {
            error_ranges: vec![range(0, 1000), range(200, 260)],
            nameless_ranges: vec![],
        };
        let c_score = charged_error_score(&c_outcome);
        let cpp_score = charged_error_score(&cpp_outcome);
        assert_eq!(c_score, (1000, 5));
        assert_eq!(cpp_score, (1000, 2));
        assert!(
            cpp_score < c_score,
            "same merged bytes with fewer charged error regions must switch to C++"
        );

        // Genuine tie: identical merged bytes AND identical region count keeps C.
        let tie_cpp = ParseOutcome::Partial {
            error_ranges: vec![
                range(0, 1000),
                range(100, 150),
                range(200, 260),
                range(300, 340),
                range(400, 450),
                range(500, 501), // nameless range excluded from both bytes and count
            ],
            nameless_ranges: vec![range(500, 501)],
        };
        let tie_score = charged_error_score(&tie_cpp);
        assert_eq!(tie_score, c_score);
        assert!(
            !(tie_score < c_score),
            "genuine (bytes, regions) tie must keep C"
        );
    }
}
