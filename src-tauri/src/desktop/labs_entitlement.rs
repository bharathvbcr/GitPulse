// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Minimal offline Ed25519 JWS verifier for short-lived Waylode Labs
//! entitlement tokens in the open-source Waylode binary.
//!
//! Intentionally contains zero proprietary Labs cloud sync, billing, or relay
//! code. It only reads a signed compact RFC 8037 EdDSA (`Ed25519`) JWS token
//! from the OS keychain (or a private `0600` local token file) and verifies its
//! signature and expiration offline against pinned Ed25519 verifying key(s) so
//! an entitled open-source install can switch in place to `labs-stable` or
//! `labs-beta`.

use crate::desktop::updater::LabsEntitlementState;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::Deserialize;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

/// OS keychain service identifier for the signed Labs entitlement token.
pub const LABS_ENTITLEMENT_KEYCHAIN_SERVICE: &str = "dev.vbcr.waylode.labs-entitlement";

/// OS keychain account identifier for the signed Labs entitlement token.
pub const LABS_ENTITLEMENT_KEYCHAIN_ACCOUNT: &str = "labs-entitlement-token";

/// Local private (`0600`) fallback filename under `~/.config/waylode/`.
pub const LABS_ENTITLEMENT_TOKEN_FILE: &str = "labs-entitlement.token";

/// Maximum accepted compact JWS token size (8 KiB).
pub const MAX_ENTITLEMENT_TOKEN_BYTES: usize = 8 * 1024;

/// Maximum allowed token lifetime (`exp - iat`): 30 days in seconds.
pub const MAX_ENTITLEMENT_TOKEN_LIFETIME_SECS: u64 = 30 * 86_400;

/// Allowed wall-clock skew tolerance for `iat` (5 minutes).
pub const CLOCK_SKEW_TOLERANCE_SECS: u64 = 300;

/// Public key derived from the all-zero `[0u8; 32]` Ed25519 seed — forbidden in
/// release builds so a synthetic zero seed can never be trusted.
const FORBIDDEN_ZERO_SEED_PUBKEY_BYTES: [u8; 32] = [
    0x3b, 0x6a, 0x27, 0xbc, 0xce, 0xb6, 0xa4, 0x2d, 0x62, 0xa3, 0xa8, 0xd0, 0x2a, 0x6f, 0x0d, 0x73,
    0x65, 0x32, 0x15, 0x77, 0x1d, 0xe2, 0x43, 0xa6, 0x3a, 0xc0, 0x48, 0xa1, 0x8b, 0x59, 0xda, 0x29,
];

/// RFC 8032 Ed25519 test vector 1 public key bytes — forbidden in release builds.
#[cfg(not(debug_assertions))]
const RFC8032_TEST_VECTOR_1_PUBKEY_BYTES: [u8; 32] = [
    0xd7, 0x5a, 0x98, 0x01, 0x82, 0xb1, 0x0a, 0xb7, 0xd5, 0x4b, 0xfe, 0xd3, 0xc9, 0x64, 0x07, 0x3a,
    0x0e, 0xe1, 0x72, 0xf3, 0xda, 0xa6, 0x23, 0x25, 0xaf, 0x02, 0x1a, 0x68, 0xf7, 0x07, 0x51, 0x1a,
];

const fn hex_nibble(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        b'A'..=b'F' => b - b'A' + 10,
        _ => panic!("WAYLODE_LABS_ENTITLEMENT_PUBKEY_HEX contains a non-hex character"),
    }
}

const fn parse_pubkey_hex_const(hex: &str) -> [u8; 32] {
    let bytes = hex.as_bytes();
    if bytes.len() != 64 {
        panic!("WAYLODE_LABS_ENTITLEMENT_PUBKEY_HEX must be 64 hex characters (32 bytes)");
    }
    let mut out = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        out[i] = (hex_nibble(bytes[i * 2]) << 4) | hex_nibble(bytes[i * 2 + 1]);
        i += 1;
    }
    out
}

