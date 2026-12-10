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

const ANTHROPIC_SEARCH_REQUEST_USD: f64 = 0.01;

fn default_true() -> bool {
    true
}

/// Token rates for one pricing tier, in USD per 1,000,000 tokens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TierRates {
    pub input_per_m_usd: f64,
    pub output_per_m_usd: f64,
    pub cache_read_per_m_usd: f64,
    pub cache_write_per_m_usd: f64,
    /// Optional 1-hour ephemeral cache-write rate ($/MTok). Defaults to `2.0 * input_per_m_usd`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_1h_per_m_usd: Option<f64>,
}

/// USD per 1,000,000 tokens for one model from the `models.dev` catalog.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelPricing {
    pub model_id: String,
    pub provider: String,
    pub input_per_m_usd: f64,
    pub output_per_m_usd: f64,
    pub cache_read_per_m_usd: f64,
    pub cache_write_per_m_usd: f64,
    /// Optional 1-hour ephemeral cache-write rate ($/MTok). Defaults to `2.0 * input_per_m_usd`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_1h_per_m_usd: Option<f64>,
    /// When set and total prompt tokens exceed this threshold, every rate switches to `long_rates`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_prompt_above: Option<u64>,
    /// Alternate token rates applied when total prompt tokens exceed `long_prompt_above`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_rates: Option<TierRates>,
    /// True when the provider's `output` token count already includes reasoning/thinking tokens.
    #[serde(default = "default_true")]
    pub reasoning_in_output: bool,
    /// USD surcharge per provider-hosted web search request (e.g. $0.01 = $10 per 1,000 searches).
    #[serde(default)]
    pub search_request_usd: f64,
}

fn anthropic_flat(
    model_id: &str,
    input_per_m_usd: f64,
    output_per_m_usd: f64,
    cache_read_per_m_usd: f64,
) -> ModelPricing {
    ModelPricing {
        model_id: model_id.into(),
        provider: "anthropic".into(),
        input_per_m_usd,
        output_per_m_usd,
        cache_read_per_m_usd,
        cache_write_per_m_usd: input_per_m_usd * 1.25,
        cache_write_1h_per_m_usd: Some(input_per_m_usd * 2.0),
        long_prompt_above: None,
        long_rates: None,
        reasoning_in_output: true,
        search_request_usd: ANTHROPIC_SEARCH_REQUEST_USD,
    }
}

fn standard_model(
    model_id: &str,
    provider: &str,
    input_per_m_usd: f64,
    output_per_m_usd: f64,
    cache_read_per_m_usd: f64,
    cache_write_per_m_usd: f64,
) -> ModelPricing {
    ModelPricing {
        model_id: model_id.into(),
        provider: provider.into(),
        input_per_m_usd,
        output_per_m_usd,
        cache_read_per_m_usd,
        cache_write_per_m_usd,
        cache_write_1h_per_m_usd: None,
        long_prompt_above: None,
        long_rates: None,
        reasoning_in_output: true,
        search_request_usd: 0.0,
    }
}

