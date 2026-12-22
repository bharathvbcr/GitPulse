// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Build-time parser and Rust code generator for `WAYLODE_SIDECAR_VERIFYING_KEYS`.
//!
//! Kept dependency-free (`std` only) so `src-tauri/build.rs` adds zero crates to
//! `[build-dependencies]` and both `build.rs` and unit tests in `release.rs`
//! exercise the exact same strict validation logic.
//!
//! Format of `WAYLODE_SIDECAR_VERIFYING_KEYS`:
//!   - Optional: when unset or whitespace-only, generates an empty slice `&[]`
//!     so local and fork builds remain unpinned and fail closed on remote
//!     signed-manifest fetches.
//!   - Non-empty: one or more labeled `<id>=<key>` entries separated by commas
//!     and/or newlines, where `<id>` is `[A-Za-z0-9._-]{1,64}` and `<key>` is
//!     either a 64-character hex string or a strict RFC 4648 base64 string
//!     encoding an exact 32-byte raw Ed25519 public verifying key.
//!   - Never accepts private key material (PEM blocks or 64-byte keypairs).

use std::collections::BTreeSet;
use std::fmt::Write as _;

/// Maximum allowed length of a key identifier label.
const MAX_KEY_ID_LEN: usize = 64;

/// A validated build-time Ed25519 public verifying key entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedVerifyingKey {
    pub id: String,
    pub bytes: [u8; 32],
}

/// Parses `WAYLODE_SIDECAR_VERIFYING_KEYS` into a list of validated 32-byte
/// Ed25519 public verifying keys.
///
/// Empty or whitespace-only input returns `Ok(Vec::new())`. Any non-empty input
/// with malformed syntax, invalid encoding, wrong byte length, private key
/// material, all-zero key bytes, or duplicate IDs/keys fails closed with `Err`.
pub fn parse_verifying_keys(raw: &str) -> Result<Vec<ParsedVerifyingKey>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    if trimmed.contains("PRIVATE KEY") {
        return Err(
            "refusing private key material in WAYLODE_SIDECAR_VERIFYING_KEYS; only 32-byte Ed25519 public verifying keys are allowed"
                .to_string(),
        );
    }
    if trimmed.contains("BEGIN PUBLIC KEY") {
        return Err(
            "WAYLODE_SIDECAR_VERIFYING_KEYS expects labeled raw 32-byte base64 or 64-char hex keys (`id=<key>`), not SPKI PEM"
                .to_string(),
        );
    }

    let mut parsed = Vec::new();
    let mut seen_ids = BTreeSet::new();
    let mut seen_keys = BTreeSet::new();

    for (line_idx, raw_line) in trimmed.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        for raw_entry in line.split(',') {
            let entry = raw_entry.trim();
            if entry.is_empty() {
                return Err(format!(
                    "WAYLODE_SIDECAR_VERIFYING_KEYS has an empty entry on line {}",
                    line_idx + 1
                ));
            }
            let (raw_id, raw_key) = entry.split_once('=').ok_or_else(|| {
                format!(
                    "WAYLODE_SIDECAR_VERIFYING_KEYS entry {entry:?} must be labeled as `<id>=<base64-or-hex>`"
                )
            })?;
            let id = raw_id.trim();
            validate_key_id(id)?;
            if !seen_ids.insert(id.to_string()) {
                return Err(format!(
                    "WAYLODE_SIDECAR_VERIFYING_KEYS contains duplicate key id {id:?}"
                ));
            }

            let key_str = raw_key.trim();
            let bytes = decode_ed25519_public_key_bytes(id, key_str)?;
            if bytes == [0u8; 32] {
                return Err(format!(
                    "WAYLODE_SIDECAR_VERIFYING_KEYS key {id:?} must not be all-zero bytes"
                ));
            }
            if !seen_keys.insert(bytes) {
                return Err(format!(
                    "WAYLODE_SIDECAR_VERIFYING_KEYS key {id:?} duplicates key material already registered under another id"
                ));
            }

            parsed.push(ParsedVerifyingKey {
                id: id.to_string(),
                bytes,
            });
        }
    }

    Ok(parsed)
}

fn validate_key_id(id: &str) -> Result<(), String> {
    if id.is_empty() {
        return Err("WAYLODE_SIDECAR_VERIFYING_KEYS key id must not be empty".to_string());
    }
    if id.len() > MAX_KEY_ID_LEN {
        return Err(format!(
            "WAYLODE_SIDECAR_VERIFYING_KEYS key id {id:?} exceeds {MAX_KEY_ID_LEN} bytes"
        ));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(format!(
            "WAYLODE_SIDECAR_VERIFYING_KEYS key id {id:?} contains invalid characters (allowed: [A-Za-z0-9._-])"
        ));
    }
    Ok(())
}

