//! Signed capability budget envelopes (`WAYLODE_BUDGET_ENVELOPE`) and host spend
//! cap formatting matching `Manvi/manvi/serve/budget_envelope.go` and
//! `Manvi/manvi/cmd/manvi/budget.go`.
//!
//! Format: `gpbe_<base64url-no-pad(json)>.<64-lower-hex-hmac-sha256>`
//! MAC input: `"waylode-budget-envelope-v1:" || payload_b64`

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Environment variable carrying the signed capability budget envelope.
pub const BUDGET_ENVELOPE_ENV: &str = "WAYLODE_BUDGET_ENVELOPE";
/// Legacy `GITPULSE_*` alias for [`BUDGET_ENVELOPE_ENV`].
pub const LEGACY_BUDGET_ENVELOPE_ENV: &str = "GITPULSE_BUDGET_ENVELOPE";
/// Environment variable overriding the path to the per-profile HMAC key file.
pub const BUDGET_KEY_PATH_ENV: &str = "WAYLODE_BUDGET_KEY_PATH";
/// Prefix on every signed budget envelope so logs/errors can scrub it unconditionally.
pub const BUDGET_ENVELOPE_PREFIX: &str = "gpbe_";
/// Per-profile 256-bit HMAC key filename inside the config dir.
pub const BUDGET_KEY_FILE: &str = "budget-envelope.key";

/// Manvi CLI spend cap environment variables (`Manvi/manvi/cmd/manvi/budget.go`).
pub const MANVI_BUDGET_DAILY_USD_ENV: &str = "MANVI_BUDGET_DAILY_USD";
pub const MANVI_BUDGET_RUN_USD_ENV: &str = "MANVI_BUDGET_RUN_USD";

const BUDGET_HMAC_DOMAIN_PREFIX: &[u8] = b"waylode-budget-envelope-v1:";
const BUDGET_ENVELOPE_VERSION: u32 = 1;
const MAX_BUDGET_ENVELOPE_BYTES: usize = 4096;
const MAX_BUDGET_ROOT_TASK_ID_BYTES: usize = 128;
const MIN_SCRUB_BUDGET_ENVELOPE_BODY: usize = 16;
const MAX_USD_AMOUNT: f64 = 1_000_000.0;
const NANO_PER_USD: f64 = 1_000_000_000.0;

/// Default envelope ceilings when issuing a fresh sidecar launch token.
pub const DEFAULT_REMAINING_DEPTH: u32 = 4;
pub const DEFAULT_REMAINING_SPAWNS: u32 = 32;
pub const DEFAULT_REMAINING_VERIFICATIONS: u32 = 64;
pub const DEFAULT_ENVELOPE_TTL_MS: u64 = 24 * 60 * 60 * 1000;

/// Wire claims mirroring `Manvi/manvi/serve/budget_envelope.go:BudgetEnvelopeClaims`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetEnvelopeClaims {
    pub v: u32,
    pub root_task_id: String,
    pub remaining_depth: u32,
    pub remaining_spawns: u32,
    pub remaining_verifications: u32,
    pub usd_ceiling_nano: u64,
    pub expires_at_ms: u64,
    pub issuer: String,
}

impl BudgetEnvelopeClaims {
    /// Builds default launch claims for a sidecar session with an optional USD ceiling.
    pub fn for_sidecar_launch(root_task_id: String, usd_ceiling: Option<f64>, now_ms: u64) -> Self {
        let usd_ceiling_nano = usd_ceiling
            .filter(|v| v.is_finite() && *v > 0.0 && *v <= MAX_USD_AMOUNT)
            .map(|v| (v * NANO_PER_USD).round() as u64)
            .unwrap_or(0);
        Self {
            v: BUDGET_ENVELOPE_VERSION,
            root_task_id,
            remaining_depth: DEFAULT_REMAINING_DEPTH,
            remaining_spawns: DEFAULT_REMAINING_SPAWNS,
            remaining_verifications: DEFAULT_REMAINING_VERIFICATIONS,
            usd_ceiling_nano,
            expires_at_ms: now_ms.saturating_add(DEFAULT_ENVELOPE_TTL_MS),
            issuer: "waylode-host".to_string(),
        }
    }
}

