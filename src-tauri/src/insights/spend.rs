//! Solo AI Spend (`models.dev` pricing catalog) and Solo Runaway Circuit Breakers.
//!
//! Privacy & edition invariants (Waylode Primary):
//! - Pricing lookup, USD cost computation from ingested `session.usage` ledger
//!   events, and solo daily/session USD runaway circuit breakers run 100% locally
//!   and sign-in-free (`requires_sign_in: false`, `paywalled: false`, zero network).

use crate::ipc_error::CommandError;
use crate::ledger::{query_readonly_page, EventQuery};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

const EMBEDDED_PRICING_CATALOG: &str = include_str!("pricing_catalog.json");
const CATALOG_SCHEMA_VERSION: u32 = 1;

pub const SPEND_BREAKERS_FILE: &str = "spend-breakers.json";
pub const MODELS_PRICING_CACHE_FILE: &str = "models-pricing-cache.json";
const MAX_CONFIG_BYTES: u64 = 64 * 1024;
const MAX_PRICING_CACHE_BYTES: u64 = 256 * 1024;
const MAX_LEDGER_READ_BYTES: usize = 4 * 1024 * 1024;
const LEDGER_PAGE_SIZE: u32 = 1000;
const MAX_LEDGER_PAGES: usize = 500;
const MAX_CAP_USD: f64 = 100_000.0;
const NANO_PER_USD: f64 = 1_000_000_000.0;

/// Resolves the per-user configuration directory, honouring
/// `WAYLODE_TOOL_CONFIG` / `GITPULSE_TOOL_CONFIG` overrides in tests.
pub(crate) fn effective_config_dir() -> Option<PathBuf> {
    if let Some(raw) = crate::env_compat::var_os_compat(
        crate::tool_config::TOOL_CONFIG_ENV,
        crate::tool_config::LEGACY_TOOL_CONFIG_ENV,
    ) {
        let p = PathBuf::from(raw);
        if let Some(parent) = p.parent() {
            if !parent.as_os_str().is_empty() {
                return Some(parent.to_path_buf());
            }
        }
    }
    crate::tool_config::default_config_dir()
}

/// Atomically writes `bytes` to `path` with `0o600` permissions on Unix.
pub(crate) fn write_private_file_atomic(
    path: &Path,
    bytes: &[u8],
    label: &str,
) -> Result<(), String> {
    let dir = path
        .parent()
        .ok_or_else(|| format!("Invalid path for {label}"))?;
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("Could not create directory for {label}: {e}"))?;

    let mut rand = [0u8; 8];
    getrandom::fill(&mut rand)
        .map_err(|e| format!("Could not generate temporary filename for {label}: {e}"))?;
    let hex: String = rand.iter().map(|b| format!("{b:02x}")).collect();
    let tmp = dir.join(format!(".{label}.{hex}.tmp"));

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
        opts.custom_flags(libc::O_NOFOLLOW);
    }

    let write_res = (|| -> std::io::Result<()> {
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("Could not write temporary {label}: {e}"));
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("Could not commit {label}: {e}"));
    }
    Ok(())
}

/// Exact per-token rates in nano-USD (`$1/MTok = 1000 nano-USD/token`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NanoRates {
    pub input: u64,
    pub output: u64,
    pub cache_write: u64,
    #[serde(default)]
    pub cache_write_1h: u64,
    pub cache_read: u64,
}

/// Optional long-prompt tier rates in USD per 1,000,000 tokens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TierPricingRates {
    pub input_per_m_usd: f64,
    pub output_per_m_usd: f64,
    pub cache_read_per_m_usd: f64,
    pub cache_write_per_m_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_1h_per_m_usd: Option<f64>,
}

fn default_reasoning_in_output() -> bool {
    true
}

/// USD per 1,000,000 tokens (plus optional tiered/1h/search fields) for one model
/// from the shared versioned pricing catalog (`pricing_catalog.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelPricing {
    pub model_id: String,
    pub provider: String,
    pub input_per_m_usd: f64,
    pub output_per_m_usd: f64,
    pub cache_read_per_m_usd: f64,
    pub cache_write_per_m_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_1h_per_m_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_prompt_above: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_rates: Option<TierPricingRates>,
    #[serde(default = "default_reasoning_in_output")]
    pub reasoning_in_output: bool,
    #[serde(default)]
    pub search_request_nano_usd: u64,
    #[serde(skip)]
    pub(crate) nano_rates: Option<NanoRates>,
    #[serde(skip)]
    pub(crate) long_nano_rates: Option<NanoRates>,
}

#[derive(Debug, Deserialize)]
struct SharedCatalogFile {
    schema_version: u32,
    models: Vec<SharedCatalogModel>,
}

#[derive(Debug, Deserialize)]
struct SharedCatalogModel {
    model_id: String,
    provider: String,
    rates: NanoRates,
    #[serde(default)]
    long_prompt_above: Option<u64>,
    #[serde(default)]
    long_rates: Option<NanoRates>,
    #[serde(default = "default_reasoning_in_output")]
    reasoning_in_output: bool,
    #[serde(default)]
    search_request: u64,
}

fn nano_rate_to_usd_per_m(nano_per_token: u64) -> f64 {
    (nano_per_token as f64) / 1_000.0
}

impl From<SharedCatalogModel> for ModelPricing {
    fn from(m: SharedCatalogModel) -> Self {
        let long_rates = m.long_rates.map(|lr| TierPricingRates {
            input_per_m_usd: nano_rate_to_usd_per_m(lr.input),
            output_per_m_usd: nano_rate_to_usd_per_m(lr.output),
            cache_read_per_m_usd: nano_rate_to_usd_per_m(lr.cache_read),
            cache_write_per_m_usd: nano_rate_to_usd_per_m(lr.cache_write),
            cache_write_1h_per_m_usd: (lr.cache_write_1h > 0)
                .then(|| nano_rate_to_usd_per_m(lr.cache_write_1h)),
        });
        Self {
            model_id: m.model_id,
            provider: m.provider,
            input_per_m_usd: nano_rate_to_usd_per_m(m.rates.input),
            output_per_m_usd: nano_rate_to_usd_per_m(m.rates.output),
            cache_read_per_m_usd: nano_rate_to_usd_per_m(m.rates.cache_read),
            cache_write_per_m_usd: nano_rate_to_usd_per_m(m.rates.cache_write),
            cache_write_1h_per_m_usd: (m.rates.cache_write_1h > 0)
                .then(|| nano_rate_to_usd_per_m(m.rates.cache_write_1h)),
            long_prompt_above: m.long_prompt_above.filter(|&v| v > 0),
            long_rates,
            reasoning_in_output: m.reasoning_in_output,
            search_request_nano_usd: m.search_request,
            nano_rates: Some(m.rates),
            long_nano_rates: m.long_rates,
        }
    }
}

