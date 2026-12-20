//! Strictly local AST diff-fingerprint engine for 2-stage PR deduplication.
//!
//! Operates exclusively on local Git objects (`git diff --name-status -z` and
//! `git cat-file -p <rev>:<path>`) with zero forge API calls. Produces:
//! - Type-1 exact AST diff hash (`type1_hash`): comment- and formatting-insensitive,
//!   identifier- and literal-sensitive.
//! - Type-2 structural AST diff hash (`type2_hash`): identifier- and literal-normalized
//!   for bodies with `nodes >= MIN_SIGNATURE_NODES` (32).
//! - Type-3 32-lane MinHash shingle `sketch` (`[u64; SHINGLE_SKETCH_LEN]`) for
//!   Jaccard near-clone similarity estimation.
//! - `non_ast_digest`: SHA-256 over raw bytes of non-AST, binary, or deleted files.
//!
//! Auto-close (`CloseDuplicate`) is ONLY permitted on Stage 1 `git patch-id` or
//! Stage 2 Type-1 exact AST match with identical `non_ast_digest`. Type-2 and
//! Type-3 matches are strictly advisory.

use crate::engine::git_cli::git;
use crate::ipc_error::CommandError;
use devmap_extract::model::{BodySignature, SHINGLE_SKETCH_LEN};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Minimum AST/token node count required before emitting a structural signature
/// and MinHash sketch (matches `devmap_extract::MIN_SIGNATURE_NODES`).
pub const MIN_SIGNATURE_NODES: u32 = 32;

/// Default Jaccard similarity threshold for Type-3 advisory near-clone matching.
pub const DEFAULT_TYPE3_THRESHOLD: f64 = 0.65;

const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
const FNV_PRIME: u64 = 0x100000001b3;
const SHINGLE_WINDOW: usize = 5;

/// Deterministic AST diff-fingerprint for `<base_rev>..<head_rev>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffFingerprint {
    pub base_sha: String,
    pub head_sha: String,
    pub type1_hash: String,
    pub type2_hash: String,
    pub non_ast_digest: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sketch: Option<[u32; SHINGLE_SKETCH_LEN]>,
    pub signed_body_count: usize,
    pub symbol_count: usize,
    pub complete: bool,
}

/// Classification of pairwise Stage-2 AST comparison between two PR diffs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AstMatchKind {
    None,
    /// Exact AST match (comment/whitespace invariant) AND identical `non_ast_digest`.
    /// Eligible for deterministic duplicate clustering (`CloseDuplicate`).
    Type1Exact,
    /// Structural/rename AST match (advisory only; never auto-closed).
    Type2Structural,
    /// MinHash Jaccard near-clone match (advisory only; never auto-closed).
    Type3NearClone,
}

/// Pairwise Stage-2 comparison result between two [`DiffFingerprint`]s.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AstMatchResult {
    pub kind: AstMatchKind,
    pub similarity: f64,
    pub non_ast_match: bool,
}

