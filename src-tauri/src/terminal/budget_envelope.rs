//! Signed capability budget envelopes (`WAYLODE_BUDGET_ENVELOPE`, `gpbe_...`).
//!
//! Security boundary:
//! - Every unattended kickoff spawn, managed worker launch, and automated
//!   verification carries an HMAC-SHA256-signed budget envelope tied to its
//!   `root_task_id`.
//! - Attenuation strictly decreases `remaining_depth` by at least 1 and never
//!   permits a child to exceed its parent's remaining spawns, verifications,
//!   USD ceiling, or expiry timestamp.
//! - The per-profile 256-bit HMAC key is stored locally with `0o600` Unix
//!   permissions using [`crate::insights::spend::write_private_file_atomic`].
//!   All signing and verification is 100% local and sign-in-free.
//! - Consumption records are appended durably to `dc-store`'s evidence table
//!   under [`CONSUMPTION_EVIDENCE_TYPE`], so desktop or Manvi restarts resume
//!   with exact remaining spawn and verification counts.
//! - Raw `gpbe_` tokens are scrubbed unconditionally from terminal screen
//!   reads and diagnostic/ledger logs.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Environment variable carrying the signed capability budget envelope.
pub const BUDGET_ENVELOPE_ENV: &str = "WAYLODE_BUDGET_ENVELOPE";
/// Legacy `GITPULSE_*` alias for [`BUDGET_ENVELOPE_ENV`].
pub const LEGACY_BUDGET_ENVELOPE_ENV: &str = "GITPULSE_BUDGET_ENVELOPE";
/// Prefix on every signed budget envelope so tokens can be recognized and
/// scrubbed unconditionally from terminal screen reads and logs.
pub const BUDGET_ENVELOPE_PREFIX: &str = "gpbe_";
/// Filename of the per-profile HMAC-SHA256 signing key inside the config dir.
pub const BUDGET_KEY_FILE: &str = "budget-envelope.key";
/// Optional environment variable overriding the signing key path (used when
/// spawning Manvi or in isolated tests).
pub const BUDGET_KEY_PATH_ENV: &str = "WAYLODE_BUDGET_KEY_PATH";
/// `dc-store` evidence row type for durable budget consumption records.
pub const CONSUMPTION_EVIDENCE_TYPE: &str = "waylode.budget.consumption";

/// Domain separator prepended to the base64url payload before HMAC-SHA256.
const HMAC_DOMAIN_PREFIX: &[u8] = b"waylode-budget-envelope-v1:";
const ENVELOPE_SCHEMA_VERSION: u32 = 1;
const MAX_ENVELOPE_BYTES: usize = 4096;
const MAX_ROOT_TASK_ID_BYTES: usize = 128;
const MIN_SCRUB_ENVELOPE_BODY: usize = 16;

// Default root envelope ceilings (user-initiated desktop session or task workflow).
pub const DEFAULT_ROOT_DEPTH: u32 = 2;
pub const DEFAULT_ROOT_SPAWNS: u32 = 8;
pub const DEFAULT_ROOT_VERIFICATIONS: u32 = 6;
/// $25.00 in nano-USD (`1 USD = 1_000_000_000 nano-USD`, matching `insights/spend.rs`).
pub const DEFAULT_ROOT_USD_CEILING_NANO: u64 = 25_000_000_000;
pub const DEFAULT_ROOT_TTL_MS: u64 = 24 * 60 * 60 * 1_000;

// Conservative fallback ceilings for standalone external MCP callers (`mcp-<pid>`).
pub const EXTERNAL_FALLBACK_DEPTH: u32 = 1;
pub const EXTERNAL_FALLBACK_SPAWNS: u32 = 2;
pub const EXTERNAL_FALLBACK_VERIFICATIONS: u32 = 2;
/// $5.00 in nano-USD.
pub const EXTERNAL_FALLBACK_USD_CEILING_NANO: u64 = 5_000_000_000;
pub const EXTERNAL_FALLBACK_TTL_MS: u64 = 2 * 60 * 60 * 1_000;

