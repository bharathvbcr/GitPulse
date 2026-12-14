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

/// Time-bounded, audited budget boost lease stored inside `spend-breakers.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpendOverrideLease {
    pub id: String,
    pub expires_at_utc: String,
    #[serde(default)]
    pub extra_daily_usd: f64,
    #[serde(default)]
    pub extra_session_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Configurable solo daily & per-session USD runaway circuit breakers (100% local & free in Primary).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpendBreakerConfig {
    pub enabled: bool,
    #[serde(default)]
    pub daily_cap_usd: Option<f64>,
    #[serde(default)]
    pub session_cap_usd: Option<f64>,
    #[serde(default)]
    pub overrides: Vec<SpendOverrideLease>,
}

impl Default for SpendBreakerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            daily_cap_usd: Some(25.0),
            session_cap_usd: Some(5.0),
            overrides: Vec::new(),
        }
    }
}

const MAX_OVERRIDES: usize = 64;

pub(crate) fn now_utc_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0))
}

/// Parses an ISO-8601 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ` or `YYYY-MM-DDTHH:MM:SS.sssZ`)
/// into Unix epoch milliseconds without external dependencies.
pub fn parse_iso8601_utc_ms(raw: &str) -> Option<u64> {
    let s = raw.trim();
    let s = s.strip_suffix('Z').or_else(|| s.strip_suffix('z'))?;
    let (date_part, time_part) = s.split_once('T')?;
    let mut d_iter = date_part.split('-');
    let year: i64 = d_iter.next()?.parse().ok()?;
    let month: u32 = d_iter.next()?.parse().ok()?;
    let day: u32 = d_iter.next()?.parse().ok()?;
    if d_iter.next().is_some() || !(1970..=9999).contains(&year) || !(1..=12).contains(&month) {
        return None;
    }
    let is_leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap {
                29
            } else {
                28
            }
        }
        _ => return None,
    };
    if day < 1 || day > max_day {
        return None;
    }
    let (hms_part, frac_part) = match time_part.split_once('.') {
        Some((hms, frac)) => (hms, Some(frac)),
        None => (time_part, None),
    };
    let mut t_iter = hms_part.split(':');
    let hour: u64 = t_iter.next()?.parse().ok()?;
    let min: u64 = t_iter.next()?.parse().ok()?;
    let sec: u64 = t_iter.next()?.parse().ok()?;
    if t_iter.next().is_some() || hour > 23 || min > 59 || sec > 59 {
        return None;
    }
    let millis: u64 = match frac_part {
        None => 0,
        Some(frac) => {
            if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let padded = format!("{frac:0<3}");
            padded.get(0..3)?.parse().ok()?
        }
    };
    // Howard Hinnant's civil-from-days inverse: days since 1970-01-01.
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days_since_epoch = era * 146_097 + doe as i64 - 719_468;
    if days_since_epoch < 0 {
        return None;
    }
    let total_secs = (days_since_epoch as u64)
        .checked_mul(86_400)?
        .checked_add(hour * 3600 + min * 60 + sec)?;
    total_secs.checked_mul(1000)?.checked_add(millis)
}

/// Returns non-expired override leases at `now_ms`.
pub fn active_overrides_at<'a>(
    breakers: &'a SpendBreakerConfig,
    now_ms: u64,
) -> Vec<&'a SpendOverrideLease> {
    breakers
        .overrides
        .iter()
        .filter(|lease| {
            parse_iso8601_utc_ms(&lease.expires_at_utc).is_some_and(|exp_ms| exp_ms > now_ms)
        })
        .collect()
}