/// Embedded shared pricing catalog (Claude / OpenAI / Gemini / Mavi / Manvi),
/// loaded from `pricing_catalog.json` (shared byte-for-byte with Manvi).
pub fn baseline_pricing_catalog() -> Vec<ModelPricing> {
    let parsed: SharedCatalogFile = serde_json::from_str(EMBEDDED_PRICING_CATALOG)
        .expect("embedded pricing_catalog.json must be valid JSON");
    assert_eq!(
        parsed.schema_version, CATALOG_SCHEMA_VERSION,
        "unsupported pricing_catalog.json schema_version"
    );
    parsed.models.into_iter().map(ModelPricing::from).collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedPricingFile {
    models: Vec<ModelPricing>,
}

/// Loads the embedded `models.dev` baseline catalog merged with any valid local
/// override cache (`models-pricing-cache.json`).
pub fn load_pricing_catalog(config_dir: Option<&Path>) -> (Vec<ModelPricing>, String) {
    let mut catalog = baseline_pricing_catalog();
    let Some(dir) = config_dir else {
        return (catalog, "models.dev_baseline".to_string());
    };
    let path = dir.join(MODELS_PRICING_CACHE_FILE);
    let Ok(meta) = std::fs::symlink_metadata(&path) else {
        return (catalog, "models.dev_baseline".to_string());
    };
    if !meta.is_file() || meta.len() > MAX_PRICING_CACHE_BYTES {
        return (catalog, "models.dev_baseline".to_string());
    }
    let Ok(file) = std::fs::File::open(&path) else {
        return (catalog, "models.dev_baseline".to_string());
    };
    let mut buf = Vec::new();
    if file
        .take(MAX_PRICING_CACHE_BYTES + 1)
        .read_to_end(&mut buf)
        .is_err()
        || buf.len() as u64 > MAX_PRICING_CACHE_BYTES
    {
        return (catalog, "models.dev_baseline".to_string());
    }
    let Ok(parsed) = serde_json::from_slice::<CachedPricingFile>(&buf) else {
        return (catalog, "models.dev_baseline".to_string());
    };
    let valid: Vec<ModelPricing> = parsed
        .models
        .into_iter()
        .filter(|m| {
            let is_known_baseline = catalog
                .iter()
                .any(|b| b.model_id.eq_ignore_ascii_case(m.model_id.trim()));
            let min_rate = if is_known_baseline {
                f64::MIN_POSITIVE
            } else {
                0.0
            };
            !m.model_id.trim().is_empty()
                && m.input_per_m_usd.is_finite()
                && m.input_per_m_usd >= min_rate
                && m.output_per_m_usd.is_finite()
                && m.output_per_m_usd >= min_rate
                && m.cache_read_per_m_usd.is_finite()
                && m.cache_read_per_m_usd >= 0.0
                && m.cache_write_per_m_usd.is_finite()
                && m.cache_write_per_m_usd >= 0.0
        })
        .collect();
    if valid.is_empty() {
        return (catalog, "models.dev_baseline".to_string());
    }
    for custom in valid {
        if let Some(slot) = catalog
            .iter_mut()
            .find(|m| m.model_id.eq_ignore_ascii_case(&custom.model_id))
        {
            *slot = custom;
        } else {
            catalog.push(custom);
        }
    }
    (catalog, "models.dev_cache".to_string())
}

/// Resolves pricing for an explicit model name or agent kind fallback across
/// Claude, Codex/OpenAI, Gemini, Mavi, and Manvi.
/// Uses exact match first, then longest matching `model_id` prefix/substring
/// (so `gpt-4o-mini-2024-07-18` matches `gpt-4o-mini` rather than `gpt-4o`).
pub fn resolve_model_pricing<'a>(
    catalog: &'a [ModelPricing],
    model: Option<&str>,
    agent_kind: &str,
) -> &'a ModelPricing {
    if let Some(raw) = model.map(str::trim).filter(|s| !s.is_empty()) {
        let normalized = crate::ingest::manvi::strip_provider_prefix(raw);
        let lower = normalized.to_ascii_lowercase();
        if let Some(exact) = catalog.iter().find(|m| m.model_id == lower) {
            return exact;
        }
        if let Some(best_prefix) = catalog
            .iter()
            .filter(|m| lower.starts_with(&m.model_id))
            .max_by_key(|m| m.model_id.len())
        {
            return best_prefix;
        }
        if let Some(best_sub) = catalog
            .iter()
            .filter(|m| lower.contains(&m.model_id))
            .max_by_key(|m| m.model_id.len())
        {
            return best_sub;
        }
        if lower.contains("fable") {
            if let Some(m) = catalog.iter().find(|m| m.model_id == "claude-fable-5-1") {
                return m;
            }
        } else if lower.contains("opus") {
            if let Some(m) = catalog.iter().find(|m| m.model_id == "claude-opus-5-5") {
                return m;
            }
        } else if lower.contains("sonnet") {
            if let Some(m) = catalog.iter().find(|m| m.model_id == "claude-sonnet-5-5") {
                return m;
            }
        } else if lower.contains("haiku") {
            if let Some(m) = catalog.iter().find(|m| m.model_id == "claude-haiku-5-5") {
                return m;
            }
        } else if lower.contains("gemini") && lower.contains("flash") {
            if let Some(m) = catalog.iter().find(|m| m.model_id == "gemini-2.5-flash") {
                return m;
            }
        } else if lower.contains("gemini") {
            if let Some(m) = catalog.iter().find(|m| m.model_id == "gemini-2.5-pro") {
                return m;
            }
        }
    }
    let kind_lower = agent_kind.trim().to_ascii_lowercase();
    let fallback_id = if kind_lower.contains("codex") || kind_lower.contains("openai") {
        "gpt-4o"
    } else if kind_lower.contains("gemini") {
        "gemini-2.5-pro"
    } else {
        // Claude, Mavi (defaults to Claude Code), and Manvi (prices Anthropic)
        // all fall back to Claude rather than Gemini.
        "claude-sonnet-5-5"
    };
    catalog
        .iter()
        .find(|m| m.model_id == fallback_id)
        .unwrap_or(&catalog[0])
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_creation: u64,
    #[serde(default)]
    pub cache_creation_1h: u64,
    #[serde(default)]
    pub reasoning: u64,
    #[serde(default)]
    pub web_search_requests: u64,
}

