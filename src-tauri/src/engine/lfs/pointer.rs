//! Git LFS v1 pointer specification parser and formatter.
//!
//! Reference: <https://github.com/git-lfs/git-lfs/blob/main/docs/spec.md>

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Canonical Git LFS v1 pointer version URI.
pub const LFS_POINTER_VERSION: &str = "https://git-lfs.github.com/spec/v1";

/// Legacy Git LFS v1 pointer version URI (Hawser) accepted on read per the LFS spec.
pub const LFS_LEGACY_POINTER_VERSION: &str = "https://hawser.github.com/spec/v1";

/// Maximum byte size of a valid Git LFS pointer file per specification.
pub const MAX_POINTER_BYTES: usize = 1024;

/// A validated Git LFS pointer file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LfsPointer {
    pub version: String,
    /// Lowercase 64-character hex SHA-256 object ID (without the `sha256:` prefix).
    pub oid: String,
    /// Object size in bytes.
    pub size: u64,
    /// Optional sorted extension metadata (`ext-0-...`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extensions: BTreeMap<String, String>,
}

/// Validates that `oid` is a canonical 64-character lowercase hexadecimal SHA-256 digest.
pub fn is_valid_oid(oid: &str) -> bool {
    oid.len() == 64
        && oid
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Returns true if `bytes` look like a valid Git LFS v1 pointer file.
pub fn is_pointer_bytes(bytes: &[u8]) -> bool {
    parse_pointer_bytes(bytes).is_some()
}

/// Parses raw bytes as a Git LFS v1 pointer, enforcing the 1024-byte spec cap and UTF-8.
pub fn parse_pointer_bytes(bytes: &[u8]) -> Option<LfsPointer> {
    if bytes.is_empty() || bytes.len() > MAX_POINTER_BYTES {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    parse_pointer(text)
}

/// Parses a Git LFS v1 pointer from UTF-8 text.
///
/// Accepts LF or CRLF line endings. Rejects duplicate required keys, invalid
/// SHA-256 OIDs, negative/non-numeric sizes, or missing required fields.
pub fn parse_pointer(text: &str) -> Option<LfsPointer> {
    if text.is_empty() || text.len() > MAX_POINTER_BYTES {
        return None;
    }

    let mut version: Option<String> = None;
    let mut oid: Option<String> = None;
    let mut size: Option<u64> = None;
    let mut extensions: BTreeMap<String, String> = BTreeMap::new();

    for raw_line in text.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        let (key, value) = line.split_once(' ')?;
        if key.is_empty() || value.is_empty() {
            return None;
        }
        match key {
            "version" => {
                if version.is_some()
                    || (value != LFS_POINTER_VERSION && value != LFS_LEGACY_POINTER_VERSION)
                {
                    return None;
                }
                version = Some(value.to_string());
            }
            "oid" => {
                if oid.is_some() {
                    return None;
                }
                let hex = value.strip_prefix("sha256:")?;
                if !is_valid_oid(hex) {
                    return None;
                }
                oid = Some(hex.to_string());
            }
            "size" => {
                if size.is_some() {
                    return None;
                }
                let parsed = value.parse::<u64>().ok()?;
                size = Some(parsed);
            }
            ext if ext.starts_with("ext-") => {
                if extensions.contains_key(ext) {
                    return None;
                }
                extensions.insert(ext.to_string(), value.to_string());
            }
            _ => {
                // Spec: unknown keys are not valid in canonical v1 pointers.
                return None;
            }
        }
    }

    Some(LfsPointer {
        version: version?,
        oid: oid?,
        size: size?,
        extensions,
    })
}

/// Formats an [`LfsPointer`] into its canonical Git LFS v1 text representation.
pub fn format_pointer(oid: &str, size: u64) -> Result<String, String> {
    if !is_valid_oid(oid) {
        return Err("Invalid LFS object ID: expected 64 lowercase hex characters".into());
    }
    Ok(format!(
        "version {LFS_POINTER_VERSION}\noid sha256:{oid}\nsize {size}\n"
    ))
}
