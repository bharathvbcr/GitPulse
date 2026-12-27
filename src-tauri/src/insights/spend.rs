// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Solo AI Spend (`models.dev` pricing catalog) and Solo Runaway Circuit Breakers.
//!
//! Privacy & edition invariants (Waylode Primary):
//! - Pricing lookup, USD cost computation from ingested `session.usage` ledger
//!   events, and solo daily/session USD runaway circuit breakers run 100% locally
//!   and sign-in-free (`requires_sign_in: false`, `paywalled: false`, zero network).

use crate::ipc_error::CommandError;
use crate::ledger::{query_readonly_page, EventQuery, LedgerError, LedgerEvent};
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
    crate::path_layout::config_dir()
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
    /// Five-minute cache writes; see [`ONE_HOUR_CACHE_WRITE_MULTIPLE`].
    pub cache_write_per_m_usd: f64,
    /// The rates of a response whose prompt was long, for a model that has them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_prompt: Option<LongPromptPricing>,
    /// USD for one web search the provider ran.
    #[serde(default)]
    pub web_search_usd: f64,
}

/// The rates for every token of a response whose whole prompt, cached tokens
/// included, is over `above_tokens`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LongPromptPricing {
    pub above_tokens: u64,
    pub input_per_m_usd: f64,
    pub output_per_m_usd: f64,
    pub cache_read_per_m_usd: f64,
    pub cache_write_per_m_usd: f64,
}

/// A one-hour cache write costs this many times the model's input rate, on
/// every Claude model (the only ones whose transcripts report such writes).
const ONE_HOUR_CACHE_WRITE_MULTIPLE: f64 = 2.0;

fn listed(id: &str, provider: &str, [input, output, read, write]: [f64; 4]) -> ModelPricing {
    ModelPricing {
        model_id: id.into(),
        provider: provider.into(),
        input_per_m_usd: input,
        output_per_m_usd: output,
        cache_read_per_m_usd: read,
        cache_write_per_m_usd: write,
        long_prompt: None,
        web_search_usd: 0.0,
    }
}

/// Every Claude model writes the five-minute cache at 1.25 times its input rate
/// and is charged $10 per 1,000 web searches.
fn claude(id: &str, input: f64, output: f64, cache_read: f64) -> ModelPricing {
    ModelPricing {
        web_search_usd: 0.01,
        ..listed(id, "anthropic", [input, output, cache_read, input * 1.25])
    }
}

/// An OpenAI model charged at its long-context rates over 272,000 input tokens:
/// 1.5 times the output rate and twice the others.
fn openai_long(id: &str, rates: [f64; 4]) -> ModelPricing {
    let [input, output, read, write] = rates;
    ModelPricing {
        long_prompt: Some(LongPromptPricing {
            above_tokens: 272_000,
            input_per_m_usd: input * 2.0,
            output_per_m_usd: output * 1.5,
            cache_read_per_m_usd: read * 2.0,
            cache_write_per_m_usd: write * 2.0,
        }),
        ..listed(id, "openai", rates)
    }
}