/// Computes exact cost in nanodollars (`USD * 1e9`) from token usage and the
/// shared pricing catalog, matching Manvi's `budget.Prices.Charge` semantics:
/// - Switches to `long_rates` when `long_prompt_above > 0` and total prompt
///   tokens (`input + cache_read + cache_creation`) exceed `long_prompt_above`.
/// - Prices 1-hour cache-write tokens at `cache_write_1h` and the remaining
///   5-minute cache-write tokens at `cache_write`.
/// - Adds `reasoning` to `output` only when `!reasoning_in_output`.
/// - Adds `web_search_requests * search_request_nano_usd`.
pub fn compute_cost_nano_usd(usage: TokenUsage, pricing: &ModelPricing) -> u64 {
    let total_cache_write = usage.cache_creation.max(usage.cache_creation_1h);
    let prompt_tokens = usage
        .input
        .saturating_add(usage.cache_read)
        .saturating_add(total_cache_write);
    let write_1h = usage.cache_creation_1h;
    let write_5m = total_cache_write.saturating_sub(write_1h);
    let billable_output = if pricing.reasoning_in_output {
        usage.output
    } else {
        usage.output.saturating_add(usage.reasoning)
    };
    let use_long = pricing
        .long_prompt_above
        .is_some_and(|threshold| threshold > 0 && prompt_tokens > threshold);
    let search_nano =
        (usage.web_search_requests as u128).saturating_mul(pricing.search_request_nano_usd as u128);

    if let Some(base_nano) = pricing.nano_rates {
        let tier = if use_long {
            pricing.long_nano_rates.unwrap_or(base_nano)
        } else {
            base_nano
        };
        let write_1h_rate = if tier.cache_write_1h > 0 {
            tier.cache_write_1h
        } else {
            tier.cache_write
        };
        let total = (usage.input as u128)
            .saturating_mul(tier.input as u128)
            .saturating_add((write_5m as u128).saturating_mul(tier.cache_write as u128))
            .saturating_add((write_1h as u128).saturating_mul(write_1h_rate as u128))
            .saturating_add((usage.cache_read as u128).saturating_mul(tier.cache_read as u128))
            .saturating_add((billable_output as u128).saturating_mul(tier.output as u128))
            .saturating_add(search_nano);
        return u64::try_from(total).unwrap_or(u64::MAX);
    }

    let (in_m, out_m, read_m, write_5m_m, write_1h_m) = if use_long {
        if let Some(lr) = &pricing.long_rates {
            (
                lr.input_per_m_usd,
                lr.output_per_m_usd,
                lr.cache_read_per_m_usd,
                lr.cache_write_per_m_usd,
                lr.cache_write_1h_per_m_usd
                    .unwrap_or(lr.cache_write_per_m_usd),
            )
        } else {
            (
                pricing.input_per_m_usd,
                pricing.output_per_m_usd,
                pricing.cache_read_per_m_usd,
                pricing.cache_write_per_m_usd,
                pricing
                    .cache_write_1h_per_m_usd
                    .unwrap_or(pricing.cache_write_per_m_usd),
            )
        }
    } else {
        (
            pricing.input_per_m_usd,
            pricing.output_per_m_usd,
            pricing.cache_read_per_m_usd,
            pricing.cache_write_per_m_usd,
            pricing
                .cache_write_1h_per_m_usd
                .unwrap_or(pricing.cache_write_per_m_usd),
        )
    };
    let usd = (usage.input as f64 / 1_000_000.0) * in_m
        + (billable_output as f64 / 1_000_000.0) * out_m
        + (usage.cache_read as f64 / 1_000_000.0) * read_m
        + (write_5m as f64 / 1_000_000.0) * write_5m_m
        + (write_1h as f64 / 1_000_000.0) * write_1h_m;
    let token_nano = if !usd.is_finite() || usd <= 0.0 {
        0u128
    } else {
        (usd * NANO_PER_USD).round().clamp(0.0, u64::MAX as f64) as u128
    };
    u64::try_from(token_nano.saturating_add(search_nano)).unwrap_or(u64::MAX)
}

pub fn nano_to_usd(nano: u64) -> f64 {
    (nano as f64) / NANO_PER_USD
}

/// Configurable solo daily & per-session USD runaway circuit breakers (100% local & free in Primary).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpendBreakerConfig {
    pub enabled: bool,
    #[serde(default)]
    pub daily_cap_usd: Option<f64>,
    #[serde(default)]
    pub session_cap_usd: Option<f64>,
}

impl Default for SpendBreakerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            daily_cap_usd: Some(25.0),
            session_cap_usd: Some(5.0),
        }
    }
}

pub fn validate_breaker_config(cfg: &SpendBreakerConfig) -> Result<(), String> {
    for (label, cap) in [
        ("Daily USD cap", cfg.daily_cap_usd),
        ("Per-session USD cap", cfg.session_cap_usd),
    ] {
        if let Some(val) = cap {
            if !val.is_finite() || val <= 0.0 || val > MAX_CAP_USD {
                return Err(format!(
                    "{label} must be greater than $0.00 and at most ${MAX_CAP_USD:.0}."
                ));
            }
        }
    }
    Ok(())
}

pub fn load_breaker_config_in_dir(config_dir: Option<&Path>) -> SpendBreakerConfig {
    let Some(dir) = config_dir else {
        return SpendBreakerConfig::default();
    };
    let path = dir.join(SPEND_BREAKERS_FILE);
    let Ok(meta) = std::fs::symlink_metadata(&path) else {
        return SpendBreakerConfig::default();
    };
    if !meta.is_file() || meta.len() > MAX_CONFIG_BYTES {
        return SpendBreakerConfig::default();
    }
    let Ok(bytes) = std::fs::read(&path) else {
        return SpendBreakerConfig::default();
    };
    let Ok(cfg) = serde_json::from_slice::<SpendBreakerConfig>(&bytes) else {
        return SpendBreakerConfig::default();
    };
    if validate_breaker_config(&cfg).is_ok() {
        cfg
    } else {
        SpendBreakerConfig::default()
    }
}

pub fn save_breaker_config_in_dir(
    config_dir: &Path,
    cfg: &SpendBreakerConfig,
) -> Result<SpendBreakerConfig, String> {
    validate_breaker_config(cfg)?;
    let path = config_dir.join(SPEND_BREAKERS_FILE);
    let bytes = serde_json::to_vec_pretty(cfg)
        .map_err(|e| format!("Could not serialize {SPEND_BREAKERS_FILE}: {e}"))?;
    write_private_file_atomic(&path, &bytes, SPEND_BREAKERS_FILE)?;
    Ok(cfg.clone())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionSpendRow {
    pub session_id: String,
    pub agent_kind: String,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub cost_usd: f64,
    pub cost_nano_usd: u64,
    pub tripped: bool,
    #[serde(default)]
    pub is_lower_bound: bool,
    #[serde(default)]
    pub unpriced_steps: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpendBreakerStatus {
    pub armed: bool,
    pub tripped: bool,
    pub daily_tripped: bool,
    pub tripped_sessions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpendSummary {
    pub repo_path: String,
    pub period_ym: String,
    pub pricing_source: String,
    pub today_cost_usd: f64,
    pub today_cost_nano_usd: u64,
    pub month_cost_usd: f64,
    pub month_cost_nano_usd: u64,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub total_cache_read_tokens: u64,
    pub total_cache_creation_tokens: u64,
    pub sessions: Vec<SessionSpendRow>,
    pub breakers: SpendBreakerConfig,
    pub breaker_status: SpendBreakerStatus,
    #[serde(default)]
    pub is_lower_bound: bool,
    #[serde(default)]
    pub unpriced_steps: u64,
}

fn utc_today_and_period() -> (String, String) {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0));
    let iso = crate::ledger::ids::iso8601_utc(now_ms);
    let today = iso.get(0..10).unwrap_or("1970-01-01").to_string();
    let period = iso.get(0..7).unwrap_or("1970-01").to_string();
    (today, period)
}

/// Validates a `YYYY-MM` period string strictly (`01..=12`).
pub fn validate_period_ym(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() != 7
        || bytes[4] != b'-'
        || !bytes[0..4].iter().all(u8::is_ascii_digit)
        || !bytes[5..7].iter().all(u8::is_ascii_digit)
    {
        return Err("period_ym must match YYYY-MM.".to_string());
    }
    let month: u32 = trimmed[5..7]
        .parse()
        .map_err(|_| "period_ym month must be 01..=12.".to_string())?;
    if !(1..=12).contains(&month) {
        return Err("period_ym month must be 01..=12.".to_string());
    }
    Ok(trimmed.to_string())
}

fn sanitize_agent_kind(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
        }
        if out.len() >= 64 {
            break;
        }
    }
    let trimmed = out.trim_start_matches(|c: char| !c.is_ascii_lowercase() && !c.is_ascii_digit());
    if trimmed.is_empty() {
        "claude".to_string()
    } else {
        trimmed.to_string()
    }
}