#[derive(Debug, Clone)]
struct ExtractedSymbolSig {
    name: String,
    kind: &'static str,
    declaration_hash: u64,
    body: Option<BodySignature>,
    source_sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ChangeKind {
    Added = 0,
    Modified = 1,
    Removed = 2,
}

#[derive(Debug, Clone)]
struct ChangedSymbol {
    path: String,
    name: String,
    kind: &'static str,
    change_kind: ChangeKind,
    before_decl: Option<u64>,
    after_decl: Option<u64>,
    before_body: Option<BodySignature>,
    after_body: Option<BodySignature>,
    after_source_sha256: Option<String>,
}

/// Compute Jaccard similarity between two 32-lane MinHash sketches.
pub fn sketch_jaccard(a: &[u32; SHINGLE_SKETCH_LEN], b: &[u32; SHINGLE_SKETCH_LEN]) -> f64 {
    let mut matches = 0usize;
    let mut active = 0usize;
    for i in 0..SHINGLE_SKETCH_LEN {
        if a[i] == u32::MAX && b[i] == u32::MAX {
            continue;
        }
        active += 1;
        if a[i] == b[i] {
            matches += 1;
        }
    }
    if active == 0 {
        0.0
    } else {
        matches as f64 / active as f64
    }
}

/// Compare two [`DiffFingerprint`]s and classify the strongest AST relationship.
pub fn compare_diff_fingerprints(
    a: &DiffFingerprint,
    b: &DiffFingerprint,
    type3_threshold: f64,
) -> AstMatchResult {
    let non_ast_match = a.non_ast_digest == b.non_ast_digest;

    if a.complete
        && b.complete
        && !a.type1_hash.is_empty()
        && a.type1_hash == b.type1_hash
        && non_ast_match
    {
        return AstMatchResult {
            kind: AstMatchKind::Type1Exact,
            similarity: 1.0,
            non_ast_match: true,
        };
    }

    if !a.type2_hash.is_empty() && a.type2_hash == b.type2_hash {
        return AstMatchResult {
            kind: AstMatchKind::Type2Structural,
            similarity: 1.0,
            non_ast_match,
        };
    }

    if let (Some(sa), Some(sb)) = (a.sketch.as_ref(), b.sketch.as_ref()) {
        let sim = sketch_jaccard(sa, sb);
        if sim >= type3_threshold {
            return AstMatchResult {
                kind: AstMatchKind::Type3NearClone,
                similarity: sim,
                non_ast_match,
            };
        }
    }

    AstMatchResult {
        kind: AstMatchKind::None,
        similarity: 0.0,
        non_ast_match,
    }
}

/// Compute a deterministic AST [`DiffFingerprint`] for `<base_rev>..<head_rev>`
/// strictly against local Git objects.
pub fn compute_diff_fingerprint(
    repo: &Path,
    base_rev: &str,
    head_rev: &str,
) -> Result<DiffFingerprint, CommandError> {
    let base_sha = rev_parse_local(repo, base_rev)?;
    let head_sha = rev_parse_local(repo, head_rev)?;

    let raw = git(
        repo,
        &[
            "diff",
            "--name-status",
            "-z",
            "--no-renames",
            &base_sha,
            &head_sha,
        ],
    )?;

    let entries = parse_name_status_z(&raw);
    let mut changed_symbols: Vec<ChangedSymbol> = Vec::new();
    let mut non_ast_files: Vec<(String, String, String)> = Vec::new();
    let mut complete = true;

    for (path, status) in entries {
        if is_tool_state_path(&path) {
            continue;
        }
        if status == "deleted" {
            non_ast_files.push((path, status, "deleted".to_string()));
            continue;
        }
        let before_bytes = if status == "added" {
            None
        } else {
            read_git_blob(repo, &base_sha, &path)
        };
        let Some(after_bytes) = read_git_blob(repo, &head_sha, &path) else {
            complete = false;
            non_ast_files.push((path, status, "unreadable".to_string()));
            continue;
        };

        if after_bytes.contains(&0) || !is_ast_code_path(&path) {
            non_ast_files.push((path, status, sha256_hex(&after_bytes)));
            continue;
        }
        let Ok(after_src) = std::str::from_utf8(&after_bytes) else {
            non_ast_files.push((path, status, sha256_hex(&after_bytes)));
            continue;
        };

        let Some(after_syms) = extract_symbols_for_path(&path, after_src) else {
            complete = false;
            non_ast_files.push((path, status, sha256_hex(&after_bytes)));
            continue;
        };

        let before_syms = if let Some(ref b_raw) = before_bytes {
            if b_raw.contains(&0) {
                BTreeMap::new()
            } else if let Ok(b_src) = std::str::from_utf8(b_raw) {
                match extract_symbols_for_path(&path, b_src) {
                    Some(map) => map,
                    None => {
                        complete = false;
                        non_ast_files.push((path, status, sha256_hex(&after_bytes)));
                        continue;
                    }
                }
            } else {
                BTreeMap::new()
            }
        } else {
            BTreeMap::new()
        };

        diff_symbol_maps(&path, &before_syms, &after_syms, &mut changed_symbols);
    }

    changed_symbols.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.change_kind.cmp(&b.change_kind))
    });
    non_ast_files.sort();

    let mut type1_hasher = Sha256::new();
    type1_hasher.update(b"ast-diff-type1-v1\0");
    let mut type2_hasher = Sha256::new();
    type2_hasher.update(b"ast-diff-type2-v1\0");
    let mut non_ast_hasher = Sha256::new();
    non_ast_hasher.update(b"ast-diff-non-ast-v1\0");

    let mut sketch: Option<[u32; SHINGLE_SKETCH_LEN]> = None;
    let mut signed_body_count = 0usize;

    for sym in &changed_symbols {
        type1_hasher.update(b"sym\0");
        type1_hasher.update(sym.path.as_bytes());
        type1_hasher.update(b"\0");
        type1_hasher.update(sym.name.as_bytes());
        type1_hasher.update(b"\0");
        type1_hasher.update(sym.kind.as_bytes());
        type1_hasher.update(b"\0");
        type1_hasher.update([sym.change_kind as u8]);
        type1_hasher.update(sym.before_decl.unwrap_or(0).to_le_bytes());
        type1_hasher.update(sym.after_decl.unwrap_or(0).to_le_bytes());
        type1_hasher.update(sym.before_body.map(|b| b.exact).unwrap_or(0).to_le_bytes());
        type1_hasher.update(sym.after_body.map(|b| b.exact).unwrap_or(0).to_le_bytes());
        if let Some(ref src_hash) = sym.after_source_sha256 {
            type1_hasher.update(b"src\0");
            type1_hasher.update(src_hash.as_bytes());
        }

        let active_body = sym.after_body.or(sym.before_body);
        if let Some(body) = active_body {
            if body.nodes >= MIN_SIGNATURE_NODES {
                signed_body_count += 1;
                if let Some(s) = body.sketch {
                    fold_sketch(&mut sketch, s);
                }
            }
        }
    }

    let mut type2_entries: Vec<(&str, &str, u8, u64, u64)> = changed_symbols
        .iter()
        .filter_map(|sym| {
            let b_struct = sym
                .before_body
                .filter(|b| b.nodes >= MIN_SIGNATURE_NODES)
                .map(|b| b.structural)
                .unwrap_or(0);
            let a_struct = sym
                .after_body
                .filter(|b| b.nodes >= MIN_SIGNATURE_NODES)
                .map(|b| b.structural)
                .unwrap_or(0);
            if b_struct == 0 && a_struct == 0 {
                return None;
            }
            Some((
                sym.path.as_str(),
                sym.kind,
                sym.change_kind as u8,
                b_struct,
                a_struct,
            ))
        })
        .collect();
    type2_entries.sort();
    for (path, kind, ck, b_struct, a_struct) in type2_entries {
        type2_hasher.update(b"t2\0");
        type2_hasher.update(path.as_bytes());
        type2_hasher.update(b"\0");
        type2_hasher.update(kind.as_bytes());
        type2_hasher.update(b"\0");
        type2_hasher.update([ck]);
        type2_hasher.update(b_struct.to_le_bytes());
        type2_hasher.update(a_struct.to_le_bytes());
    }

    for (path, status, digest) in &non_ast_files {
        non_ast_hasher.update(b"file\0");
        non_ast_hasher.update(path.as_bytes());
        non_ast_hasher.update(b"\0");
        non_ast_hasher.update(status.as_bytes());
        non_ast_hasher.update(b"\0");
        non_ast_hasher.update(digest.as_bytes());
        non_ast_hasher.update(b"\0");
    }

    let type1_hash = if changed_symbols.is_empty() {
        String::new()
    } else {
        hex_encode(&type1_hasher.finalize())
    };
    let type2_hash = if signed_body_count == 0 {
        String::new()
    } else {
        hex_encode(&type2_hasher.finalize())
    };
    let non_ast_digest = hex_encode(&non_ast_hasher.finalize());

    Ok(DiffFingerprint {
        base_sha,
        head_sha,
        type1_hash,
        type2_hash,
        non_ast_digest,
        sketch,
        signed_body_count,
        symbol_count: changed_symbols.len(),
        complete,
    })
}

