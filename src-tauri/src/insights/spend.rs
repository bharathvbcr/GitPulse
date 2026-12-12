//! Solo AI Spend (`models.dev` pricing catalog) and Solo Runaway Circuit Breakers.
//!
//! Privacy & edition invariants (Waylode Primary):
//! - Pricing lookup, USD cost computation from ingested `session.usage` ledger
//!   events, and solo daily/session USD runaway circuit breakers run 100% locally
//!   and sign-in-free (`requires_sign_in: false`, `paywalled: false`, zero network).

use crate::ipc_error::CommandError;
use crate::ledger::{query_readonly_page, EventQuery};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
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
pub const PRICING_CATALOG_SCHEMA_VERSION: u32 = 1;
const MAX_RATE_NANO_USD: u64 = 1_000_000;
const MAX_TOKENS: u64 = 10_000_000;
const MAX_SEARCH_REQUEST_NANO_USD: u64 = 1_000_000_000;
const MAX_SEARCHES: u64 = 1_000;

const MANVI_PRICING_CATALOG_JSON: &str = include_str!("pricing-catalog.v1.json");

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

/// One price tier in integer nano-USD per token ($1 per million tokens = 1,000 nano-USD/token).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PricingRates {
    pub input: u64,
    pub output: u64,
    pub cache_write: u64,
    pub cache_read: u64,
}

impl PricingRates {
    fn validate(&self, require_positive: bool) -> Result<(), String> {
        let min_val = if require_positive { 1 } else { 0 };
        for (name, v) in [
            ("input", self.input),
            ("output", self.output),
            ("cache_write", self.cache_write),
            ("cache_read", self.cache_read),
        ] {
            if v < min_val || v > MAX_RATE_NANO_USD {
                return Err(format!(
                    "pricing rate {name}={v} nano-USD/token outside [{min_val}, {MAX_RATE_NANO_USD}]"
                ));
            }
        }
        Ok(())
    }
}

/// Integer nano-USD pricing table for one model, aligned with Manvi's `budget.Prices`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelPricing {
    pub model_id: String,
    pub provider: String,
    #[serde(flatten)]
    pub rates: PricingRates,
    #[serde(default)]
    pub long_prompt_above: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_rates: Option<PricingRates>,
    #[serde(default)]
    pub reasoning_in_output: bool,
    #[serde(default)]
    pub search_request: u64,
    #[serde(default)]
    pub input_includes_cached: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
}

impl ModelPricing {
    fn validate(&self, is_known_baseline: bool) -> Result<(), String> {
        if self.model_id.trim().is_empty() {
            return Err("pricing entry missing model_id".to_string());
        }
        if self.provider.trim().is_empty() {
            return Err(format!("pricing entry {} missing provider", self.model_id));
        }
        if is_known_baseline {
            self.rates.validate(true)?;
        } else if self.rates.input == 0
            || self.rates.output == 0
            || self.rates.input > MAX_RATE_NANO_USD
            || self.rates.output > MAX_RATE_NANO_USD
            || self.rates.cache_write > MAX_RATE_NANO_USD
            || self.rates.cache_read > MAX_RATE_NANO_USD
        {
            return Err(format!("pricing rates out of range for {}", self.model_id));
        }
        if self.search_request > MAX_SEARCH_REQUEST_NANO_USD {
            return Err(format!(
                "search_request {} outside [0, {MAX_SEARCH_REQUEST_NANO_USD}]",
                self.search_request
            ));
        }
        if self.long_prompt_above > 0 {
            let Some(lr) = self.long_rates else {
                return Err(format!(
                    "long_prompt_above set without long_rates for {}",
                    self.model_id
                ));
            };
            lr.validate(true)?;
        }
        Ok(())
    }

