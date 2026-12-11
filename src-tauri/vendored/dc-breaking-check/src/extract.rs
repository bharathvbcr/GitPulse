//! Declaration snapshot extraction with SQLite caching.
//!
//! Computes deterministic per-file declaration hashes (`CachedSymbolDecl`)
//! keyed by `(file_path, content_sha256, extractor_mode)` in `devmap-store`.
//!
//! - With `feature = "parse"` (DevCouncil CLI): extracts symbols via full
//!   tree-sitter AST (`devmap_extract::extract_file`).
//! - Without `feature = "parse"` (Waylode in-process embedder): checks for
//!   a cached `treesitter` entry in SQLite first (so a store warmed by
//!   `devmap` shares identical declarations), then falls back to
//!   `devmap_extract::fallback::scan_declarations` with deterministic
//!   declaration-header hashing.

use devmap_extract::model::{LineIndex, SymbolKind};
use devmap_store::Store;
use sha2::{Digest, Sha256};

use crate::model::CachedSymbolDecl;

pub const MODE_TREESITTER: &str = "treesitter";
pub const MODE_FALLBACK: &str = "fallback";

/// Active extractor mode for this build.
pub fn active_extractor_mode() -> &'static str {
    #[cfg(feature = "parse")]
    {
        MODE_TREESITTER
    }
    #[cfg(not(feature = "parse"))]
    {
        MODE_FALLBACK
    }
}

