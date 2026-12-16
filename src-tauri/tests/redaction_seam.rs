//! Source-level guardrail ensuring all text redaction routes through
//! `crate::ledger::redact::text` / `crate::ledger::redact::text_with_report`
//! instead of calling `dc_redact::redact_secrets` or
//! `dc_redact::redact_secrets_report` directly.
//!
//! Detection-only helpers such as `dc_redact::find_secret` and
//! `dc_redact::contains_secret` remain permitted.

// The hermetic test environment: a per-process home, git config and trust
// store, rewritten before `main`. See `src/test_support/env.rs`.
#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn collect_rs(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

fn rel_path(root: &Path, file: &Path) -> String {
    file.strip_prefix(root)
        .unwrap_or(file)
        .to_string_lossy()
        .replace('\\', "/")
}

#[test]
fn clippy_bans_direct_dc_redact_redaction_calls() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let config = std::fs::read_to_string(root.join("clippy.toml")).expect("clippy.toml");
    for method in ["redact_secrets", "redact_secrets_report"] {
        let path = format!("\"dc_redact::{method}\"");
        assert!(config.contains(&path), "clippy.toml no longer bans {path}");
    }
}

#[test]
fn no_direct_dc_redact_redaction_outside_ledger_redact() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for dir in ["src", "tests", "benches"] {
        collect_rs(&root.join(dir), &mut files);
    }

    // Split needle strings so this test file does not match itself.
    let needles = [
        concat!("dc_redact::", "redact_secrets("),
        concat!("dc_redact::", "redact_secrets_report("),
        concat!("dc_redact::", "redact_secrets)"),
        concat!("dc_redact::", "redact_secrets_report)"),
    ];

    let mut violations: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut ledger_hits = 0usize;
    let mut find_secret_hits = 0usize;

    for file in &files {
        let rel = rel_path(&root, file);
        let text = std::fs::read_to_string(file).expect("read source");
        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                continue;
            }
            if line.contains("dc_redact::find_secret") {
                find_secret_hits += 1;
            }
            if needles.iter().any(|needle| line.contains(needle)) {
                if rel == "src/ledger/redact.rs" {
                    ledger_hits += 1;
                } else {
                    violations.entry(rel.clone()).or_default().push(idx + 1);
                }
            }
        }
    }

    assert!(
        violations.is_empty(),
        "direct dc_redact::redact_secrets* calls found outside src/ledger/redact.rs — \
         route through crate::ledger::redact::text or text_with_report instead: {violations:?}"
    );
    assert!(
        ledger_hits >= 2,
        "expected src/ledger/redact.rs to delegate to dc_redact::redact_secrets*, found {ledger_hits}"
    );
    assert!(
        find_secret_hits >= 1,
        "expected detection-only dc_redact::find_secret callers (e.g. leak_scan) to remain permitted"
    );
}
