//! Host-side budget authority and signed capability budget envelopes for `manvi serve`.
//!
//! Answers Manvi-initiated reverse-RPC requests (`budget.reserve`,
//! `budget.transport_result`, `budget.settle`, `budget.retain`) against a
//! unified local spend ledger and Waylode's solo spend circuit breakers, and
//! signs `WAYLODE_BUDGET_ENVELOPE` tokens matching `Manvi/manvi/serve/budget_envelope.go`.

use super::protocol::{
    Request, Response, WireError, ERR_BUDGET_EXHAUSTED, OP_BUDGET_RESERVE, OP_BUDGET_RETAIN,
    OP_BUDGET_SETTLE, OP_BUDGET_TRANSPORT_RESULT,
};
use crate::insights::spend::{
    compute_cost_nano_usd, effective_config_dir, load_breaker_config_in_dir, load_pricing_catalog,
    resolve_model_pricing, write_private_file_atomic, SpendBreakerConfig, TokenUsage,
};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Environment variable carrying the signed capability budget envelope.
pub const BUDGET_ENVELOPE_ENV: &str = "WAYLODE_BUDGET_ENVELOPE";
/// Environment variable overriding the per-profile 256-bit HMAC key path.
pub const BUDGET_KEY_PATH_ENV: &str = "WAYLODE_BUDGET_KEY_PATH";
/// Environment variable enabling bidirectional host budget RPC in `manvi serve`.
pub const HOST_BUDGET_RPC_ENV: &str = "MANVI_HOST_BUDGET_RPC";
/// Daily USD spend cap environment variable read by Manvi.
pub const BUDGET_DAILY_USD_ENV: &str = "MANVI_BUDGET_DAILY_USD";
/// Per-run USD spend cap environment variable read by Manvi.
pub const BUDGET_RUN_USD_ENV: &str = "MANVI_BUDGET_RUN_USD";
/// Per-profile 256-bit HMAC key filename inside the Waylode config directory.
pub const BUDGET_KEY_FILE: &str = "budget-envelope.key";
/// Prefix on every signed budget envelope (`gpbe_<b64url>.<64-hex>`).
pub const BUDGET_ENVELOPE_PREFIX: &str = "gpbe_";
const BUDGET_HMAC_DOMAIN_PREFIX: &[u8] = b"waylode-budget-envelope-v1:";
const BUDGET_ENVELOPE_VERSION: u32 = 1;
const MAX_BUDGET_ENVELOPE_BYTES: usize = 4096;
const NANO_PER_USD: f64 = 1_000_000_000.0;

/// Strict upper bound on any single host budget RPC handler execution.
/// Strictly smaller than Manvi's `DefaultHostRPCTimeout` (5s) so a slow
/// ledger read or write fails closed instead of stalling `manvi serve`.
pub const HOST_BUDGET_RPC_TIMEOUT: Duration = Duration::from_secs(4);

/// Default envelope ceilings when Waylode spawns a `manvi serve` sidecar.
const DEFAULT_ENVELOPE_DEPTH: u32 = 6;
const DEFAULT_ENVELOPE_SPAWNS: u32 = 64;
const DEFAULT_ENVELOPE_VERIFICATIONS: u32 = 64;
const DEFAULT_ENVELOPE_TTL_MS: u64 = 24 * 60 * 60 * 1000;

/// Wire contract mirroring `Manvi/manvi/serve/budget_envelope.go:BudgetEnvelopeClaims`.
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

/// RFC 2104 HMAC-SHA256 using `sha2::Sha256` (zero extra crate dependencies).
fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut k_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let hashed = Sha256::digest(key);
        k_block[..32].copy_from_slice(&hashed);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    let outer_digest = outer.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&outer_digest);
    out
}

fn compute_budget_mac(key: &[u8; 32], payload_b64: &str) -> [u8; 32] {
    let mut msg = Vec::with_capacity(BUDGET_HMAC_DOMAIN_PREFIX.len() + payload_b64.len());
    msg.extend_from_slice(BUDGET_HMAC_DOMAIN_PREFIX);
    msg.extend_from_slice(payload_b64.as_bytes());
    hmac_sha256(key, &msg)
}