const fn bytes_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut i = 0;
    while i < 32 {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

const fn resolve_pinned_entitlement_pubkey_bytes() -> Option<[u8; 32]> {
    let raw = match option_env!("WAYLODE_LABS_ENTITLEMENT_PUBKEY_HEX") {
        Some(hex) if !hex.is_empty() => Some(hex),
        _ => match option_env!("WAYLODE_RELAY_ROOT_PUBKEY_HEX") {
            Some(hex) if !hex.is_empty() => Some(hex),
            _ => None,
        },
    };
    match raw {
        Some(hex) => {
            let parsed = parse_pubkey_hex_const(hex);
            if bytes_eq_32(&parsed, &[0u8; 32]) {
                panic!("Labs entitlement verifying key must not be all zeros");
            }
            if bytes_eq_32(&parsed, &FORBIDDEN_ZERO_SEED_PUBKEY_BYTES) {
                panic!("Labs entitlement verifying key must not match [0u8; 32] public key");
            }
            #[cfg(not(debug_assertions))]
            if bytes_eq_32(&parsed, &RFC8032_TEST_VECTOR_1_PUBKEY_BYTES) {
                panic!(
                    "Labs entitlement verifying key must not match RFC 8032 test vector 1 in release builds"
                );
            }
            Some(parsed)
        }
        None => None,
    }
}

const PINNED_ENTITLEMENT_PUBKEY_BYTES: Option<[u8; 32]> = resolve_pinned_entitlement_pubkey_bytes();

/// Returns the compile-time pinned Ed25519 verifying key for Labs entitlement
/// tokens, or `None` when not configured (fail-closed).
pub fn pinned_entitlement_verifying_key() -> Option<VerifyingKey> {
    static KEY: OnceLock<Option<VerifyingKey>> = OnceLock::new();
    *KEY.get_or_init(|| {
        PINNED_ENTITLEMENT_PUBKEY_BYTES
            .as_ref()
            .and_then(|bytes| VerifyingKey::from_bytes(bytes).ok())
    })
}

#[derive(Debug, Deserialize)]
struct JwsHeader {
    alg: String,
    #[serde(default)]
    kid: Option<String>,
    #[serde(default)]
    crit: Option<serde_json::Value>,
}

/// Minimal claims verified from a short-lived signed Labs entitlement token.
/// Compatible with both dedicated short-lived Labs entitlement tokens
/// (`labs_entitled`) and relay entitlement leases (`labs_addon` / `labs_unlocked`).
#[derive(Debug, Deserialize)]
struct EntitlementTokenClaims {
    sub: String,
    #[serde(default)]
    labs_entitled: bool,
    #[serde(default)]
    labs_addon: bool,
    #[serde(default)]
    labs_unlocked: bool,
    #[serde(default)]
    revoked: bool,
    iat: u64,
    exp: u64,
    #[serde(default)]
    offline_grace_exp: Option<u64>,
}

fn decode_canonical_b64url(segment: &str) -> Result<Vec<u8>, &'static str> {
    if segment.is_empty()
        || !segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("invalid base64url segment in Labs entitlement token");
    }
    let decoded = URL_SAFE_NO_PAD
        .decode(segment.as_bytes())
        .map_err(|_| "invalid base64url encoding in Labs entitlement token")?;
    if URL_SAFE_NO_PAD.encode(&decoded) != segment {
        return Err("non-canonical base64url encoding in Labs entitlement token");
    }
    Ok(decoded)
}

