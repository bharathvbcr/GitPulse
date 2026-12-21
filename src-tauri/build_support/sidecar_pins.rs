// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Compile-time derivation of Rung 3 sidecar commit pins.
//!
//! `src-tauri/build.rs` calls these helpers to read:
//! - the vendored DevCouncil commit from `src-tauri/vendored/VENDOR.json`
//!   (`WAYLODE_DEVMAP_REV`), and
//! - the shared Manvi commit from `../sidecar-pins.json`
//!   (`WAYLODE_MANVI_REV`, `WAYLODE_MANVI_GO_INSTALL`).
//!
//! Keeping this parser in `build_support/` with zero external dependencies lets
//! both `build.rs` and the crate's own unit tests exercise the exact same
//! validation logic.

/// Validates that `sha` is an exact 40-character lowercase ASCII hexadecimal
/// Git commit SHA.
pub fn validate_full_sha<'a>(label: &str, sha: &'a str) -> Result<&'a str, String> {
    if sha.len() != 40 || !sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(format!(
            "{label} must be a 40-character lowercase hex commit SHA, got {sha:?}"
        ));
    }
    Ok(sha)
}

/// Extracts a JSON string value for `key` within `slice` (first occurrence),
/// allowing arbitrary ASCII whitespace around `:`.
fn extract_json_string<'a>(slice: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\"");
    let mut search = slice;
    while let Some(pos) = search.find(&needle) {
        let after_key = &search[pos + needle.len()..];
        let trimmed = after_key.trim_start();
        if let Some(after_colon) = trimmed.strip_prefix(':') {
            let after_ws = after_colon.trim_start();
            if let Some(after_open) = after_ws.strip_prefix('"') {
                if let Some(end) = after_open.find('"') {
                    return Some(&after_open[..end]);
                }
            }
        }
        search = after_key;
    }
    None
}

/// Reads the DevCouncil commit SHA recorded for vendored `devmap-*` crates in
/// `VENDOR.json`. Fails if no `devmap-*` crate from `devcouncil` is found, if
/// any recorded commit is not a 40-char lowercase hex SHA, or if different
/// `devmap-*` crates disagree on their commit SHA.
pub fn extract_devmap_rev(vendor_json: &str) -> Result<String, String> {
    // Limit scanning to the `"crates"` section so `"contracts"` or other keys
    // cannot be mistaken for crate entries.
    let crates_section = vendor_json
        .split_once("\"crates\"")
        .map(|(_, rest)| rest)
        .ok_or_else(|| "vendored/VENDOR.json has no \"crates\" section".to_string())?;
    let crates_section = crates_section
        .split_once("\"contracts\"")
        .map(|(head, _)| head)
        .unwrap_or(crates_section);

    let mut found_rev: Option<String> = None;
    let mut cursor = crates_section;
    while let Some(pos) = cursor.find("\"name\"") {
        let entry_start = &cursor[pos..];
        let next_pos = entry_start[6..].find("\"name\"").map(|idx| idx + 6);
        let entry = match next_pos {
            Some(end) => &entry_start[..end],
            None => entry_start,
        };
        if let Some(name) = extract_json_string(entry, "name") {
            if name.starts_with("devmap-") {
                let origin = entry
                    .split_once("\"origin\"")
                    .map(|(_, rest)| rest)
                    .ok_or_else(|| {
                        format!("vendored/VENDOR.json entry {name:?} has no \"origin\" block")
                    })?;
                let repo = extract_json_string(origin, "repo").ok_or_else(|| {
                    format!("vendored/VENDOR.json entry {name:?} has no origin.repo")
                })?;
                if repo == "devcouncil" {
                    let commit = extract_json_string(origin, "commit").ok_or_else(|| {
                        format!("vendored/VENDOR.json entry {name:?} has no origin.commit")
                    })?;
                    let validated =
                        validate_full_sha(&format!("vendored/VENDOR.json {name} commit"), commit)?;
                    match &found_rev {
                        None => found_rev = Some(validated.to_string()),
                        Some(existing) if existing == validated => {}
                        Some(existing) => {
                            return Err(format!(
                                "vendored/VENDOR.json devmap-* crates disagree on DevCouncil commit: {existing} vs {validated} ({name})"
                            ));
                        }
                    }
                }
            }
        }
        match next_pos {
            Some(end) => cursor = &entry_start[end..],
            None => break,
        }
    }

    found_rev
        .ok_or_else(|| "vendored/VENDOR.json has no devcouncil devmap-* crate entry".to_string())
}

/// Reads and validates `"dc_compat_rev"` from `sidecar-pins.json`.
pub fn extract_dc_compat_rev(sidecar_pins_json: &str) -> Result<String, String> {
    let rev = extract_json_string(sidecar_pins_json, "dc_compat_rev")
        .ok_or_else(|| "sidecar-pins.json has no \"dc_compat_rev\" string field".to_string())?;
    let validated = validate_full_sha("sidecar-pins.json dc_compat_rev", rev)?;
    Ok(validated.to_string())
}

/// Reads and validates `"manvi_rev"` from `sidecar-pins.json`.
pub fn extract_manvi_rev(sidecar_pins_json: &str) -> Result<String, String> {
    let rev = extract_json_string(sidecar_pins_json, "manvi_rev")
        .ok_or_else(|| "sidecar-pins.json has no \"manvi_rev\" string field".to_string())?;
    let validated = validate_full_sha("sidecar-pins.json manvi_rev", rev)?;
    Ok(validated.to_string())
}

/// Formats the pinned `go install` target for `manvi` at `manvi_rev`.
pub fn manvi_go_install_spec(manvi_rev: &str) -> String {
    format!("github.com/bharathvbcr/Manvi/manvi/cmd/manvi@{manvi_rev}")
}
