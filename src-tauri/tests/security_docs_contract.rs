// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Security documentation and release-signing drift contracts.
//!
//! Guards two invariants that previously drifted silently from the codebase:
//!
//! 1. `docs/security/threat-model.md`: every backticked repository path cited in
//!    the threat model must exist on disk, and every tracked security-critical
//!    module must remain documented there.
//! 2. Release signing (`src-tauri/tauri.conf.json`,
//!    `docs/security/WAYLODE_RELEASE_GPG.asc`, `docs/RELEASE_SIGNING.md`): the
//!    committed Ed25519 minisign keys (`pubkey` and `nextPubkey`) must pass
//!    non-placeholder validation, the committed GPG public key must be a valid
//!    ASCII-armored PGP public key block, and the runbook must not carry stale
//!    pre-release placeholder-replacement instructions.

// The hermetic test environment: a per-process home, git config and trust
// store, rewritten before `main`. See `src/test_support/env.rs`.
#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use waylode_lib::updates::assert_not_placeholder_pubkey;

/// Security-critical modules that must stay documented in
/// `docs/security/threat-model.md`.
const TRACKED_SECURITY_MODULES: &[&str] = &[
    "src-tauri/tests/acl_contract.rs",
    "src-tauri/tauri.conf.json",
    "src-tauri/src/browser/policy.rs",
    "src-tauri/src/browser/mod.rs",
    "src-tauri/src/engine/git_cli.rs",
    "src-tauri/crates/waylode-explorer/src/formats/archive.rs",
    "src-tauri/src/asset/archive.rs",
    "src-tauri/src/vscode_ext/mod.rs",
    "src-tauri/crates/waylode-explorer/src/vscode/",
    "src-tauri/src/enterprise_policy.rs",
    "src-tauri/src/enterprise_policy/locks.rs",
    "src-tauri/src/repository_trust.rs",
    "src-tauri/src/procguard",
    "src-tauri/src/mavi/delegate.rs",
    "src-tauri/src/mavi/codex.rs",
    "src-tauri/src/acp/mod.rs",
    "src-tauri/vendored/dc-redact",
    "src-tauri/src/ledger/redact.rs",
    "src-tauri/src/mavi/transcript_index.rs",
    "src/lib/diagnostics/diagnostics.ts",
    "src-tauri/src/desktop/updater.rs",
    "src-tauri/src/portable_repo_id.rs",
    "scripts/cloud/portable.sh",
    "src-tauri/src/tool_install/release.rs",
];

/// Top-level repository directories whose backticked references in
/// `docs/security/threat-model.md` are checked as repository paths.
const REPO_PATH_PREFIXES: &[&str] = &[
    ".github/",
    "apps/",
    "contracts/",
    "crates/",
    "docs/",
    "harness/",
    "packages/",
    "plugins/",
    "protocols/",
    "scripts/",
    "src/",
    "src-tauri/",
    "tests/",
];

/// Stale placeholder-replacement phrases that must not reappear in
/// `docs/RELEASE_SIGNING.md` now that real production keys are committed.
const FORBIDDEN_SIGNING_DOC_PHRASES: &[&str] = &[
    "before cutting the first signed release",
    "must replace the committed public keys",
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("src-tauri has a parent")
        .to_path_buf()
}

/// Extracts every inline-code (single-backtick) span from `markdown`.
fn extract_backticked_tokens(markdown: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let bytes = markdown.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            // Skip fenced code blocks (``` ... ```).
            if bytes[i..].starts_with(b"```") {
                i += 3;
                if let Some(end) = markdown[i..].find("```") {
                    i += end + 3;
                } else {
                    break;
                }
                continue;
            }
            let start = i + 1;
            if let Some(rel_end) = markdown[start..].find('`') {
                let end = start + rel_end;
                let span = &markdown[start..end];
                if !span.is_empty() && !span.contains('\n') {
                    tokens.push(span.to_string());
                }
                i = end + 1;
                continue;
            }
        }
        i += 1;
    }
    tokens
}

/// Returns `true` if a backticked token looks like a repository-relative path.
fn is_repo_path_token(token: &str) -> bool {
    !token.contains(char::is_whitespace)
        && !token.contains("://")
        && REPO_PATH_PREFIXES
            .iter()
            .any(|prefix| token.starts_with(prefix))
}