/// Computes effective daily and per-session USD caps at `now_ms`, adding active
/// override boosts (respecting optional `session_id` scoping).
pub fn effective_caps_at(
    breakers: &SpendBreakerConfig,
    session_id: Option<&str>,
    now_ms: u64,
) -> (Option<f64>, Option<f64>) {
    let active = active_overrides_at(breakers, now_ms);
    let target_sid = session_id.map(str::trim).filter(|s| !s.is_empty());
    let extra_daily: f64 = active
        .iter()
        .filter(|lease| match (lease.session_id.as_deref(), target_sid) {
            (None, _) => true,
            (Some(scope), Some(sid)) => scope.trim() == sid,
            (Some(_), None) => true,
        })
        .map(|lease| lease.extra_daily_usd.max(0.0))
        .sum();
    let extra_session: f64 = active
        .iter()
        .filter(|lease| match (lease.session_id.as_deref(), target_sid) {
            (None, _) => true,
            (Some(scope), Some(sid)) => scope.trim() == sid,
            (Some(_), None) => false,
        })
        .map(|lease| lease.extra_session_usd.max(0.0))
        .sum();
    let eff_daily = breakers
        .daily_cap_usd
        .map(|base| (base + extra_daily).min(MAX_CAP_USD * 2.0));
    let eff_session = breakers
        .session_cap_usd
        .map(|base| (base + extra_session).min(MAX_CAP_USD * 2.0));
    (eff_daily, eff_session)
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
    if cfg.overrides.len() > MAX_OVERRIDES {
        return Err(format!(
            "At most {MAX_OVERRIDES} spend override leases may be stored."
        ));
    }
    for lease in &cfg.overrides {
        if lease.id.trim().is_empty() || lease.id.len() > 128 {
            return Err("Spend override lease id must be non-empty (<= 128 chars).".to_string());
        }
        if parse_iso8601_utc_ms(&lease.expires_at_utc).is_none() {
            return Err(format!(
                "Spend override '{}' has invalid expires_at_utc '{}'.",
                lease.id, lease.expires_at_utc
            ));
        }
        if !lease.extra_daily_usd.is_finite()
            || lease.extra_daily_usd < 0.0
            || lease.extra_daily_usd > MAX_CAP_USD
        {
            return Err(format!(
                "Spend override '{}' extra_daily_usd must be between $0 and ${MAX_CAP_USD:.0}.",
                lease.id
            ));
        }
        if !lease.extra_session_usd.is_finite()
            || lease.extra_session_usd < 0.0
            || lease.extra_session_usd > MAX_CAP_USD
        {
            return Err(format!(
                "Spend override '{}' extra_session_usd must be between $0 and ${MAX_CAP_USD:.0}.",
                lease.id
            ));
        }
        if lease.extra_daily_usd <= 0.0 && lease.extra_session_usd <= 0.0 {
            return Err(format!(
                "Spend override '{}' must add positive daily or session headroom.",
                lease.id
            ));
        }
    }
    Ok(())
}

/// Strictly loads `spend-breakers.json`. Missing config directory or missing file
/// returns `Ok(SpendBreakerConfig::default())`; an unreadable, corrupt, or invalid
/// existing file returns `Err` so armed execution paths can fail closed.
pub fn load_breaker_config_strict_in_dir(
    config_dir: Option<&Path>,
) -> Result<SpendBreakerConfig, String> {
    let Some(dir) = config_dir else {
        return Ok(SpendBreakerConfig::default());
    };
    let path = dir.join(SPEND_BREAKERS_FILE);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SpendBreakerConfig::default());
        }
        Err(e) => {
            return Err(format!("Could not stat {SPEND_BREAKERS_FILE}: {e}"));
        }
    };
    if !meta.is_file() || meta.len() > MAX_CONFIG_BYTES {
        return Err(format!(
            "{SPEND_BREAKERS_FILE} is not a regular file or exceeds {MAX_CONFIG_BYTES} bytes."
        ));
    }
    let bytes =
        std::fs::read(&path).map_err(|e| format!("Could not read {SPEND_BREAKERS_FILE}: {e}"))?;
    let cfg = serde_json::from_slice::<SpendBreakerConfig>(&bytes)
        .map_err(|e| format!("Could not parse {SPEND_BREAKERS_FILE}: {e}"))?;
    validate_breaker_config(&cfg)?;
    Ok(cfg)
}