fn diff_symbol_maps(
    path: &str,
    before: &BTreeMap<String, ExtractedSymbolSig>,
    after: &BTreeMap<String, ExtractedSymbolSig>,
    out: &mut Vec<ChangedSymbol>,
) {
    for (name, after_sym) in after {
        match before.get(name) {
            None => {
                out.push(ChangedSymbol {
                    path: path.to_string(),
                    name: name.clone(),
                    kind: after_sym.kind,
                    change_kind: ChangeKind::Added,
                    before_decl: None,
                    after_decl: Some(after_sym.declaration_hash),
                    before_body: None,
                    after_body: after_sym.body,
                    after_source_sha256: if after_sym.body.is_none() {
                        Some(after_sym.source_sha256.clone())
                    } else {
                        None
                    },
                });
            }
            Some(before_sym) => {
                let decl_changed = before_sym.declaration_hash != after_sym.declaration_hash;
                let body_changed = match (before_sym.body, after_sym.body) {
                    (Some(b), Some(a)) => b.exact != a.exact,
                    (None, None) => before_sym.source_sha256 != after_sym.source_sha256,
                    _ => true,
                };
                if decl_changed || body_changed {
                    out.push(ChangedSymbol {
                        path: path.to_string(),
                        name: name.clone(),
                        kind: after_sym.kind,
                        change_kind: ChangeKind::Modified,
                        before_decl: Some(before_sym.declaration_hash),
                        after_decl: Some(after_sym.declaration_hash),
                        before_body: before_sym.body,
                        after_body: after_sym.body,
                        after_source_sha256: if after_sym.body.is_none() {
                            Some(after_sym.source_sha256.clone())
                        } else {
                            None
                        },
                    });
                }
            }
        }
    }
    for (name, before_sym) in before {
        if !after.contains_key(name) {
            out.push(ChangedSymbol {
                path: path.to_string(),
                name: name.clone(),
                kind: before_sym.kind,
                change_kind: ChangeKind::Removed,
                before_decl: Some(before_sym.declaration_hash),
                after_decl: None,
                before_body: before_sym.body,
                after_body: None,
                after_source_sha256: None,
            });
        }
    }
}