/// Embedded baseline `models.dev` pricing catalog (Claude / OpenAI / Gemini / Mavi).
///
/// A model's dated and suffixed names resolve to its entry by prefix, so a new
/// version needs its own entry or it is priced as the one its name begins with.
pub fn baseline_pricing_catalog() -> Vec<ModelPricing> {
    vec![
        // Anthropic Claude (platform.claude.com/docs/en/about-claude/pricing)
        claude("claude-fable-5-2", 8.0, 40.0, 0.2),
        claude("claude-fable-5-1", 10.0, 50.0, 0.25),
        claude("claude-fable-5", 10.0, 50.0, 1.0),
        claude("claude-mythos-5-2", 8.0, 40.0, 0.2),
        claude("claude-mythos-5-1", 10.0, 50.0, 0.25),
        claude("claude-mythos-5", 10.0, 50.0, 1.0),
        claude("claude-opus-5-6", 4.0, 20.0, 0.2),
        claude("claude-opus-5-5", 4.0, 20.0, 0.2),
        claude("claude-opus-5", 5.0, 25.0, 0.5),
        claude("claude-opus-4-8", 5.0, 25.0, 0.5),
        claude("claude-opus-4-7", 5.0, 25.0, 0.5),
        claude("claude-opus-4-6", 5.0, 25.0, 0.5),
        claude("claude-opus-4-5", 5.0, 25.0, 0.5),
        claude("claude-opus-4", 15.0, 75.0, 1.5),
        claude("claude-sonnet-5-6", 2.0, 10.0, 0.1),
        claude("claude-sonnet-5-5", 2.0, 10.0, 0.1),
        claude("claude-sonnet-5", 2.0, 10.0, 0.2),
        claude("claude-sonnet-4-6", 3.0, 15.0, 0.3),
        claude("claude-sonnet-4", 3.0, 15.0, 0.3),
        claude("claude-3-7-sonnet", 3.0, 15.0, 0.3),
        claude("claude-3-5-sonnet", 3.0, 15.0, 0.3),
        ModelPricing {
            long_prompt: Some(LongPromptPricing {
                above_tokens: 100_000,
                input_per_m_usd: 0.5,
                output_per_m_usd: 2.5,
                cache_read_per_m_usd: 0.05,
                cache_write_per_m_usd: 0.625,
            }),
            ..claude("claude-haiku-5-5", 0.1, 0.5, 0.01)
        },
        claude("claude-haiku-4-5", 1.0, 5.0, 0.1),
        claude("claude-3-5-haiku", 0.8, 4.0, 0.08),
        // OpenAI / Codex (developers.openai.com/api/docs/pricing)
        openai_long("gpt-6.3-astra", [8.0, 40.0, 0.4, 10.0]),
        openai_long("gpt-6.2-astra", [8.0, 40.0, 0.4, 10.0]),
        openai_long("gpt-6.2-sol", [2.0, 10.0, 0.1, 2.5]),
        openai_long("gpt-6.1-sol", [2.0, 10.0, 0.1, 2.5]),
        openai_long("gpt-6.1-terra", [1.0, 5.0, 0.05, 1.25]),
        openai_long("gpt-6-astra", [10.0, 50.0, 1.0, 12.5]),
        openai_long("gpt-6-sol", [2.0, 10.0, 0.2, 2.5]),
        openai_long("gpt-6-luna", [0.1, 0.5, 0.01, 0.125]),
        // `gpt-5.6` is an alias of `gpt-5.6-sol`.
        openai_long("gpt-5.6", [5.0, 30.0, 0.5, 6.25]),
        openai_long("gpt-5.6-terra", [2.0, 12.0, 0.2, 2.5]),
        openai_long("gpt-5.6-luna", [0.2, 1.2, 0.02, 0.25]),
        openai_long("gpt-5.5", [5.0, 30.0, 0.5, 5.0]),
        openai_long("gpt-5.4", [2.5, 15.0, 0.25, 2.5]),
        listed("gpt-5.4-mini", "openai", [0.75, 4.5, 0.075, 0.75]),
        listed("gpt-5.4-nano", "openai", [0.2, 1.25, 0.02, 0.2]),
        listed("gpt-5.3-codex", "openai", [1.75, 14.0, 0.175, 1.75]),
        listed("gpt-5.2", "openai", [1.75, 14.0, 0.175, 1.75]),
        listed("gpt-5.1", "openai", [1.25, 10.0, 0.125, 1.25]),
        listed("gpt-5", "openai", [1.25, 10.0, 0.125, 1.25]),
        listed("gpt-5-mini", "openai", [0.25, 2.0, 0.025, 0.25]),
        listed("gpt-4.1", "openai", [2.0, 8.0, 0.5, 2.0]),
        listed("gpt-4.1-mini", "openai", [0.4, 1.6, 0.1, 0.4]),
        listed("gpt-4o", "openai", [2.5, 10.0, 1.25, 2.5]),
        listed("gpt-4o-mini", "openai", [0.15, 0.6, 0.075, 0.15]),
        listed("o3", "openai", [2.0, 8.0, 0.5, 2.0]),
        listed("o4-mini", "openai", [1.1, 4.4, 0.275, 1.1]),
        listed("codex-mini", "openai", [1.5, 6.0, 0.375, 1.5]),
        // Google Gemini
        listed("gemini-2.5-pro", "google", [1.25, 10.0, 0.31, 1.25]),
        listed("gemini-2.5-flash", "google", [0.15, 0.6, 0.0375, 0.15]),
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
                && m.web_search_usd.is_finite()
                && m.web_search_usd >= 0.0
                && m.long_prompt.as_ref().is_none_or(|long| {
                    [
                        (long.input_per_m_usd, min_rate),
                        (long.output_per_m_usd, min_rate),
                        (long.cache_read_per_m_usd, 0.0),
                        (long.cache_write_per_m_usd, 0.0),
                    ]
                    .iter()
                    .all(|(rate, min)| rate.is_finite() && rate >= min)
                })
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
    /// The part of `cache_creation` written to the one-hour cache.
    #[serde(default)]
    pub cache_creation_1h: u64,
    #[serde(default)]
    pub web_search_requests: u64,
}

/// Computes exact cost in nanodollars (`USD * 1e9`) of one response from its
/// token usage and `models.dev` pricing. Never pass a sum of responses: which
/// rates apply depends on the length of each one's prompt.
pub fn compute_cost_nano_usd(usage: TokenUsage, pricing: &ModelPricing) -> u64 {
    let prompt = usage
        .input
        .saturating_add(usage.cache_read)
        .saturating_add(usage.cache_creation);
    let [input, output, cache_read, cache_write] = match &pricing.long_prompt {
        Some(long) if prompt > long.above_tokens => [
            long.input_per_m_usd,
            long.output_per_m_usd,
            long.cache_read_per_m_usd,
            long.cache_write_per_m_usd,
        ],
        _ => [
            pricing.input_per_m_usd,
            pricing.output_per_m_usd,
            pricing.cache_read_per_m_usd,
            pricing.cache_write_per_m_usd,
        ],
    };
    let write_1h = usage.cache_creation_1h.min(usage.cache_creation);
    let write_5m = usage.cache_creation - write_1h;
    let usd = (usage.input as f64 / 1_000_000.0) * input
        + (usage.output as f64 / 1_000_000.0) * output
        + (usage.cache_read as f64 / 1_000_000.0) * cache_read
        + (write_5m as f64 / 1_000_000.0) * cache_write
        + (write_1h as f64 / 1_000_000.0) * input * ONE_HOUR_CACHE_WRITE_MULTIPLE
        + usage.web_search_requests as f64 * pricing.web_search_usd;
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
    /// Whether a reached cap stops agents instead of only turning the
    /// indicator red. Off until the person turns it on, a file saved before
    /// it existed included. It does nothing while `enabled` is off.
    #[serde(default)]
    pub enforce: bool,
}

impl Default for SpendBreakerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            daily_cap_usd: Some(25.0),
            session_cap_usd: Some(5.0),
            enforce: false,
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

/// The saved settings: `None` when nothing was ever saved, `Err` when there is
/// a file and it does not say what the person chose. The caps are not judged.
fn read_breaker_file(config_dir: Option<&Path>) -> Result<Option<SpendBreakerConfig>, String> {
    let Some(dir) = config_dir else {
        return Ok(None);
    };
    let path = dir.join(SPEND_BREAKERS_FILE);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    if !meta.is_file() || meta.len() > MAX_CONFIG_BYTES {
        return Err(format!("{} is not a settings file", path.display()));
    }
    let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|e| format!("{}: {e}", path.display()))
}

pub fn load_breaker_config_in_dir(config_dir: Option<&Path>) -> SpendBreakerConfig {
    match read_breaker_file(config_dir) {
        Ok(Some(cfg)) if validate_breaker_config(&cfg).is_ok() => cfg,
        _ => SpendBreakerConfig::default(),
    }
}

/// The saved caps for the settings card, and what is wrong with the file they
/// came from. Needs no repository and no ledger, so the switch can be turned
/// off whatever state those are in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpendBreakerSettings {
    pub config: SpendBreakerConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

pub fn breaker_settings_in_dir(config_dir: Option<&Path>) -> SpendBreakerSettings {
    match read_breaker_file(config_dir) {
        Err(why) => SpendBreakerSettings {
            config: SpendBreakerConfig::default(),
            problem: Some(format!(
                "Waylode couldn't read the saved spend limits, so no limit is applied. Saving here replaces the file. ({why})"
            )),
        },
        // Shown as saved, so a bad cap can be corrected where it stands.
        Ok(Some(config)) => {
            let problem = validate_breaker_config(&config).err().map(|why| {
                let effect = if config.enabled && config.enforce {
                    "Agents are stopped until this is corrected."
                } else {
                    "The default caps are used until this is corrected."
                };
                format!("The saved spend limits are not valid: {why} {effect}")
            });
            SpendBreakerSettings { config, problem }
        }
        Ok(None) => SpendBreakerSettings {
            config: SpendBreakerConfig::default(),
            problem: None,
        },
    }
}

pub fn breaker_settings() -> SpendBreakerSettings {
    breaker_settings_in_dir(effective_config_dir().as_deref())
}