/// Embedded baseline `models.dev` pricing catalog (Claude / OpenAI / Gemini / Mavi).
pub fn baseline_pricing_catalog() -> Vec<ModelPricing> {
    vec![
        // Anthropic Claude (synced with Manvi anthropic/capability.go + legacy Claude 3.x/4.x)
        anthropic_flat("claude-fable-5-1", 10.0, 50.0, 0.25),
        anthropic_flat("claude-fable-5", 10.0, 50.0, 1.0),
        anthropic_flat("claude-opus-5-5", 4.0, 20.0, 0.2),
        anthropic_flat("claude-opus-5", 5.0, 25.0, 0.5),
        anthropic_flat("claude-opus-4-8", 5.0, 25.0, 0.5),
        anthropic_flat("claude-sonnet-5-5", 2.0, 10.0, 0.1),
        anthropic_flat("claude-sonnet-5", 2.0, 10.0, 0.2),
        ModelPricing {
            model_id: "claude-haiku-5-5".into(),
            provider: "anthropic".into(),
            input_per_m_usd: 0.1,
            output_per_m_usd: 0.5,
            cache_read_per_m_usd: 0.01,
            cache_write_per_m_usd: 0.125,
            cache_write_1h_per_m_usd: Some(0.2),
            long_prompt_above: Some(100_000),
            long_rates: Some(TierRates {
                input_per_m_usd: 0.5,
                output_per_m_usd: 2.5,
                cache_read_per_m_usd: 0.05,
                cache_write_per_m_usd: 0.625,
                cache_write_1h_per_m_usd: Some(1.0),
            }),
            reasoning_in_output: true,
            search_request_usd: ANTHROPIC_SEARCH_REQUEST_USD,
        },
        anthropic_flat("claude-haiku-4-5", 1.0, 5.0, 0.1),
        anthropic_flat("claude-opus-4-6", 15.0, 75.0, 1.5),
        anthropic_flat("claude-opus-4", 15.0, 75.0, 1.5),
        anthropic_flat("claude-sonnet-4-6", 3.0, 15.0, 0.3),
        anthropic_flat("claude-sonnet-4", 3.0, 15.0, 0.3),
        anthropic_flat("claude-3-7-sonnet", 3.0, 15.0, 0.3),
        anthropic_flat("claude-3-5-sonnet", 3.0, 15.0, 0.3),
        anthropic_flat("claude-3-5-haiku", 0.8, 4.0, 0.08),
        // OpenAI / Codex
        standard_model("gpt-5", "openai", 2.0, 8.0, 0.5, 2.0),
        standard_model("gpt-4.1", "openai", 2.0, 8.0, 0.5, 2.0),
        standard_model("gpt-4.1-mini", "openai", 0.4, 1.6, 0.1, 0.4),
        standard_model("gpt-4o", "openai", 2.5, 10.0, 1.25, 2.5),
        standard_model("gpt-4o-mini", "openai", 0.15, 0.6, 0.075, 0.15),
        standard_model("o3", "openai", 2.0, 8.0, 0.5, 2.0),
        standard_model("o4-mini", "openai", 1.1, 4.4, 0.275, 1.1),
        standard_model("codex-mini", "openai", 1.5, 6.0, 0.375, 1.5),
        // Google Gemini
        standard_model("gemini-2.5-pro", "google", 1.25, 10.0, 0.31, 1.25),
        standard_model("gemini-2.5-flash", "google", 0.15, 0.6, 0.0375, 0.15),
    ]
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
            let long_ok = m.long_rates.as_ref().is_none_or(|lr| {
                lr.input_per_m_usd.is_finite()
                    && lr.input_per_m_usd >= 0.0
                    && lr.output_per_m_usd.is_finite()
                    && lr.output_per_m_usd >= 0.0
                    && lr.cache_read_per_m_usd.is_finite()
                    && lr.cache_read_per_m_usd >= 0.0
                    && lr.cache_write_per_m_usd.is_finite()
                    && lr.cache_write_per_m_usd >= 0.0
                    && lr
                        .cache_write_1h_per_m_usd
                        .is_none_or(|v| v.is_finite() && v >= 0.0)
            });
            !m.model_id.trim().is_empty()
                && m.input_per_m_usd.is_finite()
                && m.input_per_m_usd >= min_rate
                && m.output_per_m_usd.is_finite()
                && m.output_per_m_usd >= min_rate
                && m.cache_read_per_m_usd.is_finite()
                && m.cache_read_per_m_usd >= 0.0
                && m.cache_write_per_m_usd.is_finite()
                && m.cache_write_per_m_usd >= 0.0
                && m.cache_write_1h_per_m_usd
                    .is_none_or(|v| v.is_finite() && v >= 0.0)
                && m.search_request_usd.is_finite()
                && m.search_request_usd >= 0.0
                && long_ok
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
    } else if kind_lower.contains("gemini") {
        "gemini-2.5-pro"
    } else {
        // Claude, Mavi, Manvi, and unknown agent kinds default to Claude Sonnet.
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
    #[serde(default)]
    pub cache_creation_1h: u64,
    #[serde(default)]
    pub cache_creation_5m: u64,
    #[serde(default)]
    pub reasoning: u64,
    #[serde(default)]
    pub web_search_requests: u64,
}