fn is_tool_state_path(path: &str) -> bool {
    path == ".devmap"
        || path.starts_with(".devmap/")
        || path == ".devcouncil"
        || path.starts_with(".devcouncil/")
        || path == ".waylode"
        || path.starts_with(".waylode/")
}

/// Code languages eligible for AST symbol extraction (excludes config/doc files
/// like `.md`, `.json`, `.yaml`, `.toml` which belong in `non_ast_digest`).
fn is_ast_code_path(path: &str) -> bool {
    if !devmap_extract::is_indexable_source(path) {
        return false;
    }
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    matches!(
        ext.as_deref(),
        Some(
            "rs" | "go"
                | "js"
                | "jsx"
                | "mjs"
                | "cjs"
                | "ts"
                | "tsx"
                | "mts"
                | "cts"
                | "py"
                | "c"
                | "h"
                | "cc"
                | "cpp"
                | "cxx"
                | "hpp"
                | "java"
                | "kt"
                | "kts"
                | "swift"
                | "cs"
                | "rb"
                | "php"
                | "scala"
                | "zig"
        )
    )
}

fn is_js_family(path: &str) -> bool {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    matches!(ext.as_deref(), Some("js" | "jsx" | "mjs" | "cjs"))
}

fn is_hash_comment_lang(path: &str) -> bool {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    matches!(ext.as_deref(), Some("py" | "rb"))
}

fn extract_symbols_for_path(path: &str, src: &str) -> Option<BTreeMap<String, ExtractedSymbolSig>> {
    if is_js_family(path) {
        if let Some(map) = extract_js_treesitter(src) {
            return Some(map);
        }
    }
    Some(extract_lexical_symbols(src, is_hash_comment_lang(path)))
}

