// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Build-time parser and Rust code generator for `WAYLODE_SIDECAR_VERIFYING_KEYS`.
//!
//! `std` only, so `build.rs` needs no crate for it and this file's tests also run
//! on their own: `rustc --edition 2021 --test build_support/verifying_keys.rs`.
//!
//! The variable is empty (a build that cannot check signed helper downloads) or
//! holds `<id>=<key>` entries separated by commas or newlines. An id is
//! `[A-Za-z0-9._-]{1,64}`; a key is a raw 32-byte Ed25519 public key as 64 hex
//! digits or as base64. `scripts/sidecar-verifying-keys.mjs` reads the same
//! format, and `verifying_keys.cases.txt` holds both readers to it.
//!
//! No error repeats what was in the variable: it ends up in a public build log,
//! and a private key pasted by mistake must not be printed there again.

use std::collections::BTreeSet;
use std::fmt::Write as _;

/// What to do about a private key in the variable, worded as in the script.
const LEAKED: &str = "STOP: GitHub shows variables in public logs, so treat that private key as \
     leaked. Delete the variable and make a new key pair";

/// Maximum allowed length of a key identifier label.
const MAX_KEY_ID_LEN: usize = 64;

/// A validated build-time Ed25519 public verifying key entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedVerifyingKey {
    pub id: String,
    pub bytes: [u8; 32],
}

/// Parses `WAYLODE_SIDECAR_VERIFYING_KEYS`. Empty or whitespace-only input is no
/// key; anything else must be entirely well formed.
pub fn parse_verifying_keys(raw: &str) -> Result<Vec<ParsedVerifyingKey>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if trimmed.contains("PRIVATE KEY") {
        return Err(format!(
            "it holds a private key; only public keys belong here. {LEAKED}"
        ));
    }
    if trimmed.contains("BEGIN PUBLIC KEY") {
        return Err(
            "it holds a PEM block; write each key as `<id>=<32 raw bytes in base64 or hex>`"
                .to_string(),
        );
    }

    let mut parsed = Vec::new();
    let mut seen_ids = BTreeSet::new();
    let mut seen_keys = BTreeSet::new();
    let entries = trimmed
        .lines()
        .filter(|line| !line.trim().is_empty())
        .flat_map(|line| line.split(','));
    for (index, raw_entry) in entries.enumerate() {
        let fail = |what: &str| format!("entry {}: {what}", index + 1);
        let (id, key) = raw_entry
            .split_once('=')
            .ok_or_else(|| fail("must be written as `<id>=<base64-or-hex>`"))?;
        let (id, key) = (id.trim(), key.trim());
        if id.is_empty()
            || id.len() > MAX_KEY_ID_LEN
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(fail("the id must be 1 to 64 of A-Z a-z 0-9 . _ -"));
        }
        let bytes = decode_public_key(key).map_err(|what| fail(&what))?;
        if bytes == [0u8; 32] {
            return Err(fail("the key is all zeros"));
        }
        if !seen_ids.insert(id.to_string()) {
            return Err(fail("the id is already used"));
        }
        if !seen_keys.insert(bytes) {
            return Err(fail("the key is already listed under another id"));
        }
        parsed.push(ParsedVerifyingKey {
            id: id.to_string(),
            bytes,
        });
    }
    Ok(parsed)
}

fn decode_public_key(raw: &str) -> Result<[u8; 32], String> {
    let decoded = if raw.len().is_multiple_of(64)
        && !raw.is_empty()
        && raw.bytes().all(|b| b.is_ascii_hexdigit())
    {
        decode_hex(raw)
    } else {
        decode_base64_strict(raw)
    }
    .ok_or("the key is neither 64 hex digits nor base64 of 32 bytes")?;
    if decoded.len() == 64 {
        return Err(format!(
            "64 bytes look like a private key pair; a public key has 32. {LEAKED}"
        ));
    }
    if decoded.len() == 48 {
        return Err(format!(
            "48 bytes look like a private key file; a public key has 32. {LEAKED}"
        ));
    }
    let length = decoded.len();
    decoded
        .try_into()
        .map_err(|_| format!("a public key has 32 bytes, this one has {length}"))
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    hex.as_bytes()
        .chunks(2)
        .map(|pair| Some((hex_nibble(pair[0])? << 4) | hex_nibble(*pair.get(1)?)?))
        .collect()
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

/// Canonical, padded RFC 4648 base64; `None` for anything else, including
/// non-zero bits behind the last byte.
fn decode_base64_strict(input: &str) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return None;
    }
    let padding = bytes.iter().rev().take_while(|b| **b == b'=').count();
    if padding > 2 {
        return None;
    }
    let digits = &bytes[..bytes.len() - padding];
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let (mut buffer, mut bits) = (0u32, 0u32);
    for digit in digits {
        buffer = (buffer << 6) | u32::from(b64_val(*digit)?);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    (buffer == 0).then_some(out)
}