/// Computes exact cost in nanodollars (`USD * 1e9`) from token usage and `models.dev` pricing,
/// supporting 1-hour cache-write rates, long-prompt tiered rates, reasoning token inclusion rules,
/// and provider-hosted web search surcharges.
pub fn compute_cost_nano_usd(usage: TokenUsage, pricing: &ModelPricing) -> u64 {
    let total_prompt = usage
        .input
        .saturating_add(usage.cache_read)
        .saturating_add(usage.cache_creation);
    let use_long_tier = pricing
        .long_prompt_above
        .is_some_and(|threshold| total_prompt > threshold);
    let (input_rate, output_rate, cache_read_rate, cache_write_5m_rate, cache_write_1h_rate) =
        match (use_long_tier, &pricing.long_rates) {
            (true, Some(long)) => (
                long.input_per_m_usd,
                long.output_per_m_usd,
                long.cache_read_per_m_usd,
                long.cache_write_per_m_usd,
                long.cache_write_1h_per_m_usd
                    .unwrap_or(2.0 * long.input_per_m_usd),
            ),
            _ => (
                pricing.input_per_m_usd,
                pricing.output_per_m_usd,
                pricing.cache_read_per_m_usd,
                pricing.cache_write_per_m_usd,
                pricing
                    .cache_write_1h_per_m_usd
                    .unwrap_or(2.0 * pricing.input_per_m_usd),
            ),
        };
    let write_1h = usage.cache_creation_1h;
    let write_5m = if usage.cache_creation >= write_1h {
        usage.cache_creation - write_1h
    } else {
        usage.cache_creation_5m
    };
    let billable_output = if pricing.reasoning_in_output {
        usage.output
    } else {
        usage.output.saturating_add(usage.reasoning)
    };
    let usd = (usage.input as f64 / 1_000_000.0) * input_rate
        + (billable_output as f64 / 1_000_000.0) * output_rate
        + (usage.cache_read as f64 / 1_000_000.0) * cache_read_rate
        + (write_5m as f64 / 1_000_000.0) * cache_write_5m_rate
        + (write_1h as f64 / 1_000_000.0) * cache_write_1h_rate
        + (usage.web_search_requests as f64) * pricing.search_request_usd;
    if !usd.is_finite() || usd <= 0.0 {
        return 0;
    }
    (usd * NANO_PER_USD).round().clamp(0.0, u64::MAX as f64) as u64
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
    message_ids: Vec<String>,
}