/// Resolves a repository path or simple single-segment `*` glob (such as
/// `src-tauri/capabilities/*.json`) against `root`.
fn repo_path_exists(root: &Path, spec: &str) -> bool {
    let trimmed = spec.trim_end_matches('/');
    if !trimmed.contains('*') {
        return root.join(trimmed).exists();
    }
    let Some((dir_part, file_pattern)) = trimmed.rsplit_once('/') else {
        return false;
    };
    if dir_part.contains('*') {
        return false;
    }
    let dir = root.join(dir_part);
    let Ok(entries) = fs::read_dir(&dir) else {
        return false;
    };
    let Some((prefix, suffix)) = file_pattern.split_once('*') else {
        return false;
    };
    if suffix.contains('*') {
        return false;
    }
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        name.starts_with(prefix)
            && name.ends_with(suffix)
            && name.len() >= prefix.len() + suffix.len()
    })
}

/// Validates `threat_model` markdown against `root` and `tracked_modules`,
/// returning a list of concrete drift errors.
fn validate_threat_model(root: &Path, threat_model: &str, tracked_modules: &[&str]) -> Vec<String> {
    let mut errors = Vec::new();
    let tokens = extract_backticked_tokens(threat_model);
    let repo_paths: BTreeSet<String> = tokens
        .into_iter()
        .filter(|t| is_repo_path_token(t))
        .collect();

    if repo_paths.is_empty() {
        errors.push(
            "no backticked repository paths found in docs/security/threat-model.md".to_string(),
        );
        return errors;
    }

    for path in &repo_paths {
        if !repo_path_exists(root, path) {
            errors.push(format!(
                "docs/security/threat-model.md cites `{path}`, which does not exist in the repository"
            ));
        }
    }

    for &module in tracked_modules {
        let normalized = module.trim_end_matches('/');
        let documented = repo_paths
            .iter()
            .any(|cited| cited.trim_end_matches('/') == normalized);
        if !documented {
            errors.push(format!(
                "tracked security surface `{module}` is missing from docs/security/threat-model.md"
            ));
        }
    }

    errors
}

/// Validates that `armored` is a well-formed ASCII-armored PGP public key block.
fn validate_armored_pgp_public_key(armored: &str) -> Result<(), String> {
    const BEGIN: &str = "-----BEGIN PGP PUBLIC KEY BLOCK-----";
    const END: &str = "-----END PGP PUBLIC KEY BLOCK-----";

    let lines: Vec<&str> = armored.lines().map(str::trim_end).collect();
    let begin_idx = lines
        .iter()
        .position(|&l| l == BEGIN)
        .ok_or_else(|| format!("missing `{BEGIN}` header"))?;
    let end_idx = lines
        .iter()
        .rposition(|&l| l == END)
        .ok_or_else(|| format!("missing `{END}` footer"))?;
    if end_idx <= begin_idx + 1 {
        return Err("armored PGP block has no body".to_string());
    }

    // RFC 4880 ASCII armor: optional headers, blank line, base64 payload, CRC24 (`=XXXX`).
    let body = &lines[begin_idx + 1..end_idx];
    let blank_idx = body
        .iter()
        .position(|l| l.is_empty())
        .ok_or_else(|| "missing blank separator line after PGP armor header".to_string())?;
    let payload_lines: Vec<&str> = body[blank_idx + 1..]
        .iter()
        .copied()
        .filter(|l| !l.is_empty())
        .collect();
    if payload_lines.len() < 2 {
        return Err("armored PGP block body is too short".to_string());
    }

    let crc = *payload_lines.last().expect("checked len >= 2");
    if !crc.starts_with('=')
        || crc.len() != 5
        || !crc[1..]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
    {
        return Err(format!("invalid PGP armor CRC24 line: `{crc}`"));
    }

    let b64_lines = &payload_lines[..payload_lines.len() - 1];
    let b64: String = b64_lines.concat();
    if b64.len() < 64 {
        return Err("armored PGP public key payload is unexpectedly short".to_string());
    }
    if !b64
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
    {
        return Err("armored PGP public key payload contains non-base64 characters".to_string());
    }

    Ok(())
}

/// Validates that `doc` does not contain stale pre-release placeholder
/// replacement instructions.
fn validate_release_signing_doc(doc: &str) -> Vec<String> {
    let lower = doc.to_ascii_lowercase();
    let mut errors = Vec::new();
    for &phrase in FORBIDDEN_SIGNING_DOC_PHRASES {
        if lower.contains(phrase) {
            errors.push(format!(
                "docs/RELEASE_SIGNING.md still contains stale placeholder-replacement text: `{phrase}`"
            ));
        }
    }
    errors
}