fn hex_encode_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

fn hex_decode_32(raw: &str) -> Option<[u8; 32]> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, chunk) in trimmed.as_bytes().chunks_exact(2).enumerate() {
        let s = std::str::from_utf8(chunk).ok()?;
        out[i] = u8::from_str_radix(s, 16).ok()?;
    }
    Some(out)
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Signs `claims` into a `gpbe_<b64url>.<64-hex>` token matching Manvi's
/// `SignBudgetEnvelope`.
pub fn sign_budget_envelope(
    claims: &BudgetEnvelopeClaims,
    key: &[u8; 32],
) -> Result<String, String> {
    if claims.v != BUDGET_ENVELOPE_VERSION {
        return Err(format!("unsupported budget envelope version {}", claims.v));
    }
    let tid = claims.root_task_id.trim();
    if tid.is_empty() || tid.len() > 128 || tid.contains(['\0', '\r', '\n']) {
        return Err("budget envelope root_task_id is invalid".into());
    }
    if claims.issuer.trim().is_empty() || claims.issuer.len() > 64 {
        return Err("budget envelope issuer is invalid".into());
    }
    let raw =
        serde_json::to_vec(claims).map_err(|e| format!("marshal budget envelope claims: {e}"))?;
    let payload_b64 = URL_SAFE_NO_PAD.encode(&raw);
    let mac = compute_budget_mac(key, &payload_b64);
    let token = format!(
        "{BUDGET_ENVELOPE_PREFIX}{payload_b64}.{}",
        hex_encode_lower(&mac)
    );
    if token.len() > MAX_BUDGET_ENVELOPE_BYTES {
        return Err("budget envelope exceeds maximum size".into());
    }
    Ok(token)
}

/// Verifies a signed `gpbe_<b64url>.<64-hex>` token at `now_ms`.
pub fn verify_budget_envelope_at(
    token: &str,
    key: &[u8; 32],
    now_ms: u64,
) -> Result<BudgetEnvelopeClaims, String> {
    let trimmed = token.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_BUDGET_ENVELOPE_BYTES {
        return Err("invalid or missing budget envelope".into());
    }
    let Some(body) = trimmed.strip_prefix(BUDGET_ENVELOPE_PREFIX) else {
        return Err("invalid budget envelope prefix".into());
    };
    let Some((payload_b64, sig_hex)) = body.split_once('.') else {
        return Err("malformed budget envelope structure".into());
    };
    if payload_b64.is_empty() || sig_hex.contains('.') || sig_hex != sig_hex.to_ascii_lowercase() {
        return Err("malformed budget envelope signature".into());
    }
    let provided_mac =
        hex_decode_32(sig_hex).ok_or_else(|| "malformed budget envelope signature".to_string())?;
    let expected_mac = compute_budget_mac(key, payload_b64);
    if !ct_eq(&provided_mac, &expected_mac) {
        return Err("budget envelope signature verification failed".into());
    }
    let payload_bytes = URL_SAFE_NO_PAD
        .decode(payload_b64)
        .map_err(|_| "malformed budget envelope payload encoding".to_string())?;
    let claims: BudgetEnvelopeClaims = serde_json::from_slice(&payload_bytes)
        .map_err(|_| "malformed budget envelope payload JSON".to_string())?;
    if claims.v != BUDGET_ENVELOPE_VERSION {
        return Err(format!("unsupported budget envelope version {}", claims.v));
    }
    if claims.expires_at_ms <= now_ms {
        return Err("budget envelope has expired".into());
    }
    Ok(claims)
}

/// Loads or creates the per-profile 256-bit HMAC signing key at `<dir>/budget-envelope.key`.
pub fn load_or_create_budget_key_in_dir(dir: &Path) -> Result<([u8; 32], PathBuf), String> {
    let path = dir.join(BUDGET_KEY_FILE);
    if let Ok(raw) = std::fs::read_to_string(&path) {
        if let Some(key) = hex_decode_32(&raw) {
            return Ok((key, path));
        }
    }
    let mut key = [0u8; 32];
    getrandom::fill(&mut key).map_err(|e| format!("generate budget envelope key: {e}"))?;
    let hex_key = format!("{}\n", hex_encode_lower(&key));
    write_private_file_atomic(&path, hex_key.as_bytes(), "budget-envelope-key")?;
    Ok((key, path))
}