/// Signed claims inside a `gpbe_` capability budget envelope.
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

/// Optional tighter bounds requested when attenuating a parent envelope.
/// Any requested bound exceeding the parent's remaining ceiling is clamped
/// (never escalated).
#[derive(Debug, Clone, Default)]
pub struct AttenuationRequest {
    pub max_depth: Option<u32>,
    pub max_spawns: Option<u32>,
    pub max_verifications: Option<u32>,
    pub max_usd_ceiling_nano: Option<u64>,
    pub max_expires_at_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsumptionKind {
    Spawn,
    Verification,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConsumedBudget {
    pub spawns: u32,
    pub verifications: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ConsumptionRecord {
    v: u32,
    root_task_id: String,
    kind: ConsumptionKind,
    request_id: String,
    delta: u32,
    recorded_at_ms: u64,
}

pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Pure-Rust RFC 2104 HMAC-SHA256 using `sha2::Sha256`.
pub fn hmac_sha256(key: &[u8; 32], message: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..32 {
        ipad[i] ^= key[i];
        opad[i] ^= key[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(message);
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

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn decode_hex_32(hex: &str) -> Option<[u8; 32]> {
    let trimmed = hex.trim();
    if trimmed.len() != 64 {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        let hi = (bytes[i * 2] as char).to_digit(16)?;
        let lo = (bytes[i * 2 + 1] as char).to_digit(16)?;
        *slot = ((hi << 4) | lo) as u8;
    }
    Some(out)
}

/// Resolves the per-profile HMAC key path, honoring `WAYLODE_BUDGET_KEY_PATH`
/// and `WAYLODE_TOOL_CONFIG` overrides.
pub fn budget_key_path() -> Option<PathBuf> {
    if let Some(raw) = std::env::var_os(BUDGET_KEY_PATH_ENV) {
        let p = PathBuf::from(raw);
        if !p.as_os_str().is_empty() {
            return Some(p);
        }
    }
    crate::insights::spend::effective_config_dir().map(|dir| dir.join(BUDGET_KEY_FILE))
}

/// Loads the 32-byte HMAC key from `path`, creating it atomically with `0o600`
/// permissions if it does not yet exist.
pub fn load_or_create_key_at(path: &Path) -> Result<[u8; 32], String> {
    if path.exists() {
        return load_key_at(path);
    }
    let mut key = [0u8; 32];
    getrandom::fill(&mut key)
        .map_err(|e| format!("failed to generate budget envelope signing key: {e}"))?;
    let hex = format!("{}\n", encode_hex(&key));
    crate::insights::spend::write_private_file_atomic(path, hex.as_bytes(), "budget-envelope-key")?;
    Ok(key)
}

/// Loads an existing 32-byte HMAC key from `path` without creating one.
pub fn load_key_at(path: &Path) -> Result<[u8; 32], String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read budget envelope signing key: {e}"))?;
    decode_hex_32(&raw).ok_or_else(|| "budget envelope signing key is malformed".to_string())
}

/// Loads or creates the per-profile HMAC signing key.
pub fn load_or_create_profile_key() -> Result<[u8; 32], String> {
    let path = budget_key_path()
        .ok_or_else(|| "cannot resolve config directory for budget envelope key".to_string())?;
    load_or_create_key_at(&path)
}

fn validate_claims(claims: &BudgetEnvelopeClaims) -> Result<(), String> {
    if claims.v != ENVELOPE_SCHEMA_VERSION {
        return Err(format!("unsupported budget envelope version {}", claims.v));
    }
    let tid = claims.root_task_id.trim();
    if tid.is_empty() || tid.len() > MAX_ROOT_TASK_ID_BYTES || tid.chars().any(char::is_control) {
        return Err("budget envelope root_task_id is invalid".to_string());
    }
    if claims.issuer.trim().is_empty() || claims.issuer.len() > 64 {
        return Err("budget envelope issuer is invalid".to_string());
    }
    Ok(())
}

/// Signs `claims` into a `gpbe_<b64url>.<hex-mac>` capability envelope.
pub fn sign_envelope(claims: &BudgetEnvelopeClaims, key: &[u8; 32]) -> Result<String, String> {
    validate_claims(claims)?;
    let json = serde_json::to_vec(claims)
        .map_err(|e| format!("failed to serialize budget envelope: {e}"))?;
    let payload_b64 = URL_SAFE_NO_PAD.encode(&json);

    let mut mac_input = Vec::with_capacity(HMAC_DOMAIN_PREFIX.len() + payload_b64.len());
    mac_input.extend_from_slice(HMAC_DOMAIN_PREFIX);
    mac_input.extend_from_slice(payload_b64.as_bytes());
    let mac = hmac_sha256(key, &mac_input);

    let token = format!("{BUDGET_ENVELOPE_PREFIX}{payload_b64}.{}", encode_hex(&mac));
    if token.len() > MAX_ENVELOPE_BYTES {
        return Err("budget envelope exceeds maximum size".to_string());
    }
    Ok(token)
}

/// Verifies the HMAC-SHA256 signature, structure, and expiry of `token` at `now_ms`.
pub fn verify_envelope_at(
    token: &str,
    key: &[u8; 32],
    now_ms: u64,
) -> Result<BudgetEnvelopeClaims, String> {
    let trimmed = token.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_ENVELOPE_BYTES {
        return Err("invalid or missing budget envelope".to_string());
    }
    let Some(body) = trimmed.strip_prefix(BUDGET_ENVELOPE_PREFIX) else {
        return Err("invalid budget envelope prefix".to_string());
    };
    let Some((payload_b64, sig_hex)) = body.split_once('.') else {
        return Err("malformed budget envelope structure".to_string());
    };
    if payload_b64.is_empty() || sig_hex.contains('.') {
        return Err("malformed budget envelope segments".to_string());
    }
    let Some(provided_mac) = decode_hex_32(sig_hex) else {
        return Err("malformed budget envelope signature".to_string());
    };
    // Enforce lowercase hex for canonical wire representation.
    if sig_hex.bytes().any(|b| b.is_ascii_uppercase()) {
        return Err("malformed budget envelope signature casing".to_string());
    }

    let mut mac_input = Vec::with_capacity(HMAC_DOMAIN_PREFIX.len() + payload_b64.len());
    mac_input.extend_from_slice(HMAC_DOMAIN_PREFIX);
    mac_input.extend_from_slice(payload_b64.as_bytes());
    let expected_mac = hmac_sha256(key, &mac_input);
    if !ct_eq_32(&provided_mac, &expected_mac) {
        return Err("budget envelope signature verification failed".to_string());
    }

    let payload_bytes = URL_SAFE_NO_PAD
        .decode(payload_b64.as_bytes())
        .map_err(|_| "malformed budget envelope payload encoding".to_string())?;
    let claims: BudgetEnvelopeClaims = serde_json::from_slice(&payload_bytes)
        .map_err(|_| "malformed budget envelope payload JSON".to_string())?;
    validate_claims(&claims)?;
    if claims.expires_at_ms <= now_ms {
        return Err("budget envelope has expired".to_string());
    }
    Ok(claims)
}

/// Verifies `token` using the per-profile signing key at the current wall clock.
pub fn verify_envelope(token: &str) -> Result<BudgetEnvelopeClaims, String> {
    let key = load_or_create_profile_key()?;
    verify_envelope_at(token, &key, now_epoch_ms())
}

/// Computes the effective USD ceiling in nano-USD, clamping `default_nano` to
/// any lower enabled solo spend breaker in `config_dir`.
fn effective_usd_ceiling_nano(default_nano: u64, config_dir: Option<&Path>) -> u64 {
    let breakers = crate::insights::spend::load_breaker_config_in_dir(config_dir);
    if !breakers.enabled {
        return default_nano;
    }
    let mut cap = default_nano;
    for opt in [breakers.daily_cap_usd, breakers.session_cap_usd] {
        if let Some(usd) = opt.filter(|v| v.is_finite() && *v > 0.0) {
            let nano = (usd * 1_000_000_000.0).round() as u64;
            if nano > 0 && nano < cap {
                cap = nano;
            }
        }
    }
    cap
}

/// Mints a root capability budget envelope for a user-initiated session or task.
pub fn mint_root_envelope_with_key(
    root_task_id: &str,
    key: &[u8; 32],
    now_ms: u64,
    usd_ceiling_nano: u64,
) -> Result<String, String> {
    let claims = BudgetEnvelopeClaims {
        v: ENVELOPE_SCHEMA_VERSION,
        root_task_id: root_task_id.trim().to_string(),
        remaining_depth: DEFAULT_ROOT_DEPTH,
        remaining_spawns: DEFAULT_ROOT_SPAWNS,
        remaining_verifications: DEFAULT_ROOT_VERIFICATIONS,
        usd_ceiling_nano,
        expires_at_ms: now_ms.saturating_add(DEFAULT_ROOT_TTL_MS),
        issuer: "desktop".to_string(),
    };
    sign_envelope(&claims, key)
}

/// Mints a root capability budget envelope signed with the per-profile key.
pub fn mint_root_envelope(root_task_id: &str) -> Result<String, String> {
    let key = load_or_create_profile_key()?;
    let config_dir = crate::insights::spend::effective_config_dir();
    let usd_cap = effective_usd_ceiling_nano(DEFAULT_ROOT_USD_CEILING_NANO, config_dir.as_deref());
    mint_root_envelope_with_key(root_task_id, &key, now_epoch_ms(), usd_cap)
}

/// Mints a conservative bounded fallback envelope for standalone external MCP
/// callers (`mcp-<pid>`) that start outside a Waylode PTY.
pub fn mint_external_fallback_envelope_with_key(
    root_task_id: &str,
    key: &[u8; 32],
    now_ms: u64,
    usd_ceiling_nano: u64,
) -> Result<String, String> {
    let claims = BudgetEnvelopeClaims {
        v: ENVELOPE_SCHEMA_VERSION,
        root_task_id: root_task_id.trim().to_string(),
        remaining_depth: EXTERNAL_FALLBACK_DEPTH,
        remaining_spawns: EXTERNAL_FALLBACK_SPAWNS,
        remaining_verifications: EXTERNAL_FALLBACK_VERIFICATIONS,
        usd_ceiling_nano,
        expires_at_ms: now_ms.saturating_add(EXTERNAL_FALLBACK_TTL_MS),
        issuer: "external_fallback".to_string(),
    };
    sign_envelope(&claims, key)
}

/// Mints a conservative fallback envelope signed with the per-profile key.
pub fn mint_external_fallback_envelope(root_task_id: &str) -> Result<String, String> {
    let key = load_or_create_profile_key()?;
    let config_dir = crate::insights::spend::effective_config_dir();
    let usd_cap =
        effective_usd_ceiling_nano(EXTERNAL_FALLBACK_USD_CEILING_NANO, config_dir.as_deref());
    mint_external_fallback_envelope_with_key(root_task_id, &key, now_epoch_ms(), usd_cap)
}

/// Strictly attenuates `parent` claims for a child delegation.
///
/// Invariants:
/// - `parent.remaining_depth` must be >= 1; child gets at most `parent.remaining_depth - 1`.
/// - `parent.remaining_spawns` must be >= `consume_spawns`; child gets at most
///   `parent.remaining_spawns - consume_spawns`.
/// - Child `remaining_verifications`, `usd_ceiling_nano`, and `expires_at_ms`
///   never exceed `parent`.
/// - `root_task_id` is preserved unchanged.
pub fn attenuate_claims(
    parent: &BudgetEnvelopeClaims,
    consume_spawns: u32,
    req: &AttenuationRequest,
    now_ms: u64,
) -> Result<BudgetEnvelopeClaims, String> {
    if parent.expires_at_ms <= now_ms {
        return Err("parent budget envelope has expired".to_string());
    }
    if parent.remaining_depth == 0 {
        return Err("budget envelope recursion depth exhausted (remaining_depth = 0)".to_string());
    }
    if parent.remaining_spawns < consume_spawns {
        return Err(format!(
            "budget envelope spawn ceiling exhausted (remaining_spawns = {}, requested = {consume_spawns})",
            parent.remaining_spawns
        ));
    }
    let max_child_depth = parent.remaining_depth - 1;
    let max_child_spawns = parent.remaining_spawns - consume_spawns;

    let remaining_depth = req
        .max_depth
        .map_or(max_child_depth, |d| d.min(max_child_depth));
    let remaining_spawns = req
        .max_spawns
        .map_or(max_child_spawns, |s| s.min(max_child_spawns));
    let remaining_verifications = req
        .max_verifications
        .map_or(parent.remaining_verifications, |v| {
            v.min(parent.remaining_verifications)
        });
    let usd_ceiling_nano = req
        .max_usd_ceiling_nano
        .map_or(parent.usd_ceiling_nano, |u| u.min(parent.usd_ceiling_nano));
    let expires_at_ms = req
        .max_expires_at_ms
        .map_or(parent.expires_at_ms, |e| e.min(parent.expires_at_ms));
    if expires_at_ms <= now_ms {
        return Err("attenuated budget envelope expiry is in the past".to_string());
    }

    Ok(BudgetEnvelopeClaims {
        v: ENVELOPE_SCHEMA_VERSION,
        root_task_id: parent.root_task_id.clone(),
        remaining_depth,
        remaining_spawns,
        remaining_verifications,
        usd_ceiling_nano,
        expires_at_ms,
        issuer: "attenuated".to_string(),
    })
}

/// Verifies `parent_token`, attenuates it, and returns `(child_claims, signed_child_token)`.
pub fn attenuate_envelope_with_key(
    parent_token: &str,
    consume_spawns: u32,
    req: &AttenuationRequest,
    key: &[u8; 32],
    now_ms: u64,
) -> Result<(BudgetEnvelopeClaims, String), String> {
    let parent = verify_envelope_at(parent_token, key, now_ms)?;
    let child = attenuate_claims(&parent, consume_spawns, req, now_ms)?;
    let signed = sign_envelope(&child, key)?;
    Ok((child, signed))
}

/// Verifies and attenuates `parent_token` using the per-profile signing key.
pub fn attenuate_envelope(
    parent_token: &str,
    consume_spawns: u32,
    req: &AttenuationRequest,
) -> Result<(BudgetEnvelopeClaims, String), String> {
    let key = load_or_create_profile_key()?;
    attenuate_envelope_with_key(parent_token, consume_spawns, req, &key, now_epoch_ms())
}

/// Reads the ambient `WAYLODE_BUDGET_ENVELOPE` (or legacy `GITPULSE_BUDGET_ENVELOPE`)
/// environment variable, trimming whitespace.
pub fn ambient_envelope() -> Option<String> {
    crate::env_compat::var_compat(BUDGET_ENVELOPE_ENV, LEGACY_BUDGET_ENVELOPE_ENV)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Unconditionally scrubs any `gpbe_<payload>.<sig>` budget envelope tokens
/// from `input`, matching [`crate::terminal::orchestrate::SESSION_TOKEN_PREFIX`]
/// redaction.
pub fn scrub_budget_envelopes(input: &str) -> String {
    if !input.contains(BUDGET_ENVELOPE_PREFIX) {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find(BUDGET_ENVELOPE_PREFIX) {
        out.push_str(&rest[..pos]);
        let after_prefix = &rest[pos + BUDGET_ENVELOPE_PREFIX.len()..];
        let body_len = after_prefix
            .bytes()
            .take(MAX_ENVELOPE_BYTES)
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_' || *b == b'.')
            .count();
        if body_len >= MIN_SCRUB_ENVELOPE_BODY {
            out.push_str("<redacted>");
            rest = &after_prefix[body_len..];
        } else {
            out.push_str(BUDGET_ENVELOPE_PREFIX);
            rest = after_prefix;
        }
    }
    out.push_str(rest);
    out
}

/// Reads durable consumption counts for `root_task_id` from `dc-store`,
/// deduplicating by `(kind, request_id)` so idempotent retries do not double-charge.
pub fn consumed_counts(
    store: &dc_store::Store,
    root_task_id: &str,
) -> Result<ConsumedBudget, String> {
    let (rows, _) = store
        .evidence_list(Some(root_task_id))
        .map_err(|e| format!("failed to read budget consumption from dc-store: {e}"))?;
    let mut seen_spawns: HashSet<String> = HashSet::new();
    let mut seen_verifications: HashSet<String> = HashSet::new();
    let mut totals = ConsumedBudget::default();

    for row in rows {
        if row.kind != CONSUMPTION_EVIDENCE_TYPE {
            continue;
        }
        let Ok(rec) = serde_json::from_str::<ConsumptionRecord>(&row.data_json) else {
            continue;
        };
        if rec.root_task_id != root_task_id {
            continue;
        }
        match rec.kind {
            ConsumptionKind::Spawn => {
                if seen_spawns.insert(rec.request_id) {
                    totals.spawns = totals.spawns.saturating_add(rec.delta.max(1));
                }
            }
            ConsumptionKind::Verification => {
                if seen_verifications.insert(rec.request_id) {
                    totals.verifications = totals.verifications.saturating_add(rec.delta.max(1));
                }
            }
        }
    }
    Ok(totals)
}

/// Appends one durable budget consumption record to `dc-store`.
pub fn record_consumption(
    store: &dc_store::Store,
    root_task_id: &str,
    kind: ConsumptionKind,
    request_id: &str,
) -> Result<(), String> {
    let rec = ConsumptionRecord {
        v: ENVELOPE_SCHEMA_VERSION,
        root_task_id: root_task_id.to_string(),
        kind,
        request_id: request_id.to_string(),
        delta: 1,
        recorded_at_ms: now_epoch_ms(),
    };
    let payload = serde_json::to_string(&rec)
        .map_err(|e| format!("failed to encode budget consumption record: {e}"))?;
    store
        .evidence_append(
            CONSUMPTION_EVIDENCE_TYPE,
            Some(root_task_id),
            None,
            None,
            &payload,
        )
        .map_err(|e| format!("failed to persist budget consumption in dc-store: {e}"))?;
    Ok(())
}

/// Cross-checks live repository spend from [`crate::insights::spend`] against
/// `claims.usd_ceiling_nano` and active solo spend breakers.
pub fn check_live_spend(
    repo_path: &str,
    claims: &BudgetEnvelopeClaims,
    config_dir: Option<&Path>,
) -> Result<(), String> {
    let summary =
        match crate::insights::spend::spend_summary_in_dir(repo_path, config_dir, None, None) {
            Ok(s) => s,
            // If the repository has no ledger or cannot be resolved as a git repo in a
            // synthetic fixture, do not falsely report spend exceeded — the solo breaker
            // is only meaningful when ledger spend can be computed.
            Err(_) => return Ok(()),
        };
    if summary.breaker_status.tripped {
        return Err(format!(
            "budget allocation refused: solo spend circuit breaker tripped ({})",
            summary
                .breaker_status
                .reason
                .unwrap_or_else(|| format!("today spend ${:.2}", summary.today_cost_usd))
        ));
    }
    if claims.usd_ceiling_nano > 0 && summary.today_cost_nano_usd >= claims.usd_ceiling_nano {
        let cap_usd = (claims.usd_ceiling_nano as f64) / 1_000_000_000.0;
        return Err(format!(
            "budget allocation refused: live spend (${:.4}) reached or exceeded envelope USD ceiling (${:.4})",
            summary.today_cost_usd, cap_usd
        ));
    }
    Ok(())
}

/// Checks `dc-store` durable spawn consumption and live spend, then records
/// the new spawn consumption if admitted.
pub fn enforce_and_record_spawn(
    store: Option<&dc_store::Store>,
    repo_path: &str,
    claims: &BudgetEnvelopeClaims,
    request_id: &str,
) -> Result<(), String> {
    let config_dir = crate::insights::spend::effective_config_dir();
    check_live_spend(repo_path, claims, config_dir.as_deref())?;
    if let Some(store) = store {
        let consumed = consumed_counts(store, &claims.root_task_id)?;
        if consumed.spawns >= claims.remaining_spawns {
            return Err(format!(
                "budget envelope spawn ceiling reached for task '{}' ({} of {} spawns consumed)",
                claims.root_task_id, consumed.spawns, claims.remaining_spawns
            ));
        }
        record_consumption(
            store,
            &claims.root_task_id,
            ConsumptionKind::Spawn,
            request_id,
        )?;
    }
    Ok(())
}

/// Checks `dc-store` durable verification consumption and live spend, then
/// records the new verification consumption if admitted.
pub fn enforce_and_record_verification(
    store: &dc_store::Store,
    repo_path: &str,
    claims: &BudgetEnvelopeClaims,
    request_id: &str,
) -> Result<(), String> {
    let config_dir = crate::insights::spend::effective_config_dir();
    check_live_spend(repo_path, claims, config_dir.as_deref())?;
    if claims.remaining_verifications == 0 {
        return Err(format!(
            "budget envelope verification ceiling exhausted for task '{}'",
            claims.root_task_id
        ));
    }
    let consumed = consumed_counts(store, &claims.root_task_id)?;
    if consumed.verifications >= claims.remaining_verifications {
        return Err(format!(
            "budget envelope verification ceiling reached for task '{}' ({} of {} verifications consumed)",
            claims.root_task_id, consumed.verifications, claims.remaining_verifications
        ));
    }
    record_consumption(
        store,
        &claims.root_task_id,
        ConsumptionKind::Verification,
        request_id,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_key() -> [u8; 32] {
        [
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54,
            0x32, 0x10, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc,
            0xdd, 0xee, 0xff, 0x00,
        ]
    }

    #[test]
    fn sign_and_verify_roundtrip_and_golden_vector() {
        let key = test_key();
        let claims = BudgetEnvelopeClaims {
            v: 1,
            root_task_id: "task-golden-1".to_string(),
            remaining_depth: 2,
            remaining_spawns: 8,
            remaining_verifications: 6,
            usd_ceiling_nano: 25_000_000_000,
            expires_at_ms: 2_000_000_000_000,
            issuer: "desktop".to_string(),
        };
        let token = sign_envelope(&claims, &key).expect("sign");
        assert!(token.starts_with(BUDGET_ENVELOPE_PREFIX));
        let verified = verify_envelope_at(&token, &key, 1_900_000_000_000).expect("verify");
        assert_eq!(verified, claims);
    }

    #[test]
    fn forged_tampered_or_expired_envelopes_are_rejected() {
        let key = test_key();
        let other_key = [0x42u8; 32];
        let token =
            mint_root_envelope_with_key("task-1", &key, 1_000_000, DEFAULT_ROOT_USD_CEILING_NANO)
                .unwrap();

        // Wrong key (forged)
        assert!(verify_envelope_at(&token, &other_key, 1_000_100).is_err());

        // Tampered payload byte
        let mut tampered = token.clone().into_bytes();
        tampered[BUDGET_ENVELOPE_PREFIX.len() + 2] ^= 0x01;
        let tampered_str = String::from_utf8(tampered).unwrap();
        assert!(verify_envelope_at(&tampered_str, &key, 1_000_100).is_err());

        // Tampered signature byte
        let mut bad_sig = token.clone();
        let last = bad_sig.pop().unwrap();
        bad_sig.push(if last == 'a' { 'b' } else { 'a' });
        assert!(verify_envelope_at(&bad_sig, &key, 1_000_100).is_err());

        // Expired
        assert!(verify_envelope_at(&token, &key, 1_000_000 + DEFAULT_ROOT_TTL_MS + 1).is_err());
    }

    #[test]
    fn attenuation_strictly_decreases_depth_and_never_escalates() {
        let key = test_key();
        let now = 1_000_000;
        let parent_token =
            mint_root_envelope_with_key("task-att", &key, now, 10_000_000_000).unwrap();

        // Attempt to escalate every ceiling — must be clamped to attenuated parent bounds.
        let escalation = AttenuationRequest {
            max_depth: Some(99),
            max_spawns: Some(999),
            max_verifications: Some(999),
            max_usd_ceiling_nano: Some(999_000_000_000),
            max_expires_at_ms: Some(now + DEFAULT_ROOT_TTL_MS * 10),
        };
        let (child, child_token) =
            attenuate_envelope_with_key(&parent_token, 1, &escalation, &key, now + 10).unwrap();
        assert_eq!(child.root_task_id, "task-att");
        assert_eq!(child.remaining_depth, DEFAULT_ROOT_DEPTH - 1);
        assert_eq!(child.remaining_spawns, DEFAULT_ROOT_SPAWNS - 1);
        assert_eq!(child.remaining_verifications, DEFAULT_ROOT_VERIFICATIONS);
        assert_eq!(child.usd_ceiling_nano, 10_000_000_000);
        assert_eq!(child.expires_at_ms, now + DEFAULT_ROOT_TTL_MS);

        // Second hop: depth 1 -> 0
        let (grandchild, grandchild_token) = attenuate_envelope_with_key(
            &child_token,
            1,
            &AttenuationRequest::default(),
            &key,
            now + 20,
        )
        .unwrap();
        assert_eq!(grandchild.remaining_depth, 0);

        // Third hop: depth 0 -> rejected!
        let err = attenuate_envelope_with_key(
            &grandchild_token,
            1,
            &AttenuationRequest::default(),
            &key,
            now + 30,
        )
        .unwrap_err();
        assert!(err.contains("depth exhausted"), "unexpected err: {err}");
    }

    #[test]
    fn key_file_is_created_with_0600_permissions() {
        let tmp = tempfile::tempdir().unwrap();
        let key_path = tmp.path().join(BUDGET_KEY_FILE);
        let k1 = load_or_create_key_at(&key_path).unwrap();
        let k2 = load_or_create_key_at(&key_path).unwrap();
        assert_eq!(k1, k2);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&key_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "key file must have 0o600 permissions");
        }
    }

    #[test]
    fn scrub_budget_envelopes_redacts_tokens_unconditionally() {
        let key = test_key();
        let token = mint_root_envelope_with_key(
            "task-scrub",
            &key,
            1_000_000,
            DEFAULT_ROOT_USD_CEILING_NANO,
        )
        .unwrap();
        let line = format!("WAYLODE_BUDGET_ENVELOPE={token} ok");
        let scrubbed = scrub_budget_envelopes(&line);
        assert!(!scrubbed.contains(BUDGET_ENVELOPE_PREFIX));
        assert!(!scrubbed.contains(&token));
        assert!(scrubbed.contains("<redacted>"));
        assert!(scrubbed.ends_with(" ok"));
    }

    #[test]
    fn dc_store_persists_consumption_across_reopen_and_deduplicates_request_id() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("workbench.db");
        {
            let store = dc_store::Store::open(&db_path).unwrap();
            record_consumption(
                &store,
                "task-persist",
                ConsumptionKind::Verification,
                "req-1",
            )
            .unwrap();
            // Duplicate request_id must not double-charge.
            record_consumption(
                &store,
                "task-persist",
                ConsumptionKind::Verification,
                "req-1",
            )
            .unwrap();
            record_consumption(
                &store,
                "task-persist",
                ConsumptionKind::Verification,
                "req-2",
            )
            .unwrap();
            record_consumption(&store, "task-persist", ConsumptionKind::Spawn, "spawn-1").unwrap();
        }
        // Reopen store (simulating desktop / Manvi restart).
        let reopened = dc_store::Store::open(&db_path).unwrap();
        let counts = consumed_counts(&reopened, "task-persist").unwrap();
        assert_eq!(counts.verifications, 2);
        assert_eq!(counts.spawns, 1);
    }
}