fn not_entitled(reason: impl Into<String>) -> LabsEntitlementState {
    LabsEntitlementState::NotEntitled {
        reason: reason.into(),
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Verifies a compact RFC 8037 EdDSA (`Ed25519`) JWS Labs entitlement token
/// against one or more pinned `(kid, VerifyingKey)` pairs.
///
/// Fails closed (`LabsEntitlementState::NotEntitled`) on any malformed token,
/// unsupported algorithm (`alg != "EdDSA"`), `crit` header, unknown `kid`,
/// invalid/malleable signature, expired/overlong window, revoked flag, or
/// missing Labs entitlement claim.
pub fn verify_labs_entitlement_token(
    token: &str,
    verifying_keys: &[(&str, VerifyingKey)],
    now_unix: u64,
) -> LabsEntitlementState {
    let token = token.trim();
    if token.is_empty() || token.len() > MAX_ENTITLEMENT_TOKEN_BYTES {
        return not_entitled("Labs entitlement token is empty or exceeds size limit");
    }
    if token
        .bytes()
        .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return not_entitled("Labs entitlement token contains invalid control or whitespace bytes");
    }

    let mut parts = token.split('.');
    let (Some(header_b64), Some(payload_b64), Some(sig_b64), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return not_entitled("Labs entitlement token is not a 3-part compact JWS");
    };

    let header_bytes = match decode_canonical_b64url(header_b64) {
        Ok(b) => b,
        Err(msg) => return not_entitled(msg),
    };
    let header: JwsHeader = match serde_json::from_slice(&header_bytes) {
        Ok(h) => h,
        Err(_) => return not_entitled("Labs entitlement token has invalid JWS header JSON"),
    };
    if header.alg != "EdDSA" {
        return not_entitled("Labs entitlement token must use EdDSA (Ed25519)");
    }
    if header.crit.is_some() {
        return not_entitled("Labs entitlement token contains unsupported crit header");
    }

    let sig_bytes = match decode_canonical_b64url(sig_b64) {
        Ok(b) => b,
        Err(msg) => return not_entitled(msg),
    };
    let sig_arr: [u8; 64] = match sig_bytes.try_into() {
        Ok(a) => a,
        Err(_) => return not_entitled("Labs entitlement token signature must be 64 bytes"),
    };
    let signature = Signature::from_bytes(&sig_arr);

    let signing_input = format!("{header_b64}.{payload_b64}");

    // Match by `kid` if both token and key ring specify one; otherwise try all keys.
    let mut verified = false;
    for (kid, key) in verifying_keys {
        if let Some(ref token_kid) = header.kid {
            if !kid.is_empty() && token_kid != kid {
                continue;
            }
        }
        if key
            .verify_strict(signing_input.as_bytes(), &signature)
            .is_ok()
        {
            verified = true;
            break;
        }
    }
    if !verified {
        return not_entitled("Labs entitlement token signature verification failed");
    }

    let payload_bytes = match decode_canonical_b64url(payload_b64) {
        Ok(b) => b,
        Err(msg) => return not_entitled(msg),
    };
    let claims: EntitlementTokenClaims = match serde_json::from_slice(&payload_bytes) {
        Ok(c) => c,
        Err(_) => return not_entitled("Labs entitlement token has invalid claims JSON"),
    };

    if claims.sub.trim().is_empty() {
        return not_entitled("Labs entitlement token is missing subject claim");
    }
    if claims.revoked {
        return not_entitled("Labs entitlement token has been revoked");
    }
    if !(claims.labs_entitled || claims.labs_addon || claims.labs_unlocked) {
        return not_entitled("Account does not hold an active Labs entitlement");
    }
    if claims.exp <= claims.iat {
        return not_entitled("Labs entitlement token has invalid expiry window");
    }
    if claims.exp.saturating_sub(claims.iat) > MAX_ENTITLEMENT_TOKEN_LIFETIME_SECS {
        return not_entitled("Labs entitlement token exceeds maximum allowed lifetime");
    }
    if claims.iat > now_unix.saturating_add(CLOCK_SKEW_TOLERANCE_SECS) {
        return not_entitled("Labs entitlement token is not yet valid");
    }
    let effective_exp = claims
        .offline_grace_exp
        .map_or(claims.exp, |grace| claims.exp.min(grace));
    if effective_exp <= now_unix {
        return not_entitled("Labs entitlement token has expired");
    }

    LabsEntitlementState::Entitled {
        subject: Some(claims.sub),
        expires_at_unix: Some(effective_exp),
    }
}

/// Convenience helper verifying a compact JWS Labs entitlement token against a
/// single [`VerifyingKey`].
pub fn verify_labs_entitlement_token_with_key(
    token: &str,
    verifying_key: &VerifyingKey,
    now_unix: u64,
) -> LabsEntitlementState {
    verify_labs_entitlement_token(token, &[("", *verifying_key)], now_unix)
}

/// Resolves the Labs entitlement token file path under [`crate::path_layout::config_dir`].
pub(crate) fn default_token_file_path() -> Option<PathBuf> {
    crate::path_layout::config_dir().map(|dir| dir.join(LABS_ENTITLEMENT_TOKEN_FILE))
}

/// Legacy read-only token file path (`~/.config/waylode/labs-entitlement.token`)
/// consulted only when no Waylode path override is active so un-relocated macOS
/// and Windows users keep entitlement access across upgrades.
fn legacy_token_file_path() -> Option<PathBuf> {
    let home = {
        #[cfg(windows)]
        {
            crate::env_compat::absolute_base(std::env::var_os("USERPROFILE"))
        }
        #[cfg(not(windows))]
        {
            crate::env_compat::absolute_base(std::env::var_os("HOME"))
        }
    }?;
    Some(
        home.join(".config")
            .join("waylode")
            .join(LABS_ENTITLEMENT_TOKEN_FILE),
    )
}

/// Reads a Labs entitlement token from a private (`0600` on Unix) non-symlink
/// local file, failing closed on symlinks, oversized files, or world/group
/// readable permissions.
pub fn read_token_file(path: &Path) -> Result<Option<String>, String> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("cannot stat Labs entitlement token file: {err}")),
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err("refusing symlink or non-regular Labs entitlement token file".to_string());
    }
    if meta.len() > MAX_ENTITLEMENT_TOKEN_BYTES as u64 {
        return Err("Labs entitlement token file exceeds size limit".to_string());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(format!(
                "refusing Labs entitlement token file with unsafe permissions {mode:04o}"
            ));
        }
    }

    let file = std::fs::File::open(path)
        .map_err(|e| format!("cannot open Labs entitlement token file: {e}"))?;
    let mut buf = String::new();
    file.take((MAX_ENTITLEMENT_TOKEN_BYTES + 1) as u64)
        .read_to_string(&mut buf)
        .map_err(|e| format!("cannot read Labs entitlement token file: {e}"))?;
    let trimmed = buf.trim().to_string();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(trimmed))
    }
}