/// Formats a positive USD cap into the plain decimal string accepted by Manvi's
/// `usdPattern` (`^([0-9]{1,7})(?:\.([0-9]{1,9}))?$`).
pub fn format_usd_env(usd: f64) -> Option<String> {
    if !usd.is_finite() || usd <= 0.0 || usd > 1_000_000.0 {
        return None;
    }
    let formatted = format!("{usd:.6}");
    let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Environment bundle injected into `manvi serve` on startup.
#[derive(Debug, Clone, Default)]
pub struct SidecarBudgetEnv {
    pub envelope: Option<String>,
    pub key_path: Option<PathBuf>,
    pub daily_usd: Option<String>,
    pub run_usd: Option<String>,
}

/// Prepares the signed `WAYLODE_BUDGET_ENVELOPE` and spend-breaker USD caps
/// for a `manvi serve` sidecar invocation.
pub fn build_sidecar_budget_env_in_dir(config_dir: Option<&Path>) -> SidecarBudgetEnv {
    let breakers = load_breaker_config_in_dir(config_dir);
    let daily_usd = if breakers.enabled {
        breakers.daily_cap_usd.and_then(format_usd_env)
    } else {
        None
    };
    let run_usd = if breakers.enabled {
        breakers.session_cap_usd.and_then(format_usd_env)
    } else {
        None
    };

    let usd_ceiling_nano = if breakers.enabled {
        let cap_usd = match (breakers.daily_cap_usd, breakers.session_cap_usd) {
            (Some(d), Some(s)) => d.min(s),
            (Some(d), None) => d,
            (None, Some(s)) => s,
            (None, None) => 0.0,
        };
        if cap_usd.is_finite() && cap_usd > 0.0 {
            (cap_usd * NANO_PER_USD).round() as u64
        } else {
            0
        }
    } else {
        0
    };

    let key_pair = if let Some(override_path) = std::env::var_os(BUDGET_KEY_PATH_ENV) {
        let p = PathBuf::from(override_path);
        std::fs::read_to_string(&p)
            .ok()
            .and_then(|raw| hex_decode_32(&raw))
            .map(|k| (k, p))
    } else if let Some(dir) = config_dir {
        load_or_create_budget_key_in_dir(dir).ok()
    } else {
        None
    };

    let (envelope, key_path) = match key_pair {
        Some((key, path)) => {
            let now_ms = now_unix_ms();
            let claims = BudgetEnvelopeClaims {
                v: BUDGET_ENVELOPE_VERSION,
                root_task_id: format!("waylode-host-{}", std::process::id()),
                remaining_depth: DEFAULT_ENVELOPE_DEPTH,
                remaining_spawns: DEFAULT_ENVELOPE_SPAWNS,
                remaining_verifications: DEFAULT_ENVELOPE_VERIFICATIONS,
                usd_ceiling_nano,
                expires_at_ms: now_ms.saturating_add(DEFAULT_ENVELOPE_TTL_MS),
                issuer: "waylode-host".into(),
            };
            match sign_budget_envelope(&claims, &key) {
                Ok(tok) => (Some(tok), Some(path)),
                Err(_) => (None, None),
            }
        }
        None => (None, None),
    };

    SidecarBudgetEnv {
        envelope,
        key_path,
        daily_usd,
        run_usd,
    }
}

pub fn build_sidecar_budget_env() -> SidecarBudgetEnv {
    let dir = effective_config_dir();
    build_sidecar_budget_env_in_dir(dir.as_deref())
}

// ----- Host Budget Authority (reverse-RPC handler) ---------------------------

#[derive(Debug, Clone, Default, Deserialize)]
struct WireTokenUsage {
    #[serde(default)]
    input: i64,
    #[serde(default)]
    output: i64,
    #[serde(default)]
    cache_read: i64,
    #[serde(default)]
    cache_creation: i64,
    #[serde(default)]
    reasoning: i64,
    #[serde(default)]
    web_search_requests: i64,
}

#[derive(Debug, Clone, Deserialize)]
struct WireReserveParams {
    #[serde(default)]
    provider: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    prompt_tokens: i64,
    #[serde(default)]
    output_tokens: i64,
    #[serde(default)]
    max_searches: i64,
    #[serde(default)]
    amount_nano_usd: i64,
    #[serde(default)]
    session_id: String,
}

#[derive(Debug, Clone, Deserialize)]
struct WireTransportResultParams {
    attempt_id: u64,
    #[serde(default)]
    state: String,
    #[serde(default)]
    status: i64,
    #[serde(default)]
    refund: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct WireSettleParams {
    attempt_id: u64,
    #[serde(default)]
    provider: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    usage: WireTokenUsage,
    #[serde(default)]
    charge_nano_usd: i64,
    #[serde(default)]
    session_id: String,
}

#[derive(Debug, Clone, Deserialize)]
struct WireRetainParams {
    attempt_id: u64,
    #[serde(default)]
    provider: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    bound_nano_usd: i64,
    #[serde(default)]
    partial_usage: Option<WireTokenUsage>,
    #[serde(default)]
    output_tokens: i64,
    #[serde(default)]
    max_searches: i64,
    #[serde(default)]
    session_id: String,
}

#[derive(Debug, Clone)]
struct InFlightAttempt {
    reserved_nano_usd: u64,
    session_id: String,
}

#[derive(Debug, Default)]
struct LedgerState {
    day_key: String,
    committed_today_nano: u64,
    by_session_nano: HashMap<String, u64>,
    in_flight: HashMap<u64, InFlightAttempt>,
}

impl LedgerState {
    fn ensure_day(&mut self, today: &str) {
        if self.day_key != today {
            self.day_key = today.to_string();
            self.committed_today_nano = 0;
        }
    }

    fn total_in_flight_nano(&self) -> u64 {
        self.in_flight
            .values()
            .fold(0u64, |acc, a| acc.saturating_add(a.reserved_nano_usd))
    }

    fn session_in_flight_nano(&self, session_id: &str) -> u64 {
        if session_id.is_empty() {
            return 0;
        }
        self.in_flight
            .values()
            .filter(|a| a.session_id == session_id)
            .fold(0u64, |acc, a| acc.saturating_add(a.reserved_nano_usd))
    }
}

/// Unified local spend authority answering Manvi's `budget.*` reverse-RPC calls.
pub struct HostBudgetAuthority {
    config_dir: Option<PathBuf>,
    override_breakers: Mutex<Option<SpendBreakerConfig>>,
    next_attempt_id: AtomicU64,
    state: Mutex<LedgerState>,
}

impl HostBudgetAuthority {
    pub fn new(config_dir: Option<PathBuf>) -> Self {
        Self {
            config_dir,
            override_breakers: Mutex::new(None),
            next_attempt_id: AtomicU64::new(1),
            state: Mutex::new(LedgerState::default()),
        }
    }

    /// Sets an explicit breaker override (used in tests and runtime updates).
    pub fn set_breaker_override(&self, cfg: Option<SpendBreakerConfig>) {
        *self
            .override_breakers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = cfg;
    }

    /// Returns the currently committed spend for today (in nano-USD).
    pub fn committed_today_nano(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .committed_today_nano
    }

    /// Returns the currently reserved in-flight spend (in nano-USD).
    pub fn in_flight_nano(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .total_in_flight_nano()
    }

    fn breakers(&self) -> SpendBreakerConfig {
        if let Some(ov) = self
            .override_breakers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        {
            return ov;
        }
        let dir = self.config_dir.clone().or_else(effective_config_dir);
        load_breaker_config_in_dir(dir.as_deref())
    }

    fn price_usage(&self, provider: &str, model: &str, u: &WireTokenUsage) -> u64 {
        let dir = self.config_dir.clone().or_else(effective_config_dir);
        let (catalog, _) = load_pricing_catalog(dir.as_deref());
        let pricing = resolve_model_pricing(&catalog, Some(model), provider);
        let usage = TokenUsage {
            input: u.input.max(0) as u64,
            output: u.output.max(0) as u64,
            cache_read: u.cache_read.max(0) as u64,
            cache_creation: u.cache_creation.max(0) as u64,
        };
        let mut nano = compute_cost_nano_usd(usage, pricing);
        // Add web search surcharge if reported ($10 / 1,000 searches = 10_000_000 nano-USD each).
        if u.web_search_requests > 0 {
            nano = nano.saturating_add((u.web_search_requests as u64).saturating_mul(10_000_000));
        }
        let _ = u.reasoning;
        nano
    }

    fn price_reservation(&self, p: &WireReserveParams) -> u64 {
        if p.amount_nano_usd > 0 {
            return p.amount_nano_usd as u64;
        }
        let usage = WireTokenUsage {
            input: p.prompt_tokens.max(0),
            output: p.output_tokens.max(0),
            web_search_requests: p.max_searches.max(0),
            ..Default::default()
        };
        self.price_usage(&p.provider, &p.model, &usage)
    }

    /// Handles a single Manvi-initiated `host-<seq>` reverse-RPC request.
    pub fn handle_request(&self, req: &Request) -> Response {
        match req.op.as_str() {
            OP_BUDGET_RESERVE => self.handle_reserve(req),
            OP_BUDGET_TRANSPORT_RESULT => self.handle_transport_result(req),
            OP_BUDGET_SETTLE => self.handle_settle(req),
            OP_BUDGET_RETAIN => self.handle_retain(req),
            other => Response {
                id: req.id.clone(),
                ok: false,
                result: None,
                error: Some(WireError {
                    code: "E_NOT_SERVED".into(),
                    message: format!("host does not serve reverse-RPC op {other}"),
                    retryable: false,
                }),
            },
        }
    }

    fn handle_reserve(&self, req: &Request) -> Response {
        let params: WireReserveParams = match req
            .params
            .clone()
            .ok_or_else(|| "missing budget.reserve params".to_string())
            .and_then(|v| serde_json::from_value(v).map_err(|e| e.to_string()))
        {
            Ok(p) => p,
            Err(msg) => return err_response(&req.id, "E_BAD_REQUEST", msg),
        };
        if params.model.trim().is_empty()
            || (params.prompt_tokens <= 0
                && params.output_tokens <= 0
                && params.amount_nano_usd <= 0)
        {
            return err_response(
                &req.id,
                "E_BAD_REQUEST",
                "budget.reserve requires a model and positive bounds".into(),
            );
        }

        let reserved_nano = self.price_reservation(&params);
        let breakers = self.breakers();
        let today = utc_day_key();

        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.ensure_day(&today);

        if breakers.enabled {
            if let Some(daily_cap) = breakers.daily_cap_usd.filter(|v| v.is_finite() && *v > 0.0) {
                let cap_nano = (daily_cap * NANO_PER_USD).round() as u64;
                let projected = state
                    .committed_today_nano
                    .saturating_add(state.total_in_flight_nano())
                    .saturating_add(reserved_nano);
                if projected > cap_nano {
                    return err_response(
                        &req.id,
                        ERR_BUDGET_EXHAUSTED,
                        format!(
                            "daily spend budget exhausted (projected ${:.4} exceeds daily cap ${:.2})",
                            (projected as f64) / NANO_PER_USD,
                            daily_cap
                        ),
                    );
                }
            }
            if let Some(session_cap) = breakers
                .session_cap_usd
                .filter(|v| v.is_finite() && *v > 0.0)
            {
                let cap_nano = (session_cap * NANO_PER_USD).round() as u64;
                let session_key = params.session_id.trim();
                let current = if session_key.is_empty() {
                    state
                        .committed_today_nano
                        .saturating_add(state.total_in_flight_nano())
                } else {
                    state
                        .by_session_nano
                        .get(session_key)
                        .copied()
                        .unwrap_or(0)
                        .saturating_add(state.session_in_flight_nano(session_key))
                };
                let projected = current.saturating_add(reserved_nano);
                if projected > cap_nano {
                    return err_response(
                        &req.id,
                        ERR_BUDGET_EXHAUSTED,
                        format!(
                            "session spend budget exhausted (projected ${:.4} exceeds session cap ${:.2})",
                            (projected as f64) / NANO_PER_USD,
                            session_cap
                        ),
                    );
                }
            }
        }

        let attempt_id = self.next_attempt_id.fetch_add(1, Ordering::AcqRel);
        state.in_flight.insert(
            attempt_id,
            InFlightAttempt {
                reserved_nano_usd: reserved_nano,
                session_id: params.session_id.trim().to_string(),
            },
        );

        Response {
            id: req.id.clone(),
            ok: true,
            result: Some(json!({
                "attempt_id": attempt_id,
                "reserved_nano_usd": reserved_nano as i64,
            })),
            error: None,
        }
    }

    fn handle_transport_result(&self, req: &Request) -> Response {
        let params: WireTransportResultParams = match req
            .params
            .clone()
            .ok_or_else(|| "missing budget.transport_result params".to_string())
            .and_then(|v| serde_json::from_value(v).map_err(|e| e.to_string()))
        {
            Ok(p) => p,
            Err(msg) => return err_response(&req.id, "E_BAD_REQUEST", msg),
        };
        let _ = (&params.state, params.status);
        if params.refund {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.in_flight.remove(&params.attempt_id);
        }
        Response {
            id: req.id.clone(),
            ok: true,
            result: Some(json!({"ok": true})),
            error: None,
        }
    }

    fn handle_settle(&self, req: &Request) -> Response {
        let params: WireSettleParams = match req
            .params
            .clone()
            .ok_or_else(|| "missing budget.settle params".to_string())
            .and_then(|v| serde_json::from_value(v).map_err(|e| e.to_string()))
        {
            Ok(p) => p,
            Err(msg) => return err_response(&req.id, "E_BAD_REQUEST", msg),
        };
        let computed = self.price_usage(&params.provider, &params.model, &params.usage);
        let cost_nano = if computed > 0 {
            computed
        } else if params.charge_nano_usd > 0 {
            params.charge_nano_usd as u64
        } else {
            0
        };
        let today = utc_day_key();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.ensure_day(&today);
        let removed = state.in_flight.remove(&params.attempt_id);
        state.committed_today_nano = state.committed_today_nano.saturating_add(cost_nano);
        let sid = if !params.session_id.trim().is_empty() {
            params.session_id.trim().to_string()
        } else {
            removed.map(|a| a.session_id).unwrap_or_default()
        };
        if !sid.is_empty() {
            let entry = state.by_session_nano.entry(sid).or_insert(0);
            *entry = entry.saturating_add(cost_nano);
        }
        Response {
            id: req.id.clone(),
            ok: true,
            result: Some(json!({
                "cost_nano_usd": cost_nano as i64,
            })),
            error: None,
        }
    }

    fn handle_retain(&self, req: &Request) -> Response {
        let params: WireRetainParams = match req
            .params
            .clone()
            .ok_or_else(|| "missing budget.retain params".to_string())
            .and_then(|v| serde_json::from_value(v).map_err(|e| e.to_string()))
        {
            Ok(p) => p,
            Err(msg) => return err_response(&req.id, "E_BAD_REQUEST", msg),
        };
        let partial_nano = params
            .partial_usage
            .as_ref()
            .map(|u| self.price_usage(&params.provider, &params.model, u))
            .unwrap_or(0);
        let _ = (params.output_tokens, params.max_searches);
        let today = utc_day_key();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.ensure_day(&today);
        let removed = state.in_flight.remove(&params.attempt_id);
        let reserved = removed.as_ref().map(|a| a.reserved_nano_usd).unwrap_or(0);
        let bound = if params.bound_nano_usd > 0 {
            params.bound_nano_usd as u64
        } else {
            reserved
        };
        let retained_nano = if reserved > 0 {
            reserved.min(bound.max(partial_nano))
        } else {
            bound.max(partial_nano)
        };
        state.committed_today_nano = state.committed_today_nano.saturating_add(retained_nano);
        let sid = if !params.session_id.trim().is_empty() {
            params.session_id.trim().to_string()
        } else {
            removed.map(|a| a.session_id).unwrap_or_default()
        };
        if !sid.is_empty() {
            let entry = state.by_session_nano.entry(sid).or_insert(0);
            *entry = entry.saturating_add(retained_nano);
        }
        Response {
            id: req.id.clone(),
            ok: true,
            result: Some(json!({
                "retained_nano_usd": retained_nano as i64,
            })),
            error: None,
        }
    }
}

fn err_response(id: &str, code: &str, message: String) -> Response {
    Response {
        id: id.to_string(),
        ok: false,
        result: None,
        error: Some(WireError {
            code: code.to_string(),
            message,
            retryable: false,
        }),
    }
}

/// Process-wide host budget authority shared across all `manvi serve` sidecars.
pub fn global_host_budget_authority() -> Arc<HostBudgetAuthority> {
    static GLOBAL: OnceLock<Arc<HostBudgetAuthority>> = OnceLock::new();
    GLOBAL
        .get_or_init(|| Arc::new(HostBudgetAuthority::new(None)))
        .clone()
}

/// Runs `handler(req)` with a strict `timeout` bound so a slow ledger I/O
/// cannot stall `manvi serve` indefinitely. Fails closed with `E_INTERNAL` on
/// timeout.
pub fn dispatch_host_rpc_bounded<F>(req: Request, timeout: Duration, handler: F) -> Response
where
    F: FnOnce(&Request) -> Response + Send + 'static,
{
    let req_id = req.id.clone();
    let req_op = req.op.clone();
    let (tx, rx) = mpsc::sync_channel::<Response>(1);
    std::thread::spawn(move || {
        let resp = handler(&req);
        let _ = tx.send(resp);
    });
    match rx.recv_timeout(timeout) {
        Ok(resp) => resp,
        Err(_) => err_response(
            &req_id,
            "E_INTERNAL",
            format!("host budget rpc {req_op} exceeded {timeout:?} timeout; failing closed"),
        ),
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn utc_day_key() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Civil day number since 1970-01-01 UTC; exact day boundary without chrono.
    format!("utc-day-{}", secs / 86_400)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_sha256_matches_rfc_4231_test_case_2() {
        let key = b"Jefe";
        let data = b"what do ya want for nothing?";
        let mac = hmac_sha256(key, data);
        assert_eq!(
            hex_encode_lower(&mac),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn budget_envelope_sign_verify_and_reject_tampering_or_expiry() {
        let key = [0x42u8; 32];
        let claims = BudgetEnvelopeClaims {
            v: 1,
            root_task_id: "task-123".into(),
            remaining_depth: 4,
            remaining_spawns: 10,
            remaining_verifications: 5,
            usd_ceiling_nano: 25_000_000_000,
            expires_at_ms: 2_000_000,
            issuer: "waylode-host".into(),
        };
        let token = sign_budget_envelope(&claims, &key).expect("sign");
        assert!(token.starts_with(BUDGET_ENVELOPE_PREFIX));

        let decoded = verify_budget_envelope_at(&token, &key, 1_000_000).expect("verify");
        assert_eq!(decoded, claims);

        // Expired token must fail closed.
        assert!(verify_budget_envelope_at(&token, &key, 2_000_000).is_err());

        // Tampered signature must fail closed.
        let mut tampered = token.clone();
        let last = tampered.pop().unwrap();
        tampered.push(if last == 'a' { 'b' } else { 'a' });
        assert!(verify_budget_envelope_at(&tampered, &key, 1_000_000).is_err());
    }

    #[test]
    fn host_budget_authority_enforces_daily_and_session_caps_fail_closed() {
        let dir = tempfile::tempdir().unwrap();
        let auth = HostBudgetAuthority::new(Some(dir.path().to_path_buf()));
        auth.set_breaker_override(Some(SpendBreakerConfig {
            enabled: true,
            daily_cap_usd: Some(0.05),
            session_cap_usd: Some(0.03),
        }));

        // First reserve: $0.02 -> allowed.
        let r1 = auth.handle_request(&Request {
            id: "host-1".into(),
            op: OP_BUDGET_RESERVE.into(),
            params: Some(json!({
                "provider": "anthropic",
                "model": "claude-sonnet-4-6",
                "amount_nano_usd": 20_000_000,
                "session_id": "sess-1"
            })),
        });
        assert!(r1.ok, "expected reserve 1 ok, got {r1:?}");
        let attempt_id = r1.result.unwrap()["attempt_id"].as_u64().unwrap();
        assert!(attempt_id >= 1);

        // Second reserve on same session: another $0.02 -> exceeds $0.03 session cap -> E_BUDGET_EXHAUSTED.
        let r2 = auth.handle_request(&Request {
            id: "host-2".into(),
            op: OP_BUDGET_RESERVE.into(),
            params: Some(json!({
                "provider": "anthropic",
                "model": "claude-sonnet-4-6",
                "amount_nano_usd": 20_000_000,
                "session_id": "sess-1"
            })),
        });
        assert!(!r2.ok);
        assert_eq!(r2.error.as_ref().unwrap().code, ERR_BUDGET_EXHAUSTED);

        // Refund attempt 1 -> frees the reservation immediately.
        let ref1 = auth.handle_request(&Request {
            id: "host-3".into(),
            op: OP_BUDGET_TRANSPORT_RESULT.into(),
            params: Some(json!({
                "attempt_id": attempt_id,
                "state": "rejected",
                "status": 429,
                "refund": true
            })),
        });
        assert!(ref1.ok);
        assert_eq!(auth.in_flight_nano(), 0);

        // Reserve & settle $0.025 on sess-1, then reserve $0.03 on sess-2 -> exceeds $0.05 daily cap.
        let r3 = auth.handle_request(&Request {
            id: "host-4".into(),
            op: OP_BUDGET_RESERVE.into(),
            params: Some(json!({
                "provider": "anthropic",
                "model": "claude-sonnet-4-6",
                "amount_nano_usd": 25_000_000,
                "session_id": "sess-1"
            })),
        });
        assert!(r3.ok);
        let a3 = r3.result.unwrap()["attempt_id"].as_u64().unwrap();
        let s3 = auth.handle_request(&Request {
            id: "host-5".into(),
            op: OP_BUDGET_SETTLE.into(),
            params: Some(json!({
                "attempt_id": a3,
                "provider": "anthropic",
                "model": "claude-sonnet-4-6",
                "charge_nano_usd": 25_000_000,
                "usage": {"input": 0, "output": 0, "cache_read": 0, "cache_creation": 0},
                "session_id": "sess-1"
            })),
        });
        assert!(s3.ok);
        assert_eq!(auth.committed_today_nano(), 25_000_000);

        let r4 = auth.handle_request(&Request {
            id: "host-6".into(),
            op: OP_BUDGET_RESERVE.into(),
            params: Some(json!({
                "provider": "anthropic",
                "model": "claude-sonnet-4-6",
                "amount_nano_usd": 30_000_000,
                "session_id": "sess-2"
            })),
        });
        assert!(!r4.ok);
        assert_eq!(r4.error.as_ref().unwrap().code, ERR_BUDGET_EXHAUSTED);
    }

    #[test]
    fn dispatch_host_rpc_bounded_fails_closed_on_timeout() {
        let resp = dispatch_host_rpc_bounded(
            Request {
                id: "host-99".into(),
                op: OP_BUDGET_RESERVE.into(),
                params: None,
            },
            Duration::from_millis(30),
            |_| {
                std::thread::sleep(Duration::from_millis(200));
                Response {
                    id: "host-99".into(),
                    ok: true,
                    result: Some(json!({"attempt_id": 1})),
                    error: None,
                }
            },
        );
        assert!(!resp.ok);
        assert_eq!(resp.id, "host-99");
        assert!(resp.error.unwrap().message.contains("timeout"));
    }

    #[test]
    fn format_usd_env_produces_manvi_compatible_plain_decimal() {
        assert_eq!(format_usd_env(25.0).as_deref(), Some("25"));
        assert_eq!(format_usd_env(12.50).as_deref(), Some("12.5"));
        assert_eq!(format_usd_env(0.05).as_deref(), Some("0.05"));
        assert_eq!(format_usd_env(0.0), None);
        assert_eq!(format_usd_env(-1.0), None);
        assert_eq!(format_usd_env(f64::NAN), None);
    }
}