fn extract_js_treesitter(src: &str) -> Option<BTreeMap<String, ExtractedSymbolSig>> {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_javascript::LANGUAGE.into())
        .ok()?;
    let tree = parser.parse(src, None)?;
    let root = tree.root_node();
    if root.has_error() {
        return None;
    }

    let mut out = BTreeMap::new();
    let mut stack = vec![root];
    let mut seen_names: BTreeSet<String> = BTreeSet::new();
    while let Some(node) = stack.pop() {
        let kind = node.kind();
        if matches!(
            kind,
            "function_declaration" | "method_definition" | "class_declaration"
        ) {
            let name = node
                .child_by_field_name("name")
                .and_then(|n| n.utf8_text(src.as_bytes()).ok())
                .unwrap_or("anonymous")
                .to_string();
            let unique_name = if seen_names.insert(name.clone()) {
                name
            } else {
                format!("{name}@{}", node.start_byte())
            };
            let body_node = node.child_by_field_name("body").unwrap_or(node);
            let decl_slice = &src[node.start_byte()..body_node.start_byte()];
            let decl_tokens = lex_tokens(decl_slice, false);
            let declaration_hash = hash_tokens_exact(&decl_tokens);
            let body_tokens = collect_ts_tokens(body_node, src.as_bytes());
            let body = build_body_signature(&body_tokens);
            let source_sha256 = sha256_hex(
                src.as_bytes()
                    .get(node.start_byte()..node.end_byte())
                    .unwrap_or_default(),
            );
            out.insert(
                unique_name.clone(),
                ExtractedSymbolSig {
                    name: unique_name,
                    kind: if kind == "class_declaration" {
                        "Class"
                    } else {
                        "Function"
                    },
                    declaration_hash,
                    body,
                    source_sha256,
                },
            );
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }
    if out.is_empty() {
        // File-level fallback so top-level JS statements are still fingerprinted.
        let tokens = collect_ts_tokens(root, src.as_bytes());
        let body = build_body_signature(&tokens);
        out.insert(
            "<module>".to_string(),
            ExtractedSymbolSig {
                name: "<module>".to_string(),
                kind: "Module",
                declaration_hash: hash_tokens_exact(&tokens),
                body,
                source_sha256: sha256_hex(src.as_bytes()),
            },
        );
    }
    Some(out)
}

fn collect_ts_tokens<'a>(node: tree_sitter::Node<'a>, src: &'a [u8]) -> Vec<LexToken> {
    let mut tokens = Vec::new();
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        if cur.kind() == "comment" {
            continue;
        }
        if cur.child_count() == 0 {
            let text = cur.utf8_text(src).unwrap_or_default();
            if text.trim().is_empty() {
                continue;
            }
            let kind = match cur.kind() {
                "identifier" | "property_identifier" | "shorthand_property_identifier" => {
                    TokenKind::Ident
                }
                "number" | "string" | "string_fragment" | "template_string" => TokenKind::Literal,
                _ => TokenKind::PunctOrKeyword,
            };
            tokens.push(LexToken {
                kind,
                text: text.to_string(),
            });
        } else {
            let mut cursor = cur.walk();
            let children: Vec<_> = cur.children(&mut cursor).collect();
            for child in children.into_iter().rev() {
                stack.push(child);
            }
        }
    }
    tokens
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    Keyword,
    Ident,
    Literal,
    PunctOrKeyword,
}

#[derive(Debug, Clone)]
struct LexToken {
    kind: TokenKind,
    text: String,
}