fn json_token_u64(v: &serde_json::Value) -> u64 {
    if let Some(u) = v.as_u64() {
        return u;
    }
    if let Some(f) = v.as_f64() {
        if f.is_finite() && f > 0.0 {
            return f.ceil().clamp(0.0, u64::MAX as f64) as u64;
        }
    }
    0
}

struct ParsedUsageDetail {
    usage: TokenUsage,
    model: Option<String>,
    cost_nano_usd: Option<u64>,
    unpriced_steps: u64,
    is_lower_bound: bool,
    source: Option<String>,
    message_id: Option<String>,
    begun_message_ids: Vec<String>,
}

fn parse_usage_detail(detail_json: Option<&str>) -> Option<ParsedUsageDetail> {
    let raw = detail_json?;
    let val: serde_json::Value = serde_json::from_str(raw).ok()?;
    let cost_nano_usd = val.get("cost_nano_usd").and_then(|v| v.as_u64());
    let unpriced_steps = val.get("unpriced_steps").map(json_token_u64).unwrap_or(0);
    let is_lower_bound = val
        .get("is_lower_bound")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
        || unpriced_steps > 0;
    let usage = match val.get("usage") {
        Some(u) => TokenUsage {
            input: u.get("input").map(json_token_u64).unwrap_or(0),
            output: u.get("output").map(json_token_u64).unwrap_or(0),
            cache_read: u.get("cache_read").map(json_token_u64).unwrap_or(0),
            cache_creation: u.get("cache_creation").map(json_token_u64).unwrap_or(0),
            cache_creation_1h: u.get("cache_creation_1h").map(json_token_u64).unwrap_or(0),
            reasoning: u.get("reasoning").map(json_token_u64).unwrap_or(0),
            web_search_requests: u
                .get("web_search_requests")
                .map(json_token_u64)
                .unwrap_or(0),
        },
        None => TokenUsage::default(),
    };
    let has_tokens = usage.input > 0
        || usage.output > 0
        || usage.cache_read > 0
        || usage.cache_creation > 0
        || usage.web_search_requests > 0;
    if !has_tokens && cost_nano_usd.unwrap_or(0) == 0 && unpriced_steps == 0 {
        return None;
    }
    let model = val
        .get("model")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let source = val
        .get("source")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let message_id = val
        .get("message_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let begun_message_ids = val
        .get("begun_message_ids")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    Some(ParsedUsageDetail {
        usage,
        model,
        cost_nano_usd,
        unpriced_steps,
        is_lower_bound,
        source,
        message_id,
        begun_message_ids,
    })
}

/// Evaluates solo daily/session runaway circuit breakers (100% local & free in Primary).
pub fn evaluate_breakers(
    breakers: &SpendBreakerConfig,
    today_cost_usd: f64,
    sessions: &[SessionSpendRow],
) -> SpendBreakerStatus {
    if !breakers.enabled {
        return SpendBreakerStatus {
            armed: false,
            tripped: false,
            daily_tripped: false,
            tripped_sessions: Vec::new(),
            reason: None,
        };
    }
    let daily_tripped = breakers
        .daily_cap_usd
        .is_some_and(|cap| cap > 0.0 && today_cost_usd >= cap);
    let tripped_sessions: Vec<String> = breakers
        .session_cap_usd
        .map(|cap| {
            sessions
                .iter()
                .filter(|s| cap > 0.0 && s.cost_usd >= cap)
                .map(|s| s.session_id.clone())
                .collect()
        })
        .unwrap_or_default();
    let tripped = daily_tripped || !tripped_sessions.is_empty();
    let reason = if daily_tripped {
        Some(format!(
            "Daily AI spend cap reached (${:.2} / ${:.2}).",
            today_cost_usd,
            breakers.daily_cap_usd.unwrap_or(0.0)
        ))
    } else if !tripped_sessions.is_empty() {
        Some(format!(
            "{} session(s) reached the ${:.2} per-session runaway cap.",
            tripped_sessions.len(),
            breakers.session_cap_usd.unwrap_or(0.0)
        ))
    } else {
        None
    };
    SpendBreakerStatus {
        armed: true,
        tripped,
        daily_tripped,
        tripped_sessions,
        reason,
    }
}

/// Computes local AI spend summary and circuit-breaker verdict from ingested
/// `session.usage` ledger events plus read-only Manvi state (`budget.Snapshot`
/// and `ui.Event` logs). Deduplicates live Mavi, transcript, and Manvi records
/// so combined spend has zero double-counting. Runs 100% locally and free in Primary.
pub fn spend_summary_in_dir(
    repo_path: &str,
    config_dir: Option<&Path>,
    today_override: Option<&str>,
    period_override: Option<&str>,
) -> Result<SpendSummary, CommandError> {
    spend_summary_in_dir_with_manvi_dir(
        repo_path,
        config_dir,
        None,
        today_override,
        period_override,
    )
}

/// Variant of [`spend_summary_in_dir`] accepting an explicit Manvi state directory
/// override (used by integration tests for hermetic `budget.Snapshot` and `ui.Event` fixtures).
pub fn spend_summary_in_dir_with_manvi_dir(
    repo_path: &str,
    config_dir: Option<&Path>,
    manvi_state_dir: Option<&Path>,
    today_override: Option<&str>,
    period_override: Option<&str>,
) -> Result<SpendSummary, CommandError> {
    let resolved = crate::engine::git_cli::validate_repo(repo_path)?;
    let repo_str = resolved.to_string_lossy().into_owned();
    let (default_today, default_period) = utc_today_and_period();
    let today_prefix = today_override.unwrap_or(&default_today);
    let period_ym = match period_override {
        Some(raw) => validate_period_ym(raw).map_err(CommandError::plain)?,
        None => default_period,
    };
    let (catalog, pricing_source) = load_pricing_catalog(config_dir);
    let breakers = load_breaker_config_in_dir(config_dir);

    let mut today_nano: u64 = 0;
    let mut month_nano: u64 = 0;
    let mut total_input: u64 = 0;
    let mut total_output: u64 = 0;
    let mut total_cache_read: u64 = 0;
    let mut total_cache_creation: u64 = 0;
    let mut total_unpriced_steps: u64 = 0;
    let mut any_lower_bound = false;

    #[derive(Default)]
    struct SessionAccum {
        agent_kind: String,
        model: String,
        usage: TokenUsage,
        cost_nano: u64,
        is_lower_bound: bool,
        unpriced_steps: u64,
    }
    let mut by_session: BTreeMap<String, SessionAccum> = BTreeMap::new();

    struct RawLedgerUsage {
        ts_utc: String,
        agent_kind: String,
        session_id: String,
        parsed: ParsedUsageDetail,
    }
    let mut ledger_rows: Vec<RawLedgerUsage> = Vec::new();
    let mut live_covered_messages: HashSet<(String, String)> = HashSet::new();
    let mut live_sessions_without_msg_ids: HashSet<String> = HashSet::new();

    let period_since_ts = format!("{period_ym}-01T00:00:00");
    let mut after_id: i64 = 0;
    for _ in 0..MAX_LEDGER_PAGES {
        let query = EventQuery {
            after: after_id,
            limit: LEDGER_PAGE_SIZE,
            descending: false,
            since_ts: Some(period_since_ts.clone()),
            action: Some("session.usage".to_string()),
            ..Default::default()
        };
        let Some(page) =
            query_readonly_page(&repo_str, &query, MAX_LEDGER_READ_BYTES).map_err(|e| {
                CommandError::plain(format!("Could not read ledger for spend summary: {e}"))
            })?
        else {
            break;
        };
        if page.events.is_empty() {
            break;
        }
        let mut last_id = after_id;
        for ev in &page.events {
            if ev.id > last_id {
                last_id = ev.id;
            }
            if !ev.ts_utc.starts_with(&period_ym) {
                continue;
            }
            let Some(parsed) = parse_usage_detail(ev.detail_json.as_deref()) else {
                continue;
            };
            let agent_kind = sanitize_agent_kind(ev.actor_id.as_deref().unwrap_or(&ev.actor_kind));
            let sid = ev
                .session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("unknown")
                .to_string();
            if parsed.source.as_deref() == Some("mavi_live") {
                if parsed.begun_message_ids.is_empty() {
                    live_sessions_without_msg_ids.insert(sid.clone());
                } else {
                    for mid in &parsed.begun_message_ids {
                        live_covered_messages.insert((sid.clone(), mid.clone()));
                    }
                }
            }
            ledger_rows.push(RawLedgerUsage {
                ts_utc: ev.ts_utc.clone(),
                agent_kind,
                session_id: sid,
                parsed,
            });
        }
        if last_id <= after_id || (!page.more && !page.byte_capped) {
            break;
        }
        after_id = last_id;
    }

    let mut seen_message_ids: HashSet<(String, String)> = HashSet::new();
    let mut ingested_manvi_nano: u64 = 0;

    for row in ledger_rows {
        let is_transcript = row.parsed.source.as_deref() == Some("transcript");
        if is_transcript {
            if let Some(mid) = &row.parsed.message_id {
                if live_covered_messages.contains(&(row.session_id.clone(), mid.clone())) {
                    continue;
                }
            } else if live_sessions_without_msg_ids.contains(&row.session_id) {
                continue;
            }
            if live_sessions_without_msg_ids.contains(&row.session_id) {
                continue;
            }
        }
        if let Some(mid) = &row.parsed.message_id {
            if !seen_message_ids.insert((row.session_id.clone(), mid.clone())) {
                continue;
            }
        }
        let pricing = resolve_model_pricing(&catalog, row.parsed.model.as_deref(), &row.agent_kind);
        let nano = match row.parsed.cost_nano_usd {
            Some(authoritative) if authoritative > 0 || row.parsed.is_lower_bound => authoritative,
            _ => compute_cost_nano_usd(row.parsed.usage, pricing),
        };
        if row.agent_kind == "manvi" {
            ingested_manvi_nano = ingested_manvi_nano.saturating_add(nano);
        }

        month_nano = month_nano.saturating_add(nano);
        if row.ts_utc.starts_with(today_prefix) {
            today_nano = today_nano.saturating_add(nano);
        }
        total_input = total_input.saturating_add(row.parsed.usage.input);
        total_output = total_output.saturating_add(row.parsed.usage.output);
        total_cache_read = total_cache_read.saturating_add(row.parsed.usage.cache_read);
        total_cache_creation = total_cache_creation.saturating_add(row.parsed.usage.cache_creation);
        total_unpriced_steps = total_unpriced_steps.saturating_add(row.parsed.unpriced_steps);
        any_lower_bound |= row.parsed.is_lower_bound;

        let entry = by_session.entry(row.session_id).or_default();
        if entry.agent_kind.is_empty() {
            entry.agent_kind = row.agent_kind;
        }
        if entry.model.is_empty() {
            entry.model = row.parsed.model.unwrap_or_else(|| pricing.model_id.clone());
        }
        entry.usage.input = entry.usage.input.saturating_add(row.parsed.usage.input);
        entry.usage.output = entry.usage.output.saturating_add(row.parsed.usage.output);
        entry.usage.cache_read = entry
            .usage
            .cache_read
            .saturating_add(row.parsed.usage.cache_read);
        entry.usage.cache_creation = entry
            .usage
            .cache_creation
            .saturating_add(row.parsed.usage.cache_creation);
        entry.cost_nano = entry.cost_nano.saturating_add(nano);
        entry.is_lower_bound |= row.parsed.is_lower_bound;
        entry.unpriced_steps = entry
            .unpriced_steps
            .saturating_add(row.parsed.unpriced_steps);
    }

    // Ingest Manvi persisted state read-only (`budget.Snapshot` + `ui.Event` logs)
    // without touching Manvi's `.lock` file. In unit tests without an explicit
    // `manvi_state_dir`, only read repo-local `.devcouncil` (or explicit env overrides)
    // so host-machine `~/.config/manvi` never leaks into hermetic tests.
    let should_scan_manvi = manvi_state_dir.is_some()
        || !cfg!(test)
        || std::env::var_os("MANVI_STATE_DIR").is_some_and(|v| !v.is_empty())
        || std::env::var_os("MANVI_ANTHROPIC_BUDGET_LEDGER").is_some_and(|v| !v.is_empty())
        || Path::new(&repo_str).join(".devcouncil").is_dir();
    if should_scan_manvi {
        let effective_state_override = manvi_state_dir.map(Path::to_path_buf).or_else(|| {
            if cfg!(test)
                && std::env::var_os("MANVI_STATE_DIR").is_none_or(|v| v.is_empty())
                && std::env::var_os("MANVI_ANTHROPIC_BUDGET_LEDGER").is_none_or(|v| v.is_empty())
            {
                Some(Path::new(&repo_str).join(".devcouncil"))
            } else {
                None
            }
        });
        let manvi_state = crate::ingest::manvi::collect_manvi_state_spend(
            &repo_str,
            effective_state_override.as_deref(),
        );
        for rec in manvi_state.event_records {
            if !rec.ts_utc.starts_with(&period_ym) {
                continue;
            }
            if !rec.message_id.is_empty()
                && !seen_message_ids.insert((rec.session_id.clone(), rec.message_id.clone()))
            {
                continue;
            }
            let pricing = resolve_model_pricing(&catalog, rec.model.as_deref(), "manvi");
            let usage = TokenUsage {
                input: rec.usage.input,
                output: rec.usage.output,
                cache_read: rec.usage.cache_read,
                cache_creation: rec.usage.cache_creation,
                cache_creation_1h: rec.usage.cache_creation_1h,
                reasoning: rec.usage.reasoning,
                web_search_requests: rec.usage.web_search_requests,
            };
            let is_lower_bound = rec.unpriced_steps > 0;
            let nano = match rec.cost_nano_usd {
                Some(authoritative) if authoritative > 0 || is_lower_bound => authoritative,
                _ => compute_cost_nano_usd(usage, pricing),
            };
            ingested_manvi_nano = ingested_manvi_nano.saturating_add(nano);
            month_nano = month_nano.saturating_add(nano);
            if rec.ts_utc.starts_with(today_prefix) {
                today_nano = today_nano.saturating_add(nano);
            }
            total_input = total_input.saturating_add(usage.input);
            total_output = total_output.saturating_add(usage.output);
            total_cache_read = total_cache_read.saturating_add(usage.cache_read);
            total_cache_creation = total_cache_creation.saturating_add(usage.cache_creation);
            total_unpriced_steps = total_unpriced_steps.saturating_add(rec.unpriced_steps);
            any_lower_bound |= is_lower_bound;

            let sid = if rec.attributed_to_repo {
                rec.session_id
            } else {
                format!("manvi-global:{}", rec.session_id)
            };
            let entry = by_session.entry(sid).or_default();
            if entry.agent_kind.is_empty() {
                entry.agent_kind = "manvi".to_string();
            }
            if entry.model.is_empty() {
                entry.model = rec.model.unwrap_or_else(|| pricing.model_id.clone());
            }
            entry.usage.input = entry.usage.input.saturating_add(usage.input);
            entry.usage.output = entry.usage.output.saturating_add(usage.output);
            entry.usage.cache_read = entry.usage.cache_read.saturating_add(usage.cache_read);
            entry.usage.cache_creation = entry
                .usage
                .cache_creation
                .saturating_add(usage.cache_creation);
            entry.cost_nano = entry.cost_nano.saturating_add(nano);
            entry.is_lower_bound |= is_lower_bound;
            entry.unpriced_steps = entry.unpriced_steps.saturating_add(rec.unpriced_steps);
        }

        // Fold any persisted Manvi `budget.Snapshot` spend not already covered
        // by ingested Manvi `ui.Event` rows into the workspace/global bucket.
        let excess_snapshot = manvi_state
            .snapshot_spent_nano_usd
            .saturating_sub(ingested_manvi_nano);
        if excess_snapshot > 0 {
            month_nano = month_nano.saturating_add(excess_snapshot);
            today_nano = today_nano.saturating_add(excess_snapshot);
            let entry = by_session
                .entry("manvi-budget-ledger".to_string())
                .or_default();
            if entry.agent_kind.is_empty() {
                entry.agent_kind = "manvi".to_string();
            }
            if entry.model.is_empty() {
                entry.model = "anthropic-budget-ledger".to_string();
            }
            entry.cost_nano = entry.cost_nano.saturating_add(excess_snapshot);
        }
    }

    let session_cap = if breakers.enabled {
        breakers.session_cap_usd
    } else {
        None
    };
    let mut sessions: Vec<SessionSpendRow> = by_session
        .into_iter()
        .map(|(session_id, acc)| {
            let cost_usd = nano_to_usd(acc.cost_nano);
            let tripped = session_cap.is_some_and(|cap| cap > 0.0 && cost_usd >= cap);
            SessionSpendRow {
                session_id,
                agent_kind: acc.agent_kind,
                model: acc.model,
                input_tokens: acc.usage.input,
                output_tokens: acc.usage.output,
                cache_read_tokens: acc.usage.cache_read,
                cache_creation_tokens: acc.usage.cache_creation,
                cost_usd,
                cost_nano_usd: acc.cost_nano,
                tripped,
                is_lower_bound: acc.is_lower_bound,
                unpriced_steps: acc.unpriced_steps,
            }
        })
        .collect();
    sessions.sort_by(|a, b| {
        b.cost_nano_usd
            .cmp(&a.cost_nano_usd)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });

    let today_cost_usd = nano_to_usd(today_nano);
    let breaker_status = evaluate_breakers(&breakers, today_cost_usd, &sessions);

    Ok(SpendSummary {
        repo_path: repo_str,
        period_ym,
        pricing_source,
        today_cost_usd,
        today_cost_nano_usd: today_nano,
        month_cost_usd: nano_to_usd(month_nano),
        month_cost_nano_usd: month_nano,
        total_input_tokens: total_input,
        total_output_tokens: total_output,
        total_cache_read_tokens: total_cache_read,
        total_cache_creation_tokens: total_cache_creation,
        sessions,
        breakers,
        breaker_status,
        is_lower_bound: any_lower_bound,
        unpriced_steps: total_unpriced_steps,
    })
}

/// Walks ancestors of `raw` to locate the enclosing git repository or worktree root.
fn resolve_git_root_from_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = Path::new(trimmed);
    for ancestor in path.ancestors() {
        if !ancestor.is_dir() {
            continue;
        }
        if ancestor.join(".git").exists() {
            return Some(ancestor.to_string_lossy().into_owned());
        }
    }
    None
}

