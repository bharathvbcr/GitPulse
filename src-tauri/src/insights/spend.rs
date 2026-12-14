//! Solo AI Spend (`models.dev` pricing catalog) and Solo Runaway Circuit Breakers.
//!
//! Privacy & edition invariants (Waylode Primary):
//! - Pricing lookup, USD cost computation from ingested `session.usage` ledger
//!   events, and solo daily/session USD runaway circuit breakers run 100% locally
//!   and sign-in-free (`requires_sign_in: false`, `paywalled: false`, zero network).

use crate::insights::pricing::{self, CatalogModelEntry, ChargeUsage, Prices, Rates, MAX_RATE};
use crate::ipc_error::CommandError;
use crate::ledger::{query_readonly_page, EventQuery};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

pub const SPEND_BREAKERS_FILE: &str = "spend-breakers.json";
pub const MODELS_PRICING_CACHE_FILE: &str = "models-pricing-cache.json";
pub const DEFAULT_PRICING_CATALOG_URL: &str =
    "https://raw.githubusercontent.com/bharathvbcr/Manvi/main/manvi/llm/budget/pricing_catalog.json";
const MAX_CONFIG_BYTES: u64 = 64 * 1024;
const MAX_PRICING_CACHE_BYTES: u64 = 256 * 1024;
const MAX_LEDGER_READ_BYTES: usize = 4 * 1024 * 1024;
const LEDGER_PAGE_SIZE: u32 = 1000;
const MAX_LEDGER_PAGES: usize = 500;
const MAX_CAP_USD: f64 = 100_000.0;
const NANO_PER_USD: f64 = 1_000_000_000.0;
const NANO_PER_USD_PER_M: f64 = 1_000.0;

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

/// USD per 1,000,000 tokens for one model, backed by Manvi tiered nano-USD [`Prices`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelPricing {
    pub model_id: String,
    pub provider: String,
    pub input_per_m_usd: f64,
    pub output_per_m_usd: f64,
    pub cache_read_per_m_usd: f64,
    pub cache_write_per_m_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prices: Option<Prices>,
}

impl ModelPricing {
    /// Builds a [`ModelPricing`] from a validated Manvi schema v1 catalog entry.
    pub fn from_catalog_entry(entry: CatalogModelEntry) -> Self {
        let prices = entry.prices();
        Self {
            model_id: entry.model_id,
            provider: entry.provider,
            input_per_m_usd: (prices.rates.input as f64) / NANO_PER_USD_PER_M,
            output_per_m_usd: (prices.rates.output as f64) / NANO_PER_USD_PER_M,
            cache_read_per_m_usd: (prices.rates.cache_read as f64) / NANO_PER_USD_PER_M,
            cache_write_per_m_usd: (prices.rates.cache_write as f64) / NANO_PER_USD_PER_M,
            prices: Some(prices),
        }
    }

    /// Returns the effective Manvi [`Prices`] table for integer nano-USD billing.
    pub fn effective_prices(&self) -> Prices {
        if let Some(p) = self.prices {
            return p;
        }
        let to_nano = |usd_per_m: f64| -> i64 {
            if !usd_per_m.is_finite() || usd_per_m <= 0.0 {
                return 0;
            }
            (usd_per_m * NANO_PER_USD_PER_M)
                .round()
                .clamp(0.0, MAX_RATE as f64) as i64
        };
        Prices {
            rates: Rates {
                input: to_nano(self.input_per_m_usd),
                output: to_nano(self.output_per_m_usd),
                cache_write: to_nano(self.cache_write_per_m_usd),
                cache_write_1h: 0,
                cache_read: to_nano(self.cache_read_per_m_usd),
            },
            reasoning_in_output: true,
            ..Prices::default()
        }
    }
}