fn parse_usage_detail(detail_json: Option<&str>) -> Option<ParsedUsageDetail> {
    let raw = detail_json?;
    let val: serde_json::Value = serde_json::from_str(raw).ok()?;
    let u = val.get("usage");
    let usage = TokenUsage {
        input: u
            .and_then(|u| u.get("input"))
            .map(json_token_u64)
            .unwrap_or(0),
        output: u
            .and_then(|u| u.get("output"))
            .map(json_token_u64)
            .unwrap_or(0),
        cache_read: u
            .and_then(|u| u.get("cache_read"))
            .map(json_token_u64)
            .unwrap_or(0),
        cache_creation: u
            .and_then(|u| u.get("cache_creation"))
            .map(json_token_u64)
            .unwrap_or(0),
        cache_creation_1h: u
            .and_then(|u| u.get("cache_creation_1h"))
            .or_else(|| val.get("cache_creation_1h"))
            .map(json_token_u64)
            .unwrap_or(0),
        cache_creation_5m: u
            .and_then(|u| u.get("cache_creation_5m"))
            .or_else(|| val.get("cache_creation_5m"))
            .map(json_token_u64)
            .unwrap_or(0),
        reasoning: u
            .and_then(|u| u.get("reasoning"))
            .or_else(|| val.get("reasoning"))
            .map(json_token_u64)
            .unwrap_or(0),
        web_search_requests: u
            .and_then(|u| u.get("web_search_requests"))
            .or_else(|| val.get("web_search_requests"))
            .map(json_token_u64)
            .unwrap_or(0),
    };
    let cost_nano_usd = val
        .get("cost_nano_usd")
        .map(json_token_u64)
        .filter(|&c| c > 0);
    let has_tokens = usage.input > 0
        || usage.output > 0
        || usage.cache_read > 0
        || usage.cache_creation > 0
        || usage.cache_creation_1h > 0
        || usage.cache_creation_5m > 0
        || usage.reasoning > 0
        || usage.web_search_requests > 0;
    if !has_tokens && cost_nano_usd.is_none() {
        return None;
    }
    let model = val
        .get("model")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut message_ids = Vec::new();
    if let Some(id) = val
        .get("message_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        message_ids.push(id.to_string());
    }
    if let Some(arr) = val.get("message_ids").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(id) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                if !message_ids.iter().any(|existing| existing == id) {
                    message_ids.push(id.to_string());
                }
            }
        }
    }
    Some(ParsedUsageDetail {
        usage,
        model,
        cost_nano_usd,
        message_ids,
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
    let mut total_input: u64 = 0;
    let mut total_output: u64 = 0;
    let mut total_cache_read: u64 = 0;
    let mut total_cache_creation: u64 = 0;

    #[derive(Default)]
    struct SessionAccum {
        agent_kind: String,
        model: String,
        usage: TokenUsage,
        cost_nano: u64,
    }
    let mut by_session: BTreeMap<String, SessionAccum> = BTreeMap::new();

    struct LedgerUsageRow {
        session_id: String,
        agent_kind: String,
        is_today: bool,
        detail: ParsedUsageDetail,
    }
    let mut rows: Vec<LedgerUsageRow> = Vec::new();
    let mut authoritative_keys: HashSet<(String, String)> = HashSet::new();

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
            let agent_kind = sanitize_agent_kind(ev.actor_id.as_deref().unwrap_or(&ev.actor_kind));
            let sid = ev
                .session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("unknown")
                .to_string();
            if detail.cost_nano_usd.is_some() {
                for mid in &detail.message_ids {
                    authoritative_keys.insert((sid.clone(), mid.clone()));
                }
            }
            rows.push(LedgerUsageRow {
                session_id: sid,
                agent_kind,
                is_today: ev.ts_utc.starts_with(today_prefix),
                detail,
            });
        }
        if last_id <= after_id || (!page.more && !page.byte_capped) {
            break;
        }
        after_id = last_id;
    }

    let mut seen_authoritative: HashSet<(String, String)> = HashSet::new();
    for row in rows {
        if row.detail.cost_nano_usd.is_some() {
            if !row.detail.message_ids.is_empty()
                && row
                    .detail
                    .message_ids
                    .iter()
                    .all(|mid| seen_authoritative.contains(&(row.session_id.clone(), mid.clone())))
            {
                continue;
            }
            for mid in &row.detail.message_ids {
                seen_authoritative.insert((row.session_id.clone(), mid.clone()));
            }
        } else if row
            .detail
            .message_ids
            .iter()
            .any(|mid| authoritative_keys.contains(&(row.session_id.clone(), mid.clone())))
        {
            // Already accounted for by an authoritative Mavi/provider cost row for this session & message.
            continue;
        }

        let pricing = resolve_model_pricing(&catalog, row.detail.model.as_deref(), &row.agent_kind);
        let nano = row
            .detail
            .cost_nano_usd
            .unwrap_or_else(|| compute_cost_nano_usd(row.detail.usage, pricing));

        month_nano = month_nano.saturating_add(nano);
        if row.is_today {
            today_nano = today_nano.saturating_add(nano);
        }
        total_input = total_input.saturating_add(row.detail.usage.input);
        total_output = total_output.saturating_add(row.detail.usage.output);
        total_cache_read = total_cache_read.saturating_add(row.detail.usage.cache_read);
        total_cache_creation = total_cache_creation.saturating_add(row.detail.usage.cache_creation);

        let entry = by_session.entry(row.session_id).or_default();
        if entry.agent_kind.is_empty() {
            entry.agent_kind = row.agent_kind;
        }
        if entry.model.is_empty() {
            entry.model = row.detail.model.unwrap_or_else(|| pricing.model_id.clone());
        }
        entry.usage.input = entry.usage.input.saturating_add(row.detail.usage.input);
        entry.usage.output = entry.usage.output.saturating_add(row.detail.usage.output);
        entry.usage.cache_read = entry
            .usage
            .cache_read
            .saturating_add(row.detail.usage.cache_read);
        entry.usage.cache_creation = entry
            .usage
            .cache_creation
            .saturating_add(row.detail.usage.cache_creation);
        entry.cost_nano = entry.cost_nano.saturating_add(nano);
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
                ..TokenUsage::default()
            },
            sonnet,
        );
        assert_eq!(nano, 18_300_000_000);

        // Longest-prefix match: gpt-4o-mini-2024-07-18 matches gpt-4o-mini, NOT gpt-4o.
        let mini = resolve_model_pricing(&baseline, Some("gpt-4o-mini-2024-07-18"), "codex");
        assert_eq!(mini.model_id, "gpt-4o-mini");

        // Mavi/Manvi fallback resolves to Claude Sonnet rather than Gemini.
        let mavi = resolve_model_pricing(&baseline, None, "mavi");
        assert_eq!(mavi.model_id, "claude-sonnet-4-6");
        let manvi = resolve_model_pricing(&baseline, None, "manvi");
        assert_eq!(manvi.model_id, "claude-sonnet-4-6");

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
    fn deny_interrupt_fixture_matches_actual_opus_5_5_bill_with_1h_cache_writes() {
        let fixture_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("src/lib/mavi/__fixtures__/deny-interrupt.jsonl");
        let raw = std::fs::read_to_string(&fixture_path)
            .expect("deny-interrupt.jsonl fixture must exist");
        let line_158 = raw
            .lines()
            .nth(157)
            .expect("fixture must have at least 158 lines");
        let val: serde_json::Value = serde_json::from_str(line_158).unwrap();
        let model_usage = &val["modelUsage"]["claude-opus-5-5"];
        let expected_cost_usd = model_usage["costUSD"].as_f64().unwrap();

        let catalog = baseline_pricing_catalog();
        let pricing = resolve_model_pricing(&catalog, Some("claude-opus-5-5"), "claude");
        assert_eq!(pricing.model_id, "claude-opus-5-5");

        let usage = TokenUsage {
            input: model_usage["inputTokens"].as_u64().unwrap(),
            output: model_usage["outputTokens"].as_u64().unwrap(),
            cache_read: model_usage["cacheReadInputTokens"].as_u64().unwrap(),
            cache_creation: model_usage["cacheCreationInputTokens"].as_u64().unwrap(),
            cache_creation_1h: model_usage["cacheCreationEphemeral1hInputTokens"]
                .as_u64()
                .unwrap(),
            cache_creation_5m: model_usage["cacheCreationEphemeral5mInputTokens"]
                .as_u64()
                .unwrap(),
            web_search_requests: model_usage["webSearchRequests"].as_u64().unwrap(),
            reasoning: 0,
        };
        let computed_nano = compute_cost_nano_usd(usage, pricing);
        let computed_usd = nano_to_usd(computed_nano);
        assert_eq!(computed_nano, 235_026_800);
        assert!(
            (computed_usd - expected_cost_usd).abs() / expected_cost_usd < 0.001,
            "computed {computed_usd} vs expected {expected_cost_usd}"
        );
    }

    #[test]
    fn all_manvi_anthropic_models_resolve_and_tiered_pricing_and_search_surcharges_work() {
        let catalog = baseline_pricing_catalog();
        let expected_models = [
            ("claude-fable-5-1", 10.0, 50.0, 0.25),
            ("claude-fable-5", 10.0, 50.0, 1.0),
            ("claude-opus-5-5", 4.0, 20.0, 0.2),
            ("claude-opus-5", 5.0, 25.0, 0.5),
            ("claude-opus-4-8", 5.0, 25.0, 0.5),
            ("claude-sonnet-5-5", 2.0, 10.0, 0.1),
            ("claude-sonnet-5", 2.0, 10.0, 0.2),
            ("claude-haiku-5-5", 0.1, 0.5, 0.01),
            ("claude-haiku-4-5", 1.0, 5.0, 0.1),
        ];
        for (id, inp, out, cr) in expected_models {
            let p = resolve_model_pricing(&catalog, Some(id), "claude");
            assert_eq!(p.model_id, id, "model {id} must match exact catalog entry");
            assert_eq!(p.input_per_m_usd, inp);
            assert_eq!(p.output_per_m_usd, out);
            assert_eq!(p.cache_read_per_m_usd, cr);
            assert_eq!(p.search_request_usd, 0.01);
        }

        // Haiku 5.5 tier switching: <= 100,000 prompt tokens uses base rates ($0.10/$0.50);
        // > 100,000 prompt tokens switches every rate to long tier ($0.50/$2.50).
        let haiku55 = resolve_model_pricing(&catalog, Some("claude-haiku-5-5"), "claude");
        let short_nano = compute_cost_nano_usd(
            TokenUsage {
                input: 100_000,
                output: 10_000,
                ..TokenUsage::default()
            },
            haiku55,
        );
        // 0.1M * $0.10 + 0.01M * $0.50 = $0.01 + $0.005 = $0.015
        assert_eq!(short_nano, 15_000_000);

        let long_nano = compute_cost_nano_usd(
            TokenUsage {
                input: 100_001,
                output: 10_000,
                ..TokenUsage::default()
            },
            haiku55,
        );
        // 100,001 * 500 + 10,000 * 2,500 = 50,000,500 + 25,000,000 = 75,000,500 nano-USD
        assert_eq!(long_nano, 75_000_500);

        // Web search surcharge: $10 / 1,000 searches = $0.01 per search = 10,000,000 nano-USD.
        let search_nano = compute_cost_nano_usd(
            TokenUsage {
                web_search_requests: 3,
                ..TokenUsage::default()
            },
            haiku55,
        );
        assert_eq!(search_nano, 30_000_000);

        // Haiku 4.5 updated to $1.00 / $5.00 per MTok.
        let haiku45 = resolve_model_pricing(&catalog, Some("claude-haiku-4-5"), "claude");
        let haiku45_nano = compute_cost_nano_usd(
            TokenUsage {
                input: 1_000_000,
                output: 1_000_000,
                ..TokenUsage::default()
            },
            haiku45,
        );
        assert_eq!(haiku45_nano, 6_000_000_000);

        // reasoning_in_output = false bills reasoning tokens on top of output tokens.
        let mut separate_reasoning = haiku45.clone();
        separate_reasoning.reasoning_in_output = false;
        let reasoning_nano = compute_cost_nano_usd(
            TokenUsage {
                output: 1_000,
                reasoning: 2_000,
                ..TokenUsage::default()
            },
            &separate_reasoning,
        );
        // (1,000 + 2,000) * $5/MTok = 15,000,000 nano-USD
        assert_eq!(reasoning_nano, 15_000_000);

        // Legacy pricing cache entry without tiered fields defaults 1h cache write to 2x input.
        let legacy: ModelPricing = serde_json::from_value(serde_json::json!({
            "model_id": "custom-legacy",
            "provider": "anthropic",
            "input_per_m_usd": 4.0,
            "output_per_m_usd": 20.0,
            "cache_read_per_m_usd": 0.4,
            "cache_write_per_m_usd": 5.0
        }))
        .unwrap();
        assert_eq!(legacy.long_prompt_above, None);
        assert_eq!(legacy.cache_write_1h_per_m_usd, None);
        let legacy_1h = compute_cost_nano_usd(
            TokenUsage {
                cache_creation: 1_000_000,
                cache_creation_1h: 1_000_000,
                ..TokenUsage::default()
            },
            &legacy,
        );
        assert_eq!(legacy_1h, 8_000_000_000);
    }

    #[test]
    fn spend_summary_prefers_authoritative_cost_and_deduplicates_transcript_rows() {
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

        // Transcript row arrives first (no authoritative cost_nano_usd).
        append(Draft {
            repo_path: repo_str.clone(),
            action: "session.usage".into(),
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some("claude".into()),
            session_id: Some("conv-1".into()),
            outcome: Some(Outcome::Ok),
            detail_json: Some(
                serde_json::json!({
                    "source": "transcript",
                    "model": "claude-opus-5-5",
                    "message_id": "msg_dup",
                    "usage": {
                        "input": 8,
                        "output": 706,
                        "cache_read": 134_014,
                        "cache_creation": 24_259,
                        "cache_creation_1h": 24_259
                    }
                })
                .to_string(),
            ),
            ..Default::default()
        })
        .unwrap();

        // Authoritative Mavi row for the same (session_id, message_id) arrives after.
        append(Draft {
            repo_path: repo_str.clone(),
            action: "session.usage".into(),
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some("mavi".into()),
            session_id: Some("conv-1".into()),
            outcome: Some(Outcome::Ok),
            detail_json: Some(
                serde_json::json!({
                    "source": "mavi",
                    "model": "claude-opus-5-5",
                    "message_id": "msg_dup",
                    "message_ids": ["msg_dup"],
                    "cost_nano_usd": 235_026_800u64,
                    "usage": {
                        "input": 8,
                        "output": 706,
                        "cache_read": 134_014,
                        "cache_creation": 24_259,
                        "cache_creation_1h": 24_259
                    }
                })
                .to_string(),
            ),
            ..Default::default()
        })
        .unwrap();

        let summary =
            spend_summary_in_dir(&repo_str, Some(dir.path()), Some(&today), Some(&period)).unwrap();
        assert_eq!(summary.today_cost_nano_usd, 235_026_800);
        assert_eq!(summary.sessions.len(), 1);
        assert_eq!(summary.sessions[0].cost_nano_usd, 235_026_800);
        assert_eq!(summary.sessions[0].model, "claude-opus-5-5");
    }
}