/// Renders the Rust source file included by `src/tool_install/release.rs` that
/// defines `PRODUCTION_SIDECAR_VERIFYING_KEYS`.
pub fn render_verifying_keys_rs(keys: &[ParsedVerifyingKey]) -> String {
    let mut out = String::new();
    out.push_str("// @generated by src-tauri/build.rs from WAYLODE_SIDECAR_VERIFYING_KEYS.\n");
    out.push_str("// Do not edit by hand.\n\n");
    out.push_str("/// Public keys that may sign `waylode-sidecar-manifest.json`: the only trust\n");
    out.push_str("/// root for it. Empty when the build was given none; such a build fetches no\n");
    out.push_str("/// signed manifest at all.\n");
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_the_shared_cases_say() {
        let mut seen = (0, 0);
        for line in include_str!("verifying_keys.cases.txt").lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (verdict, input) = line.split_once('|').expect("verdict|input");
            let result = parse_verifying_keys(&input.replace("\\n", "\n").replace("\\k", "KEY"));
            if let Ok(count) = verdict.parse::<usize>() {
                seen.0 += 1;
                assert_eq!(result.expect(line).len(), count, "{line}");
            } else {
                seen.1 += 1;
                assert_eq!(verdict, "reject", "{line}");
                assert!(result.is_err(), "{line}");
            }
        }
        assert!(seen.0 >= 5 && seen.1 >= 15, "{seen:?}");
    }

    #[test]
    fn hex_and_base64_name_the_same_bytes() {
        let bytes: [u8; 32] = std::array::from_fn(|i| i as u8);
        let hex = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
        let base64 = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
        for key in [hex, base64] {
            let parsed = parse_verifying_keys(&format!("a={key}")).unwrap();
            assert_eq!(parsed[0].bytes, bytes);
        }
    }

    #[test]
    fn an_error_never_repeats_the_value() {
        // Made up, in parts so that a secret scan does not take it for a key.
        let secret = concat!("q83vEjRW", "eJCrze8S", "NFZ4kKvN", "7xI0VniQ", "q83vEjRW", "eJA=");
        let seed = secret.trim_end_matches('=');
        for raw in [
            secret.to_string(),
            seed.to_string(),
            format!("{secret},{secret}"),
            format!("a={secret}{secret}"),
            format!("bad id={secret}"),
            format!("a={secret},a={secret}"),
            format!("-----BEGIN PRIVATE KEY-----\n{secret}\n-----END PRIVATE KEY-----"),
        ] {
            let error = parse_verifying_keys(&raw).unwrap_err();
            assert!(!error.contains(&seed[..8]), "{error}");
        }
    }

    #[test]
    fn renders_every_key_and_an_empty_table() {
        let none = render_verifying_keys_rs(&[]);
        assert!(none.contains(
            "pub const PRODUCTION_SIDECAR_VERIFYING_KEYS: &[SidecarVerifyingKey] = &[];"
        ));
        let two = render_verifying_keys_rs(&[
            ParsedVerifyingKey {
                id: "old".into(),
                bytes: [0xa1; 32],
            },
            ParsedVerifyingKey {
                id: "new".into(),
                bytes: [0xb2; 32],
            },
        ]);
        assert!(two.contains("id: \"old\"") && two.contains("id: \"new\""));
        assert_eq!(two.matches("0xa1,").count(), 32);
        assert_eq!(two.matches("0xb2,").count(), 32);
    }
}