/// Deterministic comment-stripping, language-aware block symbol extractor for
/// brace-delimited (Rust, Go, TS, C/C++, Java, Swift, C#, Kotlin, Zig) and
/// indentation-delimited (Python, Ruby) languages.
fn extract_lexical_symbols(src: &str, hash_comments: bool) -> BTreeMap<String, ExtractedSymbolSig> {
    let tokens = lex_tokens(src, hash_comments);
    let mut out = BTreeMap::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();

    if hash_comments {
        // Indentation-based (Python/Ruby): split at `def` / `class` tokens.
        let mut i = 0usize;
        while i < tokens.len() {
            if tokens[i].kind == TokenKind::Keyword
                && (tokens[i].text == "def" || tokens[i].text == "class")
            {
                let sym_kind = if tokens[i].text == "class" {
                    "Class"
                } else {
                    "Function"
                };
                let name = tokens
                    .get(i + 1)
                    .map(|t| t.text.clone())
                    .unwrap_or_else(|| format!("anon_{i}"));
                let mut colon_idx = i + 1;
                while colon_idx < tokens.len() && tokens[colon_idx].text != ":" {
                    colon_idx += 1;
                }
                let mut end = (colon_idx + 1).min(tokens.len());
                while end < tokens.len()
                    && !(tokens[end].kind == TokenKind::Keyword
                        && (tokens[end].text == "def" || tokens[end].text == "class"))
                {
                    end += 1;
                }
                let decl_slice = &tokens[i..colon_idx.min(tokens.len())];
                let body_slice = if colon_idx + 1 < end {
                    &tokens[colon_idx + 1..end]
                } else {
                    &tokens[i..end]
                };
                let unique_name = if seen.insert(name.clone()) {
                    name
                } else {
                    format!("{name}@{i}")
                };
                let decl_hash = hash_tokens_exact(decl_slice);
                let body = build_body_signature(body_slice);
                let src_hash = hash_tokens_sha256(&tokens[i..end]);
                out.insert(
                    unique_name.clone(),
                    ExtractedSymbolSig {
                        name: unique_name,
                        kind: sym_kind,
                        declaration_hash: decl_hash,
                        body,
                        source_sha256: src_hash,
                    },
                );
                i = end;
                continue;
            }
            i += 1;
        }
    } else {
        // Brace-delimited languages: match `fn` / `func` / `function` / `def` / `struct` / `class`.
        let mut i = 0usize;
        while i < tokens.len() {
            let is_decl_kw = tokens[i].kind == TokenKind::Keyword
                && matches!(
                    tokens[i].text.as_str(),
                    "fn" | "func" | "function" | "class" | "struct" | "impl"
                );
            if is_decl_kw {
                let sym_kind = match tokens[i].text.as_str() {
                    "class" | "struct" | "impl" => "Type",
                    _ => "Function",
                };
                // Walk forward to find symbol name and opening `{`.
                let mut name = format!("anon_{i}");
                let mut j = i + 1;
                let mut found_name = false;
                while j < tokens.len() && tokens[j].text != "{" && tokens[j].text != ";" {
                    if !found_name && tokens[j].kind == TokenKind::Ident {
                        name = tokens[j].text.clone();
                        found_name = true;
                    }
                    j += 1;
                }
                if j < tokens.len() && tokens[j].text == "{" {
                    let mut depth = 0usize;
                    let mut end = j;
                    while end < tokens.len() {
                        if tokens[end].text == "{" {
                            depth += 1;
                        } else if tokens[end].text == "}" {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                end += 1;
                                break;
                            }
                        }
                        end += 1;
                    }
                    let decl_slice = &tokens[i..j];
                    let body_slice = &tokens[j..end];
                    let unique_name = if seen.insert(name.clone()) {
                        name
                    } else {
                        format!("{name}@{i}")
                    };
                    let decl_hash = hash_tokens_exact(decl_slice);
                    let body = build_body_signature(body_slice);
                    let src_hash = hash_tokens_sha256(&tokens[i..end]);
                    out.insert(
                        unique_name.clone(),
                        ExtractedSymbolSig {
                            name: unique_name,
                            kind: sym_kind,
                            declaration_hash: decl_hash,
                            body,
                            source_sha256: src_hash,
                        },
                    );
                    i = end;
                    continue;
                }
            }
            i += 1;
        }
    }

    if out.is_empty() {
        let body = build_body_signature(&tokens);
        out.insert(
            "<module>".to_string(),
            ExtractedSymbolSig {
                name: "<module>".to_string(),
                kind: "Module",
                declaration_hash: hash_tokens_exact(&tokens),
                body,
                source_sha256: hash_tokens_sha256(&tokens),
            },
        );
    }

    out
}