/// Embedded offline Manvi schema v1 pricing catalog (all 32 models across
/// Anthropic, OpenAI/Codex, Google Gemini, and Bedrock).
pub fn baseline_pricing_catalog() -> Vec<ModelPricing> {
    pricing::embedded_catalog()
        .into_iter()
        .map(ModelPricing::from_catalog_entry)
        .collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedPricingFile {
    models: Vec<ModelPricing>,
}

/// Result returned by an explicit opt-in pricing catalog refresh.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PricingCatalogRefreshResult {
    pub pricing_source: String,
    pub model_count: usize,
    pub updated_at_ms: u64,
}

/// Validates a Manvi schema v1 catalog JSON payload and atomically writes it to
/// `models-pricing-cache.json` inside `config_dir`. Fails closed on any schema
/// or rate bound violation.
pub fn write_validated_pricing_catalog_in_dir(
    config_dir: &Path,
    raw_json: &[u8],
) -> Result<PricingCatalogRefreshResult, String> {
    if raw_json.len() as u64 > MAX_PRICING_CACHE_BYTES {
        return Err(format!(
            "Pricing catalog exceeds {MAX_PRICING_CACHE_BYTES} byte safety cap."
        ));
    }
    let parsed = pricing::parse_catalog_v1(raw_json)?;
    let model_count = parsed.models.len();
    let canonical = serde_json::to_vec_pretty(&parsed)
        .map_err(|e| format!("Could not serialize {MODELS_PRICING_CACHE_FILE}: {e}"))?;
    let path = config_dir.join(MODELS_PRICING_CACHE_FILE);
    write_private_file_atomic(&path, &canonical, MODELS_PRICING_CACHE_FILE)?;
    let updated_at_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0));
    Ok(PricingCatalogRefreshResult {
        pricing_source: "models.dev_cache".to_string(),
        model_count,
        updated_at_ms,
    })
}

/// Explicitly user-triggered opt-in pricing catalog refresh.
/// Never runs automatically during startup or normal spend evaluation.
pub fn refresh_pricing_catalog(
    source_url: Option<String>,
) -> Result<PricingCatalogRefreshResult, CommandError> {
    let dir = effective_config_dir()
        .ok_or_else(|| CommandError::plain("Could not resolve configuration directory."))?;
    let raw_url = source_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_PRICING_CATALOG_URL);
    let url = url::Url::parse(raw_url)
        .map_err(|_| CommandError::plain("Pricing catalog URL is not a valid URL."))?;
    if url.scheme() != "https" {
        return Err(CommandError::plain(
            "Pricing catalog refresh requires an https:// URL.",
        ));
    }
    let resp = crate::github::forge::forge_http_request(reqwest::Method::GET, url, &[], None)?;
    if resp.status != 200 {
        return Err(CommandError::plain(format!(
            "Pricing catalog refresh failed with HTTP {}.",
            resp.status
        )));
    }
    write_validated_pricing_catalog_in_dir(&dir, &resp.body).map_err(CommandError::plain)
}

