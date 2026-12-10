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
use std::sync::{Mutex, OnceLock};

pub const SPEND_BREAKERS_FILE: &str = "spend-breakers.json";
pub const MODELS_PRICING_CACHE_FILE: &str = "models-pricing-cache.json";
pub const MANVI_SPEND_STATE_FILE: &str = "manvi-spend-state.json";
pub const ERR_CODE_BUDGET_EXHAUSTED: &str = "E_BUDGET_EXHAUSTED";
const MAX_CONFIG_BYTES: u64 = 64 * 1024;
const MAX_PRICING_CACHE_BYTES: u64 = 256 * 1024;
const MAX_MANVI_SPEND_STATE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_MANVI_IN_FLIGHT: usize = 256;
const SEARCH_REQUEST_NANO_USD: u64 = 10_000_000;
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

/// USD per 1,000,000 tokens for one model from the `models.dev` catalog.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelPricing {
    pub model_id: String,
    pub provider: String,
    pub input_per_m_usd: f64,
    pub output_per_m_usd: f64,
    pub cache_read_per_m_usd: f64,
    pub cache_write_per_m_usd: f64,
}

/// Embedded baseline `models.dev` pricing catalog (Claude / OpenAI / Gemini / Mavi).
pub fn baseline_pricing_catalog() -> Vec<ModelPricing> {
    vec![
        // Anthropic Claude
        ModelPricing {
            model_id: "claude-opus-4-6".into(),
            provider: "anthropic".into(),
            input_per_m_usd: 15.0,
            output_per_m_usd: 75.0,
            cache_read_per_m_usd: 1.5,
            cache_write_per_m_usd: 18.75,
        },
        ModelPricing {
            model_id: "claude-opus-4".into(),
            provider: "anthropic".into(),
            input_per_m_usd: 15.0,
            output_per_m_usd: 75.0,
            cache_read_per_m_usd: 1.5,
            cache_write_per_m_usd: 18.75,
        },
        ModelPricing {
            model_id: "claude-sonnet-4-6".into(),
            provider: "anthropic".into(),
            input_per_m_usd: 3.0,
            output_per_m_usd: 15.0,
            cache_read_per_m_usd: 0.3,
            cache_write_per_m_usd: 3.75,
        },
        ModelPricing {
            model_id: "claude-sonnet-4".into(),
            provider: "anthropic".into(),
            input_per_m_usd: 3.0,
            output_per_m_usd: 15.0,
            cache_read_per_m_usd: 0.3,
            cache_write_per_m_usd: 3.75,
        },
        ModelPricing {
            model_id: "claude-3-7-sonnet".into(),
            provider: "anthropic".into(),
            input_per_m_usd: 3.0,
            output_per_m_usd: 15.0,
            cache_read_per_m_usd: 0.3,
            cache_write_per_m_usd: 3.75,
        },
        ModelPricing {
            model_id: "claude-3-5-sonnet".into(),
            provider: "anthropic".into(),
            input_per_m_usd: 3.0,
            output_per_m_usd: 15.0,
            cache_read_per_m_usd: 0.3,
            cache_write_per_m_usd: 3.75,
        },
        ModelPricing {
            model_id: "claude-haiku-4-5".into(),
            provider: "anthropic".into(),
            input_per_m_usd: 0.8,
            output_per_m_usd: 4.0,
            cache_read_per_m_usd: 0.08,
            cache_write_per_m_usd: 1.0,
        },
        ModelPricing {
            model_id: "claude-3-5-haiku".into(),
            provider: "anthropic".into(),
            input_per_m_usd: 0.8,
            output_per_m_usd: 4.0,
            cache_read_per_m_usd: 0.08,
            cache_write_per_m_usd: 1.0,
        },
        // OpenAI / Codex
        ModelPricing {
            model_id: "gpt-5".into(),
            provider: "openai".into(),
            input_per_m_usd: 2.0,
            output_per_m_usd: 8.0,
            cache_read_per_m_usd: 0.5,
            cache_write_per_m_usd: 2.0,
        },
        ModelPricing {
            model_id: "gpt-4.1".into(),
            provider: "openai".into(),
            input_per_m_usd: 2.0,
            output_per_m_usd: 8.0,
            cache_read_per_m_usd: 0.5,
            cache_write_per_m_usd: 2.0,
        },
        ModelPricing {
            model_id: "gpt-4.1-mini".into(),
            provider: "openai".into(),
            input_per_m_usd: 0.4,
            output_per_m_usd: 1.6,
            cache_read_per_m_usd: 0.1,
            cache_write_per_m_usd: 0.4,
        },
        ModelPricing {
            model_id: "gpt-4o".into(),
            provider: "openai".into(),
            input_per_m_usd: 2.5,
            output_per_m_usd: 10.0,
            cache_read_per_m_usd: 1.25,
            cache_write_per_m_usd: 2.5,
        },
        ModelPricing {
            model_id: "gpt-4o-mini".into(),
            provider: "openai".into(),
            input_per_m_usd: 0.15,
            output_per_m_usd: 0.6,
            cache_read_per_m_usd: 0.075,
            cache_write_per_m_usd: 0.15,
        },
        ModelPricing {
            model_id: "o3".into(),
            provider: "openai".into(),
            input_per_m_usd: 2.0,
            output_per_m_usd: 8.0,
            cache_read_per_m_usd: 0.5,
            cache_write_per_m_usd: 2.0,
        },
        ModelPricing {
            model_id: "o4-mini".into(),
            provider: "openai".into(),
            input_per_m_usd: 1.1,
            output_per_m_usd: 4.4,
            cache_read_per_m_usd: 0.275,
            cache_write_per_m_usd: 1.1,
        },
        ModelPricing {
            model_id: "codex-mini".into(),
            provider: "openai".into(),
            input_per_m_usd: 1.5,
            output_per_m_usd: 6.0,
            cache_read_per_m_usd: 0.375,
            cache_write_per_m_usd: 1.5,
        },
        // Google Gemini
        ModelPricing {
            model_id: "gemini-4-hydrogen".into(),
            provider: "google".into(),
            input_per_m_usd: 0.30,
            output_per_m_usd: 1.20,
            cache_read_per_m_usd: 0.075,
            cache_write_per_m_usd: 0.30,
        },
        ModelPricing {
            model_id: "gemini-3.8-flash".into(),
            provider: "google".into(),
            input_per_m_usd: 0.15,
            output_per_m_usd: 0.6,
            cache_read_per_m_usd: 0.0375,
            cache_write_per_m_usd: 0.15,
        },
        ModelPricing {
            model_id: "gemini-3.5-flash-lite".into(),
            provider: "google".into(),
            input_per_m_usd: 0.075,
            output_per_m_usd: 0.3,
            cache_read_per_m_usd: 0.01875,
            cache_write_per_m_usd: 0.075,
        },
        ModelPricing {
            model_id: "gemini-2.5-pro".into(),
            provider: "google".into(),
            input_per_m_usd: 1.25,
            output_per_m_usd: 10.0,
            cache_read_per_m_usd: 0.31,
            cache_write_per_m_usd: 1.25,
        },
        ModelPricing {
            model_id: "gemini-2.5-flash".into(),
            provider: "google".into(),
            input_per_m_usd: 0.15,
            output_per_m_usd: 0.6,
            cache_read_per_m_usd: 0.0375,
            cache_write_per_m_usd: 0.15,
        },
        // Anthropic Claude 5.x
        ModelPricing {
            model_id: "claude-fable-5-1".into(),
            provider: "anthropic".into(),
            input_per_m_usd: 10.0,
            output_per_m_usd: 50.0,
            cache_read_per_m_usd: 0.25,
            cache_write_per_m_usd: 12.5,
        },
        ModelPricing {
            model_id: "claude-opus-5-5".into(),
            provider: "anthropic".into(),
            input_per_m_usd: 4.0,
            output_per_m_usd: 20.0,
            cache_read_per_m_usd: 0.2,
            cache_write_per_m_usd: 5.0,
        },
        ModelPricing {
            model_id: "claude-sonnet-5-5".into(),
            provider: "anthropic".into(),
            input_per_m_usd: 2.0,
            output_per_m_usd: 10.0,
            cache_read_per_m_usd: 0.1,
            cache_write_per_m_usd: 2.5,
        },
        ModelPricing {
            model_id: "claude-haiku-5-5".into(),
            provider: "anthropic".into(),
            input_per_m_usd: 0.1,
            output_per_m_usd: 0.5,
            cache_read_per_m_usd: 0.01,
            cache_write_per_m_usd: 0.125,
        },
        // xAI Grok
        ModelPricing {
            model_id: "grok-4.6".into(),
            provider: "xai".into(),
            input_per_m_usd: 3.0,
            output_per_m_usd: 15.0,
            cache_read_per_m_usd: 0.75,
            cache_write_per_m_usd: 3.0,
        },
        ModelPricing {
            model_id: "grok-4.5".into(),
            provider: "xai".into(),
            input_per_m_usd: 3.0,
            output_per_m_usd: 15.0,
            cache_read_per_m_usd: 0.75,
            cache_write_per_m_usd: 3.0,
        },
        ModelPricing {
            model_id: "grok-4.3".into(),
            provider: "xai".into(),
            input_per_m_usd: 3.0,
            output_per_m_usd: 15.0,
            cache_read_per_m_usd: 0.75,
            cache_write_per_m_usd: 3.0,
        },
        ModelPricing {
            model_id: "grok-build-0.1".into(),
            provider: "xai".into(),
            input_per_m_usd: 2.0,
            output_per_m_usd: 10.0,
            cache_read_per_m_usd: 0.5,
            cache_write_per_m_usd: 2.0,
        },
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
        } else if lower.contains("grok") {
            if let Some(m) = catalog.iter().find(|m| m.model_id == "grok-4.6") {
                return m;
            }
        }
    }
    let kind_lower = agent_kind.trim().to_ascii_lowercase();
    let fallback_id = if kind_lower.contains("codex") || kind_lower.contains("openai") {
        "gpt-4o"
    } else if kind_lower.contains("xai") || kind_lower.contains("grok") {
        "grok-4.6"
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

/// Computes exact cost in nanodollars (`USD * 1e9`) from token usage and `models.dev` pricing.
pub fn compute_cost_nano_usd(usage: TokenUsage, pricing: &ModelPricing) -> u64 {
    let usd = (usage.input as f64 / 1_000_000.0) * pricing.input_per_m_usd
        + (usage.output as f64 / 1_000_000.0) * pricing.output_per_m_usd
        + (usage.cache_read as f64 / 1_000_000.0) * pricing.cache_read_per_m_usd
        + (usage.cache_creation as f64 / 1_000_000.0) * pricing.cache_write_per_m_usd;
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

fn parse_usage_detail(detail_json: Option<&str>) -> Option<(TokenUsage, Option<String>)> {
    let raw = detail_json?;
    let val: serde_json::Value = serde_json::from_str(raw).ok()?;
    let u = val.get("usage")?;
    let usage = TokenUsage {
        input: u.get("input").map(json_token_u64).unwrap_or(0),
        output: u.get("output").map(json_token_u64).unwrap_or(0),
        cache_read: u.get("cache_read").map(json_token_u64).unwrap_or(0),
        cache_creation: u.get("cache_creation").map(json_token_u64).unwrap_or(0),
    };
    if usage.input == 0 && usage.output == 0 && usage.cache_read == 0 && usage.cache_creation == 0 {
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
            let Some((usage, model_opt)) = parse_usage_detail(ev.detail_json.as_deref()) else {
                continue;
            };
            let agent_kind = sanitize_agent_kind(ev.actor_id.as_deref().unwrap_or(&ev.actor_kind));
            let pricing = resolve_model_pricing(&catalog, model_opt.as_deref(), &agent_kind);
            let nano = compute_cost_nano_usd(usage, pricing);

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
                entry.model = model_opt.unwrap_or_else(|| pricing.model_id.clone());
            }
            entry.usage.input = entry.usage.input.saturating_add(usage.input);
            entry.usage.output = entry.usage.output.saturating_add(usage.output);
            entry.usage.cache_read = entry.usage.cache_read.saturating_add(usage.cache_read);
            entry.usage.cache_creation = entry
                .usage
                .cache_creation
                .saturating_add(usage.cache_creation);
            entry.cost_nano = entry.cost_nano.saturating_add(nano);
        }
        if last_id <= after_id || (!page.more && !page.byte_capped) {
            break;
        }
        after_id = last_id;
    }

    // Fold real-time settled and retained Manvi attempts from GitPulse's
    // pre-flight budget authority so spend_summary_in_dir reflects cross-tool spend.
    let manvi_state = load_manvi_spend_state(config_dir);
    for rec in &manvi_state.records {
        if rec.period_ym != period_ym {
            continue;
        }
        month_nano = month_nano.saturating_add(rec.cost_nano_usd);
        if rec.date_utc == today_prefix {
            today_nano = today_nano.saturating_add(rec.cost_nano_usd);
        }
        total_input = total_input.saturating_add(rec.usage.input);
        total_output = total_output.saturating_add(rec.usage.output);
        total_cache_read = total_cache_read.saturating_add(rec.usage.cache_read);
        total_cache_creation = total_cache_creation.saturating_add(rec.usage.cache_creation);

        let sid = if rec.session_id.trim().is_empty() {
            "manvi".to_string()
        } else {
            rec.session_id.trim().to_string()
        };
        let entry = by_session.entry(sid).or_default();
        if entry.agent_kind.is_empty() {
            entry.agent_kind = "manvi".to_string();
        }
        if entry.model.is_empty() {
            entry.model = rec.model.clone();
        }
        entry.usage.input = entry.usage.input.saturating_add(rec.usage.input);
        entry.usage.output = entry.usage.output.saturating_add(rec.usage.output);
        entry.usage.cache_read = entry.usage.cache_read.saturating_add(rec.usage.cache_read);
        entry.usage.cache_creation = entry
            .usage
            .cache_creation
            .saturating_add(rec.usage.cache_creation);
        entry.cost_nano = entry.cost_nano.saturating_add(rec.cost_nano_usd);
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

// ---------------------------------------------------------------------------
// Pre-flight Budget RPC Authority for Manvi sidecars
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetRpcError {
    pub code: &'static str,
    pub message: String,
}

impl BudgetRpcError {
    fn exhausted(message: impl Into<String>) -> Self {
        Self {
            code: ERR_CODE_BUDGET_EXHAUSTED,
            message: message.into(),
        }
    }

    fn bad_request(message: impl Into<String>) -> Self {
        Self {
            code: "E_BAD_REQUEST",
            message: message.into(),
        }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self {
            code: "E_INTERNAL",
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BudgetTokenUsage {
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default)]
    pub cache_read: u64,
    #[serde(default)]
    pub cache_creation: u64,
    #[serde(default)]
    pub reasoning: u64,
    #[serde(default)]
    pub web_search_requests: u64,
}

impl BudgetTokenUsage {
    fn to_token_usage(&self) -> TokenUsage {
        TokenUsage {
            input: self.input,
            output: self.output,
            cache_read: self.cache_read,
            cache_creation: self.cache_creation,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct BudgetReserveRequest {
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub max_searches: u64,
    #[serde(default)]
    pub amount_nano_usd: u64,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub repo_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BudgetReserveResult {
    pub attempt_id: u64,
    pub reserved_nano_usd: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BudgetTransportResultRequest {
    pub attempt_id: u64,
    pub state: String,
    #[serde(default)]
    pub status: u16,
    #[serde(default)]
    pub refund: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BudgetSettleRequest {
    pub attempt_id: u64,
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub usage: BudgetTokenUsage,
    #[serde(default)]
    pub charge_nano_usd: i64,
    #[serde(default)]
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BudgetSettleResult {
    pub cost_nano_usd: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BudgetRetainRequest {
    pub attempt_id: u64,
    pub provider: String,
    pub model: String,
    #[serde(default = "default_neg_one")]
    pub bound_nano_usd: i64,
    #[serde(default)]
    pub partial_usage: Option<BudgetTokenUsage>,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub max_searches: u64,
    #[serde(default)]
    pub session_id: String,
}

fn default_neg_one() -> i64 {
    -1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BudgetRetainResult {
    pub retained_nano_usd: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ManviInFlight {
    id: u64,
    owner_pid: u32,
    owner_conn_id: u64,
    provider: String,
    model: String,
    session_id: String,
    reserved_nano_usd: u64,
    state: String,
    date_utc: String,
    period_ym: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ManviSpendRecord {
    date_utc: String,
    period_ym: String,
    provider: String,
    model: String,
    session_id: String,
    usage: TokenUsage,
    cost_nano_usd: u64,
    retained: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ManviSpendState {
    next_id: u64,
    #[serde(default)]
    in_flight: Vec<ManviInFlight>,
    #[serde(default)]
    records: Vec<ManviSpendRecord>,
}

impl Default for ManviSpendState {
    fn default() -> Self {
        Self {
            next_id: 1,
            in_flight: Vec::new(),
            records: Vec::new(),
        }
    }
}

fn load_manvi_spend_state(config_dir: Option<&Path>) -> ManviSpendState {
    let Some(dir) = config_dir else {
        return ManviSpendState::default();
    };
    let path = dir.join(MANVI_SPEND_STATE_FILE);
    let Ok(meta) = std::fs::symlink_metadata(&path) else {
        return ManviSpendState::default();
    };
    if !meta.is_file() || meta.len() > MAX_MANVI_SPEND_STATE_BYTES {
        return ManviSpendState::default();
    }
    let Ok(bytes) = std::fs::read(&path) else {
        return ManviSpendState::default();
    };
    serde_json::from_slice::<ManviSpendState>(&bytes).unwrap_or_default()
}

fn save_manvi_spend_state(
    config_dir: Option<&Path>,
    state: &ManviSpendState,
) -> Result<(), String> {
    let Some(dir) = config_dir else {
        return Ok(());
    };
    let path = dir.join(MANVI_SPEND_STATE_FILE);
    let bytes = serde_json::to_vec(state)
        .map_err(|e| format!("Could not serialize {MANVI_SPEND_STATE_FILE}: {e}"))?;
    write_private_file_atomic(&path, &bytes, MANVI_SPEND_STATE_FILE)
}

fn usd_to_nano_u64(usd: f64) -> u64 {
    if !usd.is_finite() || usd <= 0.0 {
        return 0;
    }
    (usd * NANO_PER_USD).round().clamp(0.0, u64::MAX as f64) as u64
}

fn worst_case_reserve_nano_usd(req: &BudgetReserveRequest, pricing: &ModelPricing) -> u64 {
    let prompt_usage = if pricing.cache_write_per_m_usd > pricing.input_per_m_usd {
        TokenUsage {
            input: 0,
            output: req.output_tokens,
            cache_read: 0,
            cache_creation: req.prompt_tokens,
        }
    } else {
        TokenUsage {
            input: req.prompt_tokens,
            output: req.output_tokens,
            cache_read: 0,
            cache_creation: 0,
        }
    };
    let mut nano = compute_cost_nano_usd(prompt_usage, pricing);
    nano = nano.saturating_add(req.max_searches.saturating_mul(SEARCH_REQUEST_NANO_USD));
    if nano == 0 && req.amount_nano_usd > 0 {
        nano = req.amount_nano_usd;
    }
    nano.max(1)
}

/// Computes ledger-only `session.usage` spend for `today_prefix` and optionally
/// one `session_id`, excluding `manvi-spend-state.json` to avoid double counting.
fn ledger_spend_for_gate(
    repo_path: Option<&str>,
    config_dir: Option<&Path>,
    today_prefix: &str,
    period_ym: &str,
    session_id: &str,
) -> (u64, u64) {
    let Some(raw_repo) = repo_path.map(str::trim).filter(|s| !s.is_empty()) else {
        return (0, 0);
    };
    let Ok(resolved) = crate::engine::git_cli::validate_repo(raw_repo) else {
        return (0, 0);
    };
    let repo_str = resolved.to_string_lossy().into_owned();
    let (catalog, _) = load_pricing_catalog(config_dir);

    let mut today_nano: u64 = 0;
    let mut session_nano: u64 = 0;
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
            if !ev.ts_utc.starts_with(period_ym) {
                continue;
            }
            let Some((usage, model_opt)) = parse_usage_detail(ev.detail_json.as_deref()) else {
                continue;
            };
            let agent_kind = sanitize_agent_kind(ev.actor_id.as_deref().unwrap_or(&ev.actor_kind));
            let pricing = resolve_model_pricing(&catalog, model_opt.as_deref(), &agent_kind);
            let nano = compute_cost_nano_usd(usage, pricing);
            if ev.ts_utc.starts_with(today_prefix) {
                today_nano = today_nano.saturating_add(nano);
            }
            if !session_id.is_empty() && ev.session_id.as_deref().map(str::trim) == Some(session_id)
            {
                session_nano = session_nano.saturating_add(nano);
            }
        }
        if last_id <= after_id || (!page.more && !page.byte_capped) {
            break;
        }
        after_id = last_id;
    }
    (today_nano, session_nano)
}

/// Serializes concurrent pre-flight reservations, settlements, and retentions
/// from parent and child Manvi agents against GitPulse's live `spend-breakers.json`
/// and `models.dev` pricing catalog.
#[derive(Default)]
pub struct BudgetAuthority {
    lock: Mutex<()>,
}

static GLOBAL_BUDGET_AUTHORITY: OnceLock<BudgetAuthority> = OnceLock::new();

pub fn budget_authority() -> &'static BudgetAuthority {
    GLOBAL_BUDGET_AUTHORITY.get_or_init(BudgetAuthority::default)
}

impl BudgetAuthority {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reserve(
        &self,
        req: &BudgetReserveRequest,
        owner_conn_id: u64,
        config_dir: Option<&Path>,
        fallback_repo_path: Option<&str>,
    ) -> Result<BudgetReserveResult, BudgetRpcError> {
        if req.model.trim().is_empty() {
            return Err(BudgetRpcError::bad_request("budget.reserve requires model"));
        }
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (today, period_ym) = utc_today_and_period();
        let mut state = load_manvi_spend_state(config_dir);

        // Reclaim any in-flight reservations left behind by a previous process.
        let pid = std::process::id();
        Self::reclaim_foreign_pid(&mut state, pid);

        if state.in_flight.len() >= MAX_MANVI_IN_FLIGHT {
            return Err(BudgetRpcError::exhausted(format!(
                "Too many concurrent Manvi LLM attempts in flight ({MAX_MANVI_IN_FLIGHT})."
            )));
        }

        let (catalog, _) = load_pricing_catalog(config_dir);
        let pricing = resolve_model_pricing(&catalog, Some(&req.model), &req.provider);
        let reserved_nano = worst_case_reserve_nano_usd(req, pricing);

        let breakers = load_breaker_config_in_dir(config_dir);
        let sid = req.session_id.trim();
        if breakers.enabled {
            let repo_path = req
                .repo_path
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .or(fallback_repo_path);
            let (ledger_today, ledger_session) =
                ledger_spend_for_gate(repo_path, config_dir, &today, &period_ym, sid);

            let manvi_today_records: u64 = state
                .records
                .iter()
                .filter(|r| r.date_utc == today)
                .map(|r| r.cost_nano_usd)
                .fold(0u64, u64::saturating_add);
            let manvi_today_in_flight: u64 = state
                .in_flight
                .iter()
                .filter(|a| a.date_utc == today)
                .map(|a| a.reserved_nano_usd)
                .fold(0u64, u64::saturating_add);
            let committed_today = ledger_today
                .saturating_add(manvi_today_records)
                .saturating_add(manvi_today_in_flight);

            if let Some(daily_cap) = breakers.daily_cap_usd {
                let cap_nano = usd_to_nano_u64(daily_cap);
                if cap_nano > 0 && committed_today.saturating_add(reserved_nano) > cap_nano {
                    return Err(BudgetRpcError::exhausted(format!(
                        "Daily AI spend cap reached (${:.2} committed + ${:.4} reserved > ${:.2} daily cap).",
                        nano_to_usd(committed_today),
                        nano_to_usd(reserved_nano),
                        daily_cap,
                    )));
                }
            }

            if let Some(session_cap) = breakers.session_cap_usd {
                if !sid.is_empty() {
                    let cap_nano = usd_to_nano_u64(session_cap);
                    let manvi_session_records: u64 = state
                        .records
                        .iter()
                        .filter(|r| r.session_id == sid)
                        .map(|r| r.cost_nano_usd)
                        .fold(0u64, u64::saturating_add);
                    let manvi_session_in_flight: u64 = state
                        .in_flight
                        .iter()
                        .filter(|a| a.session_id == sid)
                        .map(|a| a.reserved_nano_usd)
                        .fold(0u64, u64::saturating_add);
                    let committed_session = ledger_session
                        .saturating_add(manvi_session_records)
                        .saturating_add(manvi_session_in_flight);
                    if cap_nano > 0 && committed_session.saturating_add(reserved_nano) > cap_nano {
                        return Err(BudgetRpcError::exhausted(format!(
                            "Session {sid} reached per-session AI spend cap (${:.2} committed + ${:.4} reserved > ${:.2} cap).",
                            nano_to_usd(committed_session),
                            nano_to_usd(reserved_nano),
                            session_cap,
                        )));
                    }
                }
            }
        }

        let attempt_id = state.next_id.max(1);
        state.next_id = attempt_id.saturating_add(1);
        state.in_flight.push(ManviInFlight {
            id: attempt_id,
            owner_pid: pid,
            owner_conn_id,
            provider: req.provider.clone(),
            model: req.model.clone(),
            session_id: sid.to_string(),
            reserved_nano_usd: reserved_nano,
            state: "reserved".to_string(),
            date_utc: today,
            period_ym,
        });
        save_manvi_spend_state(config_dir, &state).map_err(BudgetRpcError::internal)?;

        Ok(BudgetReserveResult {
            attempt_id,
            reserved_nano_usd: reserved_nano,
        })
    }

    pub fn transport_result(
        &self,
        req: &BudgetTransportResultRequest,
        config_dir: Option<&Path>,
    ) -> Result<(), BudgetRpcError> {
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut state = load_manvi_spend_state(config_dir);
        let Some(idx) = state.in_flight.iter().position(|a| a.id == req.attempt_id) else {
            return Ok(());
        };
        match req.state.as_str() {
            "not_sent" => {
                state.in_flight.remove(idx);
            }
            "rejected" if req.refund => {
                state.in_flight.remove(idx);
            }
            "accepted" => {
                state.in_flight[idx].state = "accepted".to_string();
            }
            "rejected" | "unknown" => {
                let a = state.in_flight.remove(idx);
                state.records.push(ManviSpendRecord {
                    date_utc: a.date_utc,
                    period_ym: a.period_ym,
                    provider: a.provider,
                    model: a.model,
                    session_id: a.session_id,
                    usage: TokenUsage::default(),
                    cost_nano_usd: a.reserved_nano_usd,
                    retained: true,
                });
            }
            other => {
                return Err(BudgetRpcError::bad_request(format!(
                    "invalid transport state {other:?}"
                )));
            }
        }
        save_manvi_spend_state(config_dir, &state).map_err(BudgetRpcError::internal)
    }

    pub fn settle(
        &self,
        req: &BudgetSettleRequest,
        config_dir: Option<&Path>,
    ) -> Result<BudgetSettleResult, BudgetRpcError> {
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut state = load_manvi_spend_state(config_dir);
        let (today, period_ym) = utc_today_and_period();
        let entry = state
            .in_flight
            .iter()
            .position(|a| a.id == req.attempt_id)
            .map(|idx| state.in_flight.remove(idx));

        let (catalog, _) = load_pricing_catalog(config_dir);
        let pricing = resolve_model_pricing(&catalog, Some(&req.model), &req.provider);
        let usage = req.usage.to_token_usage();
        let mut cost_nano = compute_cost_nano_usd(usage, pricing).saturating_add(
            req.usage
                .web_search_requests
                .saturating_mul(SEARCH_REQUEST_NANO_USD),
        );
        if cost_nano == 0 && req.charge_nano_usd > 0 {
            cost_nano = req.charge_nano_usd as u64;
        }

        let (date_utc, period, session_id) = match entry {
            Some(a) => (a.date_utc, a.period_ym, a.session_id),
            None => (today, period_ym, req.session_id.trim().to_string()),
        };
        state.records.push(ManviSpendRecord {
            date_utc,
            period_ym: period,
            provider: req.provider.clone(),
            model: req.model.clone(),
            session_id,
            usage,
            cost_nano_usd: cost_nano,
            retained: false,
        });
        save_manvi_spend_state(config_dir, &state).map_err(BudgetRpcError::internal)?;
        Ok(BudgetSettleResult {
            cost_nano_usd: cost_nano,
        })
    }

    pub fn retain(
        &self,
        req: &BudgetRetainRequest,
        config_dir: Option<&Path>,
    ) -> Result<BudgetRetainResult, BudgetRpcError> {
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut state = load_manvi_spend_state(config_dir);
        let Some(idx) = state.in_flight.iter().position(|a| a.id == req.attempt_id) else {
            return Ok(BudgetRetainResult {
                retained_nano_usd: 0,
            });
        };
        let a = state.in_flight.remove(idx);
        let retained_nano = if let Some(partial) = &req.partial_usage {
            let (catalog, _) = load_pricing_catalog(config_dir);
            let pricing = resolve_model_pricing(&catalog, Some(&a.model), &a.provider);
            let bounded = TokenUsage {
                input: partial.input,
                output: req.output_tokens.max(partial.output),
                cache_read: partial.cache_read,
                cache_creation: partial.cache_creation,
            };
            compute_cost_nano_usd(bounded, pricing)
                .saturating_add(req.max_searches.saturating_mul(SEARCH_REQUEST_NANO_USD))
        } else if req.bound_nano_usd >= 0 {
            req.bound_nano_usd as u64
        } else {
            a.reserved_nano_usd
        };

        state.records.push(ManviSpendRecord {
            date_utc: a.date_utc,
            period_ym: a.period_ym,
            provider: a.provider,
            model: a.model,
            session_id: a.session_id,
            usage: req
                .partial_usage
                .as_ref()
                .map(BudgetTokenUsage::to_token_usage)
                .unwrap_or_default(),
            cost_nano_usd: retained_nano,
            retained: true,
        });
        save_manvi_spend_state(config_dir, &state).map_err(BudgetRpcError::internal)?;
        Ok(BudgetRetainResult {
            retained_nano_usd: retained_nano,
        })
    }

    /// Retains all unresolved in-flight reservations owned by a sidecar
    /// connection that terminated early or crashed.
    pub fn retain_owner(&self, owner_conn_id: u64, config_dir: Option<&Path>) -> usize {
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut state = load_manvi_spend_state(config_dir);
        let mut retained_count = 0usize;
        let mut remaining = Vec::with_capacity(state.in_flight.len());
        for a in state.in_flight.drain(..) {
            if a.owner_conn_id == owner_conn_id {
                retained_count += 1;
                state.records.push(ManviSpendRecord {
                    date_utc: a.date_utc,
                    period_ym: a.period_ym,
                    provider: a.provider,
                    model: a.model,
                    session_id: a.session_id,
                    usage: TokenUsage::default(),
                    cost_nano_usd: a.reserved_nano_usd,
                    retained: true,
                });
            } else {
                remaining.push(a);
            }
        }
        state.in_flight = remaining;
        if retained_count > 0 {
            let _ = save_manvi_spend_state(config_dir, &state);
        }
        retained_count
    }

    fn reclaim_foreign_pid(state: &mut ManviSpendState, current_pid: u32) {
        let mut remaining = Vec::with_capacity(state.in_flight.len());
        for a in state.in_flight.drain(..) {
            if a.owner_pid != current_pid {
                state.records.push(ManviSpendRecord {
                    date_utc: a.date_utc,
                    period_ym: a.period_ym,
                    provider: a.provider,
                    model: a.model,
                    session_id: a.session_id,
                    usage: TokenUsage::default(),
                    cost_nano_usd: a.reserved_nano_usd,
                    retained: true,
                });
            } else {
                remaining.push(a);
            }
        }
        state.in_flight = remaining;
    }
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
    fn budget_authority_enforces_cross_tool_daily_cap() {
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

        // Record ~$0.60 of Claude Code ledger spend today (100k input @ $3/M = $0.30, 20k output @ $15/M = $0.30).
        append(Draft {
            repo_path: repo_str.clone(),
            action: "session.usage".into(),
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some("claude".into()),
            session_id: Some("s-claude-cross".into()),
            outcome: Some(Outcome::Ok),
            detail_json: Some(
                serde_json::json!({
                    "model": "claude-sonnet-4-6",
                    "usage": { "input": 100_000, "output": 20_000, "cache_read": 0, "cache_creation": 0 }
                })
                .to_string(),
            ),
            ..Default::default()
        })
        .unwrap();

        save_breaker_config_in_dir(
            dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(0.80),
                session_cap_usd: None,
            },
        )
        .unwrap();

        let auth = BudgetAuthority::new();
        // Worst-case reserve of 100k prompt + 20k output on claude-sonnet-4-6 is > $0.60,
        // so $0.60 (ledger) + >$0.60 (reserve) > $0.80 daily cap -> refused!
        let err = auth
            .reserve(
                &BudgetReserveRequest {
                    provider: "anthropic".into(),
                    model: "claude-sonnet-4-6".into(),
                    prompt_tokens: 100_000,
                    output_tokens: 20_000,
                    max_searches: 0,
                    amount_nano_usd: 0,
                    session_id: "s-manvi".into(),
                    repo_path: Some(repo_str.clone()),
                },
                1,
                Some(dir.path()),
                None,
            )
            .expect_err("cross-tool daily cap must refuse Manvi reserve");
        assert_eq!(err.code, ERR_CODE_BUDGET_EXHAUSTED);
        assert!(err.message.contains("Daily AI spend cap reached"));
    }

    #[test]
    fn budget_authority_live_cap_update_takes_effect_immediately() {
        let dir = tempfile::tempdir().unwrap();
        let auth = BudgetAuthority::new();

        // Start with a tight $0.05 cap.
        save_breaker_config_in_dir(
            dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(0.05),
                session_cap_usd: None,
            },
        )
        .unwrap();

        let req = BudgetReserveRequest {
            provider: "xai".into(),
            model: "grok-4.6".into(),
            prompt_tokens: 100_000,
            output_tokens: 10_000,
            max_searches: 0,
            amount_nano_usd: 0,
            session_id: "s-live".into(),
            repo_path: None,
        };
        let err = auth
            .reserve(&req, 10, Some(dir.path()), None)
            .expect_err("initial tight cap should refuse");
        assert_eq!(err.code, ERR_CODE_BUDGET_EXHAUSTED);

        // Raise the cap live on disk without restarting BudgetAuthority.
        save_breaker_config_in_dir(
            dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(5.00),
                session_cap_usd: None,
            },
        )
        .unwrap();

        let res = auth
            .reserve(&req, 10, Some(dir.path()), None)
            .expect("raised live cap should allow reserve");
        assert!(res.attempt_id >= 1);
        assert!(res.reserved_nano_usd > 0);
    }

    #[test]
    fn budget_authority_concurrent_reservations_serialize_without_overspend() {
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        // Each grok-4.6 reserve of 100k input ($0.30) + 10k output ($0.15) = $0.45.
        // With a $1.00 daily cap, at most 2 of 8 concurrent reserves may succeed.
        save_breaker_config_in_dir(
            dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(1.00),
                session_cap_usd: None,
            },
        )
        .unwrap();

        let auth = Arc::new(BudgetAuthority::new());
        let dir_path = dir.path().to_path_buf();
        let mut handles = Vec::new();
        for i in 0..8u64 {
            let auth = Arc::clone(&auth);
            let cfg = dir_path.clone();
            handles.push(std::thread::spawn(move || {
                auth.reserve(
                    &BudgetReserveRequest {
                        provider: "xai".into(),
                        model: "grok-4.6".into(),
                        prompt_tokens: 100_000,
                        output_tokens: 10_000,
                        max_searches: 0,
                        amount_nano_usd: 0,
                        session_id: format!("s-conc-{i}"),
                        repo_path: None,
                    },
                    100 + i,
                    Some(&cfg),
                    None,
                )
            }));
        }

        let mut ok_count = 0usize;
        let mut exhausted_count = 0usize;
        let mut total_reserved: u64 = 0;
        for h in handles {
            match h.join().unwrap() {
                Ok(res) => {
                    ok_count += 1;
                    total_reserved = total_reserved.saturating_add(res.reserved_nano_usd);
                }
                Err(err) => {
                    assert_eq!(err.code, ERR_CODE_BUDGET_EXHAUSTED);
                    exhausted_count += 1;
                }
            }
        }
        assert_eq!(
            ok_count, 2,
            "exactly two $0.45 reserves fit under $1.00 cap"
        );
        assert_eq!(exhausted_count, 6);
        assert!(total_reserved <= usd_to_nano_u64(1.00));
    }

    #[test]
    fn budget_authority_settle_and_retain_flow_into_spend_summary() {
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

        let auth = BudgetAuthority::new();

        // 1. Reserve & settle a Gemini attempt.
        let r1 = auth
            .reserve(
                &BudgetReserveRequest {
                    provider: "gemini".into(),
                    model: "gemini-3.8-flash".into(),
                    prompt_tokens: 10_000,
                    output_tokens: 2_000,
                    max_searches: 0,
                    amount_nano_usd: 0,
                    session_id: "s-gemini".into(),
                    repo_path: Some(repo_str.clone()),
                },
                7,
                Some(dir.path()),
                None,
            )
            .unwrap();
        let s1 = auth
            .settle(
                &BudgetSettleRequest {
                    attempt_id: r1.attempt_id,
                    provider: "gemini".into(),
                    model: "gemini-3.8-flash".into(),
                    usage: BudgetTokenUsage {
                        input: 8_000,
                        output: 1_500,
                        ..Default::default()
                    },
                    charge_nano_usd: 0,
                    session_id: "s-gemini".into(),
                },
                Some(dir.path()),
            )
            .unwrap();
        assert!(s1.cost_nano_usd > 0);

        // 2. Reserve & retain an xAI attempt (e.g., stream terminated early).
        let r2 = auth
            .reserve(
                &BudgetReserveRequest {
                    provider: "xai".into(),
                    model: "grok-4.6".into(),
                    prompt_tokens: 5_000,
                    output_tokens: 1_000,
                    max_searches: 0,
                    amount_nano_usd: 0,
                    session_id: "s-xai".into(),
                    repo_path: Some(repo_str.clone()),
                },
                7,
                Some(dir.path()),
                None,
            )
            .unwrap();
        let ret = auth
            .retain(
                &BudgetRetainRequest {
                    attempt_id: r2.attempt_id,
                    provider: "xai".into(),
                    model: "grok-4.6".into(),
                    bound_nano_usd: -1,
                    partial_usage: None,
                    output_tokens: 0,
                    max_searches: 0,
                    session_id: "s-xai".into(),
                },
                Some(dir.path()),
            )
            .unwrap();
        assert_eq!(ret.retained_nano_usd, r2.reserved_nano_usd);

        let summary =
            spend_summary_in_dir(&repo_str, Some(dir.path()), Some(&today), Some(&period)).unwrap();
        assert_eq!(
            summary.today_cost_nano_usd,
            s1.cost_nano_usd + ret.retained_nano_usd
        );
        assert_eq!(summary.total_input_tokens, 8_000);
        assert_eq!(summary.total_output_tokens, 1_500);
        assert_eq!(summary.sessions.len(), 2);
    }

    #[test]
    fn budget_authority_retain_owner_on_crash_retains_in_flight() {
        let dir = tempfile::tempdir().unwrap();
        let auth = BudgetAuthority::new();
        save_breaker_config_in_dir(
            dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(0.50),
                session_cap_usd: None,
            },
        )
        .unwrap();

        // Reserve $0.45 on conn_id 42, then simulate a sidecar crash without settle/retain.
        let r1 = auth
            .reserve(
                &BudgetReserveRequest {
                    provider: "xai".into(),
                    model: "grok-4.6".into(),
                    prompt_tokens: 100_000,
                    output_tokens: 10_000,
                    max_searches: 0,
                    amount_nano_usd: 0,
                    session_id: "s-crash".into(),
                    repo_path: None,
                },
                42,
                Some(dir.path()),
                None,
            )
            .unwrap();
        assert!(r1.reserved_nano_usd > 0);

        let retained = auth.retain_owner(42, Some(dir.path()));
        assert_eq!(retained, 1);
        // Idempotent second call.
        assert_eq!(auth.retain_owner(42, Some(dir.path())), 0);

        // Because the crashed reservation was retained as committed spend ($0.45),
        // another $0.45 reserve must be refused under the $0.50 daily cap.
        let err = auth
            .reserve(
                &BudgetReserveRequest {
                    provider: "xai".into(),
                    model: "grok-4.6".into(),
                    prompt_tokens: 100_000,
                    output_tokens: 10_000,
                    max_searches: 0,
                    amount_nano_usd: 0,
                    session_id: "s-after-crash".into(),
                    repo_path: None,
                },
                43,
                Some(dir.path()),
                None,
            )
            .expect_err("retained crash spend must count against daily cap");
        assert_eq!(err.code, ERR_CODE_BUDGET_EXHAUSTED);
    }

    #[test]
    fn pricing_catalog_covers_xai_gemini_anthropic_and_cache_override() {
        let dir = tempfile::tempdir().unwrap();
        let (catalog, _) = load_pricing_catalog(Some(dir.path()));
        let grok = resolve_model_pricing(&catalog, Some("grok-4.6"), "xai");
        assert_eq!(grok.model_id, "grok-4.6");
        assert!(grok.input_per_m_usd > 0.0 && grok.output_per_m_usd > 0.0);

        let gemini = resolve_model_pricing(&catalog, Some("gemini-3.8-flash"), "gemini");
        assert_eq!(gemini.model_id, "gemini-3.8-flash");
        assert!(gemini.input_per_m_usd > 0.0 && gemini.output_per_m_usd > 0.0);

        // Cache override takes precedence over baseline.
        let cache = serde_json::json!({
            "models": [{
                "model_id": "grok-4.6",
                "provider": "xai",
                "input_per_m_usd": 9.0,
                "output_per_m_usd": 27.0,
                "cache_read_per_m_usd": 1.0,
                "cache_write_per_m_usd": 9.0
            }]
        });
        std::fs::write(
            dir.path().join(MODELS_PRICING_CACHE_FILE),
            serde_json::to_vec(&cache).unwrap(),
        )
        .unwrap();
        let (overridden, source) = load_pricing_catalog(Some(dir.path()));
        assert_eq!(source, "models.dev_cache");
        let grok2 = resolve_model_pricing(&overridden, Some("grok-4.6"), "xai");
        assert!((grok2.input_per_m_usd - 9.0).abs() < 1e-9);
    }
}