fn lex_tokens(src: &str, hash_comments: bool) -> Vec<LexToken> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut tokens = Vec::new();

    while i < len {
        let b = bytes[i];
        // Skip whitespace
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comments: // or #
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if hash_comments && b == b'#' {
            i += 1;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comments: /* ... */
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        // String literals
        if b == b'"' || b == b'\'' || b == b'`' {
            let quote = b;
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            let text = String::from_utf8_lossy(&bytes[start..i]).into_owned();
            tokens.push(LexToken {
                kind: TokenKind::Literal,
                text,
            });
            continue;
        }
        // Numeric literals
        if b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.')
            {
                i += 1;
            }
            let text = String::from_utf8_lossy(&bytes[start..i]).into_owned();
            tokens.push(LexToken {
                kind: TokenKind::Literal,
                text,
            });
            continue;
        }
        // Identifiers & keywords
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let text = String::from_utf8_lossy(&bytes[start..i]).into_owned();
            let kind = if is_keyword(&text) {
                TokenKind::Keyword
            } else {
                TokenKind::Ident
            };
            tokens.push(LexToken { kind, text });
            continue;
        }
        // Two-char operators
        if i + 1 < len {
            let pair = &bytes[i..i + 2];
            if matches!(
                pair,
                b"=="
                    | b"!="
                    | b"<="
                    | b">="
                    | b"&&"
                    | b"||"
                    | b"->"
                    | b"=>"
                    | b"::"
                    | b"+="
                    | b"-="
                    | b"*="
                    | b"/="
            ) {
                tokens.push(LexToken {
                    kind: TokenKind::PunctOrKeyword,
                    text: String::from_utf8_lossy(pair).into_owned(),
                });
                i += 2;
                continue;
            }
        }
        tokens.push(LexToken {
            kind: TokenKind::PunctOrKeyword,
            text: (b as char).to_string(),
        });
        i += 1;
    }

    tokens
}

fn is_keyword(s: &str) -> bool {
    matches!(
        s,
        "fn" | "func"
            | "function"
            | "def"
            | "class"
            | "struct"
            | "enum"
            | "trait"
            | "impl"
            | "interface"
            | "type"
            | "pub"
            | "public"
            | "private"
            | "protected"
            | "let"
            | "mut"
            | "const"
            | "var"
            | "val"
            | "if"
            | "else"
            | "elif"
            | "for"
            | "while"
            | "loop"
            | "match"
            | "switch"
            | "case"
            | "return"
            | "break"
            | "continue"
            | "in"
            | "as"
            | "async"
            | "await"
            | "try"
            | "catch"
            | "throw"
            | "true"
            | "false"
            | "null"
            | "nil"
            | "None"
            | "Some"
            | "Ok"
            | "Err"
            | "self"
            | "this"
            | "super"
            | "import"
            | "export"
            | "use"
            | "mod"
            | "package"
            | "where"
    )
}

fn build_body_signature(tokens: &[LexToken]) -> Option<BodySignature> {
    let nodes = tokens.len() as u32;
    if nodes < MIN_SIGNATURE_NODES {
        return None;
    }
    let exact = hash_tokens_exact(tokens);
    let structural = hash_tokens_structural(tokens);
    let sketch = compute_minhash_sketch(tokens);
    Some(BodySignature {
        exact,
        structural,
        nodes,
        sketch,
    })
}

fn hash_tokens_exact(tokens: &[LexToken]) -> u64 {
    let mut h = FNV_OFFSET_BASIS;
    for t in tokens {
        h = fnv1a_byte(h, t.kind as u8);
        h = fnv1a_bytes(h, t.text.as_bytes());
        h = fnv1a_byte(h, 0xff);
    }
    h
}