pub fn load_breaker_config_in_dir(config_dir: Option<&Path>) -> SpendBreakerConfig {
    load_breaker_config_strict_in_dir(config_dir).unwrap_or_default()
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
    pub active_today: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpendBreakerStatus {
    pub armed: bool,
    pub tripped: bool,
    pub daily_tripped: bool,
    pub tripped_sessions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_daily_cap_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_session_cap_usd: Option<f64>,
    #[serde(default)]
    pub active_overrides: Vec<SpendOverrideLease>,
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

/// Evaluates solo daily/session runaway circuit breakers at `now_ms`, ignoring
/// expired overrides and scoping session caps to active-today sessions (or an
/// explicitly targeted `session_id`) so historical over-cap sessions never latch
/// the breaker on later days.
pub fn evaluate_breakers_at(
    breakers: &SpendBreakerConfig,
    today_cost_usd: f64,
    sessions: &[SessionSpendRow],
    target_session_id: Option<&str>,
    now_ms: u64,
) -> SpendBreakerStatus {
    let active_overrides: Vec<SpendOverrideLease> = active_overrides_at(breakers, now_ms)
        .into_iter()
        .cloned()
        .collect();
    if !breakers.enabled {
        return SpendBreakerStatus {
            armed: false,
            tripped: false,
            daily_tripped: false,
            tripped_sessions: Vec::new(),
            reason: None,
            effective_daily_cap_usd: None,
            effective_session_cap_usd: None,
            active_overrides,
        };
    }
    let (effective_daily_cap_usd, effective_session_cap_usd) =
        effective_caps_at(breakers, target_session_id, now_ms);
    let daily_tripped =
        effective_daily_cap_usd.is_some_and(|cap| cap > 0.0 && today_cost_usd >= cap);
    let target_sid = target_session_id.map(str::trim).filter(|s| !s.is_empty());
    let tripped_sessions: Vec<String> = if breakers.session_cap_usd.is_some() {
        sessions
            .iter()
            .filter(|s| {
                let in_scope = match target_sid {
                    Some(sid) => s.session_id == sid,
                    None => s.active_today,
                };
                if !in_scope {
                    return false;
                }
                let (_, eff_cap) = effective_caps_at(breakers, Some(&s.session_id), now_ms);
                eff_cap.is_some_and(|cap| cap > 0.0 && s.cost_usd >= cap)
            })
            .map(|s| s.session_id.clone())
            .collect()
    } else {
        Vec::new()
    };
    let tripped = daily_tripped || !tripped_sessions.is_empty();
    let reason = if daily_tripped {
        Some(format!(
            "Daily AI spend cap reached (${:.2} / ${:.2}).",
            today_cost_usd,
            effective_daily_cap_usd.unwrap_or(0.0)
        ))
    } else if !tripped_sessions.is_empty() {
        let cap_shown = tripped_sessions
            .first()
            .and_then(|sid| effective_caps_at(breakers, Some(sid), now_ms).1)
            .or(effective_session_cap_usd)
            .unwrap_or(0.0);
        Some(format!(
            "{} session(s) reached the ${:.2} per-session runaway cap.",
            tripped_sessions.len(),
            cap_shown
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
        effective_daily_cap_usd,
        effective_session_cap_usd,
        active_overrides,
    }
}

/// Evaluates solo daily/session runaway circuit breakers (100% local & free in Primary).
pub fn evaluate_breakers(
    breakers: &SpendBreakerConfig,
    today_cost_usd: f64,
    sessions: &[SessionSpendRow],
) -> SpendBreakerStatus {
    evaluate_breakers_at(breakers, today_cost_usd, sessions, None, now_utc_ms())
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
    let breakers = load_breaker_config_strict_in_dir(config_dir).map_err(CommandError::plain)?;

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
        active_today: bool,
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

            let is_today = ev.ts_utc.starts_with(today_prefix);
            month_nano = month_nano.saturating_add(nano);
            if is_today {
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
            if is_today {
                entry.active_today = true;
            }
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

    let now_ms = now_utc_ms();
    let mut sessions: Vec<SessionSpendRow> = by_session
        .into_iter()
        .map(|(session_id, acc)| {
            let cost_usd = nano_to_usd(acc.cost_nano);
            let (_, eff_cap) = if breakers.enabled {
                effective_caps_at(&breakers, Some(&session_id), now_ms)
            } else {
                (None, None)
            };
            let tripped =
                acc.active_today && eff_cap.is_some_and(|cap| cap > 0.0 && cost_usd >= cap);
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
                active_today: acc.active_today,
            }
        })
        .collect();
    sessions.sort_by(|a, b| {
        b.cost_nano_usd
            .cmp(&a.cost_nano_usd)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });

    let today_cost_usd = nano_to_usd(today_nano);
    let breaker_status = evaluate_breakers_at(&breakers, today_cost_usd, &sessions, None, now_ms);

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
pub(crate) fn resolve_git_root_from_path(raw: &str) -> Option<String> {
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

fn evaluate_repo_refusal_in_dir(
    repo_root: &str,
    session_id: &str,
    config_dir: Option<&Path>,
    breakers: &SpendBreakerConfig,
) -> Option<String> {
    let summary = match spend_summary_in_dir(repo_root, config_dir, None, None) {
        Ok(s) => s,
        Err(e) => {
            if e.contains("REPOSITORY_TRUST_REQUIRED") {
                return None;
            }
            return Some(format!(
                "spend_breaker_tripped: Could not verify spend ledger ({}). Failing closed while spend circuit breaker is armed. Check Settings -> Agents -> Spend Circuit Breakers.",
                e.message()
            ));
        }
    };
    let sid = session_id.trim();
    let target_sid = if sid.is_empty() { None } else { Some(sid) };
    let now_ms = now_utc_ms();
    let status = evaluate_breakers_at(
        breakers,
        summary.today_cost_usd,
        &summary.sessions,
        target_sid,
        now_ms,
    );
    if status.daily_tripped {
        let detail = status
            .reason
            .unwrap_or_else(|| "Daily AI spend cap reached.".to_string());
        return Some(format!(
            "spend_breaker_tripped: {detail} Grant a timed override or adjust caps in Settings -> Agents to resume."
        ));
    }
    if let Some(sid) = target_sid {
        if status.tripped_sessions.iter().any(|s| s == sid) {
            let cap = status
                .effective_session_cap_usd
                .or(breakers.session_cap_usd)
                .unwrap_or(0.0);
            return Some(format!(
                "spend_breaker_tripped: Session {sid} reached the ${cap:.2} per-session AI spend circuit breaker cap. Grant a timed override or adjust caps in Settings -> Agents to resume."
            ));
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
    let breakers = match load_breaker_config_strict_in_dir(config_dir) {
        Ok(cfg) => cfg,
        Err(e) => {
            return Some(format!(
                "spend_breaker_tripped: Could not read spend breaker configuration ({e}). Failing closed until spend-breakers.json is fixed."
            ));
        }
    };
    if !breakers.enabled {
        return None;
    }
    let Some(repo_root) = resolve_git_root_from_path(cwd) else {
        return Some(
            "spend_breaker_tripped: Could not resolve Git repository root to verify spend budget. Failing closed while spend circuit breaker is armed."
                .to_string(),
        );
    };
    evaluate_repo_refusal_in_dir(&repo_root, session_id, config_dir, &breakers)
}

/// Checks `cwd` first, then falls back to `file_path`, failing closed if armed
/// and neither resolves to a verifiable repository.
pub fn hook_refusal_for_target_in_dir(
    cwd: &str,
    file_path: &str,
    session_id: &str,
    config_dir: Option<&Path>,
) -> Option<String> {
    let breakers = match load_breaker_config_strict_in_dir(config_dir) {
        Ok(cfg) => cfg,
        Err(e) => {
            return Some(format!(
                "spend_breaker_tripped: Could not read spend breaker configuration ({e}). Failing closed until spend-breakers.json is fixed."
            ));
        }
    };
    if !breakers.enabled {
        return None;
    }
    let resolved_root = resolve_git_root_from_path(cwd).or_else(|| {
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
        resolve_git_root_from_path(&candidate.to_string_lossy())
    });
    let Some(repo_root) = resolved_root else {
        return Some(
            "spend_breaker_tripped: Could not resolve Git repository root to verify spend budget. Failing closed while spend circuit breaker is armed."
                .to_string(),
        );
    };
    evaluate_repo_refusal_in_dir(&repo_root, session_id, config_dir, &breakers)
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

/// Records granted and revoked timed overrides to the local audit ledger for each
/// target repository so users can trace why a cap was temporarily raised.
pub fn record_override_audit_events(
    prev: &SpendBreakerConfig,
    next: &SpendBreakerConfig,
    audit_repos: &[String],
    now_ms: u64,
) {
    if audit_repos.is_empty() {
        return;
    }
    let prev_active: std::collections::HashMap<&str, &SpendOverrideLease> =
        active_overrides_at(prev, now_ms)
            .into_iter()
            .map(|lease| (lease.id.as_str(), lease))
            .collect();
    let next_active: std::collections::HashMap<&str, &SpendOverrideLease> =
        active_overrides_at(next, now_ms)
            .into_iter()
            .map(|lease| (lease.id.as_str(), lease))
            .collect();

    for (id, lease) in &next_active {
        if !prev_active.contains_key(id) {
            let detail = serde_json::json!({
                "override_id": lease.id,
                "expires_at_utc": lease.expires_at_utc,
                "extra_daily_usd": lease.extra_daily_usd,
                "extra_session_usd": lease.extra_session_usd,
                "session_id": lease.session_id,
                "reason": lease.reason,
            })
            .to_string();
            for repo in audit_repos {
                let _ = crate::ledger::append(crate::ledger::Draft {
                    repo_path: repo.clone(),
                    action: "spend.override_granted".into(),
                    actor_kind: Some(crate::ledger::ActorKind::Human),
                    actor_id: Some("waylode-ui".into()),
                    session_id: lease.session_id.clone(),
                    outcome: Some(crate::ledger::Outcome::Ok),
                    detail_json: Some(detail.clone()),
                    ..Default::default()
                });
            }
        }
    }

    for (id, lease) in &prev_active {
        if !next_active.contains_key(id) {
            let detail = serde_json::json!({
                "override_id": lease.id,
                "expires_at_utc": lease.expires_at_utc,
                "extra_daily_usd": lease.extra_daily_usd,
                "extra_session_usd": lease.extra_session_usd,
                "session_id": lease.session_id,
                "reason": lease.reason,
            })
            .to_string();
            for repo in audit_repos {
                let _ = crate::ledger::append(crate::ledger::Draft {
                    repo_path: repo.clone(),
                    action: "spend.override_revoked".into(),
                    actor_kind: Some(crate::ledger::ActorKind::Human),
                    actor_id: Some("waylode-ui".into()),
                    session_id: lease.session_id.clone(),
                    outcome: Some(crate::ledger::Outcome::Ok),
                    detail_json: Some(detail.clone()),
                    ..Default::default()
                });
            }
        }
    }
}

pub fn save_breaker_config_in_dir_with_audit(
    config_dir: &Path,
    cfg: &SpendBreakerConfig,
    audit_repos: &[String],
) -> Result<SpendBreakerConfig, String> {
    let prev = load_breaker_config_in_dir(Some(config_dir));
    let saved = save_breaker_config_in_dir(config_dir, cfg)?;
    record_override_audit_events(&prev, &saved, audit_repos, now_utc_ms());
    Ok(saved)
}

pub fn save_breaker_config(cfg: SpendBreakerConfig) -> Result<SpendBreakerConfig, CommandError> {
    save_breaker_config_with_repo(cfg, None)
}

pub fn save_breaker_config_with_repo(
    cfg: SpendBreakerConfig,
    repo_path: Option<String>,
) -> Result<SpendBreakerConfig, CommandError> {
    let dir = effective_config_dir()
        .ok_or_else(|| CommandError::plain("Could not resolve configuration directory."))?;
    let mut audit_repos: Vec<String> = Vec::new();
    if let Some(repo) = repo_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(root) = resolve_git_root_from_path(repo) {
            audit_repos.push(root);
        }
    }
    if audit_repos.is_empty() {
        audit_repos = super::spend_governor::SpendGovernor::global().known_repos();
    }
    let saved = save_breaker_config_in_dir_with_audit(&dir, &cfg, &audit_repos)
        .map_err(CommandError::plain)?;
    super::spend_governor::SpendGovernor::global().invalidate_all();
    Ok(saved)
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
                overrides: Vec::new(),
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
                overrides: Vec::new(),
            },
            SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(-5.0),
                session_cap_usd: None,
                overrides: Vec::new(),
            },
            SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(f64::NAN),
                session_cap_usd: None,
                overrides: Vec::new(),
            },
            SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: None,
                session_cap_usd: Some(250_000.0),
                overrides: Vec::new(),
            },
        ] {
            assert!(validate_breaker_config(&bad).is_err());
        }
    }
}