/// Loads the embedded offline Manvi baseline catalog merged with any valid local
/// override cache (`models-pricing-cache.json`). Fails closed on malformed or
/// out-of-range schema v1 entries.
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

    // Schema v1 cache: fail closed if `schema_version` is present and invalid.
    let Ok(raw_val) = serde_json::from_slice::<serde_json::Value>(&buf) else {
        return (catalog, "models.dev_baseline".to_string());
    };
    if raw_val.get("schema_version").is_some() {
        let Ok(parsed_v1) = pricing::parse_catalog_v1(&buf) else {
            return (catalog, "models.dev_baseline".to_string());
        };
        for entry in parsed_v1.models {
            let custom = ModelPricing::from_catalog_entry(entry);
            if let Some(slot) = catalog
                .iter_mut()
                .find(|m| m.model_id.eq_ignore_ascii_case(&custom.model_id))
            {
                *slot = custom;
            } else {
                catalog.push(custom);
            }
        }
        return (catalog, "models.dev_cache".to_string());
    }

    // Backward-compatible legacy flat `models-pricing-cache.json`.
    let Ok(parsed) = serde_json::from_value::<CachedPricingFile>(raw_val) else {
        return (catalog, "models.dev_baseline".to_string());
    };
    let max_usd_per_m = (MAX_RATE as f64) / NANO_PER_USD_PER_M;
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
                && m.input_per_m_usd <= max_usd_per_m
                && m.output_per_m_usd.is_finite()
                && m.output_per_m_usd >= min_rate
                && m.output_per_m_usd <= max_usd_per_m
                && m.cache_read_per_m_usd.is_finite()
                && m.cache_read_per_m_usd >= 0.0
                && m.cache_read_per_m_usd <= max_usd_per_m
                && m.cache_write_per_m_usd.is_finite()
                && m.cache_write_per_m_usd >= 0.0
                && m.cache_write_per_m_usd <= max_usd_per_m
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
        let lower = raw.to_ascii_lowercase();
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
        if lower.contains("opus") {
            if let Some(m) = catalog.iter().find(|m| m.model_id == "claude-opus-4-6") {
                return m;
            }
        } else if lower.contains("haiku") {
            if let Some(m) = catalog.iter().find(|m| m.model_id == "claude-haiku-4-5") {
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
    } else if kind_lower.contains("gemini")
        || kind_lower.contains("mavi")
        || kind_lower.contains("manvi")
    {
        "gemini-2.5-pro"
    } else {
        "claude-sonnet-4-6"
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
}

/// Rich per-turn usage parsed from a ledger `session.usage` `detail_json` payload.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageDetail {
    pub usage: TokenUsage,
    pub cache_write_1h: u64,
    pub reasoning_tokens: u64,
    pub web_search_requests: u64,
    pub model: Option<String>,
    pub service_tier: Option<String>,
}

fn normalize_service_tier_for_ledger(raw: Option<&str>) -> String {
    let trimmed = raw.unwrap_or("").trim().to_ascii_lowercase();
    match trimmed.as_str() {
        "" | "default" | "standard" => String::new(),
        other => other.to_string(),
    }
}