/// The caps to hold agents to, when the person turned that on: both switches
/// on, and at least one cap set. The caps are returned as saved, valid or not
/// ([`judge`] refuses the ones it cannot use). `Err` when the file cannot be
/// read, which never switches enforcement on: the person may not have it on.
pub fn load_enforcement_in_dir(
    config_dir: Option<&Path>,
) -> Result<Option<SpendBreakerConfig>, String> {
    Ok(read_breaker_file(config_dir)?.filter(|cfg| {
        cfg.enabled && cfg.enforce && (cfg.daily_cap_usd.is_some() || cfg.session_cap_usd.is_some())
    }))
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
    /// Timestamp of the session's newest usage row in the period.
    #[serde(default)]
    pub last_activity_ts: String,
    /// Input plus cached tokens of the session's own newest usage row alone:
    /// what its context window held on the latest turn, where the totals above
    /// are cumulative. A subagent's rows are filed under this session but fill
    /// another window, so they are skipped; 0 when the period has no own row.
    #[serde(default)]
    pub last_turn_context_tokens: u64,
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
    #[serde(default)]
    pub today_input_tokens: u64,
    #[serde(default)]
    pub today_output_tokens: u64,
    #[serde(default)]
    pub today_cache_read_tokens: u64,
    #[serde(default)]
    pub today_cache_creation_tokens: u64,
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
        cache_creation_1h: u.get("cache_creation_1h").map(json_token_u64).unwrap_or(0),
        web_search_requests: u
            .get("web_search_requests")
            .map(json_token_u64)
            .unwrap_or(0),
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

/// Whether the row is a subagent's: its transcript rows carry the parent's
/// `session_id` and name the subagent in `detail.subagent_id`.
fn is_subagent_detail(detail_json: Option<&str>) -> bool {
    detail_json
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .is_some_and(|val| val.get("subagent_id").is_some_and(|id| id.is_string()))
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
                .filter(|s| s.tripped && cap > 0.0)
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

/// Hands every `session.usage` row at or after `since_ts` to `each`, oldest
/// first. `Ok(false)` when it stopped with rows still unread.
fn each_usage_row(
    repo: &str,
    since_ts: &str,
    mut each: impl FnMut(&LedgerEvent),
) -> Result<bool, LedgerError> {
    let mut after_id: i64 = 0;
    for _ in 0..MAX_LEDGER_PAGES {
        let query = EventQuery {
            after: after_id,
            limit: LEDGER_PAGE_SIZE,
            descending: false,
            since_ts: Some(since_ts.to_string()),
            action: Some("session.usage".to_string()),
            ..Default::default()
        };
        let page = match query_readonly_page(repo, &query, MAX_LEDGER_READ_BYTES) {
            Ok(Some(page)) => page,
            Ok(None) => return Ok(true),
            // A ledger file whose schema is not written yet (its first open is
            // still creating it) records nothing: zero spend, not a failure.
            Err(e) if e.code == "not_initialised" => return Ok(true),
            Err(e) => return Err(e),
        };
        let more = page.more || page.byte_capped;
        let mut last_id = after_id;
        for ev in &page.events {
            last_id = last_id.max(ev.id);
            each(ev);
        }
        if !more {
            return Ok(true);
        }
        if last_id <= after_id {
            return Ok(false);
        }
        after_id = last_id;
    }
    Ok(false)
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
        today_cost_nano: u64,
        has_today_usage: bool,
        last_activity_ts: String,
        last_turn_ts: String,
        last_turn_id: i64,
        last_turn_context_tokens: u64,
    }
    let mut by_session: BTreeMap<String, SessionAccum> = BTreeMap::new();

    let period_since_ts = format!("{period_ym}-01T00:00:00");
    each_usage_row(&repo_str, &period_since_ts, |ev| {
        if !ev.ts_utc.starts_with(&period_ym) {
            return;
        }
        let Some((usage, model_opt)) = parse_usage_detail(ev.detail_json.as_deref()) else {
            return;
        };
        let agent_kind = sanitize_agent_kind(ev.actor_id.as_deref().unwrap_or(&ev.actor_kind));
        let pricing = resolve_model_pricing(&catalog, model_opt.as_deref(), &agent_kind);
        let nano = compute_cost_nano_usd(usage, pricing);

        let is_today = ev.ts_utc.starts_with(today_prefix);
        month_nano = month_nano.saturating_add(nano);
        if is_today {
            today_nano = today_nano.saturating_add(nano);
            today_input = today_input.saturating_add(usage.input);
            today_output = today_output.saturating_add(usage.output);
            today_cache_read = today_cache_read.saturating_add(usage.cache_read);
            today_cache_creation = today_cache_creation.saturating_add(usage.cache_creation);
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
        if is_today {
            entry.has_today_usage = true;
            entry.today_cost_nano = entry.today_cost_nano.saturating_add(nano);
        }
        if ev.ts_utc > entry.last_activity_ts {
            entry.last_activity_ts.clone_from(&ev.ts_utc);
        }
        let is_newer_turn = (&ev.ts_utc, ev.id) >= (&entry.last_turn_ts, entry.last_turn_id);
        if is_newer_turn && !is_subagent_detail(ev.detail_json.as_deref()) {
            entry.last_turn_ts.clone_from(&ev.ts_utc);
            entry.last_turn_id = ev.id;
            entry.last_turn_context_tokens = usage
                .input
                .saturating_add(usage.cache_read)
                .saturating_add(usage.cache_creation);
        }
    })
    .map_err(|e| CommandError::plain(format!("Could not read ledger for spend summary: {e}")))?;

    let session_cap = if breakers.enabled {
        breakers.session_cap_usd
    } else {
        None
    };
    let mut sessions: Vec<SessionSpendRow> = by_session
        .into_iter()
        .map(|(session_id, acc)| {
            let cost_usd = nano_to_usd(acc.cost_nano);
            let today_session_usd = nano_to_usd(acc.today_cost_nano);
            let tripped = acc.has_today_usage
                && session_cap.is_some_and(|cap| cap > 0.0 && today_session_usd >= cap);
            SessionSpendRow {
                session_id,
                agent_kind: acc.agent_kind,
                model: acc.model,
                input_tokens: acc.usage.input,
                output_tokens: acc.usage.output,
                cache_read_tokens: acc.usage.cache_read,
                cache_creation_tokens: acc.usage.cache_creation,
                last_activity_ts: acc.last_activity_ts,
                last_turn_context_tokens: acc.last_turn_context_tokens,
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
        today_input_tokens: today_input,
        today_output_tokens: today_output,
        today_cache_read_tokens: today_cache_read,
        today_cache_creation_tokens: today_cache_creation,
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
pub(super) fn resolve_git_root_from_path(raw: &str) -> Option<String> {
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

/// The code of a refusal because a cap was reached.
pub const TRIPPED: &str = "spend_breaker_tripped";
/// The code of a refusal because the spend could not be worked out.
pub const UNREADABLE: &str = "spend_breaker_unreadable";

const WAY_OUT: &str =
    "Raise the cap or turn off \"Stop agents at these caps\" in Settings > Agents to continue.";

/// Why an agent is stopped at a spend cap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// [`TRIPPED`] or [`UNREADABLE`].
    pub code: &'static str,
    pub reason: String,
}

impl Refusal {
    fn unreadable(reason: impl Into<String>) -> Self {
        Self {
            code: UNREADABLE,
            reason: reason.into(),
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.reason)
    }
}

/// What the spend caps say of work an agent is about to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gate {
    /// Nothing is enforced, nothing is spent up, or this is no repository.
    Pass,
    /// The caps are on and this was not held to them, and why.
    Notice(String),
    Refuse(Refusal),
}

/// The repository `cwd` is in, then the one `file_path` is in when it is
/// another.
fn roots_of(cwd: &str, file_path: &str) -> Vec<String> {
    let mut roots: Vec<String> = resolve_git_root_from_path(cwd).into_iter().collect();
    let raw = file_path.trim();
    if !raw.is_empty() {
        let target = Path::new(raw);
        let file = if target.is_absolute() || cwd.trim().is_empty() {
            target.to_path_buf()
        } else {
            Path::new(cwd.trim()).join(target)
        };
        if let Some(root) = resolve_git_root_from_path(&file.to_string_lossy()) {
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
    }
    roots
}

/// Holds one piece of an agent's work to the caps in `cfg`
/// ([`load_enforcement_in_dir`]): the repository's spend today against the
/// daily cap, and `session_id`'s own spend today against the per-session one.
/// No session, or another one's spend, never trips the per-session cap.
///
/// A ledger that cannot be read refuses: the person asked for a stop, and
/// "could not check" is not "under the cap". A repository Waylode may not read
/// at all, because nobody trusted it, is said and let through.
pub fn judge(
    cfg: &SpendBreakerConfig,
    cwd: &str,
    file_path: &str,
    session_id: &str,
    config_dir: Option<&Path>,
) -> Gate {
    let roots = roots_of(cwd, file_path);
    if roots.is_empty() {
        return Gate::Pass;
    }
    if let Err(why) = validate_breaker_config(cfg) {
        return Gate::Refuse(Refusal::unreadable(format!(
            "The spend caps saved in {SPEND_BREAKERS_FILE} are not valid: {why} Correct them, or turn off \"Stop agents at these caps\", in Settings > Agents to continue."
        )));
    }
    let mut notice = None;
    for root in &roots {
        match judge_root(cfg, root, session_id.trim(), config_dir) {
            Gate::Pass => {}
            Gate::Notice(why) => {
                notice.get_or_insert(why);
            }
            refused @ Gate::Refuse(_) => return refused,
        }
    }
    notice.map_or(Gate::Pass, Gate::Notice)
}

/// One session's and one repository's spend today, in nanodollars.
#[derive(Default)]
struct TodaySpend {
    repository: u64,
    session: u64,
}

fn judge_root(
    cfg: &SpendBreakerConfig,
    root: &str,
    session_id: &str,
    config_dir: Option<&Path>,
) -> Gate {
    let ledger_root = match ledger_root_of(root) {
        Ok(ledger_root) => ledger_root,
        Err(why) if crate::repository_trust::refused(&why) => {
            return Gate::Notice(format!(
                "Waylode did not check the AI spend caps for {root}, because nobody has trusted this repository in Waylode."
            ));
        }
        Err(why) => {
            return Gate::Refuse(Refusal::unreadable(format!(
                "Waylode couldn't find the usage record of {root} ({why}), and agents stop when spend can't be checked. Turn off \"Stop agents at these caps\" in Settings > Agents to continue."
            )));
        }
    };
    let read = today_spend(&ledger_root, session_id, config_dir).or_else(|_| {
        // Another process may be in the middle of writing it.
        std::thread::sleep(std::time::Duration::from_millis(100));
        today_spend(&ledger_root, session_id, config_dir)
    });
    let spent = match read {
        Ok(spent) => spent,
        Err(why) => {
            return Gate::Refuse(Refusal::unreadable(format!(
                "Waylode couldn't read the usage record {} ({why}), and agents stop when spend can't be checked. Turn off \"Stop agents at these caps\" in Settings > Agents to continue.",
                crate::ledger::ledger_path(&ledger_root).display()
            )));
        }
    };
    let today = nano_to_usd(spent.repository);
    if let Some(cap) = cfg.daily_cap_usd.filter(|cap| today >= *cap) {
        return Gate::Refuse(Refusal {
            code: TRIPPED,
            reason: format!(
                "Daily AI spend cap reached for this repository (about ${today:.2} of ${cap:.2}). {WAY_OUT}"
            ),
        });
    }
    let session = nano_to_usd(spent.session);
    if !session_id.is_empty() {
        if let Some(refusal) = session_refusal(cfg, session) {
            return Gate::Refuse(refusal);
        }
    }
    Gate::Pass
}

/// The refusal of a session that has spent `spent_usd`, when that reaches the
/// per-session cap.
pub fn session_refusal(cfg: &SpendBreakerConfig, spent_usd: f64) -> Option<Refusal> {
    let cap = cfg.session_cap_usd.filter(|cap| spent_usd >= *cap)?;
    Some(Refusal {
        code: TRIPPED,
        reason: format!(
            "This session reached the per-session AI spend cap (about ${spent_usd:.2} of ${cap:.2}). {WAY_OUT}"
        ),
    })
}

/// The checkout whose ledger holds the usage of the repository at `root`: the
/// primary working tree, which catch-up writes every linked worktree's
/// sessions to. Read from the repository's own files, because a hook asks on
/// every command; Git is asked only when those cannot say.
fn ledger_root_of(root: &str) -> Result<String, String> {
    let repo = crate::engine::git_cli::validate_repo_git_safe(root)
        .map_err(CommandError::into_message)?
        .to_string_lossy()
        .into_owned();
    let pair = crate::engine::worktree::admit_worktree_pair_git_safe(&repo, &repo)
        .map_err(CommandError::into_message)?;
    if let Some(primary) = pair
        .registered_checkouts()
        .and_then(|checkouts| checkouts.into_iter().next())
    {
        return Ok(primary.to_string_lossy().into_owned());
    }
    crate::ledger::bindings::repository_address_readonly(&repo)
        .map(|address| address.anchor)
        .map_err(|error| error.to_string())
}

fn today_spend(
    repo: &str,
    session_id: &str,
    config_dir: Option<&Path>,
) -> Result<TodaySpend, String> {
    let (today, _) = utc_today_and_period();
    let (catalog, _) = load_pricing_catalog(config_dir);
    let mut spent = TodaySpend::default();
    let complete = each_usage_row(repo, &format!("{today}T00:00:00"), |ev| {
        if !ev.ts_utc.starts_with(&today) {
            return;
        }
        let Some((usage, model)) = parse_usage_detail(ev.detail_json.as_deref()) else {
            return;
        };
        let agent_kind = sanitize_agent_kind(ev.actor_id.as_deref().unwrap_or(&ev.actor_kind));
        let pricing = resolve_model_pricing(&catalog, model.as_deref(), &agent_kind);
        let nano = compute_cost_nano_usd(usage, pricing);
        spent.repository = spent.repository.saturating_add(nano);
        if !session_id.is_empty() && ev.session_id.as_deref().map(str::trim) == Some(session_id) {
            spent.session = spent.session.saturating_add(nano);
        }
    })
    .map_err(|error| error.to_string())?;
    if !complete {
        return Err("it holds more than can be read at once".to_string());
    }
    Ok(spent)
}

/// [`judge`] with the caps read from `config_dir`: [`Gate::Pass`] while the
/// person has not turned enforcement on. Settings that cannot be read are a
/// notice, never a refusal.
pub fn gate_in_dir(
    cwd: &str,
    file_path: &str,
    session_id: &str,
    config_dir: Option<&Path>,
) -> Gate {
    match load_enforcement_in_dir(config_dir) {
        Ok(None) => Gate::Pass,
        Ok(Some(cfg)) => judge(&cfg, cwd, file_path, session_id, config_dir),
        Err(why) => {
            log::warn!(target: "spend", "spend limits not applied: {why}");
            Gate::Notice(
                "Waylode couldn't read the spend limit settings, so no limit was applied."
                    .to_string(),
            )
        }
    }
}

/// The caps, asked by the app before it starts an agent in `repo` or gives one
/// more work. `Ok(Some)` is a notice to show: the work goes on unchecked.
pub fn gate_app_start(repo: &str, session_id: &str) -> Result<Option<String>, Refusal> {
    let config_dir = effective_config_dir();
    match gate_in_dir(repo, "", session_id, config_dir.as_deref()) {
        Gate::Pass => Ok(None),
        Gate::Notice(why) => {
            log::warn!(target: "spend", "an agent was not held to the spend caps: {why}");
            Ok(Some(why))
        }
        Gate::Refuse(refusal) => Err(refusal),
    }
}

/// [`gate_app_start`] after catching up on `repo`'s transcripts, so the answer
/// is about usage up to now. The catch-up runs only while the caps are
/// enforced. It is bounded and shared with a pass that just finished, but can
/// still take seconds, so a caller answering an agent on a deadline uses
/// [`gate_app_start`].
pub fn gate_app_start_fresh(repo: &str, session_id: &str) -> Result<Option<String>, Refusal> {
    let config_dir = effective_config_dir();
    if matches!(load_enforcement_in_dir(config_dir.as_deref()), Ok(Some(_))) {
        catch_up(repo);
    }
    gate_app_start(repo, session_id)
}

fn catch_up(repo: &str) {
    if let Some(root) = resolve_git_root_from_path(repo) {
        if crate::engine::git_cli::validate_repo(&root).is_ok() {
            let _ = crate::ingest::catch_up_coalesced(&root);
        }
    }
}

/// Why a turn nobody is there to send may not go to `repo` now, if it may not.
/// Held to the caps whether or not agents are stopped at them, and refused when
/// they are on and cannot be checked. `live_cost_usd` is what the agent itself
/// reported. Catches up on the usage first, which can take seconds.
pub fn unattended_refusal(repo: &str, session_id: &str, live_cost_usd: f64) -> Option<String> {
    let config_dir = effective_config_dir();
    let settings = breaker_settings_in_dir(config_dir.as_deref());
    let cfg = settings.config;
    if !cfg.enabled {
        return None;
    }
    if settings.problem.is_some() {
        return Some("The saved spend limits can't be used.".into());
    }
    if let Some(refusal) = session_refusal(&cfg, live_cost_usd) {
        return Some(without_way_out(&refusal));
    }
    catch_up(repo);
    match judge(&cfg, repo, "", session_id, config_dir.as_deref()) {
        Gate::Pass => None,
        Gate::Notice(why) => Some(why),
        Gate::Refuse(refusal) if refusal.code == TRIPPED => Some(without_way_out(&refusal)),
        Gate::Refuse(refusal) => {
            log::warn!(target: "spend", "an unattended turn was not sent: {}", refusal.reason);
            Some("What was spent today couldn't be worked out.".into())
        }
    }
}

/// The reason alone: [`WAY_OUT`] is about a switch that may be off.
fn without_way_out(refusal: &Refusal) -> String {
    let reason = refusal.reason.as_str();
    reason
        .strip_suffix(WAY_OUT)
        .unwrap_or(reason)
        .trim_end()
        .to_owned()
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

    /// The gate's refusal as a hook prints it.
    fn hook_refusal_in_dir(cwd: &str, session: &str, dir: Option<&Path>) -> Option<String> {
        hook_refusal_for_target_in_dir(cwd, "", session, dir)
    }

    fn hook_refusal_for_target_in_dir(
        cwd: &str,
        file: &str,
        session: &str,
        dir: Option<&Path>,
    ) -> Option<String> {
        match gate_in_dir(cwd, file, session, dir) {
            Gate::Pass => None,
            Gate::Notice(why) => panic!("not checked: {why}"),
            Gate::Refuse(refusal) => Some(refusal.to_string()),
        }
    }

    /// A trusted repository, and its path as the ledger spells it.
    fn trusted_repo() -> (tempfile::TempDir, String) {
        let repo = crate::test_support::git_repo();
        let path = repo.path().canonicalize().unwrap();
        (repo, path.to_string_lossy().into_owned())
    }

    /// Records $1.35 of Claude usage for `session` in `repo`.
    fn spend_some(repo: &str, session: &str) {
        append(Draft {
            repo_path: repo.into(),
            action: "session.usage".into(),
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some("claude".into()),
            session_id: Some(session.into()),
            outcome: Some(Outcome::Ok),
            detail_json: Some(
                serde_json::json!({
                    "model": "claude-sonnet-4-6",
                    "usage": { "input": 200_000, "output": 50_000 }
                })
                .to_string(),
            ),
            ..Default::default()
        })
        .unwrap();
    }

    fn save(dir: &Path, enforce: bool, daily: Option<f64>, session: Option<f64>) {
        let cfg = SpendBreakerConfig {
            enabled: true,
            daily_cap_usd: daily,
            session_cap_usd: session,
            enforce,
        };
        save_breaker_config_in_dir(dir, &cfg).unwrap();
    }

    #[test]
    fn nothing_is_refused_until_the_person_turns_enforcement_on() {
        let dir = tempfile::tempdir().unwrap();
        let (_repo, repo) = trusted_repo();
        spend_some(&repo, "s");
        let gate = || gate_in_dir(&repo, "", "s", Some(dir.path()));

        // No file, then one saved before the switch existed.
        assert_eq!(gate(), Gate::Pass);
        let file = dir.path().join(SPEND_BREAKERS_FILE);
        std::fs::write(&file, r#"{"enabled":true,"daily_cap_usd":1.0}"#).unwrap();
        assert!(!load_breaker_config_in_dir(Some(dir.path())).enforce);
        assert_eq!(gate(), Gate::Pass);
        assert!(!SpendBreakerConfig::default().enforce);

        // The switch does nothing while the breakers themselves are off, or
        // with no cap to reach.
        let off = r#"{"enabled":false,"enforce":true,"daily_cap_usd":1.0}"#;
        std::fs::write(&file, off).unwrap();
        assert_eq!(gate(), Gate::Pass);
        save(dir.path(), true, None, None);
        assert_eq!(gate(), Gate::Pass);

        save(dir.path(), true, Some(1.0), None);
        assert!(matches!(gate(), Gate::Refuse(r) if r.code == TRIPPED));
    }

    #[test]
    fn a_session_cap_stops_that_session_and_no_other() {
        let dir = tempfile::tempdir().unwrap();
        let (_repo, repo) = trusted_repo();
        spend_some(&repo, "busy");
        save(dir.path(), true, Some(50.0), Some(1.0));
        assert!(hook_refusal_in_dir(&repo, "busy", Some(dir.path())).is_some());
        assert_eq!(hook_refusal_in_dir(&repo, "fresh", Some(dir.path())), None);
        assert_eq!(hook_refusal_in_dir(&repo, "", Some(dir.path())), None);
    }

    #[test]
    fn a_linked_worktree_is_held_to_its_repositorys_spend() {
        let dir = tempfile::tempdir().unwrap();
        let (main, _parked, linked) = crate::test_support::repo_with_worktrees(1);
        crate::test_support::trust_repo(main.path());
        let main = main.path().canonicalize().unwrap();
        spend_some(&main.to_string_lossy(), "s");
        save(dir.path(), true, Some(1.0), None);
        let lane = linked[0].to_string_lossy().into_owned();
        assert!(hook_refusal_in_dir(&lane, "other", Some(dir.path())).is_some());
    }

    #[test]
    fn settings_that_cannot_be_read_are_a_notice_and_bad_caps_a_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let (_repo, repo) = trusted_repo();
        let file = dir.path().join(SPEND_BREAKERS_FILE);
        std::fs::write(&file, "{not json").unwrap();
        assert!(matches!(
            gate_in_dir(&repo, "", "s", Some(dir.path())),
            Gate::Notice(why) if why.contains("no limit was applied")
        ));
        let shown = breaker_settings_in_dir(Some(dir.path()));
        assert!(!shown.config.enforce);
        assert!(shown.problem.unwrap().contains("couldn't read"));

        let bad = r#"{"enabled":true,"enforce":true,"daily_cap_usd":-1.0}"#;
        std::fs::write(&file, bad).unwrap();
        let refusal = hook_refusal_in_dir(&repo, "s", Some(dir.path())).unwrap();
        assert!(refusal.contains(UNREADABLE), "{refusal}");
        let shown = breaker_settings_in_dir(Some(dir.path()));
        assert!(shown.config.enforce);
        assert!(shown.problem.unwrap().contains("not valid"));

        std::fs::remove_file(&file).unwrap();
        let shown = breaker_settings_in_dir(Some(dir.path()));
        assert_eq!((shown.config, shown.problem), (Default::default(), None));
    }

    #[test]
    fn an_untrusted_repository_is_said_and_a_plain_folder_is_not() {
        let dir = tempfile::tempdir().unwrap();
        save(dir.path(), true, Some(1.0), Some(1.0));
        let repo = tempfile::tempdir().unwrap();
        // `git_in` would trust what it creates.
        crate::test_support::git_stdout(repo.path(), &["init", "-q"]);
        crate::test_support::name_a_program(repo.path());
        let path = repo.path().to_string_lossy().into_owned();
        assert!(matches!(
            gate_in_dir(&path, "", "s", Some(dir.path())),
            Gate::Notice(why) if why.contains("trusted")
        ));
        let plain = tempfile::tempdir().unwrap();
        let plain = plain.path().to_string_lossy().into_owned();
        assert_eq!(gate_in_dir(&plain, "", "s", Some(dir.path())), Gate::Pass);
    }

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
                ..TokenUsage::default()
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
    fn a_response_costs_what_claude_code_reported_for_it() {
        // Two results of one recorded session: Claude Code's own `costUSD`
        // beside the counts it was worked out from.
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../src/lib/mavi/__fixtures__/deny-interrupt.jsonl");
        let raw = std::fs::read_to_string(fixture).unwrap();
        let catalog = baseline_pricing_catalog();
        let mut checked = 0;
        for line in raw.lines() {
            let record: serde_json::Value = serde_json::from_str(line).unwrap();
            let Some(models) = record["modelUsage"].as_object() else {
                continue;
            };
            for (model, counts) in models {
                let count = |key: &str| counts[key].as_u64().unwrap();
                let usage = TokenUsage {
                    input: count("inputTokens"),
                    output: count("outputTokens"),
                    cache_read: count("cacheReadInputTokens"),
                    cache_creation: count("cacheCreationInputTokens"),
                    cache_creation_1h: count("cacheCreationEphemeral1hInputTokens"),
                    web_search_requests: count("webSearchRequests"),
                };
                let pricing = resolve_model_pricing(&catalog, Some(model), "claude");
                assert_eq!(&pricing.model_id, model);
                let cost = nano_to_usd(compute_cost_nano_usd(usage, pricing));
                let billed = counts["costUSD"].as_f64().unwrap();
                assert!((cost - billed).abs() < 1e-8, "{cost} for {billed}");
                checked += 1;
            }
        }
        assert_eq!(checked, 2);
    }

    #[test]
    fn long_prompts_web_searches_and_model_names_are_priced_from_the_list() {
        let catalog = baseline_pricing_catalog();
        let cost = |model: &str, usage: TokenUsage| {
            compute_cost_nano_usd(
                usage,
                resolve_model_pricing(&catalog, Some(model), "claude"),
            )
        };
        // The threshold counts the whole prompt, cached tokens included, and
        // moves every rate.
        let prompt = |input: u64| TokenUsage {
            input,
            output: 10_000,
            cache_read: 50_000,
            ..TokenUsage::default()
        };
        assert_eq!(cost("claude-haiku-5-5", prompt(50_000)), 10_500_000);
        assert_eq!(cost("claude-haiku-5-5", prompt(50_001)), 52_500_500);
        let sol = |input| TokenUsage {
            input,
            output: 1_000,
            ..TokenUsage::default()
        };
        assert_eq!(cost("gpt-5.6-sol", sol(272_000)), 1_390_000_000);
        assert_eq!(cost("gpt-5.6-sol", sol(272_001)), 2_765_010_000);

        let searches = TokenUsage {
            web_search_requests: 3,
            ..TokenUsage::default()
        };
        assert_eq!(cost("claude-opus-5-5", searches), 30_000_000);

        // A newer version must not be priced as the older one its name begins with.
        for (name, id) in [
            ("claude-opus-5-6", "claude-opus-5-6"),
            ("claude-opus-4-5-20251101", "claude-opus-4-5"),
            ("claude-opus-4-1-20250805", "claude-opus-4"),
            ("claude-haiku-4-5-20251001", "claude-haiku-4-5"),
            ("gpt-5.6-sol", "gpt-5.6"),
            ("gpt-5.6-luna", "gpt-5.6-luna"),
            ("gpt-5.2-codex", "gpt-5.2"),
            ("gpt-5", "gpt-5"),
            ("gpt-5-codex", "gpt-5"),
            ("gpt-5-mini", "gpt-5-mini"),
        ] {
            assert_eq!(
                resolve_model_pricing(&catalog, Some(name), "claude").model_id,
                id
            );
        }
    }

    #[test]
    fn a_pricing_override_may_leave_out_or_must_validate_the_newer_rates() {
        let dir = tempfile::tempdir().unwrap();
        let load = |extra: serde_json::Value| {
            let mut model = serde_json::json!({
                "model_id": "custom", "provider": "x",
                "input_per_m_usd": 4.0, "output_per_m_usd": 20.0,
                "cache_read_per_m_usd": 0.4, "cache_write_per_m_usd": 5.0,
            });
            model
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            std::fs::write(
                dir.path().join(MODELS_PRICING_CACHE_FILE),
                serde_json::json!({ "models": [model] }).to_string(),
            )
            .unwrap();
            load_pricing_catalog(Some(dir.path()))
        };
        // A file written before these rates existed still loads.
        let (catalog, source) = load(serde_json::json!({}));
        assert_eq!(source, "models.dev_cache");
        let custom = resolve_model_pricing(&catalog, Some("custom"), "claude");
        assert_eq!(custom.long_prompt, None);
        let hour = TokenUsage {
            cache_creation: 1_000_000,
            cache_creation_1h: 1_000_000,
            ..TokenUsage::default()
        };
        assert_eq!(compute_cost_nano_usd(hour, custom), 8_000_000_000);

        for bad in [
            serde_json::json!({ "web_search_usd": -1.0 }),
            serde_json::json!({ "long_prompt": {
                "above_tokens": 1, "input_per_m_usd": -1.0, "output_per_m_usd": 1.0,
                "cache_read_per_m_usd": 1.0, "cache_write_per_m_usd": 1.0,
            }}),
        ] {
            assert_eq!(load(bad).1, "models.dev_baseline");
        }
    }

    #[test]
    fn a_recorded_model_prices_its_row_instead_of_the_agents_fallback() {
        let detail = serde_json::json!({
            "model": "claude-opus-5-5",
            "usage": {
                "input": 8, "output": 706, "cache_read": 134_014, "cache_creation": 24_259,
                "cache_creation_1h": 24_259, "web_search_requests": 1,
            }
        })
        .to_string();
        let (usage, model) = parse_usage_detail(Some(&detail)).unwrap();
        let catalog = baseline_pricing_catalog();
        let pricing = resolve_model_pricing(&catalog, model.as_deref(), "claude");
        // $0.2350268 of tokens and $0.01 for the search.
        assert_eq!(compute_cost_nano_usd(usage, pricing), 245_026_800);
    }

    #[test]
    fn a_ledger_file_with_no_schema_yet_is_zero_spend_not_an_unreadable_ledger() {
        let dir = tempfile::tempdir().unwrap();
        let repo = crate::test_support::git_repo();
        let repo_str = repo
            .path()
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let ledger = crate::ledger::ledger_path(&repo_str);
        std::fs::create_dir_all(ledger.parent().unwrap()).unwrap();
        std::fs::write(&ledger, b"").unwrap();

        let summary = spend_summary_in_dir(&repo_str, Some(dir.path()), None, None)
            .expect("nothing recorded is zero spend");
        assert_eq!(summary.total_input_tokens, 0);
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
                enforce: true,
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
        assert_eq!(summary.today_input_tokens, 400_000);
        assert_eq!(summary.today_output_tokens, 40_000);
        assert!(summary.today_cost_nano_usd > 0);
    }

    #[test]
    fn tracks_today_only_tokens_and_latest_turn_context_per_session() {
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

        // Six turns of one session, each holding about 30k tokens of context.
        for turn in 0..6u64 {
            append(Draft {
                repo_path: repo_str.clone(),
                action: "session.usage".into(),
                actor_kind: Some(ActorKind::Agent),
                actor_id: Some("claude".into()),
                session_id: Some("sess-multi".into()),
                outcome: Some(Outcome::Ok),
                detail_json: Some(
                    serde_json::json!({
                        "model": "claude-sonnet-4-6",
                        "usage": {
                            "input": 20_000,
                            "output": 2_000,
                            "cache_read": 8_000,
                            "cache_creation": 2_000 + turn
                        }
                    })
                    .to_string(),
                ),
                ..Default::default()
            })
            .unwrap();
        }

        // Read as today: the day's tokens equal the month's, and the latest-turn
        // context is the sixth turn alone (20k + 8k + 2005), not the 180k sum.
        let today_summary =
            spend_summary_in_dir(&repo_str, Some(dir.path()), Some(&today), Some(&period)).unwrap();
        assert_eq!(today_summary.today_input_tokens, 120_000);
        assert_eq!(today_summary.today_output_tokens, 12_000);
        assert_eq!(today_summary.today_cache_read_tokens, 48_000);
        assert_eq!(today_summary.today_cache_creation_tokens, 12_015);
        assert_eq!(today_summary.total_input_tokens, 120_000);

        let row = today_summary
            .sessions
            .iter()
            .find(|s| s.session_id == "sess-multi")
            .expect("multi-turn session row");
        assert!(!row.last_activity_ts.is_empty());
        assert_eq!(row.last_turn_context_tokens, 30_005);

        // Read as another day of the same month: the month's totals stand and
        // the day's are zero.
        let other_day = if today.ends_with("-01") {
            format!("{period}-02")
        } else {
            format!("{period}-01")
        };
        let other_day_summary =
            spend_summary_in_dir(&repo_str, Some(dir.path()), Some(&other_day), Some(&period))
                .unwrap();
        assert_eq!(other_day_summary.today_cost_nano_usd, 0);
        assert_eq!(other_day_summary.today_input_tokens, 0);
        assert_eq!(other_day_summary.today_output_tokens, 0);
        assert_eq!(other_day_summary.today_cache_read_tokens, 0);
        assert_eq!(other_day_summary.today_cache_creation_tokens, 0);
        assert_eq!(other_day_summary.total_input_tokens, 120_000);
        assert!(other_day_summary.month_cost_nano_usd > 0);
    }

    #[test]
    fn a_newer_subagent_row_counts_in_totals_but_not_in_latest_turn_context() {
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
        let add = |session: &str, cache_read: u64, subagent: Option<&str>| {
            let mut detail = serde_json::json!({
                "model": "claude-sonnet-4-6",
                "usage": {
                    "input": 1_000,
                    "output": 500,
                    "cache_read": cache_read,
                    "cache_creation": 0
                }
            });
            if let Some(id) = subagent {
                detail["subagent_id"] = id.into();
            }
            append(Draft {
                repo_path: repo_str.clone(),
                action: "session.usage".into(),
                actor_kind: Some(ActorKind::Agent),
                actor_id: Some("claude".into()),
                session_id: Some(session.into()),
                outcome: Some(Outcome::Ok),
                detail_json: Some(detail.to_string()),
                ..Default::default()
            })
            .unwrap();
        };
        add("sess-parent", 179_000, None);
        add("sess-parent", 19_000, Some("a1b2c3"));
        add("sess-only-sub", 19_000, Some("d4e5f6"));

        let summary =
            spend_summary_in_dir(&repo_str, Some(dir.path()), Some(&today), Some(&period)).unwrap();
        let row = |id: &str| {
            summary
                .sessions
                .iter()
                .find(|s| s.session_id == id)
                .expect("session row")
        };
        let parent = row("sess-parent");
        assert_eq!(parent.last_turn_context_tokens, 180_000);
        assert_eq!(parent.input_tokens, 2_000);
        assert_eq!(parent.cache_read_tokens, 198_000);
        let only_sub = row("sess-only-sub");
        assert_eq!(only_sub.last_turn_context_tokens, 0);
        assert!(!only_sub.last_activity_ts.is_empty());
    }

    #[test]
    fn breaker_validation_rejects_invalid_caps() {
        for bad in [
            SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(0.0),
                session_cap_usd: None,
                enforce: true,
            },
            SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(-5.0),
                session_cap_usd: None,
                enforce: true,
            },
            SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(f64::NAN),
                session_cap_usd: None,
                enforce: true,
            },
            SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: None,
                session_cap_usd: Some(250_000.0),
                enforce: true,
            },
        ] {
            assert!(validate_breaker_config(&bad).is_err());
        }
    }

    #[test]
    fn historical_session_spend_from_earlier_day_does_not_latch_breaker_next_day() {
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

        save_breaker_config_in_dir(
            dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(10.0),
                session_cap_usd: Some(5.0),
                enforce: true,
            },
        )
        .unwrap();

        // Record $6.00 of spend on claude-sonnet-4-6 (2M input tokens = $6.00).
        append(Draft {
            repo_path: repo_str.clone(),
            action: "session.usage".into(),
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some("claude".into()),
            session_id: Some("sess-day1".into()),
            outcome: Some(Outcome::Ok),
            detail_json: Some(
                serde_json::json!({
                    "model": "claude-sonnet-4-6",
                    "usage": {
                        "input": 2_000_000,
                        "output": 0,
                        "cache_read": 0,
                        "cache_creation": 0
                    }
                })
                .to_string(),
            ),
            ..Default::default()
        })
        .unwrap();

        let (day1, period) = utc_today_and_period();
        // On day 1 (the day the usage occurred), the $5 session cap trips.
        let same_day =
            spend_summary_in_dir(&repo_str, Some(dir.path()), Some(&day1), Some(&period)).unwrap();
        assert!(same_day.breaker_status.tripped);
        assert_eq!(same_day.breaker_status.tripped_sessions, vec!["sess-day1"]);
        assert!((same_day.month_cost_usd - 6.0).abs() < 1e-6);

        // On another day of the same month, historical day-1 spend must NOT latch the breaker,
        // while preserving month_cost_usd for monthly reporting.
        let day2 = if day1.ends_with("-01") {
            format!("{period}-02")
        } else {
            format!("{period}-01")
        };
        let next_day =
            spend_summary_in_dir(&repo_str, Some(dir.path()), Some(&day2), Some(&period)).unwrap();
        assert!(!next_day.breaker_status.tripped);
        assert!(next_day.breaker_status.tripped_sessions.is_empty());
        assert!(next_day.sessions.iter().all(|s| !s.tripped));
        assert!((next_day.month_cost_usd - 6.0).abs() < 1e-6);
        assert_eq!(next_day.today_cost_nano_usd, 0);
    }

    #[test]
    fn hook_refusal_fails_closed_when_breaker_enabled_and_ledger_unreadable() {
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

        save_breaker_config_in_dir(
            dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(5.0),
                session_cap_usd: Some(2.0),
                enforce: true,
            },
        )
        .unwrap();

        let ledger = crate::ledger::ledger_path(&repo_str);
        std::fs::create_dir_all(ledger.parent().unwrap()).unwrap();
        std::fs::write(&ledger, b"not a valid sqlite database").unwrap();

        let refusal = hook_refusal_in_dir(&repo_str, "sess-unreadable", Some(dir.path()))
            .expect("armed spend breaker must fail closed when ledger is unreadable");
        assert!(refusal.contains("spend_breaker_unreadable"), "{refusal}");
        assert!(refusal.contains("ledger.sqlite"), "{refusal}");
        assert!(refusal.contains("Stop agents at these caps"), "{refusal}");
    }
}