fn hash_tokens_structural(tokens: &[LexToken]) -> u64 {
    let mut h = FNV_OFFSET_BASIS;
    for t in tokens {
        h = fnv1a_byte(h, t.kind as u8);
        match t.kind {
            TokenKind::Ident => h = fnv1a_bytes(h, b"$ID"),
            TokenKind::Literal => h = fnv1a_bytes(h, b"$LIT"),
            TokenKind::Keyword | TokenKind::PunctOrKeyword => {
                h = fnv1a_bytes(h, t.text.as_bytes());
            }
        }
        h = fnv1a_byte(h, 0xff);
    }
    h
}

fn hash_tokens_sha256(tokens: &[LexToken]) -> String {
    let mut hasher = Sha256::new();
    for t in tokens {
        hasher.update([t.kind as u8]);
        hasher.update(t.text.as_bytes());
        hasher.update(b"\0");
    }
    hex_encode(&hasher.finalize())
}

fn compute_minhash_sketch(tokens: &[LexToken]) -> Option<[u32; SHINGLE_SKETCH_LEN]> {
    if tokens.len() < SHINGLE_WINDOW {
        return None;
    }
    let mut mins = [u32::MAX; SHINGLE_SKETCH_LEN];
    for window in tokens.windows(SHINGLE_WINDOW) {
        let base_hash = hash_tokens_structural(window);
        for (lane, slot) in mins.iter_mut().enumerate() {
            let lane_hash = (splitmix64(
                base_hash ^ ((lane as u64 + 1).wrapping_mul(0x9e3779b97f4a7c15)),
            ) >> 32) as u32;
            if lane_hash < *slot {
                *slot = lane_hash;
            }
        }
    }
    Some(mins)
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e3779b97f4a7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    x ^ (x >> 31)
}

fn fold_sketch(acc: &mut Option<[u32; SHINGLE_SKETCH_LEN]>, incoming: [u32; SHINGLE_SKETCH_LEN]) {
    match acc {
        None => *acc = Some(incoming),
        Some(existing) => {
            for (slot, val) in existing.iter_mut().zip(incoming.iter()) {
                if *val < *slot {
                    *slot = *val;
                }
            }
        }
    }
}

fn fnv1a_byte(h: u64, b: u8) -> u64 {
    (h ^ b as u64).wrapping_mul(FNV_PRIME)
}

fn fnv1a_bytes(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h = fnv1a_byte(h, b);
    }
    h
}

fn rev_parse_local(repo: &Path, rev: &str) -> Result<String, CommandError> {
    let raw = git(repo, &["rev-parse", "--verify", rev])?;
    let sha = String::from_utf8_lossy(&raw).trim().to_string();
    if sha.is_empty() {
        return Err(CommandError::plain(format!(
            "empty SHA resolved for '{rev}'"
        )));
    }
    Ok(sha)
}

fn read_git_blob(repo: &Path, rev: &str, rel_path: &str) -> Option<Vec<u8>> {
    let spec = format!("{rev}:{rel_path}");
    git(repo, &["cat-file", "-p", &spec]).ok()
}

fn parse_name_status_z(raw: &[u8]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut parts = raw.split(|&b| b == 0).peekable();
    while let Some(status_bytes) = parts.next() {
        if status_bytes.is_empty() {
            continue;
        }
        let status_str = String::from_utf8_lossy(status_bytes);
        let code = status_str.chars().next().unwrap_or('M');
        let Some(path_bytes) = parts.next() else {
            break;
        };
        let path = String::from_utf8_lossy(path_bytes).into_owned();
        let status = match code {
            'A' => "added",
            'D' => "deleted",
            'R' => {
                if let Some(new_path) = parts.next() {
                    out.push((
                        String::from_utf8_lossy(new_path).into_owned(),
                        "renamed".to_string(),
                    ));
                }
                continue;
            }
            _ => "modified",
        };
        out.push((path, status.to_string()));
    }
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex_encode(&hasher.finalize())
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}