/// Computes exact tiered cost in nanodollars (`USD * 1e9`) from rich per-turn
/// ledger usage using Manvi's integer nano-USD pricing engine.
pub fn compute_tiered_cost_nano_usd(detail: &UsageDetail, pricing_row: &ModelPricing) -> u64 {
    let prices = pricing_row.effective_prices();
    let total_prompt = detail
        .usage
        .input
        .saturating_add(detail.usage.cache_read)
        .saturating_add(detail.usage.cache_creation);

    if total_prompt == 0 {
        let tier = normalize_service_tier_for_ledger(detail.service_tier.as_deref());
        let r = prices.rates_for_tier(&tier, 0).unwrap_or(prices.rates);
        let mut output = detail.usage.output as u128;
        if !prices.reasoning_in_output {
            output = output.saturating_add(detail.reasoning_tokens as u128);
        }
        let nano = output
            .saturating_mul(r.output.max(0) as u128)
            .saturating_add(
                (detail.web_search_requests as u128)
                    .saturating_mul(prices.search_request.max(0) as u128),
            );
        return u64::try_from(nano).unwrap_or(u64::MAX);
    }

    let clamped_1h = detail.cache_write_1h.min(detail.usage.cache_creation);
    let tier = normalize_service_tier_for_ledger(detail.service_tier.as_deref());
    let charge_usage = ChargeUsage {
        input_tokens: i64::try_from(total_prompt).unwrap_or(pricing::MAX_TOKENS),
        output_tokens: i64::try_from(detail.usage.output).unwrap_or(pricing::MAX_TOKENS),
        reasoning_tokens: i64::try_from(detail.reasoning_tokens).unwrap_or(pricing::MAX_TOKENS),
        cache_read_tokens: i64::try_from(detail.usage.cache_read).unwrap_or(pricing::MAX_TOKENS),
        cache_write_tokens: i64::try_from(detail.usage.cache_creation)
            .unwrap_or(pricing::MAX_TOKENS),
        cache_write_1h_tokens: i64::try_from(clamped_1h).unwrap_or(pricing::MAX_TOKENS),
        web_search_requests: i64::try_from(detail.web_search_requests)
            .unwrap_or(pricing::MAX_SEARCHES),
        service_tier: tier,
    };

    if let Ok(nano) = pricing::charge_nano_usd(&prices, &charge_usage) {
        return u64::try_from(nano).unwrap_or(0);
    }
    // If an agent recorded an unknown/unsupported service tier, fall back to
    // standard rates rather than dropping spend to zero.
    if !charge_usage.service_tier.is_empty() {
        let mut fallback = charge_usage.clone();
        fallback.service_tier.clear();
        if let Ok(nano) = pricing::charge_nano_usd(&prices, &fallback) {
            return u64::try_from(nano).unwrap_or(0);
        }
    }
    // Fallback for extreme token counts above single-request MAX_TOKENS (e.g., legacy synthetic rows).
    let r = prices.tier(i64::try_from(total_prompt).unwrap_or(i64::MAX));
    let write_5m = detail.usage.cache_creation.saturating_sub(clamped_1h);
    let write_1h_rate = if r.cache_write_1h > 0 {
        r.cache_write_1h
    } else {
        r.cache_write
    };
    let mut output = detail.usage.output as u128;
    if !prices.reasoning_in_output {
        output = output.saturating_add(detail.reasoning_tokens as u128);
    }
    let nano = (detail.usage.input as u128)
        .saturating_mul(r.input.max(0) as u128)
        .saturating_add((write_5m as u128).saturating_mul(r.cache_write.max(0) as u128))
        .saturating_add((clamped_1h as u128).saturating_mul(write_1h_rate.max(0) as u128))
        .saturating_add(
            (detail.usage.cache_read as u128).saturating_mul(r.cache_read.max(0) as u128),
        )
        .saturating_add(output.saturating_mul(r.output.max(0) as u128))
        .saturating_add(
            (detail.web_search_requests as u128)
                .saturating_mul(prices.search_request.max(0) as u128),
        );
    u64::try_from(nano).unwrap_or(u64::MAX)
}

