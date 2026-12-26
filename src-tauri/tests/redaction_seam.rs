// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Text is redacted through `ledger::redact` and nowhere else.
//!
//! `dc_redact`'s own redactors miss what only the context marks as a
//! credential, such as a short bearer token in an `Authorization` header. A
//! caller that reaches for them directly gets that gap without having chosen
//! it, so `clippy.toml` bans them and this keeps the ban from being deleted or
//! allowed away. Its detectors (`find_secret`, `contains_secret`) are not
//! redactors and stay allowed.

// The hermetic test environment: a per-process home, git config and trust
// store, rewritten before `main`. See `src/test_support/env.rs`.
#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const SEAM: &str = "src/ledger/redact.rs";

fn collect_rs(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            collect_rs(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn clippy_bans_the_direct_redactors() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let config = std::fs::read_to_string(root.join("clippy.toml")).expect("clippy.toml");
    for method in ["redact_secrets", "redact_secrets_report"] {
        let path = format!("\"dc_redact::{method}\"");
        assert!(config.contains(&path), "clippy.toml no longer bans {path}");
    }
}

#[test]
fn only_the_ledger_redactor_calls_dc_redacts_redactors() {
    // Split so this file does not match itself. Also matches the variants
    // (`_with_options`, `_with_mode`) and an import of either name.
    const REDACTOR: &str = concat!("dc_redact::", "redact_");
    const IMPORT: &str = concat!("use ", "dc_redact::");
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for dir in ["src", "tests", "benches"] {
        collect_rs(&root.join(dir), &mut files);
    }
    let mut in_seam = 0usize;
    let mut elsewhere: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for file in &files {
        let rel = file
            .strip_prefix(&root)
            .expect("under the manifest directory")
            .to_string_lossy()
            .replace('\\', "/");
        let text = std::fs::read_to_string(file).expect("read source");
        for (index, line) in text.lines().enumerate() {
            let code = line.trim_start();
            if code.starts_with("//") || !(code.contains(REDACTOR) || code.contains(IMPORT)) {
                continue;
            }
            if rel == SEAM {
                in_seam += 1;
            } else {
                elsewhere.entry(rel.clone()).or_default().push(index + 1);
            }
        }
    }
    assert!(
        elsewhere.is_empty(),
        "redact through crate::ledger::redact (full_text for output and logs, \
         vendor_text for diffs and prose), not dc_redact directly: {elsewhere:?}"
    );
    assert!(in_seam >= 2, "{SEAM} no longer calls dc_redact: {in_seam}");
}