#[test]
fn threat_model_paths_exist_and_tracked_surfaces_are_documented() {
    let root = repo_root();
    let path = root.join("docs/security/threat-model.md");
    let content = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} must be readable: {e}", path.display()));

    let errors = validate_threat_model(&root, &content, TRACKED_SECURITY_MODULES);
    assert!(
        errors.is_empty(),
        "threat-model drift detected:\n- {}",
        errors.join("\n- ")
    );
}

#[test]
fn threat_model_validator_rejects_broken_paths_and_missing_surfaces() {
    let root = repo_root();
    let broken_doc = "| Broken | `src-tauri/src/does_not_exist_ever.rs` |\n";
    let errors = validate_threat_model(&root, broken_doc, &["src-tauri/src/browser/policy.rs"]);
    assert!(
        errors
            .iter()
            .any(|e| e.contains("src-tauri/src/does_not_exist_ever.rs")),
        "expected broken path error, got: {errors:?}"
    );
    assert!(
        errors
            .iter()
            .any(|e| e.contains("src-tauri/src/browser/policy.rs")),
        "expected missing tracked surface error, got: {errors:?}"
    );
}

#[test]
fn release_signing_keys_and_runbook_are_valid_and_non_placeholder() {
    let root = repo_root();

    // 1. Validate both committed Ed25519 minisign keys in tauri.conf.json.
    let conf_path = root.join("src-tauri/tauri.conf.json");
    let conf_raw = fs::read_to_string(&conf_path)
        .unwrap_or_else(|e| panic!("{} must be readable: {e}", conf_path.display()));
    let conf: serde_json::Value = serde_json::from_str(&conf_raw)
        .unwrap_or_else(|e| panic!("{} must be valid JSON: {e}", conf_path.display()));

    let pubkey = conf
        .pointer("/plugins/updater/pubkey")
        .and_then(serde_json::Value::as_str)
        .expect("plugins.updater.pubkey must be a non-empty string in src-tauri/tauri.conf.json");
    assert_not_placeholder_pubkey(pubkey)
        .unwrap_or_else(|e| panic!("plugins.updater.pubkey failed validation: {e}"));

    let next_pubkey = conf
        .pointer("/plugins/updater/nextPubkey")
        .and_then(serde_json::Value::as_str)
        .expect(
            "plugins.updater.nextPubkey must be a non-empty string in src-tauri/tauri.conf.json",
        );
    assert_not_placeholder_pubkey(next_pubkey)
        .unwrap_or_else(|e| panic!("plugins.updater.nextPubkey failed validation: {e}"));
    assert_ne!(
        pubkey.trim(),
        next_pubkey.trim(),
        "plugins.updater.pubkey and plugins.updater.nextPubkey must be distinct rotation keys"
    );

    // 2. Validate committed GPG public key block.
    let gpg_path = root.join("docs/security/WAYLODE_RELEASE_GPG.asc");
    let gpg_raw = fs::read_to_string(&gpg_path)
        .unwrap_or_else(|e| panic!("{} must be readable: {e}", gpg_path.display()));
    validate_armored_pgp_public_key(&gpg_raw).unwrap_or_else(|e| {
        panic!(
            "{} is not a valid armored PGP public key: {e}",
            gpg_path.display()
        )
    });

    // 3. Reject stale placeholder-replacement text in docs/RELEASE_SIGNING.md.
    let doc_path = root.join("docs/RELEASE_SIGNING.md");
    let doc_raw = fs::read_to_string(&doc_path)
        .unwrap_or_else(|e| panic!("{} must be readable: {e}", doc_path.display()));
    let doc_errors = validate_release_signing_doc(&doc_raw);
    assert!(
        doc_errors.is_empty(),
        "release signing doc drift detected:\n- {}",
        doc_errors.join("\n- ")
    );
}

#[test]
fn release_signing_validators_reject_placeholders_and_stale_prose() {
    // Synthetic WAYLODE1 placeholder key (key_id = b"WAYLODE1").
    let placeholder = "dW50cnVzdGVkIGNvbW1lbnQ6IHBsYWNlaG9sZGVyClJXV0FZTE9ERTFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQQ==";
    assert!(
        assert_not_placeholder_pubkey(placeholder).is_err(),
        "synthetic WAYLODE1 placeholder key must be rejected"
    );

    assert!(
        validate_armored_pgp_public_key("not a pgp key").is_err(),
        "invalid PGP armor must be rejected"
    );

    let stale_doc = "Before cutting the first signed release, the repository owner must replace the committed public keys.";
    let errors = validate_release_signing_doc(stale_doc);
    assert_eq!(
        errors.len(),
        FORBIDDEN_SIGNING_DOC_PHRASES.len(),
        "expected stale phrases to be rejected, got: {errors:?}"
    );
}