/// Fail-closed PreToolUse circuit-breaker gate.
pub fn hook_refusal_in_dir(
    cwd: &str,
    session_id: &str,
    config_dir: Option<&Path>,
) -> Option<String> {
    let repo_root = resolve_git_root_from_path(cwd)?;
    let breakers = load_breaker_config_in_dir(config_dir);
    if !breakers.enabled {
        return None;
    }
    let Ok(summary) = spend_summary_in_dir(&repo_root, config_dir, None, None) else {
        return None;
    };
    if summary.breaker_status.daily_tripped {
        let detail = summary
            .breaker_status
            .reason
            .unwrap_or_else(|| "Daily AI spend cap reached.".to_string());
        return Some(format!(
            "spend_breaker_tripped: {detail} Raise or disable the solo spend circuit breaker in Settings to resume."
        ));
    }
    let sid = session_id.trim();
    if !sid.is_empty()
        && summary
            .breaker_status
            .tripped_sessions
            .iter()
            .any(|s| s == sid)
    {
        return Some(format!(
            "spend_breaker_tripped: Session {sid} reached the ${:.2} per-session AI spend circuit breaker cap.",
            breakers.session_cap_usd.unwrap_or(0.0)
        ));
    }
    None
}

/// Checks `cwd` first, then falls back to `file_path`.
pub fn hook_refusal_for_target_in_dir(
    cwd: &str,
    file_path: &str,
    session_id: &str,
    config_dir: Option<&Path>,
) -> Option<String> {
    hook_refusal_in_dir(cwd, session_id, config_dir).or_else(|| {
        let raw = file_path.trim();
        if raw.is_empty() {
            return None;
        }
        let target = Path::new(raw);
        let candidate = if target.is_absolute() || cwd.trim().is_empty() {
            target.to_path_buf()
        } else {
            Path::new(cwd.trim()).join(target)
        };
        let candidate_str = candidate.to_string_lossy();
        hook_refusal_in_dir(&candidate_str, session_id, config_dir)
    })
}

