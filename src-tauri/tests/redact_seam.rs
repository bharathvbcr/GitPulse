//! Contract check: every redaction call outside `src/ledger/redact.rs` must
//! go through `crate::ledger::redact::text` (or `carries_secret`), never
//! `dc_redact::redact_secrets` directly.
//!
//! Calling `dc_redact::redact_secrets` directly skips PEM private-key body
//! stripping, `Authorization` / `Cookie` header redaction, URL password
//! stripping, and named secret field scrubbing — and calling it *before*
//! `ledger::redact::text` rewrites the PEM header prefix so the body can no
//! longer be matched and leaks verbatim.

#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use std::path::{Path, PathBuf};

const ALLOWED_FILE: &str = "src/ledger/redact.rs";

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(dir).expect("read_dir src");
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

/// Strips `//` line comments and `/* ... */` block comments so doc comments
/// mentioning `dc_redact::redact_secrets` do not trigger false positives, while
/// every actual code reference outside `src/ledger/redact.rs` is caught.
fn strip_comments_preserving_lines(source: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut block_depth = 0usize;
    for (idx, line) in source.lines().enumerate() {
        let bytes = line.as_bytes();
        let mut clean = String::with_capacity(line.len());
        let mut i = 0usize;
        let mut in_string = false;
        let mut escaped = false;
        while i < bytes.len() {
            if block_depth > 0 {
                if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    block_depth += 1;
                    i += 2;
                } else if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    block_depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            if in_string {
                let ch = line[i..].chars().next().unwrap();
                clean.push(ch);
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    in_string = false;
                }
                i += ch.len_utf8();
                continue;
            }
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
                break;
            }
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                block_depth += 1;
                i += 2;
                continue;
            }
            let ch = line[i..].chars().next().unwrap();
            if ch == '"' {
                in_string = true;
            }
            clean.push(ch);
            i += ch.len_utf8();
        }
        out.push((idx + 1, clean));
    }
    out
}

#[test]
fn no_direct_dc_redact_secrets_calls_outside_ledger_redact() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let src_dir = manifest_dir.join("src");
    let mut files = Vec::new();
    collect_rs_files(&src_dir, &mut files);
    files.sort();
    assert!(!files.is_empty(), "expected Rust sources under src/");

    let mut violations = Vec::new();
    let mut scanned = 0usize;
    for file in &files {
        let rel = file
            .strip_prefix(&manifest_dir)
            .expect("under manifest_dir")
            .to_string_lossy()
            .replace('\\', "/");
        if rel == ALLOWED_FILE {
            continue;
        }
        scanned += 1;
        let content = std::fs::read_to_string(file).expect("read rs file");
        for (line_no, clean) in strip_comments_preserving_lines(&content) {
            if clean.contains("dc_redact::redact_secrets(")
                || clean.contains("dc_redact::redact_secrets)")
                || clean.contains("dc_redact::redact_secrets,")
                || clean.contains("use dc_redact::redact_secrets")
            {
                violations.push(format!("{rel}:{line_no}: {}", clean.trim()));
            }
        }
    }
    assert!(scanned > 10, "expected to scan src/ files, got {scanned}");
    assert!(
        violations.is_empty(),
        "Direct dc_redact::redact_secrets calls are forbidden outside {ALLOWED_FILE} \
         (use crate::ledger::redact::text instead):\n{}",
        violations.join("\n")
    );
}