fn validate_budget_claims(claims: &BudgetEnvelopeClaims) -> Result<(), String> {
    if claims.v != BUDGET_ENVELOPE_VERSION {
        return Err(format!("unsupported budget envelope version {}", claims.v));
    }
    let tid = claims.root_task_id.trim();
    if tid.is_empty()
        || tid.len() > MAX_BUDGET_ROOT_TASK_ID_BYTES
        || tid.contains(['\0', '\r', '\n'])
    {
        return Err("budget envelope root_task_id is invalid".to_string());
    }
    let issuer = claims.issuer.trim();
    if issuer.is_empty() || issuer.len() > 64 {
        return Err("budget envelope issuer is invalid".to_string());
    }
    Ok(())
}

/// RFC 2104 HMAC-SHA256 over `waylode-budget-envelope-v1:<payload_b64>`.
fn compute_budget_mac(key: &[u8; 32], payload_b64: &str) -> [u8; 32] {
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..32 {
        ipad[i] ^= key[i];
        opad[i] ^= key[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(BUDGET_HMAC_DOMAIN_PREFIX);
    inner.update(payload_b64.as_bytes());
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let outer_hash = outer.finalize();

    let mut out = [0u8; 32];
    out.copy_from_slice(&outer_hash);
    out
}

fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

fn hex_encode_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode_32(raw: &str) -> Result<[u8; 32], String> {
    let bytes = raw.as_bytes();
    if bytes.len() != 64 {
        return Err("expected 64 hex characters".to_string());
    }
    let mut out = [0u8; 32];
    for i in 0..32 {
        let hi = hex_nibble(bytes[i * 2])?;
        let lo = hex_nibble(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Result<u8, String> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err("invalid hex character".to_string()),
    }
}

/// Signs `claims` into a `gpbe_<b64url>.<64-hex>` token matching Manvi's `SignBudgetEnvelope`.
pub fn sign_budget_envelope(
    claims: &BudgetEnvelopeClaims,
    key: &[u8; 32],
) -> Result<String, String> {
    validate_budget_claims(claims)?;
    let raw = serde_json::to_vec(claims).map_err(|e| format!("marshal budget envelope: {e}"))?;
    let payload_b64 = URL_SAFE_NO_PAD.encode(raw);
    let sig = compute_budget_mac(key, &payload_b64);
    let token = format!(
        "{BUDGET_ENVELOPE_PREFIX}{payload_b64}.{}",
        hex_encode_lower(&sig)
    );
    if token.len() > MAX_BUDGET_ENVELOPE_BYTES {
        return Err("budget envelope exceeds maximum size".to_string());
    }
    Ok(token)
}

/// Verifies the HMAC-SHA256 signature, format, and expiry of `token` at `now_ms`.
pub fn verify_budget_envelope_at(
    token: &str,
    key: &[u8; 32],
    now_ms: u64,
) -> Result<BudgetEnvelopeClaims, String> {
    let trimmed = token.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_BUDGET_ENVELOPE_BYTES {
        return Err("invalid or missing budget envelope".to_string());
    }
    let Some(body) = trimmed.strip_prefix(BUDGET_ENVELOPE_PREFIX) else {
        return Err("invalid budget envelope prefix".to_string());
    };
    let Some((payload_b64, sig_hex)) = body.split_once('.') else {
        return Err("malformed budget envelope structure".to_string());
    };
    if payload_b64.is_empty() || sig_hex.contains('.') {
        return Err("malformed budget envelope structure".to_string());
    }
    if sig_hex.len() != 64 || sig_hex.bytes().any(|b| b.is_ascii_uppercase()) {
        return Err("malformed budget envelope signature".to_string());
    }
    let provided_mac =
        hex_decode_32(sig_hex).map_err(|_| "malformed budget envelope signature".to_string())?;
    let expected_mac = compute_budget_mac(key, payload_b64);
    if !ct_eq_32(&provided_mac, &expected_mac) {
        return Err("budget envelope signature verification failed".to_string());
    }
    let payload_bytes = URL_SAFE_NO_PAD
        .decode(payload_b64)
        .map_err(|_| "malformed budget envelope payload encoding".to_string())?;
    let claims: BudgetEnvelopeClaims = serde_json::from_slice(&payload_bytes)
        .map_err(|_| "malformed budget envelope payload JSON".to_string())?;
    validate_budget_claims(&claims)?;
    if claims.expires_at_ms <= now_ms {
        return Err("budget envelope has expired".to_string());
    }
    Ok(claims)
}

/// Loads a 64-hex-char 32-byte HMAC key from `path`.
pub fn load_budget_key_at(path: &Path) -> Result<[u8; 32], String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("read budget envelope key {}: {e}", path.display()))?;
    hex_decode_32(raw.trim()).map_err(|_| "budget envelope signing key is malformed".to_string())
}

/// Loads `budget-envelope.key` from `config_dir`, or generates and persists a
/// new 256-bit key with `0o600` permissions if absent.
pub fn ensure_budget_key_in_dir(config_dir: &Path) -> Result<([u8; 32], PathBuf), String> {
    let path = config_dir.join(BUDGET_KEY_FILE);
    if path.is_file() {
        let key = load_budget_key_at(&path)?;
        return Ok((key, path));
    }
    let mut key = [0u8; 32];
    getrandom::fill(&mut key).map_err(|e| format!("generate budget envelope signing key: {e}"))?;
    let encoded = format!("{}\n", hex_encode_lower(&key));
    crate::insights::spend::write_private_file_atomic(&path, encoded.as_bytes(), BUDGET_KEY_FILE)?;
    Ok((key, path))
}

/// Resolves an existing budget signing key without creating files on disk.
/// Checks `WAYLODE_BUDGET_KEY_PATH` first, then `<config_dir>/budget-envelope.key`.
pub fn resolve_existing_budget_key(
    key_path_override: Option<&Path>,
    config_dir: Option<&Path>,
) -> Option<([u8; 32], PathBuf)> {
    if let Some(p) = key_path_override {
        if !p.as_os_str().is_empty() {
            if let Ok(key) = load_budget_key_at(p) {
                return Some((key, p.to_path_buf()));
            }
        }
    }
    if let Some(dir) = config_dir {
        let candidate = dir.join(BUDGET_KEY_FILE);
        if candidate.is_file() {
            if let Ok(key) = load_budget_key_at(&candidate) {
                return Some((key, candidate));
            }
        }
    }
    None
}

/// Formats a dollar cap as a plain decimal matching Manvi's `usdPattern`
/// (`^([0-9]{1,7})(?:\.([0-9]{1,9}))?$`). Rejects non-finite, zero, negative,
/// or out-of-range values.
pub fn format_plain_usd(usd: f64) -> Option<String> {
    if !usd.is_finite() || usd <= 0.0 || usd > MAX_USD_AMOUNT {
        return None;
    }
    let nano = (usd * NANO_PER_USD).round() as u64;
    if nano == 0 || nano > 1_000_000 * 1_000_000_000 {
        return None;
    }
    let whole = nano / 1_000_000_000;
    let frac = nano % 1_000_000_000;
    if frac == 0 {
        Some(whole.to_string())
    } else {
        let frac_str = format!("{frac:09}");
        let trimmed = frac_str.trim_end_matches('0');
        Some(format!("{whole}.{trimmed}"))
    }
}

/// Returns current Unix epoch milliseconds.
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Unconditionally replaces any `gpbe_<payload>.<sig>` token with `<redacted>`,
/// matching `Manvi/manvi/serve/budget_envelope.go:ScrubBudgetEnvelopes`.
pub fn scrub_budget_envelopes(input: &str) -> String {
    if !input.contains(BUDGET_ENVELOPE_PREFIX) {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find(BUDGET_ENVELOPE_PREFIX) {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + BUDGET_ENVELOPE_PREFIX.len()..];
        let body_len = after
            .bytes()
            .take(MAX_BUDGET_ENVELOPE_BYTES)
            .take_while(|&c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
            .count();
        if body_len >= MIN_SCRUB_BUDGET_ENVELOPE_BODY {
            out.push_str("<redacted>");
            rest = &after[body_len..];
        } else {
            out.push_str(BUDGET_ENVELOPE_PREFIX);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_and_verify_round_trip() {
        let key = [0x42u8; 32];
        let claims = BudgetEnvelopeClaims {
            v: 1,
            root_task_id: "sidecar-launch-1".into(),
            remaining_depth: 4,
            remaining_spawns: 32,
            remaining_verifications: 64,
            usd_ceiling_nano: 5_000_000_000,
            expires_at_ms: 2_000_000_000_000,
            issuer: "waylode-host".into(),
        };
        let token = sign_budget_envelope(&claims, &key).expect("sign");
        assert!(token.starts_with(BUDGET_ENVELOPE_PREFIX));
        let verified = verify_budget_envelope_at(&token, &key, 1_900_000_000_000).expect("verify");
        assert_eq!(verified, claims);

        // Wrong key fails.
        let wrong_key = [0x99u8; 32];
        assert!(verify_budget_envelope_at(&token, &wrong_key, 1_900_000_000_000).is_err());

        // Expired token fails.
        assert!(verify_budget_envelope_at(&token, &key, 2_000_000_000_000).is_err());
    }

    #[test]
    fn scrub_redacts_gpbe_tokens_and_preserves_short_noise() {
        let key = [0x11u8; 32];
        let claims = BudgetEnvelopeClaims::for_sidecar_launch("t-1".into(), Some(5.0), 1000);
        let token = sign_budget_envelope(&claims, &key).unwrap();
        let msg = format!("env WAYLODE_BUDGET_ENVELOPE={token} failed");
        let scrubbed = scrub_budget_envelopes(&msg);
        assert_eq!(scrubbed, "env WAYLODE_BUDGET_ENVELOPE=<redacted> failed");
        assert!(!scrubbed.contains("gpbe_"));

        // Short noise after gpbe_ is left intact.
        assert_eq!(
            scrub_budget_envelopes("prefix gpbe_short ok"),
            "prefix gpbe_short ok"
        );
    }

    #[test]
    fn format_plain_usd_formats_clean_decimals_only() {
        assert_eq!(format_plain_usd(25.0).as_deref(), Some("25"));
        assert_eq!(format_plain_usd(49.50).as_deref(), Some("49.5"));
        assert_eq!(format_plain_usd(0.0125).as_deref(), Some("0.0125"));
        assert_eq!(format_plain_usd(0.0), None);
        assert_eq!(format_plain_usd(-1.0), None);
        assert_eq!(format_plain_usd(f64::NAN), None);
        assert_eq!(format_plain_usd(f64::INFINITY), None);
        assert_eq!(format_plain_usd(1_000_001.0), None);
    }

    #[test]
    fn ensure_and_load_budget_key_round_trip() {
        let dir = tempfile::TempDir::new().unwrap();
        let (k1, p1) = ensure_budget_key_in_dir(dir.path()).expect("create key");
        assert!(p1.is_file());
        let (k2, p2) = ensure_budget_key_in_dir(dir.path()).expect("reload key");
        assert_eq!(k1, k2);
        assert_eq!(p1, p2);
        let (k3, p3) = resolve_existing_budget_key(None, Some(dir.path())).expect("resolve");
        assert_eq!(k1, k3);
        assert_eq!(p1, p3);
    }
}