/// Lowercase hex SHA-256 of `content`.
pub fn content_sha256(content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// FNV-1a 64-bit hash over normalized whitespace tokens.
fn fnv1a_normalized(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut in_ws = false;
    for byte in text.bytes() {
        if byte.is_ascii_whitespace() {
            if !in_ws {
                hash ^= u64::from(b' ');
                hash = hash.wrapping_mul(0x0100_0000_01b3);
                in_ws = true;
            }
        } else {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
            in_ws = false;
        }
    }
    hash
}

/// Extract declaration snapshots for `(file_path, content)`, consulting the
/// store's `breaking_file_decl_cache` when `use_cache` is true.
///
/// Returns `(symbols, cache_hit)`.
pub fn extract_file_decls(
    store: &Store,
    file_path: &str,
    content: &str,
    use_cache: bool,
) -> (Vec<CachedSymbolDecl>, bool) {
    let sha = content_sha256(content);
    let mode = active_extractor_mode();

    if use_cache {
        // Prefer a cached treesitter entry when available (allows a grammar-free
        // embedder to reuse exact AST declarations cached by `devmap`).
        if mode != MODE_TREESITTER {
            if let Ok(Some(raw)) = store.get_breaking_file_decls(file_path, &sha, MODE_TREESITTER) {
                if let Ok(parsed) = serde_json::from_str::<Vec<CachedSymbolDecl>>(&raw) {
                    return (parsed, true);
                }
            }
        }
        if let Ok(Some(raw)) = store.get_breaking_file_decls(file_path, &sha, mode) {
            if let Ok(parsed) = serde_json::from_str::<Vec<CachedSymbolDecl>>(&raw) {
                return (parsed, true);
            }
        }
    }

    let decls = extract_decls_uncached(file_path, content);

    if use_cache {
        if let Ok(serialized) = serde_json::to_string(&decls) {
            let _ = store.put_breaking_file_decls(file_path, &sha, mode, &serialized);
        }
    }

    (decls, false)
}

#[cfg(feature = "parse")]
fn extract_decls_uncached(file_path: &str, content: &str) -> Vec<CachedSymbolDecl> {
    let extraction = devmap_extract::extract_file(file_path, content);
    let line_index = LineIndex::new(content);
    let mut out = Vec::with_capacity(extraction.symbols.len());
    for sym in extraction.symbols {
        if sym.kind == SymbolKind::File {
            continue;
        }
        let (start_line, end_line) = line_index.line_range(&sym.span);
        let decl_hash = sym
            .declaration_hash
            .or_else(|| fallback_decl_header_hash(content, start_line as usize));
        let body_hash = sym
            .body_signature
            .map(|sig| sig.exact)
            .or_else(|| slice_body_hash(content, start_line, end_line));
        out.push(CachedSymbolDecl {
            name: sym.name,
            qualified_name: sym.qualified_name,
            kind: sym.kind.as_str().to_string(),
            declaration_hash: decl_hash,
            body_hash,
            signature: sym.signature,
            start_line,
            end_line,
        });
    }
    out.sort_by(|a, b| a.qualified_name.cmp(&b.qualified_name));
    out
}

#[cfg(not(feature = "parse"))]
fn extract_decls_uncached(file_path: &str, content: &str) -> Vec<CachedSymbolDecl> {
    let scan = devmap_extract::fallback::scan_declarations(file_path, content);
    let symbols = scan.symbols;
    let line_index = LineIndex::new(content);
    let lines: Vec<&str> = content.lines().collect();
    let start_lines: Vec<u32> = symbols
        .iter()
        .map(|s| line_index.line_at(s.span.start_byte))
        .collect();
    let mut out = Vec::with_capacity(symbols.len());
    for (idx, sym) in symbols.iter().enumerate() {
        if sym.kind == SymbolKind::File {
            continue;
        }
        let start_line = start_lines[idx];
        let start_idx = start_line.saturating_sub(1) as usize;
        // Estimate end line up to the next declaration or EOF.
        let end_line = start_lines
            .get(idx + 1)
            .map(|&next| next.saturating_sub(1).max(start_line))
            .unwrap_or_else(|| (lines.len() as u32).max(start_line));
        let header = extract_declaration_header(&lines, start_idx);
        let decl_hash = Some(fnv1a_normalized(&header));
        let body_hash = slice_body_hash(content, start_line, end_line);
        let signature = if header.is_empty() {
            None
        } else {
            Some(header)
        };
        out.push(CachedSymbolDecl {
            name: sym.name.clone(),
            qualified_name: sym.qualified_name.clone(),
            kind: sym.kind.as_str().to_string(),
            declaration_hash: decl_hash,
            body_hash,
            signature,
            start_line,
            end_line,
        });
    }
    out.sort_by(|a, b| a.qualified_name.cmp(&b.qualified_name));
    out
}

/// Extract the declaration header starting at `start_idx` up to `{`, `=>`, `;`,
/// or a Python `:` at end of line, bounded to 8 lines.
fn extract_declaration_header(lines: &[&str], start_idx: usize) -> String {
    let mut buf = String::new();
    let end = (start_idx + 8).min(lines.len());
    for line in &lines[start_idx..end] {
        let trimmed = line.trim();
        if !buf.is_empty() {
            buf.push(' ');
        }
        if let Some(pos) = trimmed.find('{') {
            buf.push_str(trimmed[..pos].trim_end());
            break;
        }
        if let Some(pos) = trimmed.find("=>") {
            buf.push_str(trimmed[..pos].trim_end());
            break;
        }
        if let Some(pos) = trimmed.find(';') {
            buf.push_str(trimmed[..pos].trim_end());
            break;
        }
        buf.push_str(trimmed);
        // Python `def foo(...):` ends the header at `:` on the line.
        if trimmed.ends_with(':') && !trimmed.contains('{') {
            break;
        }
    }
    buf.trim().to_string()
}

#[cfg(feature = "parse")]
fn fallback_decl_header_hash(content: &str, start_line: usize) -> Option<u64> {
    let lines: Vec<&str> = content.lines().collect();
    let start_idx = start_line.saturating_sub(1);
    if start_idx >= lines.len() {
        return None;
    }
    let header = extract_declaration_header(&lines, start_idx);
    if header.is_empty() {
        None
    } else {
        Some(fnv1a_normalized(&header))
    }
}

fn slice_body_hash(content: &str, start_line: u32, end_line: u32) -> Option<u64> {
    let lines: Vec<&str> = content.lines().collect();
    let s = start_line.saturating_sub(1) as usize;
    let e = (end_line as usize).min(lines.len());
    if s >= e || s >= lines.len() {
        return None;
    }
    let slice = lines[s..e].join("\n");
    Some(fnv1a_normalized(&slice))
}
