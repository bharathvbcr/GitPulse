//! Per-daemon capability tokens and constant-time SHA-256 verification for `waylode-ptyd`.
//!
//! Security model:
//! - On startup, `waylode-ptyd` mints random 256-bit capability tokens using
//!   `getrandom`, writes them to `0600` files in its private runtime directory,
//!   and retains **only** their `Sha256` digests in memory.
//! - Plaintext token buffers are wrapped in [`zeroize::Zeroizing`] so they are
//!   scrubbed from memory on drop.
//! - Every token uses the `gpst_` prefix so existing terminal transcript and
//!   error-hint redactors scrub any accidental leakage unconditionally.
//! - Denied requests emit a structured `PERMISSION_DENIED:` error and a
//!   `security_audit` log entry with caller identity and denied operation.

use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

/// Shared capability token prefix (matches `terminal::orchestrate::SESSION_TOKEN_PREFIX`)
/// so terminal screen/transcript scrubbers redact tokens unconditionally.
pub const CAPABILITY_TOKEN_PREFIX: &str = "gpst_";
const HEX_TOKEN_LEN: usize = 64;
const FULL_TOKEN_LEN: usize = CAPABILITY_TOKEN_PREFIX.len() + HEX_TOKEN_LEN;

/// Mints a fresh 256-bit CSPRNG capability token (`gpst_<64 lowercase hex>`)
/// inside a zeroizing buffer.
pub fn mint_capability_token() -> Result<Zeroizing<String>, String> {
    let mut bytes = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *bytes)
        .map_err(|error| format!("failed to generate capability token: {error}"))?;
    let mut out = Zeroizing::new(String::with_capacity(FULL_TOKEN_LEN));
    out.push_str(CAPABILITY_TOKEN_PREFIX);
    for byte in bytes.iter() {
        use std::fmt::Write as _;
        let _ = write!(&mut *out, "{byte:02x}");
    }
    Ok(out)
}

/// Returns whether `token` has the exact `gpst_<64 lowercase hex>` shape.
pub fn is_well_formed_token(token: &str) -> bool {
    let Some(hex) = token.strip_prefix(CAPABILITY_TOKEN_PREFIX) else {
        return false;
    };
    hex.len() == HEX_TOKEN_LEN
        && hex
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// Validates token shape and returns its `Sha256` digest.
pub fn hash_capability_token(token: &str) -> Option<[u8; 32]> {
    if !is_well_formed_token(token) {
        return None;
    }
    let digest = Sha256::digest(token.as_bytes());
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    Some(out)
}

/// Constant-time equality comparison for two 32-byte SHA-256 digests.
pub fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// Constant-time verification of a candidate plaintext token against an expected SHA-256 digest.
pub fn verify_token_digest(candidate: Option<&str>, expected_digest: &[u8; 32]) -> bool {
    let Some(token) = candidate else {
        return false;
    };
    let Some(digest) = hash_capability_token(token) else {
        return false;
    };
    ct_eq_32(&digest, expected_digest)
}

/// Path to the `waylode-ptyd` controller capability token file for `protocol`.
pub fn controller_token_path(dir: &Path, protocol: u32) -> PathBuf {
    dir.join(format!("ptyd-v{protocol}.token"))
}

/// Writes `token` to `path` with strict `0600` Unix permissions.
pub fn write_token_file(path: &Path, token: &str) -> Result<(), String> {
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(path)
        .map_err(|e| format!("open token file {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    file.write_all(token.as_bytes())
        .and_then(|()| file.flush())
        .map_err(|e| format!("write token file {}: {e}", path.display()))
}

/// Reads and trims a capability token file into a zeroizing buffer.
pub fn read_token_file(path: &Path) -> Option<Zeroizing<String>> {
    let raw = Zeroizing::new(fs::read_to_string(path).ok()?);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(Zeroizing::new(trimmed.to_owned()))
}

/// Emits a structured security audit log entry and returns a structured
/// `PERMISSION_DENIED:` error message for the refused operation.
pub fn audit_denied(boundary: &str, caller: &str, operation: &str, reason: &str) -> String {
    log::warn!(
        target: "security_audit",
        "boundary={boundary} decision=deny caller={caller} operation={operation} reason={reason}"
    );
    format!("PERMISSION_DENIED: [{boundary}] operation '{operation}' refused: {reason}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minted_token_verifies_in_constant_time_and_rejects_tampered() {
        let token = mint_capability_token().expect("mint token");
        assert!(is_well_formed_token(&token));
        let digest = hash_capability_token(&token).expect("hash token");
        assert!(verify_token_digest(Some(&token), &digest));
        assert!(!verify_token_digest(None, &digest));
        assert!(!verify_token_digest(Some("not-a-token"), &digest));

        let mut tampered = token.as_str().to_owned();
        let last = tampered.pop().unwrap();
        tampered.push(if last == '0' { '1' } else { '0' });
        assert!(!verify_token_digest(Some(&tampered), &digest));
    }

    #[cfg(unix)]
    #[test]
    fn token_file_is_written_with_0600_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = controller_token_path(dir.path(), 6);
        let token = mint_capability_token().unwrap();
        write_token_file(&path, &token).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let read_back = read_token_file(&path).unwrap();
        assert_eq!(read_back.as_str(), token.as_str());
    }
}