/// Production hook entry point reading `effective_config_dir()`.
pub fn hook_refusal_for_target(cwd: &str, file_path: &str, session_id: &str) -> Option<String> {
    hook_refusal_for_target_in_dir(
        cwd,
        file_path,
        session_id,
        effective_config_dir().as_deref(),
    )
}

/// Production hook entry point reading `effective_config_dir()`.
pub fn hook_refusal(cwd: &str, session_id: &str) -> Option<String> {
    hook_refusal_in_dir(cwd, session_id, effective_config_dir().as_deref())
}

pub fn spend_summary(repo_path: &str) -> Result<SpendSummary, CommandError> {
    spend_summary_in_dir(repo_path, effective_config_dir().as_deref(), None, None)
}

pub fn save_breaker_config(cfg: SpendBreakerConfig) -> Result<SpendBreakerConfig, CommandError> {
    let dir = effective_config_dir()
        .ok_or_else(|| CommandError::plain("Could not resolve configuration directory."))?;
    save_breaker_config_in_dir(&dir, &cfg).map_err(CommandError::plain)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::{append, ActorKind, Draft, Outcome};

    #[test]
    fn pricing_computation_and_local_cache_override_are_accurate() {
        let dir = tempfile::tempdir().unwrap();
        let (baseline, source) = load_pricing_catalog(Some(dir.path()));
        assert_eq!(source, "models.dev_baseline");

        let sonnet = resolve_model_pricing(&baseline, Some("claude-sonnet-4-6"), "claude");
        assert_eq!(sonnet.model_id, "claude-sonnet-4-6");
        // 1M input ($3) + 1M output ($15) + 1M cache read ($0.30) + 0 cache write = $18.30
        let nano = compute_cost_nano_usd(
            TokenUsage {
                input: 1_000_000,
                output: 1_000_000,
                cache_read: 1_000_000,
                cache_creation: 0,
                ..Default::default()
            },
            sonnet,
        );
        assert_eq!(nano, 18_300_000_000);

        // Longest-prefix match: gpt-4o-mini-2024-07-18 matches gpt-4o-mini, NOT gpt-4o.
        let mini = resolve_model_pricing(&baseline, Some("gpt-4o-mini-2024-07-18"), "codex");
        assert_eq!(mini.model_id, "gpt-4o-mini");

        // Mavi/Manvi fallbacks resolve to Claude rather than Gemini.
        let mavi = resolve_model_pricing(&baseline, None, "mavi");
        assert_eq!(mavi.model_id, "claude-sonnet-5-5");
        let manvi = resolve_model_pricing(&baseline, None, "manvi");
        assert_eq!(manvi.model_id, "claude-sonnet-5-5");

        // Zero-cost override for a known baseline model is rejected.
        std::fs::write(
            dir.path().join(MODELS_PRICING_CACHE_FILE),
            serde_json::json!({
                "models": [{
                    "model_id": "claude-sonnet-4-6",
                    "provider": "anthropic",
                    "input_per_m_usd": 0.0,
                    "output_per_m_usd": 0.0,
                    "cache_read_per_m_usd": 0.0,
                    "cache_write_per_m_usd": 0.0
                }]
            })
            .to_string(),
        )
        .unwrap();
        let (guarded, guarded_src) = load_pricing_catalog(Some(dir.path()));
        assert_eq!(guarded_src, "models.dev_baseline");
        assert_eq!(
            resolve_model_pricing(&guarded, Some("claude-sonnet-4-6"), "claude").input_per_m_usd,
            3.0
        );

        // Positive local cache override updates pricing cleanly.
        std::fs::write(
            dir.path().join(MODELS_PRICING_CACHE_FILE),
            serde_json::json!({
                "models": [{
                    "model_id": "claude-sonnet-4-6",
                    "provider": "anthropic",
                    "input_per_m_usd": 2.0,
                    "output_per_m_usd": 10.0,
                    "cache_read_per_m_usd": 0.2,
                    "cache_write_per_m_usd": 2.5
                }]
            })
            .to_string(),
        )
        .unwrap();
        let (cached, src) = load_pricing_catalog(Some(dir.path()));
        assert_eq!(src, "models.dev_cache");
        let updated = resolve_model_pricing(&cached, Some("claude-sonnet-4-6"), "claude");
        assert_eq!(updated.input_per_m_usd, 2.0);
    }

    #[test]
    fn solo_circuit_breakers_run_locally_in_primary_and_enforce_hook_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        crate::test_support::git_in(repo.path(), &["init", "-q"]);
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo
            .path()
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();

        // Save tight solo caps ($1.00 daily, $0.50 session) 100% locally!
        let saved = save_breaker_config_in_dir(
            dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(1.0),
                session_cap_usd: Some(0.5),
            },
        )
        .unwrap();
        assert_eq!(saved.daily_cap_usd, Some(1.0));
        assert_eq!(saved.session_cap_usd, Some(0.5));

        assert!(hook_refusal_in_dir(&repo_str, "sess-runaway", Some(dir.path())).is_none());

        let (today, period) = utc_today_and_period();
        append(Draft {
            repo_path: repo_str.clone(),
            action: "session.usage".into(),
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some("claude".into()),
            session_id: Some("sess-runaway".into()),
            outcome: Some(Outcome::Ok),
            detail_json: Some(
                serde_json::json!({
                    "model": "claude-sonnet-4-6",
                    "usage": {
                        "input": 200_000.0,
                        "output": 50_000.0,
                        "cache_read": 0,
                        "cache_creation": 0
                    }
                })
                .to_string(),
            ),
            ..Default::default()
        })
        .unwrap();

        let summary =
            spend_summary_in_dir(&repo_str, Some(dir.path()), Some(&today), Some(&period)).unwrap();
        assert_eq!(summary.today_cost_nano_usd, 1_350_000_000);
        assert!(summary.breaker_status.armed);
        assert!(summary.breaker_status.tripped);
        assert!(summary.breaker_status.daily_tripped);
        assert_eq!(
            summary.breaker_status.tripped_sessions,
            vec!["sess-runaway"]
        );

        let refusal = hook_refusal_in_dir(&repo_str, "sess-runaway", Some(dir.path()))
            .expect("tripped spend breaker must refuse PreToolUse hook");
        assert!(refusal.contains("spend_breaker_tripped"), "{refusal}");

        let nested = repo.path().join("src").join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        let nested_str = nested.to_string_lossy().into_owned();
        let sub_refusal = hook_refusal_in_dir(&nested_str, "sess-runaway", Some(dir.path()))
            .expect("tripped spend breaker must refuse hook run from subdirectory");
        assert!(
            sub_refusal.contains("spend_breaker_tripped"),
            "{sub_refusal}"
        );

        let outside = tempfile::tempdir().unwrap();
        let outside_str = outside.path().to_string_lossy().into_owned();
        let target_file = nested.join("app.rs").to_string_lossy().into_owned();
        let file_refusal = hook_refusal_for_target_in_dir(
            &outside_str,
            &target_file,
            "sess-runaway",
            Some(dir.path()),
        )
        .expect("tripped spend breaker must refuse write into tripped repo via file_path fallback");
        assert!(
            file_refusal.contains("spend_breaker_tripped"),
            "{file_refusal}"
        );
    }

    #[test]
    fn aggregates_tokens_across_claude_codex_mavi_and_manvi() {
        let dir = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        crate::test_support::git_in(repo.path(), &["init", "-q"]);
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo
            .path()
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let (today, period) = utc_today_and_period();

        for (agent, sid, model) in [
            ("claude", "s-claude", "claude-sonnet-4-6"),
            ("codex", "s-codex", "gpt-4.1"),
            ("mavi", "s-mavi", "gemini-2.5-pro"),
            ("manvi", "s-manvi", "gemini-2.5-flash"),
        ] {
            append(Draft {
                repo_path: repo_str.clone(),
                action: "session.usage".into(),
                actor_kind: Some(ActorKind::Agent),
                actor_id: Some(agent.into()),
                session_id: Some(sid.into()),
                outcome: Some(Outcome::Ok),
                detail_json: Some(
                    serde_json::json!({
                        "model": model,
                        "usage": { "input": 100_000, "output": 10_000, "cache_read": 0, "cache_creation": 0 }
                    })
                    .to_string(),
                ),
                ..Default::default()
            })
            .unwrap();
        }

        let summary =
            spend_summary_in_dir(&repo_str, Some(dir.path()), Some(&today), Some(&period)).unwrap();
        assert_eq!(summary.sessions.len(), 4);
        assert_eq!(summary.total_input_tokens, 400_000);
        assert_eq!(summary.total_output_tokens, 40_000);
        assert!(summary.today_cost_nano_usd > 0);
    }

    #[test]
    fn breaker_validation_rejects_invalid_caps() {
        for bad in [
            SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(0.0),
                session_cap_usd: None,
            },
            SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(-5.0),
                session_cap_usd: None,
            },
            SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(f64::NAN),
                session_cap_usd: None,
            },
            SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: None,
                session_cap_usd: Some(250_000.0),
            },
        ] {
            assert!(validate_breaker_config(&bad).is_err());
        }
    }

    #[test]
    fn cross_language_parity_cases_match_manvi_nanodollars() {
        #[derive(Deserialize)]
        struct ParityFile {
            cases: Vec<ParityCase>,
        }
        #[derive(Deserialize)]
        struct ParityCase {
            name: String,
            model: String,
            uncached_input: u64,
            output: u64,
            #[serde(default)]
            cache_read: u64,
            #[serde(default)]
            cache_write_5m: u64,
            #[serde(default)]
            cache_write_1h: u64,
            #[serde(default)]
            reasoning: u64,
            #[serde(default)]
            web_search_requests: u64,
            expected_nano_usd: u64,
        }

        let catalog = baseline_pricing_catalog();
        let file: ParityFile = serde_json::from_str(include_str!("pricing_parity_cases.json"))
            .expect("embedded pricing_parity_cases.json must parse");
        assert!(
            !file.cases.is_empty(),
            "parity test file must have at least one case"
        );

        for c in &file.cases {
            let pricing = resolve_model_pricing(&catalog, Some(&c.model), "claude");
            assert_eq!(
                pricing.model_id, c.model,
                "case {} resolved to wrong model {}",
                c.name, pricing.model_id
            );
            let got = compute_cost_nano_usd(
                TokenUsage {
                    input: c.uncached_input,
                    output: c.output,
                    cache_read: c.cache_read,
                    cache_creation: c.cache_write_5m.saturating_add(c.cache_write_1h),
                    cache_creation_1h: c.cache_write_1h,
                    reasoning: c.reasoning,
                    web_search_requests: c.web_search_requests,
                },
                pricing,
            );
            assert_eq!(
                got, c.expected_nano_usd,
                "parity mismatch for case {} ({})",
                c.name, c.model
            );
        }
    }

    #[test]
    fn unified_spend_and_hook_refusal_deduplicate_mavi_and_fold_manvi_state() {
        let dir = tempfile::tempdir().unwrap();
        let manvi_dir = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        crate::test_support::git_in(repo.path(), &["init", "-q"]);
        crate::test_support::trust_repo(repo.path());
        let repo_str = repo
            .path()
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let (today, period) = utc_today_and_period();

        // 1. Claude transcript row + duplicate mavi_live row for the SAME session_id -> must not double-count!
        append(Draft {
            repo_path: repo_str.clone(),
            action: "session.usage".into(),
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some("claude".into()),
            session_id: Some("sess-shared-mavi".into()),
            outcome: Some(Outcome::Ok),
            detail_json: Some(
                serde_json::json!({
                    "source": "transcript",
                    "model": "claude-opus-5-5",
                    "usage": {
                        "input": 8,
                        "output": 706,
                        "cache_read": 134014,
                        "cache_creation": 0,
                        "cache_creation_1h": 24259
                    }
                })
                .to_string(),
            ),
            ..Default::default()
        })
        .unwrap();

        append(Draft {
            repo_path: repo_str.clone(),
            action: "session.usage".into(),
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some("mavi".into()),
            session_id: Some("sess-shared-mavi".into()),
            outcome: Some(Outcome::Ok),
            detail_json: Some(
                serde_json::json!({
                    "source": "mavi_live",
                    "model": "claude-opus-5-5",
                    "cost_nano_usd": 235_026_800u64,
                    "usage": { "input": 8, "output": 706, "cache_read": 134014, "cache_creation_1h": 24259 }
                })
                .to_string(),
            ),
            ..Default::default()
        })
        .unwrap();

        // 2. Codex row.
        append(Draft {
            repo_path: repo_str.clone(),
            action: "session.usage".into(),
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some("codex".into()),
            session_id: Some("sess-codex".into()),
            outcome: Some(Outcome::Ok),
            detail_json: Some(
                serde_json::json!({
                    "model": "gpt-4.1",
                    "usage": { "input": 100_000, "output": 10_000, "cache_read": 0, "cache_creation": 0 }
                })
                .to_string(),
            ),
            ..Default::default()
        })
        .unwrap();

        // 3. Standalone Manvi ui.Event with unresolvable cwd + unpriced_steps > 0 (must fold into global bucket and flag is_lower_bound).
        let events_path = manvi_dir.path().join("events.ndjson");
        let events_content = format!(
            "{}\n{}\n",
            serde_json::json!({
                "kind": "session.start",
                "at": format!("{today}T10:00:00Z"),
                "session_id": "manvi-cli-1",
                "model": "anthropic/claude-sonnet-5-5",
                "cwd": ""
            }),
            serde_json::json!({
                "kind": "turn.usage",
                "at": format!("{today}T10:01:00Z"),
                "input_tokens": 10_000,
                "output_tokens": 1_000,
                "cost_nano_usd": 300_000_000u64,
                "unpriced_steps": 2
            })
        );
        std::fs::write(&events_path, events_content).unwrap();

        // 4. Manvi budget.Snapshot (schema_version 2) at budget/anthropic.json with higher spent total
        // ($0.50 = 500_000_000 nano-USD) than the $0.30 ui.Event, so the extra $0.20 delta is captured
        // without double-counting the $0.30 event!
        std::fs::create_dir_all(manvi_dir.path().join("budget")).unwrap();
        std::fs::write(
            manvi_dir.path().join("budget").join("anthropic.json"),
            serde_json::json!({
                "schema_version": crate::ingest::manvi::MANVI_BUDGET_SCHEMA_VERSION,
                "spent_nano_usd": 500_000_000u64,
                "retained_nano_usd": 0u64,
                "settled": 2u64,
                "in_flight": []
            })
            .to_string(),
        )
        .unwrap();

        // Expected total:
        // - sess-shared-mavi (counted ONCE, not twice): 235_026_800 nano-USD
        // - sess-codex (gpt-4.1: 100k*$2/M + 10k*$8/M = $0.20 + $0.08 = $0.28): 280_000_000 nano-USD
        // - manvi-cli-1 ui.Event: 300_000_000 nano-USD (with unpriced_steps = 2)
        // - manvi snapshot residual (500M - 300M): 200_000_000 nano-USD
        // Total = 1_015_026_800 nano-USD ($1.0150268)
        save_breaker_config_in_dir(
            dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(1.0),
                session_cap_usd: None,
            },
        )
        .unwrap();

        let summary = spend_summary_in_dir_with_manvi_dir(
            &repo_str,
            Some(dir.path()),
            Some(manvi_dir.path()),
            Some(&today),
            Some(&period),
        )
        .unwrap();

        assert_eq!(summary.today_cost_nano_usd, 1_015_026_800);
        assert!(
            summary.is_lower_bound,
            "unpriced_steps > 0 must set is_lower_bound"
        );
        assert_eq!(summary.unpriced_steps, 2);
        assert!(summary.breaker_status.tripped);
        assert!(summary.breaker_status.daily_tripped);
        // sess-shared-mavi appears only once with exact cost 235_026_800.
        let mavi_rows: Vec<_> = summary
            .sessions
            .iter()
            .filter(|s| s.session_id == "sess-shared-mavi")
            .collect();
        assert_eq!(mavi_rows.len(), 1);
        assert_eq!(mavi_rows[0].cost_nano_usd, 235_026_800);
    }
}