fn decode_ed25519_public_key_bytes(id: &str, raw: &str) -> Result<[u8; 32], String> {
    if raw.is_empty() {
        return Err(format!(
            "WAYLODE_SIDECAR_VERIFYING_KEYS key {id:?} has an empty key value"
        ));
    }
    if raw.bytes().any(|b| b.is_ascii_whitespace()) {
        return Err(format!(
            "WAYLODE_SIDECAR_VERIFYING_KEYS key {id:?} must not contain whitespace"
        ));
    }

    // 64 ASCII hex chars -> 32 raw bytes.
    if raw.len() == 64 && raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return decode_hex_32(id, raw);
    }

    // Reject 128-char hex (64-byte keypair) with an explicit security error.
    if raw.len() == 128 && raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "WAYLODE_SIDECAR_VERIFYING_KEYS key {id:?} is 64 hex-encoded bytes (looks like a private keypair; expected 32-byte public key)"
        ));
    }

    let decoded = decode_base64_strict(raw).map_err(|reason| {
        format!("WAYLODE_SIDECAR_VERIFYING_KEYS key {id:?} is not valid 64-char hex or base64: {reason}")
    })?;
    if decoded.len() == 64 {
        return Err(format!(
            "WAYLODE_SIDECAR_VERIFYING_KEYS key {id:?} decoded to 64 bytes (looks like a private keypair; expected 32-byte public key)"
        ));
    }
    let arr: [u8; 32] = decoded.try_into().map_err(|v: Vec<u8>| {
        format!(
            "WAYLODE_SIDECAR_VERIFYING_KEYS key {id:?} must decode to exactly 32 bytes, got {}",
            v.len()
        )
    })?;
    Ok(arr)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_hex_32(id: &str, hex: &str) -> Result<[u8; 32], String> {
    let bytes = hex.as_bytes();
    if bytes.len() != 64 {
        return Err(format!(
            "WAYLODE_SIDECAR_VERIFYING_KEYS key {id:?} hex must be 64 characters"
        ));
    }
    let mut out = [0u8; 32];
    for i in 0..32 {
        let hi = hex_nibble(bytes[2 * i]).ok_or_else(|| {
            format!("WAYLODE_SIDECAR_VERIFYING_KEYS key {id:?} contains non-hex character")
        })?;
        let lo = hex_nibble(bytes[2 * i + 1]).ok_or_else(|| {
            format!("WAYLODE_SIDECAR_VERIFYING_KEYS key {id:?} contains non-hex character")
        })?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Strict canonical RFC 4648 standard base64 decoder (requires `=` padding when
/// length is a multiple of 4, rejects non-canonical trailing padding bits,
/// whitespace, and invalid characters).
fn decode_base64_strict(input: &str) -> Result<Vec<u8>, String> {
    let bytes = input.as_bytes();
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return Err(format!(
            "base64 length must be a positive multiple of 4 (got {})",
            bytes.len()
        ));
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    let chunks = bytes.len() / 4;
    for (idx, chunk) in bytes.as_chunks::<4>().0.iter().enumerate() {
        let is_last = idx + 1 == chunks;
        let c0 = b64_val(chunk[0]).ok_or_else(|| "invalid base64 character".to_string())?;
        let c1 = b64_val(chunk[1]).ok_or_else(|| "invalid base64 character".to_string())?;
        if chunk[2] == b'=' {
            if !is_last || chunk[3] != b'=' {
                return Err("malformed base64 padding".to_string());
            }
            if (c1 & 0x0f) != 0 {
                return Err("non-canonical trailing base64 bits".to_string());
            }
            out.push((c0 << 2) | (c1 >> 4));
        } else if chunk[3] == b'=' {
            if !is_last {
                return Err("malformed base64 padding".to_string());
            }
            let c2 = b64_val(chunk[2]).ok_or_else(|| "invalid base64 character".to_string())?;
            if (c2 & 0x03) != 0 {
                return Err("non-canonical trailing base64 bits".to_string());
            }
            out.push((c0 << 2) | (c1 >> 4));
            out.push((c1 << 4) | (c2 >> 2));
        } else {
            let c2 = b64_val(chunk[2]).ok_or_else(|| "invalid base64 character".to_string())?;
            let c3 = b64_val(chunk[3]).ok_or_else(|| "invalid base64 character".to_string())?;
            out.push((c0 << 2) | (c1 >> 4));
            out.push((c1 << 4) | (c2 >> 2));
            out.push((c2 << 6) | c3);
        }
    }
    Ok(out)
}

/// Renders the Rust source file included by `src/tool_install/release.rs` that
/// defines `PRODUCTION_SIDECAR_VERIFYING_KEYS`.
pub fn render_verifying_keys_rs(keys: &[ParsedVerifyingKey]) -> String {
    let mut out = String::new();
    out.push_str("// @generated by src-tauri/build.rs from WAYLODE_SIDECAR_VERIFYING_KEYS.\n");
    out.push_str("// Do not edit by hand.\n\n");
    out.push_str(
        "/// Compiled-in production Ed25519 verifying keys (active and optional rotation\n",
    );
    out.push_str("/// keys) for `waylode-sidecar-manifest.json`, injected at build time from\n");
    out.push_str("/// `WAYLODE_SIDECAR_VERIFYING_KEYS`.\n");
    out.push_str("///\n");
    out.push_str(
        "/// Empty on local/fork builds where `WAYLODE_SIDECAR_VERIFYING_KEYS` is unset;\n",
    );
    out.push_str(
        "/// remote signed-manifest resolution fails closed without network requests when empty.\n",
    );
    if keys.is_empty() {
        out.push_str(
            "pub const PRODUCTION_SIDECAR_VERIFYING_KEYS: &[SidecarVerifyingKey] = &[];\n",
        );
        return out;
    }

    out.push_str("pub const PRODUCTION_SIDECAR_VERIFYING_KEYS: &[SidecarVerifyingKey] = &[\n");
    for key in keys {
        let _ = writeln!(out, "    SidecarVerifyingKey {{");
        let _ = writeln!(out, "        id: {:?},", key.id);
        out.push_str("        bytes: [\n");
        for row in key.bytes.chunks(8) {
            out.push_str("            ");
            for (i, byte) in row.iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                let _ = write!(out, "0x{byte:02x},");
            }
            out.push('\n');
        }
        out.push_str("        ],\n");
        out.push_str("    },\n");
    }
    out.push_str("];\n");
    out
}