    fn tier(&self, prompt_tokens: u64) -> Result<PricingRates, String> {
        if self.long_prompt_above > 0 && prompt_tokens > self.long_prompt_above {
            self.long_rates
                .ok_or_else(|| format!("missing long_rates for {}", self.model_id))
        } else {
            Ok(self.rates)
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmbeddedPricingCatalog {
    schema_version: u32,
    catalog_version: String,
    source: String,
    checksum_sha256: String,
    models: Vec<ModelPricing>,
}

fn embedded_manvi_catalog() -> EmbeddedPricingCatalog {
    let parsed: EmbeddedPricingCatalog = serde_json::from_str(MANVI_PRICING_CATALOG_JSON)
        .expect("embedded Manvi pricing-catalog.v1.json must be valid");
    assert_eq!(
        parsed.schema_version, PRICING_CATALOG_SCHEMA_VERSION,
        "embedded pricing catalog schema_version mismatch"
    );
    parsed
}

fn supplementary_pricing_models() -> Vec<ModelPricing> {
    let flat = |model_id: &str,
                provider: &str,
                input: u64,
                output: u64,
                cache_read: u64,
                cache_write: u64,
                reasoning_in_output: bool| ModelPricing {
        model_id: model_id.into(),
        provider: provider.into(),
        rates: PricingRates {
            input,
            output,
            cache_write,
            cache_read,
        },
        long_prompt_above: 0,
        long_rates: None,
        reasoning_in_output,
        search_request: 0,
        input_includes_cached: false,
        aliases: Vec::new(),
    };
    vec![
        // Legacy Anthropic Claude models (not in Manvi's active capability table)
        flat(
            "claude-opus-4-6",
            "anthropic",
            15_000,
            75_000,
            1_500,
            18_750,
            true,
        ),
        flat(
            "claude-opus-4",
            "anthropic",
            15_000,
            75_000,
            1_500,
            18_750,
            true,
        ),
        flat(
            "claude-sonnet-4-6",
            "anthropic",
            3_000,
            15_000,
            300,
            3_750,
            true,
        ),
        flat(
            "claude-sonnet-4",
            "anthropic",
            3_000,
            15_000,
            300,
            3_750,
            true,
        ),
        flat(
            "claude-3-7-sonnet",
            "anthropic",
            3_000,
            15_000,
            300,
            3_750,
            true,
        ),
        flat(
            "claude-3-5-sonnet",
            "anthropic",
            3_000,
            15_000,
            300,
            3_750,
            true,
        ),
        flat("claude-3-5-haiku", "anthropic", 800, 4_000, 80, 1_000, true),
        // OpenAI / Codex
        flat("gpt-5", "openai", 2_000, 8_000, 500, 2_000, true),
        flat("gpt-4.1", "openai", 2_000, 8_000, 500, 2_000, true),
        flat("gpt-4.1-mini", "openai", 400, 1_600, 100, 400, true),
        flat("gpt-4o", "openai", 2_500, 10_000, 1_250, 2_500, true),
        flat("gpt-4o-mini", "openai", 150, 600, 75, 150, true),
        flat("o3", "openai", 2_000, 8_000, 500, 2_000, true),
        flat("o4-mini", "openai", 1_100, 4_400, 275, 1_100, true),
        flat("codex-mini", "openai", 1_500, 6_000, 375, 1_500, true),
        // Google Gemini
        flat("gemini-2.5-pro", "google", 1_250, 10_000, 310, 1_250, true),
        flat("gemini-2.5-flash", "google", 150, 600, 38, 150, true),
    ]
}

/// Embedded baseline pricing catalog combining Manvi's canonical versioned
/// contract with supplementary non-Manvi models in exact integer nano-USD rates.
pub fn baseline_pricing_catalog() -> Vec<ModelPricing> {
    let mut catalog = embedded_manvi_catalog().models;
    for extra in supplementary_pricing_models() {
        if !catalog
            .iter()
            .any(|m| m.model_id.eq_ignore_ascii_case(&extra.model_id))
        {
            catalog.push(extra);
        }
    }
    catalog
}

/// Returns the embedded canonical pricing catalog version string.
pub fn baseline_pricing_catalog_version() -> String {
    embedded_manvi_catalog().catalog_version
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CachedPricingFile {
    schema_version: u32,
    catalog_version: String,
    models: Vec<ModelPricing>,
}

/// Loads the embedded pricing catalog merged with any valid local override cache
/// (`models-pricing-cache.json`) after strict schema and version validation.
pub fn load_pricing_catalog_with_version(
    config_dir: Option<&Path>,
) -> (Vec<ModelPricing>, String, String) {
    let embedded = embedded_manvi_catalog();
    let base_version = embedded.catalog_version;
    let mut catalog = embedded.models;
    for extra in supplementary_pricing_models() {
        if !catalog
            .iter()
            .any(|m| m.model_id.eq_ignore_ascii_case(&extra.model_id))
        {
            catalog.push(extra);
        }
    }
    let Some(dir) = config_dir else {
        return (catalog, "models.dev_baseline".to_string(), base_version);
    };
    let path = dir.join(MODELS_PRICING_CACHE_FILE);
    let Ok(meta) = std::fs::symlink_metadata(&path) else {
        return (catalog, "models.dev_baseline".to_string(), base_version);
    };
    if !meta.is_file() || meta.len() > MAX_PRICING_CACHE_BYTES {
        return (catalog, "models.dev_baseline".to_string(), base_version);
    }
    let Ok(file) = std::fs::File::open(&path) else {
        return (catalog, "models.dev_baseline".to_string(), base_version);
    };
    let mut buf = Vec::new();
    if file
        .take(MAX_PRICING_CACHE_BYTES + 1)
        .read_to_end(&mut buf)
        .is_err()
        || buf.len() as u64 > MAX_PRICING_CACHE_BYTES
    {
        return (catalog, "models.dev_baseline".to_string(), base_version);
    }
    let Ok(parsed) = serde_json::from_slice::<CachedPricingFile>(&buf) else {
        return (catalog, "models.dev_baseline".to_string(), base_version);
    };
    if parsed.schema_version != PRICING_CATALOG_SCHEMA_VERSION
        || parsed.catalog_version.trim().is_empty()
        || parsed.models.is_empty()
    {
        return (catalog, "models.dev_baseline".to_string(), base_version);
    }
    let mut validated = Vec::with_capacity(parsed.models.len());
    for mut m in parsed.models {
        m.model_id = m.model_id.trim().to_ascii_lowercase();
        m.provider = m.provider.trim().to_ascii_lowercase();
        let is_known_baseline = catalog
            .iter()
            .any(|b| b.model_id.eq_ignore_ascii_case(&m.model_id));
        if m.validate(is_known_baseline).is_err() {
            return (catalog, "models.dev_baseline".to_string(), base_version);
        }
        validated.push(m);
    }
    for custom in validated {
        if let Some(slot) = catalog
            .iter_mut()
            .find(|m| m.model_id.eq_ignore_ascii_case(&custom.model_id))
        {
            *slot = custom;
        } else {
            catalog.push(custom);
        }
    }
    (
        catalog,
        "models.dev_cache".to_string(),
        parsed.catalog_version.trim().to_string(),
    )
}

/// Loads the embedded pricing catalog merged with any valid local override cache.
pub fn load_pricing_catalog(config_dir: Option<&Path>) -> (Vec<ModelPricing>, String) {
    let (catalog, source, _version) = load_pricing_catalog_with_version(config_dir);
    (catalog, source)
}

fn strip_dated_snapshot_suffix(model: &str) -> Option<&str> {
    if model.len() > 11 {
        let split = model.len() - 11;
        let suffix = &model.as_bytes()[split..];
        if suffix[0] == b'-'
            && suffix[1..5].iter().all(u8::is_ascii_digit)
            && suffix[5] == b'-'
            && suffix[6..8].iter().all(u8::is_ascii_digit)
            && suffix[8] == b'-'
            && suffix[9..11].iter().all(u8::is_ascii_digit)
        {
            return Some(&model[..split]);
        }
    }
    if model.len() > 9 {
        let split = model.len() - 9;
        let suffix = &model.as_bytes()[split..];
        if suffix[0] == b'-' && suffix[1..9].iter().all(u8::is_ascii_digit) {
            return Some(&model[..split]);
        }
    }
    None
}

fn normalize_model_candidate(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    for prefix in ["anthropic/", "openai/", "google/"] {
        if let Some(stripped) = lower.strip_prefix(prefix) {
            return stripped.to_string();
        }
    }
    lower
}

/// Resolves pricing using exact and normalized alias matching only.
/// Never falls back by substring or `agent_kind`; returns `None` (`unpriced`)
/// when the model is missing or unknown.
pub fn resolve_model_pricing<'a>(
    catalog: &'a [ModelPricing],
    model: Option<&str>,
    _agent_kind: &str,
) -> Option<&'a ModelPricing> {
    let raw = model.map(str::trim).filter(|s| !s.is_empty())?;
    let normalized = normalize_model_candidate(raw);
    let find_exact = |candidate: &str| {
        catalog.iter().find(|m| {
            m.model_id.eq_ignore_ascii_case(candidate)
                || m.aliases.iter().any(|a| a.eq_ignore_ascii_case(candidate))
        })
    };
    if let Some(exact) = find_exact(&normalized) {
        return Some(exact);
    }
    if let Some(base) = strip_dated_snapshot_suffix(&normalized) {
        if let Some(aliased) = find_exact(base) {
            return Some(aliased);
        }
    }
    None
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_creation: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
    #[serde(default)]
    pub web_search_requests: u64,
    #[serde(default)]
    pub input_includes_cached: Option<bool>,
}

/// Computes exact integer nano-USD cost (`USD * 1e9`), ported directly from
/// Manvi's `budget.Prices.Charge`. Rejects negative uncached token remainders
/// and out-of-range token/search counts with `Err`.
pub fn compute_cost_nano_usd(usage: TokenUsage, pricing: &ModelPricing) -> Result<u64, String> {
    pricing.validate(false)?;
    if usage.output > MAX_TOKENS
        || usage.reasoning_tokens > MAX_TOKENS
        || usage.web_search_requests > MAX_SEARCHES
    {
        return Err(format!("usage out of bounds: {usage:?}"));
    }
    let includes_cached = usage
        .input_includes_cached
        .unwrap_or(pricing.input_includes_cached);
    let (uncached, prompt_tokens) = if includes_cached {
        if usage.input == 0 || usage.input > MAX_TOKENS {
            return Err(format!(
                "input tokens {} outside (0, {MAX_TOKENS}]",
                usage.input
            ));
        }
        let cached = usage
            .cache_read
            .checked_add(usage.cache_creation)
            .ok_or_else(|| "cached token sum overflow".to_string())?;
        if cached > usage.input {
            return Err(format!(
                "cached tokens ({} read, {} written) exceed the {}-token prompt",
                usage.cache_read, usage.cache_creation, usage.input
            ));
        }
        (usage.input - cached, usage.input)
    } else {
        let total_prompt = usage
            .input
            .checked_add(usage.cache_read)
            .and_then(|v| v.checked_add(usage.cache_creation))
            .ok_or_else(|| "prompt token sum overflow".to_string())?;
        if total_prompt > MAX_TOKENS {
            return Err(format!(
                "prompt tokens {total_prompt} exceed max {MAX_TOKENS}"
            ));
        }
        (usage.input, total_prompt)
    };

    let r = pricing.tier(prompt_tokens)?;
    let output_tokens = if pricing.reasoning_in_output {
        usage.output
    } else {
        usage
            .output
            .checked_add(usage.reasoning_tokens)
            .ok_or_else(|| "output + reasoning token overflow".to_string())?
    };

    let total: u128 = (uncached as u128) * (r.input as u128)
        + (usage.cache_creation as u128) * (r.cache_write as u128)
        + (usage.cache_read as u128) * (r.cache_read as u128)
        + (output_tokens as u128) * (r.output as u128)
        + (usage.web_search_requests as u128) * (pricing.search_request as u128);
    u64::try_from(total).map_err(|_| format!("nano-USD charge {total} overflows u64"))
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
    pub pricing_catalog_version: String,
    pub unpriced_events: u64,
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
    pub pricing_catalog_version: String,
    pub today_cost_usd: f64,
    pub today_cost_nano_usd: u64,
    pub month_cost_usd: f64,
    pub month_cost_nano_usd: u64,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub total_cache_read_tokens: u64,
    pub total_cache_creation_tokens: u64,
    pub unpriced_events: u64,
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

fn parse_usage_detail(detail_json: Option<&str>) -> Option<(TokenUsage, Option<String>)> {
    let raw = detail_json?;
    let val: serde_json::Value = serde_json::from_str(raw).ok()?;
    let u = val.get("usage")?;
    let web_search_requests = u
        .get("web_search_requests")
        .or_else(|| {
            u.get("server_tool_use")
                .and_then(|s| s.get("web_search_requests"))
        })
        .map(json_token_u64)
        .unwrap_or(0);
    let reasoning_tokens = u
        .get("reasoning_tokens")
        .or_else(|| u.get("reasoning_output_tokens"))
        .map(json_token_u64)
        .unwrap_or(0);
    let input_includes_cached = u
        .get("input_includes_cached")
        .and_then(|v| v.as_bool())
        .or_else(|| val.get("input_includes_cached").and_then(|v| v.as_bool()));
    let usage = TokenUsage {
        input: u.get("input").map(json_token_u64).unwrap_or(0),
        output: u.get("output").map(json_token_u64).unwrap_or(0),
        cache_read: u.get("cache_read").map(json_token_u64).unwrap_or(0),
        cache_creation: u.get("cache_creation").map(json_token_u64).unwrap_or(0),
        reasoning_tokens,
        web_search_requests,
        input_includes_cached,
    };
    if usage.input == 0
        && usage.output == 0
        && usage.cache_read == 0
        && usage.cache_creation == 0
        && usage.reasoning_tokens == 0
        && usage.web_search_requests == 0
    {
        return None;
    }
    let model = val
        .get("model")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Some((usage, model))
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
    let (catalog, pricing_source, pricing_catalog_version) =
        load_pricing_catalog_with_version(config_dir);
    let breakers = load_breaker_config_in_dir(config_dir);

    let mut today_nano: u64 = 0;
    let mut month_nano: u64 = 0;
    let mut total_input: u64 = 0;
    let mut total_output: u64 = 0;
    let mut total_cache_read: u64 = 0;
    let mut total_cache_creation: u64 = 0;
    let mut unpriced_events: u64 = 0;

    #[derive(Default)]
    struct SessionAccum {
        agent_kind: String,
        model: String,
        usage: TokenUsage,
        cost_nano: u64,
        unpriced_events: u64,
    }
    let mut by_session: BTreeMap<String, SessionAccum> = BTreeMap::new();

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
            let Some((mut usage, model_opt)) = parse_usage_detail(ev.detail_json.as_deref()) else {
                continue;
            };
            let agent_kind = sanitize_agent_kind(ev.actor_id.as_deref().unwrap_or(&ev.actor_kind));
            if usage.input_includes_cached.is_none() {
                usage.input_includes_cached = Some(agent_kind == "manvi");
            }
            let priced = resolve_model_pricing(&catalog, model_opt.as_deref(), &agent_kind)
                .and_then(|p| compute_cost_nano_usd(usage, p).ok().map(|nano| (p, nano)));

            let (nano, is_unpriced, resolved_model_name) = match priced {
                Some((pricing, nano)) => (
                    nano,
                    false,
                    model_opt.unwrap_or_else(|| pricing.model_id.clone()),
                ),
                None => (0, true, model_opt.unwrap_or_else(|| "unpriced".to_string())),
            };
            if is_unpriced {
                unpriced_events = unpriced_events.saturating_add(1);
            }

            month_nano = month_nano.saturating_add(nano);
            if ev.ts_utc.starts_with(today_prefix) {
                today_nano = today_nano.saturating_add(nano);
            }
            total_input = total_input.saturating_add(usage.input);
            total_output = total_output.saturating_add(usage.output);
            total_cache_read = total_cache_read.saturating_add(usage.cache_read);
            total_cache_creation = total_cache_creation.saturating_add(usage.cache_creation);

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
            if entry.model.is_empty() {
                entry.model = resolved_model_name;
            }
            entry.usage.input = entry.usage.input.saturating_add(usage.input);
            entry.usage.output = entry.usage.output.saturating_add(usage.output);
            entry.usage.cache_read = entry.usage.cache_read.saturating_add(usage.cache_read);
            entry.usage.cache_creation = entry
                .usage
                .cache_creation
                .saturating_add(usage.cache_creation);
            entry.cost_nano = entry.cost_nano.saturating_add(nano);
            if is_unpriced {
                entry.unpriced_events = entry.unpriced_events.saturating_add(1);
            }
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
                cost_usd,
                cost_nano_usd: acc.cost_nano,
                tripped,
                pricing_catalog_version: pricing_catalog_version.clone(),
                unpriced_events: acc.unpriced_events,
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
        pricing_catalog_version,
        today_cost_usd,
        today_cost_nano_usd: today_nano,
        month_cost_usd: nano_to_usd(month_nano),
        month_cost_nano_usd: month_nano,
        total_input_tokens: total_input,
        total_output_tokens: total_output,
        total_cache_read_tokens: total_cache_read,
        total_cache_creation_tokens: total_cache_creation,
        unpriced_events,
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
        let (baseline, source, version) = load_pricing_catalog_with_version(Some(dir.path()));
        assert_eq!(source, "models.dev_baseline");
        assert!(!version.is_empty());

        let sonnet = resolve_model_pricing(&baseline, Some("claude-sonnet-4-6"), "claude")
            .expect("claude-sonnet-4-6 must resolve");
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
        )
        .unwrap();
        assert_eq!(nano, 18_300_000_000);

        // Dated snapshot alias normalization: gpt-4o-mini-2024-07-18 matches gpt-4o-mini.
        let mini = resolve_model_pricing(&baseline, Some("gpt-4o-mini-2024-07-18"), "codex")
            .expect("dated gpt-4o-mini alias must resolve");
        assert_eq!(mini.model_id, "gpt-4o-mini");

        // Missing or unknown models are explicitly unpriced (no silent fallback to gemini-2.5-pro or Claude 4).
        assert!(resolve_model_pricing(&baseline, None, "mavi").is_none());
        assert!(resolve_model_pricing(&baseline, None, "manvi").is_none());
        assert!(resolve_model_pricing(&baseline, Some("claude-opus-9-9"), "claude").is_none());
        assert!(resolve_model_pricing(&baseline, Some("claude-haiku-9-9"), "manvi").is_none());

        // Newer Manvi Claude 5.x models resolve to exact Manvi rates, never gemini-2.5-pro or Claude 4.
        let fable = resolve_model_pricing(&baseline, Some("claude-fable-5-1"), "manvi").unwrap();
        assert_eq!(fable.model_id, "claude-fable-5-1");
        assert_eq!(fable.rates.input, 10_000);
        let opus55 = resolve_model_pricing(&baseline, Some("claude-opus-5-5"), "manvi").unwrap();
        assert_eq!(opus55.model_id, "claude-opus-5-5");
        assert_eq!(opus55.rates.input, 4_000);
        let sonnet55 =
            resolve_model_pricing(&baseline, Some("claude-sonnet-5-5"), "manvi").unwrap();
        assert_eq!(sonnet55.model_id, "claude-sonnet-5-5");
        assert_eq!(sonnet55.rates.input, 2_000);
        let haiku55 = resolve_model_pricing(&baseline, Some("claude-haiku-5-5"), "manvi").unwrap();
        assert_eq!(haiku55.model_id, "claude-haiku-5-5");
        assert_eq!(haiku55.long_prompt_above, 100_000);

        // Zero-cost override for a known baseline model is rejected.
        std::fs::write(
            dir.path().join(MODELS_PRICING_CACHE_FILE),
            serde_json::json!({
                "schema_version": 1,
                "catalog_version": "override-zero",
                "models": [{
                    "model_id": "claude-sonnet-4-6",
                    "provider": "anthropic",
                    "input": 0,
                    "output": 0,
                    "cache_write": 0,
                    "cache_read": 0
                }]
            })
            .to_string(),
        )
        .unwrap();
        let (guarded, guarded_src) = load_pricing_catalog(Some(dir.path()));
        assert_eq!(guarded_src, "models.dev_baseline");
        assert_eq!(
            resolve_model_pricing(&guarded, Some("claude-sonnet-4-6"), "claude")
                .unwrap()
                .rates
                .input,
            3_000
        );

        // Wrong schema_version is strictly rejected.
        std::fs::write(
            dir.path().join(MODELS_PRICING_CACHE_FILE),
            serde_json::json!({
                "schema_version": 999,
                "catalog_version": "bad-schema",
                "models": [{
                    "model_id": "claude-sonnet-4-6",
                    "provider": "anthropic",
                    "input": 2_000,
                    "output": 10_000,
                    "cache_write": 2_500,
                    "cache_read": 200
                }]
            })
            .to_string(),
        )
        .unwrap();
        let (_bad_ver, bad_ver_src) = load_pricing_catalog(Some(dir.path()));
        assert_eq!(bad_ver_src, "models.dev_baseline");

        // Positive local cache override updates pricing cleanly.
        std::fs::write(
            dir.path().join(MODELS_PRICING_CACHE_FILE),
            serde_json::json!({
                "schema_version": 1,
                "catalog_version": "2026.12.2-local-override",
                "models": [{
                    "model_id": "claude-sonnet-4-6",
                    "provider": "anthropic",
                    "input": 2_000,
                    "output": 10_000,
                    "cache_write": 2_500,
                    "cache_read": 200
                }]
            })
            .to_string(),
        )
        .unwrap();
        let (cached, src, override_ver) = load_pricing_catalog_with_version(Some(dir.path()));
        assert_eq!(src, "models.dev_cache");
        assert_eq!(override_ver, "2026.12.2-local-override");
        let updated = resolve_model_pricing(&cached, Some("claude-sonnet-4-6"), "claude").unwrap();
        assert_eq!(updated.rates.input, 2_000);
    }

    #[test]
    fn manvi_golden_vectors_produce_bit_identical_nano_usd() {
        #[derive(Deserialize)]
        struct GoldenVector {
            name: String,
            model_id: String,
            usage: TokenUsage,
            expected_cost_nano_usd: Option<u64>,
            #[serde(default)]
            expect_error: bool,
        }
        #[derive(Deserialize)]
        struct GoldenSuite {
            schema_version: u32,
            catalog_version: String,
            vectors: Vec<GoldenVector>,
        }

        let suite: GoldenSuite =
            serde_json::from_str(include_str!("pricing-golden-vectors.v1.json"))
                .expect("golden vectors json must parse");
        assert_eq!(suite.schema_version, PRICING_CATALOG_SCHEMA_VERSION);
        assert_eq!(suite.catalog_version, baseline_pricing_catalog_version());
        let catalog = baseline_pricing_catalog();

        for vec in suite.vectors {
            let pricing = resolve_model_pricing(&catalog, Some(&vec.model_id), "manvi")
                .unwrap_or_else(|| {
                    panic!("model {} missing for vector {}", vec.model_id, vec.name)
                });
            let res = compute_cost_nano_usd(vec.usage, pricing);
            if vec.expect_error {
                assert!(
                    res.is_err(),
                    "vector {} expected error, got {:?}",
                    vec.name,
                    res
                );
            } else {
                let got = res.unwrap_or_else(|e| panic!("vector {} failed: {e}", vec.name));
                assert_eq!(
                    got,
                    vec.expected_cost_nano_usd.unwrap(),
                    "vector {} mismatch",
                    vec.name
                );
            }
        }
    }

    #[test]
    fn unpriced_models_are_flagged_in_offline_spend_summary() {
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

        append(Draft {
            repo_path: repo_str.clone(),
            action: "session.usage".into(),
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some("manvi".into()),
            session_id: Some("sess-unpriced".into()),
            outcome: Some(Outcome::Ok),
            detail_json: Some(
                serde_json::json!({
                    "model": "claude-future-9-9",
                    "usage": { "input": 50_000, "output": 2_000, "cache_read": 0, "cache_creation": 0 }
                })
                .to_string(),
            ),
            ..Default::default()
        })
        .unwrap();

        let summary =
            spend_summary_in_dir(&repo_str, Some(dir.path()), Some(&today), Some(&period)).unwrap();
        assert_eq!(summary.unpriced_events, 1);
        assert_eq!(summary.today_cost_nano_usd, 0);
        assert_eq!(summary.sessions.len(), 1);
        assert_eq!(summary.sessions[0].unpriced_events, 1);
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
}