/// Computes exact cost in nanodollars (`USD * 1e9`) from token usage and model pricing.
pub fn compute_cost_nano_usd(usage: TokenUsage, pricing_row: &ModelPricing) -> u64 {
    compute_tiered_cost_nano_usd(
        &UsageDetail {
            usage,
            ..UsageDetail::default()
        },
        pricing_row,
    )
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
    pub last_turn_prompt_tokens: u64,
    pub cost_usd: f64,
    pub cost_nano_usd: u64,
    pub tripped: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorktreeSpendRow {
    pub worktree_path: String,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub cost_usd: f64,
    pub cost_nano_usd: u64,
    pub responses: u64,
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
    pub today_input_tokens: u64,
    pub today_output_tokens: u64,
    pub today_cache_read_tokens: u64,
    pub today_cache_creation_tokens: u64,
    pub month_input_tokens: u64,
    pub month_output_tokens: u64,
    pub month_cache_read_tokens: u64,
    pub month_cache_creation_tokens: u64,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub total_cache_read_tokens: u64,
    pub total_cache_creation_tokens: u64,
    pub sessions: Vec<SessionSpendRow>,
    pub worktrees: Vec<WorktreeSpendRow>,
    pub breakers: SpendBreakerConfig,
    pub breaker_status: SpendBreakerStatus,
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

fn parse_usage_detail(detail_json: Option<&str>) -> Option<UsageDetail> {
    let raw = detail_json?;
    let val: serde_json::Value = serde_json::from_str(raw).ok()?;
    let u = val.get("usage")?;
    let usage = TokenUsage {
        input: u.get("input").map(json_token_u64).unwrap_or(0),
        output: u.get("output").map(json_token_u64).unwrap_or(0),
        cache_read: u.get("cache_read").map(json_token_u64).unwrap_or(0),
        cache_creation: u.get("cache_creation").map(json_token_u64).unwrap_or(0),
    };
    let cache_write_1h = u.get("cache_write_1h").map(json_token_u64).unwrap_or(0);
    let reasoning_tokens = u.get("reasoning_tokens").map(json_token_u64).unwrap_or(0);
    let web_search_requests = u
        .get("web_search_requests")
        .map(json_token_u64)
        .unwrap_or(0);
    if usage.input == 0
        && usage.output == 0
        && usage.cache_read == 0
        && usage.cache_creation == 0
        && web_search_requests == 0
    {
        return None;
    }
    let model = val
        .get("model")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let service_tier = val
        .get("service_tier")
        .or_else(|| u.get("service_tier"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Some(UsageDetail {
        usage,
        cache_write_1h,
        reasoning_tokens,
        web_search_requests,
        model,
        service_tier,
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
/// `session.usage` ledger events. Paginates across the full period so heavy
/// users are never silently undercounted. Runs 100% locally and free in Primary.
pub fn spend_summary_in_dir(
    repo_path: &str,
    config_dir: Option<&Path>,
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
    let mut today_input: u64 = 0;
    let mut today_output: u64 = 0;
    let mut today_cache_read: u64 = 0;
    let mut today_cache_creation: u64 = 0;
    let mut month_input: u64 = 0;
    let mut month_output: u64 = 0;
    let mut month_cache_read: u64 = 0;
    let mut month_cache_creation: u64 = 0;

    #[derive(Default)]
    struct SessionAccum {
        agent_kind: String,
        model: String,
        usage: TokenUsage,
        last_turn_prompt_tokens: u64,
        cost_nano: u64,
    }
    #[derive(Default)]
    struct WorktreeAccum {
        model: String,
        usage: TokenUsage,
        cost_nano: u64,
        responses: u64,
    }
    let mut by_session: BTreeMap<String, SessionAccum> = BTreeMap::new();
    let mut by_worktree: BTreeMap<String, WorktreeAccum> = BTreeMap::new();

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
            let Some(detail) = parse_usage_detail(ev.detail_json.as_deref()) else {
                continue;
            };
            let usage = detail.usage;
            let agent_kind = sanitize_agent_kind(ev.actor_id.as_deref().unwrap_or(&ev.actor_kind));
            let pricing = resolve_model_pricing(&catalog, detail.model.as_deref(), &agent_kind);
            let nano = compute_tiered_cost_nano_usd(&detail, pricing);
            let resolved_model = detail
                .model
                .clone()
                .unwrap_or_else(|| pricing.model_id.clone());
            let turn_prompt_tokens = usage
                .input
                .saturating_add(usage.cache_read)
                .saturating_add(usage.cache_creation);

            month_nano = month_nano.saturating_add(nano);
            month_input = month_input.saturating_add(usage.input);
            month_output = month_output.saturating_add(usage.output);
            month_cache_read = month_cache_read.saturating_add(usage.cache_read);
            month_cache_creation = month_cache_creation.saturating_add(usage.cache_creation);

            if ev.ts_utc.starts_with(today_prefix) {
                today_nano = today_nano.saturating_add(nano);
                today_input = today_input.saturating_add(usage.input);
                today_output = today_output.saturating_add(usage.output);
                today_cache_read = today_cache_read.saturating_add(usage.cache_read);
                today_cache_creation = today_cache_creation.saturating_add(usage.cache_creation);
            }

            let sid = ev
                .session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("unknown")
                .to_string();
            let entry = by_session.entry(sid).or_default();
            if entry.agent_kind.is_empty() {
                entry.agent_kind = agent_kind;
            }
            if detail.model.is_some() || entry.model.is_empty() {
                entry.model = resolved_model.clone();
            }
            entry.usage.input = entry.usage.input.saturating_add(usage.input);
            entry.usage.output = entry.usage.output.saturating_add(usage.output);
            entry.usage.cache_read = entry.usage.cache_read.saturating_add(usage.cache_read);
            entry.usage.cache_creation = entry
                .usage
                .cache_creation
                .saturating_add(usage.cache_creation);
            entry.last_turn_prompt_tokens = turn_prompt_tokens;
            entry.cost_nano = entry.cost_nano.saturating_add(nano);

            let wt_key = ev
                .worktree_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&repo_str)
                .to_string();
            let wt = by_worktree.entry(wt_key).or_default();
            if detail.model.is_some() || wt.model.is_empty() {
                wt.model = resolved_model;
            }
            wt.usage.input = wt.usage.input.saturating_add(usage.input);
            wt.usage.output = wt.usage.output.saturating_add(usage.output);
            wt.usage.cache_read = wt.usage.cache_read.saturating_add(usage.cache_read);
            wt.usage.cache_creation = wt.usage.cache_creation.saturating_add(usage.cache_creation);
            wt.cost_nano = wt.cost_nano.saturating_add(nano);
            wt.responses = wt.responses.saturating_add(1);
        }
        if last_id <= after_id || (!page.more && !page.byte_capped) {
            break;
        }
        after_id = last_id;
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
                last_turn_prompt_tokens: acc.last_turn_prompt_tokens,
                cost_usd,
                cost_nano_usd: acc.cost_nano,
                tripped,
            }
        })
        .collect();
    sessions.sort_by(|a, b| {
        b.cost_nano_usd
            .cmp(&a.cost_nano_usd)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });

    let mut worktrees: Vec<WorktreeSpendRow> = by_worktree
        .into_iter()
        .map(|(worktree_path, acc)| WorktreeSpendRow {
            worktree_path,
            model: acc.model,
            input_tokens: acc.usage.input,
            output_tokens: acc.usage.output,
            cache_read_tokens: acc.usage.cache_read,
            cache_creation_tokens: acc.usage.cache_creation,
            cost_usd: nano_to_usd(acc.cost_nano),
            cost_nano_usd: acc.cost_nano,
            responses: acc.responses,
        })
        .collect();
    worktrees.sort_by(|a, b| {
        b.cost_nano_usd
            .cmp(&a.cost_nano_usd)
            .then_with(|| a.worktree_path.cmp(&b.worktree_path))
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
        today_input_tokens: today_input,
        today_output_tokens: today_output,
        today_cache_read_tokens: today_cache_read,
        today_cache_creation_tokens: today_cache_creation,
        month_input_tokens: month_input,
        month_output_tokens: month_output,
        month_cache_read_tokens: month_cache_read,
        month_cache_creation_tokens: month_cache_creation,
        total_input_tokens: month_input,
        total_output_tokens: month_output,
        total_cache_read_tokens: month_cache_read,
        total_cache_creation_tokens: month_cache_creation,
        sessions,
        worktrees,
        breakers,
        breaker_status,
    })
}

/// Aggregates all ledger `session.usage` events for `repo_path` keyed by
/// worktree path (canonicalized when possible, plus raw path) for live
/// Best-of-N candidate spend attribution.
pub fn worktree_spend_map(
    repo_path: &str,
    config_dir: Option<&Path>,
) -> BTreeMap<String, WorktreeSpendRow> {
    let Ok(resolved) = crate::engine::git_cli::validate_repo(repo_path) else {
        return BTreeMap::new();
    };
    let repo_str = resolved.to_string_lossy().into_owned();
    let (catalog, _) = load_pricing_catalog(config_dir);

    #[derive(Default)]
    struct WorktreeAccum {
        model: String,
        usage: TokenUsage,
        cost_nano: u64,
        responses: u64,
    }
    let mut by_worktree: BTreeMap<String, WorktreeAccum> = BTreeMap::new();
    let mut after_id: i64 = 0;
    for _ in 0..MAX_LEDGER_PAGES {
        let query = EventQuery {
            after: after_id,
            limit: LEDGER_PAGE_SIZE,
            descending: false,
            action: Some("session.usage".to_string()),
            ..Default::default()
        };
        let Ok(Some(page)) = query_readonly_page(&repo_str, &query, MAX_LEDGER_READ_BYTES) else {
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
            let Some(wt_raw) = ev
                .worktree_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(detail) = parse_usage_detail(ev.detail_json.as_deref()) else {
                continue;
            };
            let usage = detail.usage;
            let agent_kind = sanitize_agent_kind(ev.actor_id.as_deref().unwrap_or(&ev.actor_kind));
            let pricing = resolve_model_pricing(&catalog, detail.model.as_deref(), &agent_kind);
            let nano = compute_tiered_cost_nano_usd(&detail, pricing);
            let resolved_model = detail
                .model
                .clone()
                .unwrap_or_else(|| pricing.model_id.clone());

            let canonical_key = std::fs::canonicalize(wt_raw)
                .ok()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| wt_raw.to_string());
            let wt = by_worktree.entry(canonical_key).or_default();
            if detail.model.is_some() || wt.model.is_empty() {
                wt.model = resolved_model;
            }
            wt.usage.input = wt.usage.input.saturating_add(usage.input);
            wt.usage.output = wt.usage.output.saturating_add(usage.output);
            wt.usage.cache_read = wt.usage.cache_read.saturating_add(usage.cache_read);
            wt.usage.cache_creation = wt.usage.cache_creation.saturating_add(usage.cache_creation);
            wt.cost_nano = wt.cost_nano.saturating_add(nano);
            wt.responses = wt.responses.saturating_add(1);
        }
        if last_id <= after_id || (!page.more && !page.byte_capped) {
            break;
        }
        after_id = last_id;
    }

    by_worktree
        .into_iter()
        .map(|(worktree_path, acc)| {
            let row = WorktreeSpendRow {
                worktree_path: worktree_path.clone(),
                model: acc.model,
                input_tokens: acc.usage.input,
                output_tokens: acc.usage.output,
                cache_read_tokens: acc.usage.cache_read,
                cache_creation_tokens: acc.usage.cache_creation,
                cost_usd: nano_to_usd(acc.cost_nano),
                cost_nano_usd: acc.cost_nano,
                responses: acc.responses,
            };
            (worktree_path, row)
        })
        .collect()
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
            },
            sonnet,
        );
        assert_eq!(nano, 18_300_000_000);

        // Longest-prefix match: gpt-4o-mini-2024-07-18 matches gpt-4o-mini, NOT gpt-4o.
        let mini = resolve_model_pricing(&baseline, Some("gpt-4o-mini-2024-07-18"), "codex");
        assert_eq!(mini.model_id, "gpt-4o-mini");

        // Mavi/Manvi fallback resolves cleanly without errors.
        let mavi = resolve_model_pricing(&baseline, None, "mavi");
        assert_eq!(mavi.model_id, "gemini-2.5-pro");
        let manvi = resolve_model_pricing(&baseline, None, "manvi");
        assert_eq!(manvi.model_id, "gemini-2.5-pro");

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
    fn schema_v1_catalog_refresh_validates_and_rejects_bad_rates() {
        let dir = tempfile::tempdir().unwrap();
        let baseline = baseline_pricing_catalog();
        assert_eq!(baseline.len(), 32);
        let haiku45 = resolve_model_pricing(&baseline, Some("claude-haiku-4-5"), "claude");
        assert_eq!(haiku45.input_per_m_usd, 1.0);
        assert_eq!(haiku45.output_per_m_usd, 5.0);
        let flash = resolve_model_pricing(&baseline, Some("gemini-2.5-flash"), "manvi");
        assert_eq!(flash.cache_read_per_m_usd, 0.038);

        // Invalid schema v1 payloads fail closed and do not write the cache file.
        assert!(write_validated_pricing_catalog_in_dir(
            dir.path(),
            br#"{"schema_version": 99, "models": []}"#
        )
        .is_err());
        assert!(write_validated_pricing_catalog_in_dir(
            dir.path(),
            br#"{"schema_version": 1, "models": [{"model_id":"claude-sonnet-4-6","provider":"anthropic","rates":{"input":0,"output":15000,"cache_write":3750,"cache_read":300}}]}"#
        )
        .is_err());
        assert!(!dir.path().join(MODELS_PRICING_CACHE_FILE).exists());

        // Valid schema v1 payload writes atomically and is loaded on subsequent calls.
        let valid_v1 = serde_json::json!({
            "schema_version": 1,
            "models": [{
                "model_id": "claude-sonnet-4-6",
                "provider": "anthropic",
                "rates": {
                    "input": 2500,
                    "output": 12500,
                    "cache_write": 3125,
                    "cache_write_1h": 5000,
                    "cache_read": 250
                },
                "reasoning_in_output": true,
                "search_request": 10000000
            }]
        })
        .to_string();
        let refreshed =
            write_validated_pricing_catalog_in_dir(dir.path(), valid_v1.as_bytes()).unwrap();
        assert_eq!(refreshed.model_count, 1);
        assert_eq!(refreshed.pricing_source, "models.dev_cache");

        let (loaded, src) = load_pricing_catalog(Some(dir.path()));
        assert_eq!(src, "models.dev_cache");
        let sonnet = resolve_model_pricing(&loaded, Some("claude-sonnet-4-6"), "claude");
        assert_eq!(sonnet.input_per_m_usd, 2.5);
        assert_eq!(sonnet.effective_prices().rates.cache_write_1h, 5000);
    }

    #[test]
    fn tiered_long_prompt_1h_cache_and_worktree_summary_are_accurate() {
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
        let wt_a = format!("{repo_str}/.gitpulse/races/race-1/cand-1");
        let (today, period) = utc_today_and_period();

        // Turn 1: claude-haiku-5-5 above 100k prompt threshold (long_rates apply!) + 1h cache write.
        append(Draft {
            repo_path: repo_str.clone(),
            worktree_path: Some(wt_a.clone()),
            action: "session.usage".into(),
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some("claude".into()),
            session_id: Some("s-long".into()),
            outcome: Some(Outcome::Ok),
            detail_json: Some(
                serde_json::json!({
                    "model": "claude-haiku-5-5",
                    "service_tier": "standard",
                    "usage": {
                        "input": 70_001,
                        "output": 4_000,
                        "cache_read": 20_000,
                        "cache_creation": 10_000,
                        "cache_write_1h": 3_000,
                        "web_search_requests": 1
                    }
                })
                .to_string(),
            ),
            ..Default::default()
        })
        .unwrap();

        // Turn 2: smaller second turn in same session so last_turn_prompt_tokens reflects turn 2 (5_000), not cumulative.
        append(Draft {
            repo_path: repo_str.clone(),
            worktree_path: Some(wt_a.clone()),
            action: "session.usage".into(),
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some("claude".into()),
            session_id: Some("s-long".into()),
            outcome: Some(Outcome::Ok),
            detail_json: Some(
                serde_json::json!({
                    "model": "claude-haiku-5-5",
                    "usage": {
                        "input": 3_000,
                        "output": 500,
                        "cache_read": 2_000,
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
        // Turn 1 exact Go golden value = 63_375_500 nano-USD;
        // Turn 2 = 3000*100 + 2000*10 + 500*500 = 300_000 + 20_000 + 250_000 = 570_000 nano-USD.
        assert_eq!(summary.today_cost_nano_usd, 63_375_500 + 570_000);
        assert_eq!(summary.today_input_tokens, 73_001);
        assert_eq!(summary.month_input_tokens, 73_001);
        assert_eq!(summary.sessions.len(), 1);
        assert_eq!(summary.sessions[0].last_turn_prompt_tokens, 5_000);
        assert_eq!(summary.worktrees.len(), 1);
        assert_eq!(summary.worktrees[0].worktree_path, wt_a);
        assert_eq!(summary.worktrees[0].responses, 2);
        assert_eq!(summary.worktrees[0].model, "claude-haiku-5-5");
    }
}