/// Loads a stored Labs entitlement token from [`default_token_file_path`],
/// falling back read-only to `~/.config/waylode/labs-entitlement.token` only
/// when [`crate::path_layout::any_override_active`] is false.
fn load_token_from_disk() -> Result<Option<String>, String> {
    let primary = default_token_file_path();
    if let Some(path) = primary.as_deref() {
        if let Some(token) = read_token_file(path)? {
            return Ok(Some(token));
        }
    }

    if !crate::path_layout::any_override_active() {
        if let Some(legacy) = legacy_token_file_path() {
            if primary.as_deref() != Some(legacy.as_path()) {
                return read_token_file(&legacy);
            }
        }
    }

    Ok(None)
}

/// Loads a stored Labs entitlement token non-interactively from the OS keychain
/// first, falling back to the private `0600` token file under
/// [`crate::path_layout::config_dir`] (and, when un-relocated, the legacy
/// `~/.config/waylode/` path).
fn load_stored_entitlement_token() -> Result<Option<String>, String> {
    if let Some(secret) = crate::github::forge::keychain::load_non_interactive(
        LABS_ENTITLEMENT_KEYCHAIN_SERVICE,
        LABS_ENTITLEMENT_KEYCHAIN_ACCOUNT,
    )? {
        let trimmed = secret.trim().to_string();
        if !trimmed.is_empty() {
            return Ok(Some(trimmed));
        }
    }

    load_token_from_disk()
}

/// Resolves the current open-source Waylode build's Labs entitlement state by
/// loading a short-lived signed Labs entitlement token from the OS keychain (or
/// private `0600` token file) and verifying its Ed25519 JWS signature offline
/// against the pinned verifying key.
pub fn resolve_oss_labs_entitlement() -> LabsEntitlementState {
    let Some(verifying_key) = pinned_entitlement_verifying_key() else {
        return not_entitled(
            "Labs channels require a verified Waylode Labs entitlement signing key",
        );
    };
    let token = match load_stored_entitlement_token() {
        Ok(Some(tok)) => tok,
        Ok(None) => {
            return not_entitled(
                "Labs channels require a verified Waylode Labs account entitlement",
            );
        }
        Err(reason) => return not_entitled(reason),
    };
    verify_labs_entitlement_token_with_key(&token, &verifying_key, now_unix_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn sign_test_token(signing_key: &SigningKey, header_json: &str, payload_json: &str) -> String {
        let h = URL_SAFE_NO_PAD.encode(header_json.as_bytes());
        let p = URL_SAFE_NO_PAD.encode(payload_json.as_bytes());
        let signing_input = format!("{h}.{p}");
        let sig = signing_key.sign(signing_input.as_bytes());
        let s = URL_SAFE_NO_PAD.encode(sig.to_bytes());
        format!("{h}.{p}.{s}")
    }

    #[test]
    fn valid_signed_labs_entitlement_token_returns_entitled() {
        let sk = SigningKey::from_bytes(&[0x42u8; 32]);
        let vk = sk.verifying_key();
        let now = 1_800_000_000u64;
        let token = sign_test_token(
            &sk,
            r#"{"alg":"EdDSA","kid":"labs-v1"}"#,
            r#"{"sub":"acct_1234567890abcdef","labs_entitled":true,"iat":1799999900,"exp":1800003600}"#,
        );

        let state = verify_labs_entitlement_token(&token, &[("labs-v1", vk)], now);
        assert_eq!(
            state,
            LabsEntitlementState::Entitled {
                subject: Some("acct_1234567890abcdef".to_string()),
                expires_at_unix: Some(1_800_003_600),
            }
        );
        assert!(state.is_entitled(now));
    }

    #[test]
    fn relay_lease_claims_shape_with_labs_addon_and_offline_grace_verifies() {
        let sk = SigningKey::from_bytes(&[0x43u8; 32]);
        let vk = sk.verifying_key();
        let now = 1_800_000_000u64;
        let token = sign_test_token(
            &sk,
            r#"{"alg":"EdDSA","kid":"relay-entitlement-v1"}"#,
            r#"{"sub":"acct_abcdef1234567890","labs_addon":true,"iat":1799999000,"exp":1800086400,"offline_grace_exp":1800007200}"#,
        );

        let state = verify_labs_entitlement_token(&token, &[("relay-entitlement-v1", vk)], now);
        assert_eq!(
            state,
            LabsEntitlementState::Entitled {
                subject: Some("acct_abcdef1234567890".to_string()),
                expires_at_unix: Some(1_800_007_200),
            }
        );
    }

    #[test]
    fn rejects_expired_tampered_wrong_key_alg_none_and_revoked_tokens() {
        let sk = SigningKey::from_bytes(&[0x44u8; 32]);
        let vk = sk.verifying_key();
        let other_sk = SigningKey::from_bytes(&[0x45u8; 32]);
        let now = 1_800_000_000u64;

        // Expired token
        let expired = sign_test_token(
            &sk,
            r#"{"alg":"EdDSA","kid":"k1"}"#,
            r#"{"sub":"acct_1234567890abcdef","labs_entitled":true,"iat":1799900000,"exp":1799999999}"#,
        );
        assert!(matches!(
            verify_labs_entitlement_token_with_key(&expired, &vk, now),
            LabsEntitlementState::NotEntitled { .. }
        ));

        // Wrong signing key
        let wrong_key = sign_test_token(
            &other_sk,
            r#"{"alg":"EdDSA","kid":"k1"}"#,
            r#"{"sub":"acct_1234567890abcdef","labs_entitled":true,"iat":1799999900,"exp":1800003600}"#,
        );
        assert!(matches!(
            verify_labs_entitlement_token_with_key(&wrong_key, &vk, now),
            LabsEntitlementState::NotEntitled { .. }
        ));

        // alg: none rejected
        let alg_none = sign_test_token(
            &sk,
            r#"{"alg":"none","kid":"k1"}"#,
            r#"{"sub":"acct_1234567890abcdef","labs_entitled":true,"iat":1799999900,"exp":1800003600}"#,
        );
        assert!(matches!(
            verify_labs_entitlement_token_with_key(&alg_none, &vk, now),
            LabsEntitlementState::NotEntitled { .. }
        ));

        // Revoked claim rejected
        let revoked = sign_test_token(
            &sk,
            r#"{"alg":"EdDSA","kid":"k1"}"#,
            r#"{"sub":"acct_1234567890abcdef","labs_entitled":true,"revoked":true,"iat":1799999900,"exp":1800003600}"#,
        );
        assert!(matches!(
            verify_labs_entitlement_token_with_key(&revoked, &vk, now),
            LabsEntitlementState::NotEntitled { .. }
        ));

        // Unentitled claim rejected
        let unentitled = sign_test_token(
            &sk,
            r#"{"alg":"EdDSA","kid":"k1"}"#,
            r#"{"sub":"acct_1234567890abcdef","labs_entitled":false,"iat":1799999900,"exp":1800003600}"#,
        );
        assert!(matches!(
            verify_labs_entitlement_token_with_key(&unentitled, &vk, now),
            LabsEntitlementState::NotEntitled { .. }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn token_file_requires_0600_and_refuses_symlinks() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("labs-entitlement.token");
        std::fs::write(&path, "a.b.c\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(read_token_file(&path).unwrap().as_deref(), Some("a.b.c"));

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_token_file(&path).is_err());

        let link = dir.path().join("link.token");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(read_token_file(&link).is_err());
    }

    #[test]
    fn default_token_file_path_routes_through_path_layout_and_gates_legacy_fallback() {
        use crate::test_support::env::{bind_env, env_serial};

        let serial = env_serial();
        let root = tempfile::TempDir::new().unwrap();
        let wl_home = root.path().join("wl-home");
        let wl_cfg = root.path().join("wl-cfg");
        let host = root.path().join("host");
        let legacy_path = host
            .join(".config")
            .join("waylode")
            .join(LABS_ENTITLEMENT_TOKEN_FILE);
        std::fs::create_dir_all(legacy_path.parent().unwrap()).unwrap();
        std::fs::write(&legacy_path, "legacy.token.value\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&legacy_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }

        // Un-relocated profile (no WAYLODE_* overrides) falls back read-only to
        // ~/.config/waylode/labs-entitlement.token when primary path has no token.
        {
            let _env = bind_env(&serial)
                .remove(crate::path_layout::WAYLODE_HOME_ENV)
                .remove(crate::path_layout::WAYLODE_CONFIG_DIR_ENV)
                .remove(crate::path_layout::WAYLODE_STATE_DIR_ENV)
                .remove(crate::path_layout::WAYLODE_RUNTIME_DIR_ENV)
                .remove(crate::path_layout::WAYLODE_CACHE_DIR_ENV)
                .remove(crate::path_layout::WAYLODE_LOG_DIR_ENV)
                .remove(crate::path_layout::LEGACY_LOG_DIR_ENV)
                .set("HOME", &host)
                .set("USERPROFILE", &host)
                .set("APPDATA", host.join("AppData/Roaming"))
                .set("XDG_CONFIG_HOME", host.join("xdg-config"));
            assert_eq!(
                load_token_from_disk().unwrap().as_deref(),
                Some("legacy.token.value")
            );
        }

        // WAYLODE_HOME routes primary path under <WAYLODE_HOME>/config and
        // suppresses the host legacy fallback.
        {
            let _env = bind_env(&serial)
                .set(crate::path_layout::WAYLODE_HOME_ENV, &wl_home)
                .remove(crate::path_layout::WAYLODE_CONFIG_DIR_ENV)
                .set("HOME", &host)
                .set("USERPROFILE", &host)
                .set("APPDATA", host.join("AppData/Roaming"))
                .set("XDG_CONFIG_HOME", host.join("xdg-config"));
            assert_eq!(
                default_token_file_path(),
                Some(wl_home.join("config").join(LABS_ENTITLEMENT_TOKEN_FILE))
            );
            assert_eq!(load_token_from_disk().unwrap(), None);
        }

        // WAYLODE_CONFIG_DIR wins over WAYLODE_HOME.
        {
            let _env = bind_env(&serial)
                .set(crate::path_layout::WAYLODE_HOME_ENV, &wl_home)
                .set(crate::path_layout::WAYLODE_CONFIG_DIR_ENV, &wl_cfg);
            assert_eq!(
                default_token_file_path(),
                Some(wl_cfg.join(LABS_ENTITLEMENT_TOKEN_FILE))
            );
        }
    }
}
