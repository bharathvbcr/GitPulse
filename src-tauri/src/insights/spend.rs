//! Solo AI Spend (`models.dev` pricing catalog) and Solo Runaway Circuit Breakers.
//!
//! Privacy & edition invariants (Waylode Primary):
//! - Pricing lookup, USD cost computation from ingested `session.usage` ledger
//!   events, and solo daily/session USD runaway circuit breakers run 100% locally
//!   and sign-in-free (`requires_sign_in: false`, `paywalled: false`, zero network).

use crate::ipc_error::CommandError;
use crate::ledger::{
    append, query_readonly_page, visit_readonly_usage_events, ActorKind, Draft, EventQuery, Outcome,
};
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

pub const SPEND_BREAKERS_FILE: &str = "spend-breakers.json";
pub const MODELS_PRICING_CACHE_FILE: &str = "models-pricing-cache.json";
pub const SPEND_AUDIT_ACTION_UPDATED: &str = "spend.breaker_updated";
pub const SPEND_AUDIT_ACTION_WAIVED: &str = "spend.breaker_waived";
pub const SPEND_AUDIT_ACTION_REVOKED: &str = "spend.breaker_waiver_revoked";
const MAX_CONFIG_BYTES: u64 = 64 * 1024;
const MAX_WAIVER_REASON_CHARS: usize = 240;
const MAX_WAIVER_ID_CHARS: usize = 128;
const MAX_WAIVER_DURATION_MINUTES: u64 = 24 * 60;
const MAX_RECENT_AUDIT_EVENTS: usize = 12;
const MAX_PRICING_CACHE_BYTES: u64 = 256 * 1024;
const MAX_USAGE_EVENTS_PER_PERIOD: usize = 500_000;
const MAX_LEDGER_READ_BYTES: usize = 4 * 1024 * 1024;
const LEDGER_PAGE_SIZE: u32 = 1000;
const MAX_LEDGER_PAGES: usize = 500;
const MAX_RUN_SESSION_IDS: usize = 16;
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

/// Scope for a temporary spend circuit-breaker waiver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpendWaiverScope {
    Daily,
    Session,
}

/// Time-bounded or session-scoped temporary override persisted in `spend-breakers.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpendBreakerWaiver {
    pub id: String,
    pub scope: SpendWaiverScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temp_cap_delta_usd: Option<f64>,
    pub expires_at_utc: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at_utc: Option<String>,
}

/// Request payload for granting a temporary waiver via IPC.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpendBreakerWaiveRequest {
    #[serde(default)]
    pub repo_path: Option<String>,
    pub scope: SpendWaiverScope,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub duration_minutes: Option<u64>,
    #[serde(default)]
    pub until_end_of_utc_day: bool,
    #[serde(default)]
    pub temp_cap_delta_usd: Option<f64>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Summary of a recent spend breaker audit entry from the local repository ledger.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpendBreakerAuditEvent {
    pub id: i64,
    pub ts_utc: String,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail_json: Option<String>,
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
    pub active_waivers: Vec<SpendBreakerWaiver>,
}

impl Default for SpendBreakerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            daily_cap_usd: Some(25.0),
            session_cap_usd: Some(5.0),
            active_waivers: Vec::new(),
        }
    }
}

fn validate_waiver(waiver: &SpendBreakerWaiver) -> Result<(), String> {
    let id = waiver.id.trim();
    if id.is_empty() || id.chars().count() > MAX_WAIVER_ID_CHARS {
        return Err("Waiver id must be non-empty and at most 128 characters.".to_string());
    }
    if crate::ledger::ids::parse_event_time(&waiver.expires_at_utc).is_none() {
        return Err("Waiver requires an explicit UTC ISO-8601 expiration timestamp.".to_string());
    }
    if waiver.scope == SpendWaiverScope::Session {
        let valid_sid = waiver
            .session_id
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty() && s.chars().count() <= MAX_WAIVER_ID_CHARS);
        if !valid_sid {
            return Err("Session waiver requires a non-empty target session_id.".to_string());
        }
    }
    if let Some(delta) = waiver.temp_cap_delta_usd {
        if !delta.is_finite() || delta <= 0.0 || delta > MAX_CAP_USD {
            return Err(format!(
                "Temporary cap delta must be greater than $0.00 and at most ${MAX_CAP_USD:.0}."
            ));
        }
    }
    if let Some(reason) = waiver.reason.as_deref() {
        if reason.chars().count() > MAX_WAIVER_REASON_CHARS {
            return Err(format!(
                "Waiver reason must be at most {MAX_WAIVER_REASON_CHARS} characters."
            ));
        }
    }
    Ok(())
}

pub fn prune_expired_waivers(
    waivers: &[SpendBreakerWaiver],
    now_ms: u64,
) -> Vec<SpendBreakerWaiver> {
    waivers
        .iter()
        .filter(|w| {
            crate::ledger::ids::parse_event_time(&w.expires_at_utc)
                .is_some_and(|exp_ms| exp_ms > now_ms)
        })
        .cloned()
        .collect()
}

pub fn validate_breaker_config(cfg: &SpendBreakerConfig) -> Result<(), String> {
    for (label, cap) in [
        ("Daily USD cap", cfg.daily_cap_usd),
        ("Per-session USD cap", cfg.session_cap_usd),
    ] {
        if let Some(val) = cap {
            if !val.is_finite() || val < 0.01 || val > MAX_CAP_USD {
                return Err(format!(
                    "{label} must be between $0.01 and ${MAX_CAP_USD:.0}."
                ));
            }
        }
    }
    for waiver in &cfg.active_waivers {
        validate_waiver(waiver)?;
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
    save_breaker_config_at_in_dir(config_dir, cfg, crate::ledger::ids::now_millis())
}

pub fn save_breaker_config_at_in_dir(
    config_dir: &Path,
    cfg: &SpendBreakerConfig,
    now_ms: u64,
) -> Result<SpendBreakerConfig, String> {
    let mut normalized = cfg.clone();
    normalized.active_waivers = prune_expired_waivers(&normalized.active_waivers, now_ms);
    validate_breaker_config(&normalized)?;
    let path = config_dir.join(SPEND_BREAKERS_FILE);
    let bytes = serde_json::to_vec_pretty(&normalized)
        .map_err(|e| format!("Could not serialize {SPEND_BREAKERS_FILE}: {e}"))?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(format!(
            "{SPEND_BREAKERS_FILE} exceeds the {MAX_CONFIG_BYTES} byte limit; revoke old waivers before adding more."
        ));
    }
    write_private_file_atomic(&path, &bytes, SPEND_BREAKERS_FILE)?;
    Ok(normalized)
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
    pub last_activity_ts: String,
    #[serde(default)]
    pub last_turn_context_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpendBreakerStatus {
    pub armed: bool,
    pub tripped: bool,
    pub daily_tripped: bool,
    pub tripped_sessions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default)]
    pub waived: bool,
    #[serde(default)]
    pub daily_waived: bool,
    #[serde(default)]
    pub waived_sessions: Vec<String>,
    #[serde(default)]
    pub active_waivers: Vec<SpendBreakerWaiver>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_daily_cap_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpendSummary {
    pub repo_path: String,
    pub period_ym: String,
    pub pricing_source: String,
    pub today_cost_usd: f64,
    pub today_cost_nano_usd: u64,
    #[serde(default)]
    pub today_input_tokens: u64,
    #[serde(default)]
    pub today_output_tokens: u64,
    #[serde(default)]
    pub today_cache_read_tokens: u64,
    #[serde(default)]
    pub today_cache_creation_tokens: u64,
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
    pub recent_audit_events: Vec<SpendBreakerAuditEvent>,
}

/// Exact, age-independent spend summary for one agent run across its session IDs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunSpendSummary {
    pub session_ids: Vec<String>,
    #[serde(default)]
    pub model: Option<String>,
    pub pricing_source: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub responses: u64,
    pub cost_usd: f64,
    pub cost_nano_usd: u64,
    pub last_turn_context_tokens: u64,
    #[serde(default)]
    pub session_cap_usd: Option<f64>,
    pub session_tripped: bool,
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

/// Computes the half-open `[since_ts, until_ts)` timestamp bounds for a
/// validated `YYYY-MM` period, rolling December (`YYYY-12`) over to
/// `(YYYY+1)-01-01T00:00:00`.
fn period_timestamp_bounds(period_ym: &str) -> (String, String) {
    let since_ts = format!("{period_ym}-01T00:00:00");
    let year: u32 = period_ym
        .get(0..4)
        .and_then(|s| s.parse().ok())
        .unwrap_or(1970);
    let month: u32 = period_ym
        .get(5..7)
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);
    let until_ts = if month >= 12 {
        if year >= 9999 {
            "9999-13-01T00:00:00".to_string()
        } else {
            format!("{:04}-01-01T00:00:00", year + 1)
        }
    } else {
        format!("{year:04}-{:02}-01T00:00:00", month + 1)
    };
    (since_ts, until_ts)
}

fn deserialize_token_u64<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    struct TokenU64Visitor;

    impl<'de> Visitor<'de> for TokenU64Visitor {
        type Value = u64;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a token counter value")
        }

        fn visit_u64<E: de::Error>(self, v: u64) -> Result<u64, E> {
            Ok(v)
        }

        fn visit_i64<E: de::Error>(self, v: i64) -> Result<u64, E> {
            Ok(u64::try_from(v).unwrap_or(0))
        }

        fn visit_f64<E: de::Error>(self, v: f64) -> Result<u64, E> {
            if v.is_finite() && v > 0.0 {
                Ok(v.ceil().clamp(0.0, u64::MAX as f64) as u64)
            } else {
                Ok(0)
            }
        }

        fn visit_bool<E: de::Error>(self, _: bool) -> Result<u64, E> {
            Ok(0)
        }

        fn visit_str<E: de::Error>(self, _: &str) -> Result<u64, E> {
            Ok(0)
        }

        fn visit_unit<E: de::Error>(self) -> Result<u64, E> {
            Ok(0)
        }

        fn visit_none<E: de::Error>(self) -> Result<u64, E> {
            Ok(0)
        }

        fn visit_some<D2: Deserializer<'de>>(self, d: D2) -> Result<u64, D2::Error> {
            d.deserialize_any(self)
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<u64, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok(0)
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<u64, A::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok(0)
        }
    }

    deserializer.deserialize_any(TokenU64Visitor)
}

fn deserialize_optional_model<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    struct OptionalModelVisitor;

    impl<'de> Visitor<'de> for OptionalModelVisitor {
        type Value = Option<String>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an optional model name string")
        }

        fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
            Ok(Some(v.to_string()))
        }

        fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
            Ok(Some(v))
        }

        fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D2: Deserializer<'de>>(self, d: D2) -> Result<Self::Value, D2::Error> {
            d.deserialize_any(self)
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok(None)
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok(None)
        }
    }

    deserializer.deserialize_any(OptionalModelVisitor)
}

#[derive(Deserialize, Default)]
struct RawTokenUsage {
    #[serde(default, deserialize_with = "deserialize_token_u64")]
    input: u64,
    #[serde(default, deserialize_with = "deserialize_token_u64")]
    output: u64,
    #[serde(default, deserialize_with = "deserialize_token_u64")]
    cache_read: u64,
    #[serde(default, deserialize_with = "deserialize_token_u64")]
    cache_creation: u64,
}

#[derive(Deserialize)]
struct UsageDetail {
    #[serde(default, deserialize_with = "deserialize_optional_model")]
    model: Option<String>,
    usage: Option<RawTokenUsage>,
}

fn parse_usage_detail(detail_json: Option<&str>) -> Option<(TokenUsage, Option<String>)> {
    let raw = detail_json?;
    let detail: UsageDetail = serde_json::from_str(raw).ok()?;
    let u = detail.usage?;
    let usage = TokenUsage {
        input: u.input,
        output: u.output,
        cache_read: u.cache_read,
        cache_creation: u.cache_creation,
    };
    if usage.input == 0 && usage.output == 0 && usage.cache_read == 0 && usage.cache_creation == 0 {
        return None;
    }
    let model = detail
        .model
        .as_deref()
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
    evaluate_breakers_at(
        breakers,
        today_cost_usd,
        sessions,
        crate::ledger::ids::now_millis(),
    )
}

/// Evaluates solo daily/session runaway circuit breakers at an explicit UTC millisecond timestamp.
pub fn evaluate_breakers_at(
    breakers: &SpendBreakerConfig,
    today_cost_usd: f64,
    sessions: &[SessionSpendRow],
    now_ms: u64,
) -> SpendBreakerStatus {
    let active_waivers = prune_expired_waivers(&breakers.active_waivers, now_ms);
    if !breakers.enabled {
        return SpendBreakerStatus {
            armed: false,
            tripped: false,
            daily_tripped: false,
            tripped_sessions: Vec::new(),
            reason: None,
            waived: false,
            daily_waived: false,
            waived_sessions: Vec::new(),
            active_waivers,
            effective_daily_cap_usd: breakers.daily_cap_usd,
        };
    }

    let mut daily_snoozed = false;
    let mut daily_delta_usd = 0.0_f64;
    let mut snoozed_sessions: BTreeSet<String> = BTreeSet::new();
    let mut session_deltas: BTreeMap<String, f64> = BTreeMap::new();

    for waiver in &active_waivers {
        match waiver.scope {
            SpendWaiverScope::Daily => match waiver.temp_cap_delta_usd {
                Some(delta) if delta.is_finite() && delta > 0.0 => {
                    daily_delta_usd = (daily_delta_usd + delta).min(MAX_CAP_USD);
                }
                _ => {
                    daily_snoozed = true;
                }
            },
            SpendWaiverScope::Session => {
                if let Some(sid) = waiver
                    .session_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    match waiver.temp_cap_delta_usd {
                        Some(delta) if delta.is_finite() && delta > 0.0 => {
                            let entry = session_deltas.entry(sid.to_string()).or_insert(0.0);
                            *entry = (*entry + delta).min(MAX_CAP_USD);
                        }
                        _ => {
                            snoozed_sessions.insert(sid.to_string());
                        }
                    }
                }
            }
        }
    }

    let effective_daily_cap_usd = breakers
        .daily_cap_usd
        .map(|base| (base + daily_delta_usd).min(MAX_CAP_USD));
    let daily_waived = daily_snoozed || daily_delta_usd > 0.0;
    let daily_tripped = if daily_snoozed {
        false
    } else {
        effective_daily_cap_usd.is_some_and(|cap| cap > 0.0 && today_cost_usd >= cap)
    };

    let mut waived_session_set: BTreeSet<String> = snoozed_sessions.clone();
    for sid in session_deltas.keys() {
        waived_session_set.insert(sid.clone());
    }
    let waived_sessions: Vec<String> = waived_session_set.into_iter().collect();

    let tripped_sessions: Vec<String> = breakers
        .session_cap_usd
        .map(|cap| {
            sessions
                .iter()
                .filter(|s| {
                    if snoozed_sessions.contains(&s.session_id) {
                        return false;
                    }
                    let delta = session_deltas.get(&s.session_id).copied().unwrap_or(0.0);
                    let eff_cap = (cap + delta).min(MAX_CAP_USD);
                    eff_cap > 0.0 && s.cost_usd >= eff_cap
                })
                .map(|s| s.session_id.clone())
                .collect()
        })
        .unwrap_or_default();

    let tripped = daily_tripped || !tripped_sessions.is_empty();
    let waived = !active_waivers.is_empty();
    let reason = if daily_tripped {
        Some(format!(
            "Daily AI spend cap reached (${:.2} / ${:.2}).",
            today_cost_usd,
            effective_daily_cap_usd.unwrap_or(0.0)
        ))
    } else if !tripped_sessions.is_empty() {
        Some(format!(
            "{} session(s) reached the ${:.2} per-session runaway cap.",
            tripped_sessions.len(),
            breakers.session_cap_usd.unwrap_or(0.0)
        ))
    } else if waived {
        Some(format!(
            "{} temporary spend waiver{} active.",
            active_waivers.len(),
            if active_waivers.len() == 1 { "" } else { "s" }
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
        waived,
        daily_waived,
        waived_sessions,
        active_waivers,
        effective_daily_cap_usd,
    }
}

fn read_recent_audit_events(repo_str: &str) -> Vec<SpendBreakerAuditEvent> {
    let mut collected: Vec<SpendBreakerAuditEvent> = Vec::new();
    for action in [
        SPEND_AUDIT_ACTION_WAIVED,
        SPEND_AUDIT_ACTION_REVOKED,
        SPEND_AUDIT_ACTION_UPDATED,
    ] {
        let query = EventQuery {
            limit: MAX_RECENT_AUDIT_EVENTS as u32,
            descending: true,
            action: Some(action.to_string()),
            ..Default::default()
        };
        let Ok(Some(page)) = query_readonly_page(repo_str, &query, MAX_LEDGER_READ_BYTES) else {
            continue;
        };
        for ev in page.events {
            collected.push(SpendBreakerAuditEvent {
                id: ev.id,
                ts_utc: ev.ts_utc,
                action: ev.action,
                session_id: ev.session_id,
                object: ev.object,
                detail_json: ev.detail_json,
            });
        }
    }
    collected.sort_by(|a, b| b.ts_utc.cmp(&a.ts_utc).then_with(|| b.id.cmp(&a.id)));
    collected.truncate(MAX_RECENT_AUDIT_EVENTS);
    collected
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
    let mut today_input: u64 = 0;
    let mut today_output: u64 = 0;
    let mut today_cache_read: u64 = 0;
    let mut today_cache_creation: u64 = 0;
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
        last_activity_ts: String,
        last_event_id: i64,
        last_turn_context_tokens: u64,
    }
    let mut by_session: BTreeMap<String, SessionAccum> = BTreeMap::new();

    let (period_since_ts, period_until_ts) = period_timestamp_bounds(&period_ym);
    visit_readonly_usage_events(
        &repo_str,
        &period_since_ts,
        &period_until_ts,
        MAX_USAGE_EVENTS_PER_PERIOD,
        |ev| {
            if !ev.ts_utc.starts_with(&period_ym) {
                return;
            }
            let Some((usage, model_opt)) = parse_usage_detail(ev.detail_json.as_deref()) else {
                return;
            };
            let agent_kind = sanitize_agent_kind(ev.actor_id.as_deref().unwrap_or(&ev.actor_kind));
            let pricing = resolve_model_pricing(&catalog, model_opt.as_deref(), &agent_kind);
            let nano = compute_cost_nano_usd(usage, pricing);

            month_nano = month_nano.saturating_add(nano);
            if ev.ts_utc.starts_with(today_prefix) {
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
            let turn_context = usage
                .input
                .saturating_add(usage.cache_read)
                .saturating_add(usage.cache_creation);
            let is_latest = entry.last_activity_ts.is_empty()
                || (ev.ts_utc.as_str(), ev.id)
                    >= (entry.last_activity_ts.as_str(), entry.last_event_id);
            if is_latest {
                entry.last_activity_ts = ev.ts_utc.clone();
                entry.last_event_id = ev.id;
                entry.last_turn_context_tokens = turn_context;
                if let Some(ref explicit_model) = model_opt {
                    entry.model = explicit_model.clone();
                } else if entry.model.is_empty() {
                    entry.model = pricing.model_id.clone();
                }
            } else if entry.model.is_empty() {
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
        },
    )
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
                last_activity_ts: acc.last_activity_ts,
                last_turn_context_tokens: acc.last_turn_context_tokens,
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
    for row in &mut sessions {
        row.tripped = breaker_status
            .tripped_sessions
            .iter()
            .any(|sid| sid == &row.session_id);
    }
    let recent_audit_events = read_recent_audit_events(&repo_str);

    Ok(SpendSummary {
        repo_path: repo_str,
        period_ym,
        pricing_source,
        today_cost_usd,
        today_cost_nano_usd: today_nano,
        today_input_tokens: today_input,
        today_output_tokens: today_output,
        today_cache_read_tokens: today_cache_read,
        today_cache_creation_tokens: today_cache_creation,
        month_cost_usd: nano_to_usd(month_nano),
        month_cost_nano_usd: month_nano,
        total_input_tokens: total_input,
        total_output_tokens: total_output,
        total_cache_read_tokens: total_cache_read,
        total_cache_creation_tokens: total_cache_creation,
        sessions,
        breakers,
        breaker_status,
        recent_audit_events,
    })
}

/// Computes exact, age-independent AI spend for a single agent run by querying
/// only `session.usage` ledger events indexed by the run's `session_ids` across
/// all dates without the 400-row activity timeline cap. Runs 100% locally.
pub fn run_spend_summary_in_dir(
    repo_path: &str,
    session_ids: &[String],
    config_dir: Option<&Path>,
) -> Result<RunSpendSummary, CommandError> {
    if session_ids.len() > MAX_RUN_SESSION_IDS {
        return Err(CommandError::plain(format!(
            "Too many session_ids ({}); at most {MAX_RUN_SESSION_IDS} are allowed.",
            session_ids.len()
        )));
    }
    let resolved = crate::engine::git_cli::validate_repo(repo_path)?;
    let repo_str = resolved.to_string_lossy().into_owned();
    let (catalog, pricing_source) = load_pricing_catalog(config_dir);
    let breakers = load_breaker_config_in_dir(config_dir);
    let session_cap_usd = if breakers.enabled {
        breakers.session_cap_usd
    } else {
        None
    };

    let mut clean_ids: Vec<String> = Vec::with_capacity(session_ids.len());
    for raw in session_ids {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !clean_ids.iter().any(|existing| existing == trimmed) {
            clean_ids.push(trimmed.to_string());
        }
    }

    let mut input_tokens: u64 = 0;
    let mut output_tokens: u64 = 0;
    let mut cache_read_tokens: u64 = 0;
    let mut cache_creation_tokens: u64 = 0;
    let mut responses: u64 = 0;
    let mut cost_nano_usd: u64 = 0;
    let mut latest_ts = String::new();
    let mut latest_id: i64 = 0;
    let mut last_turn_context_tokens: u64 = 0;
    let mut model: Option<String> = None;

    for sid in &clean_ids {
        let mut after_id: i64 = 0;
        for _ in 0..MAX_LEDGER_PAGES {
            let query = EventQuery {
                after: after_id,
                limit: LEDGER_PAGE_SIZE,
                descending: false,
                since_ts: None,
                action: Some("session.usage".to_string()),
                session_id: Some(sid.clone()),
                ..Default::default()
            };
            let Some(page) = query_readonly_page(&repo_str, &query, MAX_LEDGER_READ_BYTES)
                .map_err(|e| {
                    CommandError::plain(format!("Could not read ledger for run spend summary: {e}"))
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
                let Some((usage, model_opt)) = parse_usage_detail(ev.detail_json.as_deref()) else {
                    continue;
                };
                let agent_kind =
                    sanitize_agent_kind(ev.actor_id.as_deref().unwrap_or(&ev.actor_kind));
                let pricing = resolve_model_pricing(&catalog, model_opt.as_deref(), &agent_kind);
                let nano = compute_cost_nano_usd(usage, pricing);

                input_tokens = input_tokens.saturating_add(usage.input);
                output_tokens = output_tokens.saturating_add(usage.output);
                cache_read_tokens = cache_read_tokens.saturating_add(usage.cache_read);
                cache_creation_tokens = cache_creation_tokens.saturating_add(usage.cache_creation);
                responses = responses.saturating_add(1);
                cost_nano_usd = cost_nano_usd.saturating_add(nano);

                let turn_context = usage
                    .input
                    .saturating_add(usage.cache_read)
                    .saturating_add(usage.cache_creation);
                let is_latest = latest_ts.is_empty()
                    || (ev.ts_utc.as_str(), ev.id) >= (latest_ts.as_str(), latest_id);
                if is_latest {
                    latest_ts = ev.ts_utc.clone();
                    latest_id = ev.id;
                    last_turn_context_tokens = turn_context;
                    model = Some(model_opt.unwrap_or_else(|| pricing.model_id.clone()));
                } else if model.is_none() {
                    model = Some(model_opt.unwrap_or_else(|| pricing.model_id.clone()));
                }
            }
            if last_id <= after_id || (!page.more && !page.byte_capped) {
                break;
            }
            after_id = last_id;
        }
    }

    let cost_usd = nano_to_usd(cost_nano_usd);
    let session_tripped = session_cap_usd.is_some_and(|cap| cap > 0.0 && cost_usd >= cap);

    Ok(RunSpendSummary {
        session_ids: clean_ids,
        model,
        pricing_source,
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_creation_tokens,
        responses,
        cost_usd,
        cost_nano_usd,
        last_turn_context_tokens,
        session_cap_usd,
        session_tripped,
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
            "spend_breaker_tripped: {detail} Grant a temporary waiver from the Live Spend HUD or adjust caps in Settings to resume."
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
            "spend_breaker_tripped: Session {sid} reached the ${:.2} per-session AI spend circuit breaker cap. Waive this session from the Live Spend HUD or adjust caps in Settings to resume.",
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

/// Production entry point for per-run spend summary reading `effective_config_dir()`.
pub fn run_spend_summary(
    repo_path: &str,
    session_ids: &[String],
) -> Result<RunSpendSummary, CommandError> {
    run_spend_summary_in_dir(repo_path, session_ids, effective_config_dir().as_deref())
}

fn append_spend_audit_event(
    repo_path: Option<&str>,
    action: &str,
    session_id: Option<String>,
    object: Option<String>,
    detail: serde_json::Value,
) -> Result<(), CommandError> {
    let Some(raw) = repo_path.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let resolved = crate::engine::git_cli::validate_repo(raw)?;
    let repo_str = resolved.to_string_lossy().into_owned();
    append(Draft {
        repo_path: repo_str,
        action: action.to_string(),
        actor_kind: Some(ActorKind::Human),
        actor_id: Some("solo-developer".to_string()),
        session_id,
        object,
        outcome: Some(Outcome::Ok),
        detail_json: Some(detail.to_string()),
        ..Default::default()
    })
    .map_err(|e| {
        CommandError::plain(format!("Could not append {action} ledger audit event: {e}"))
    })?;
    Ok(())
}

pub fn save_breaker_config_with_audit_in_dir(
    config_dir: &Path,
    cfg: &SpendBreakerConfig,
    repo_path: Option<&str>,
) -> Result<SpendBreakerConfig, CommandError> {
    let saved = save_breaker_config_in_dir(config_dir, cfg).map_err(CommandError::plain)?;
    append_spend_audit_event(
        repo_path,
        SPEND_AUDIT_ACTION_UPDATED,
        None,
        Some("spend-breakers".to_string()),
        serde_json::json!({
            "enabled": saved.enabled,
            "daily_cap_usd": saved.daily_cap_usd,
            "session_cap_usd": saved.session_cap_usd,
            "active_waiver_count": saved.active_waivers.len(),
        }),
    )?;
    Ok(saved)
}

pub fn grant_breaker_waiver_in_dir(
    config_dir: &Path,
    request: &SpendBreakerWaiveRequest,
) -> Result<SpendBreakerConfig, CommandError> {
    grant_breaker_waiver_at_in_dir(config_dir, request, crate::ledger::ids::now_millis())
}

pub fn grant_breaker_waiver_at_in_dir(
    config_dir: &Path,
    request: &SpendBreakerWaiveRequest,
    now_ms: u64,
) -> Result<SpendBreakerConfig, CommandError> {
    let expires_ms = if request.until_end_of_utc_day {
        let day_ms: u64 = 86_400_000;
        ((now_ms / day_ms) + 1).saturating_mul(day_ms)
    } else if let Some(mins) = request.duration_minutes {
        if mins == 0 || mins > MAX_WAIVER_DURATION_MINUTES {
            return Err(CommandError::plain(format!(
                "Waiver duration must be between 1 and {MAX_WAIVER_DURATION_MINUTES} minutes."
            )));
        }
        now_ms.saturating_add(mins.saturating_mul(60_000))
    } else if request.scope == SpendWaiverScope::Session {
        let day_ms: u64 = 86_400_000;
        ((now_ms / day_ms) + 1).saturating_mul(day_ms)
    } else {
        return Err(CommandError::plain(
            "Waiver requires an explicit duration or end-of-day expiration.",
        ));
    };

    let session_id = request
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if request.scope == SpendWaiverScope::Session && session_id.is_none() {
        return Err(CommandError::plain(
            "Session waiver requires a target session_id.",
        ));
    }

    let reason = request
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(MAX_WAIVER_REASON_CHARS).collect::<String>());

    let waiver = SpendBreakerWaiver {
        id: format!("wvr_{}", crate::ledger::ids::ulid(now_ms)),
        scope: request.scope,
        session_id: session_id.clone(),
        temp_cap_delta_usd: request.temp_cap_delta_usd,
        expires_at_utc: crate::ledger::ids::iso8601_utc(expires_ms),
        reason: reason.clone(),
        created_at_utc: Some(crate::ledger::ids::iso8601_utc(now_ms)),
    };
    validate_waiver(&waiver).map_err(CommandError::plain)?;

    let mut cfg = load_breaker_config_in_dir(Some(config_dir));
    cfg.active_waivers = prune_expired_waivers(&cfg.active_waivers, now_ms);
    cfg.active_waivers.push(waiver.clone());

    let saved =
        save_breaker_config_at_in_dir(config_dir, &cfg, now_ms).map_err(CommandError::plain)?;
    append_spend_audit_event(
        request.repo_path.as_deref(),
        SPEND_AUDIT_ACTION_WAIVED,
        session_id,
        Some(waiver.id.clone()),
        serde_json::json!({
            "waiver_id": waiver.id,
            "scope": waiver.scope,
            "session_id": waiver.session_id,
            "temp_cap_delta_usd": waiver.temp_cap_delta_usd,
            "expires_at_utc": waiver.expires_at_utc,
            "reason": waiver.reason,
        }),
    )?;
    Ok(saved)
}

pub fn revoke_breaker_waiver_in_dir(
    config_dir: &Path,
    waiver_id: &str,
    repo_path: Option<&str>,
) -> Result<SpendBreakerConfig, CommandError> {
    revoke_breaker_waiver_at_in_dir(
        config_dir,
        waiver_id,
        repo_path,
        crate::ledger::ids::now_millis(),
    )
}

pub fn revoke_breaker_waiver_at_in_dir(
    config_dir: &Path,
    waiver_id: &str,
    repo_path: Option<&str>,
    now_ms: u64,
) -> Result<SpendBreakerConfig, CommandError> {
    let target = waiver_id.trim();
    if target.is_empty() {
        return Err(CommandError::plain("Waiver id must be non-empty."));
    }
    let mut cfg = load_breaker_config_in_dir(Some(config_dir));
    let mut revoked: Option<SpendBreakerWaiver> = None;
    cfg.active_waivers.retain(|w| {
        if w.id == target && revoked.is_none() {
            revoked = Some(w.clone());
            false
        } else {
            true
        }
    });
    let saved =
        save_breaker_config_at_in_dir(config_dir, &cfg, now_ms).map_err(CommandError::plain)?;
    if let Some(removed) = revoked {
        append_spend_audit_event(
            repo_path,
            SPEND_AUDIT_ACTION_REVOKED,
            removed.session_id.clone(),
            Some(removed.id.clone()),
            serde_json::json!({
                "waiver_id": removed.id,
                "scope": removed.scope,
                "session_id": removed.session_id,
                "temp_cap_delta_usd": removed.temp_cap_delta_usd,
                "expires_at_utc": removed.expires_at_utc,
                "reason": removed.reason,
            }),
        )?;
    }
    Ok(saved)
}

pub fn save_breaker_config(
    cfg: SpendBreakerConfig,
    repo_path: Option<String>,
) -> Result<SpendBreakerConfig, CommandError> {
    let dir = effective_config_dir()
        .ok_or_else(|| CommandError::plain("Could not resolve configuration directory."))?;
    save_breaker_config_with_audit_in_dir(&dir, &cfg, repo_path.as_deref())
}

pub fn grant_breaker_waiver(
    request: SpendBreakerWaiveRequest,
) -> Result<SpendBreakerConfig, CommandError> {
    let dir = effective_config_dir()
        .ok_or_else(|| CommandError::plain("Could not resolve configuration directory."))?;
    grant_breaker_waiver_in_dir(&dir, &request)
}

pub fn revoke_breaker_waiver(
    waiver_id: String,
    repo_path: Option<String>,
) -> Result<SpendBreakerConfig, CommandError> {
    let dir = effective_config_dir()
        .ok_or_else(|| CommandError::plain("Could not resolve configuration directory."))?;
    revoke_breaker_waiver_in_dir(&dir, &waiver_id, repo_path.as_deref())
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
                active_waivers: Vec::new(),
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
                active_waivers: Vec::new(),
            },
            SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(-5.0),
                session_cap_usd: None,
                active_waivers: Vec::new(),
            },
            SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(f64::NAN),
                session_cap_usd: None,
                active_waivers: Vec::new(),
            },
            SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: None,
                session_cap_usd: Some(250_000.0),
                active_waivers: Vec::new(),
            },
        ] {
            assert!(validate_breaker_config(&bad).is_err());
        }
    }

    #[test]
    fn period_timestamp_bounds_handles_regular_and_december_rollover() {
        assert_eq!(
            period_timestamp_bounds("2026-03"),
            (
                "2026-03-01T00:00:00".to_string(),
                "2026-04-01T00:00:00".to_string()
            )
        );
        assert_eq!(
            period_timestamp_bounds("2026-12"),
            (
                "2026-12-01T00:00:00".to_string(),
                "2027-01-01T00:00:00".to_string()
            )
        );
        assert_eq!(
            period_timestamp_bounds("9999-12"),
            (
                "9999-12-01T00:00:00".to_string(),
                "9999-13-01T00:00:00".to_string()
            )
        );
    }

    #[test]
    fn parse_usage_detail_handles_floats_malformed_fields_and_non_string_model() {
        // Unsigned ints and positive floats (ceiled)
        let (usage, model) = parse_usage_detail(Some(
            r#"{"model":"  claude-sonnet-4-6  ","usage":{"input":100,"output":12.1,"cache_read":0.0,"cache_creation":3.9},"extra":{"nested":[1,2,3]}}"#,
        ))
        .expect("valid usage");
        assert_eq!(
            usage,
            TokenUsage {
                input: 100,
                output: 13,
                cache_read: 0,
                cache_creation: 4,
            }
        );
        assert_eq!(model.as_deref(), Some("claude-sonnet-4-6"));

        // Negative numbers, strings, booleans, nulls, objects, arrays in token fields fall back to 0;
        // non-string model falls back to None without failing the row.
        let (usage, model) = parse_usage_detail(Some(
            r#"{"model":123,"usage":{"input":-50,"output":-1.5,"cache_read":"42","cache_creation":[1,2]}}"#,
        ))
        .map_or((TokenUsage::default(), None), |v| v);
        assert_eq!(usage, TokenUsage::default());
        assert_eq!(model, None);

        let (usage, model) = parse_usage_detail(Some(
            r#"{"model":{"id":"x"},"usage":{"input":500,"output":null,"cache_read":true,"cache_creation":{"k":"v"}}}"#,
        ))
        .expect("row with valid input and malformed siblings must still parse");
        assert_eq!(
            usage,
            TokenUsage {
                input: 500,
                output: 0,
                cache_read: 0,
                cache_creation: 0,
            }
        );
        assert_eq!(model, None);

        // Blank model string becomes None
        let (_, model) =
            parse_usage_detail(Some(r#"{"model":"   ","usage":{"input":1}}"#)).expect("valid");
        assert_eq!(model, None);

        // Missing usage, null usage, non-object usage, all-zero usage, and invalid JSON return None
        for bad in [
            None,
            Some(""),
            Some("not json"),
            Some("[]"),
            Some(r#"{"model":"claude-sonnet-4-6"}"#),
            Some(r#"{"usage":null}"#),
            Some(r#"{"usage":123}"#),
            Some(r#"{"usage":[]}"#),
            Some(r#"{"usage":{"input":0,"output":0,"cache_read":0,"cache_creation":0}}"#),
        ] {
            assert_eq!(parse_usage_detail(bad), None, "expected None for {bad:?}");
        }
    }

    fn insert_usage_rows_raw(repo_str: &str, rows: &[(&str, &str, &str, &str)]) {
        // Ensure schema exists first via a dummy read/open, then bulk insert directly.
        let _ = crate::ledger::status(repo_str);
        let db_path = crate::ledger::ledger_path(repo_str);
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO events (ulid, ts_utc, repo_path, actor_kind, actor_id, session_id, action, outcome, detail_json)
                     VALUES (?1, ?2, ?3, 'agent', ?4, ?5, 'session.usage', 'ok', ?6)",
                )
                .unwrap();
            for (idx, (ts_utc, actor_id, session_id, detail_json)) in rows.iter().enumerate() {
                stmt.execute(rusqlite::params![
                    format!("01U{idx:023}"),
                    ts_utc,
                    repo_str,
                    actor_id,
                    session_id,
                    detail_json,
                ])
                .unwrap();
            }
        }
        tx.commit().unwrap();
    }

    #[test]
    fn spend_summary_aggregates_over_single_connection_across_more_than_one_page() {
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

        let detail = r#"{"model":"claude-sonnet-4-6","usage":{"input":1000,"output":100,"cache_read":0,"cache_creation":0}}"#;
        let mut batch = Vec::with_capacity(2_502);
        // Out-of-period rows before and after December 2026 must be excluded.
        batch.push(("2026-11-30T23:59:59.000Z", "claude", "sess-prev", detail));
        for i in 0..2_500usize {
            let sid = if i % 2 == 0 { "sess-a" } else { "sess-b" };
            let ts = if i < 500 {
                "2026-12-31T10:00:00.000Z"
            } else {
                "2026-12-15T10:00:00.000Z"
            };
            batch.push((ts, "claude", sid, detail));
        }
        batch.push(("2027-01-01T00:00:00.000Z", "claude", "sess-next", detail));
        insert_usage_rows_raw(&repo_str, &batch);

        let before_reads = crate::ledger::ledger_reads_count();
        let summary = spend_summary_in_dir(
            &repo_str,
            Some(dir.path()),
            Some("2026-12-31"),
            Some("2026-12"),
        )
        .unwrap();
        let after_reads = crate::ledger::ledger_reads_count();

        assert_eq!(
            after_reads - before_reads,
            1,
            "spend summary over 2500 rows must open the ledger exactly once"
        );
        assert_eq!(summary.total_input_tokens, 2_500_000);
        assert_eq!(summary.total_output_tokens, 250_000);
        assert_eq!(summary.sessions.len(), 2);
        // Each row: 1000 input ($3/M = 3000 nano) + 100 output ($15/M = 1500 nano) = 4500 nano?
        // Wait: 1000 * 3e9 / 1e6 = 3_000_000 nano, 100 * 15e9 / 1e6 = 1_500_000 nano -> 4_500_000 nano/row.
        assert_eq!(summary.month_cost_nano_usd, 2_500 * 4_500_000);
        assert_eq!(summary.today_cost_nano_usd, 500 * 4_500_000);
    }

    /// Before-and-after latency benchmark on 10,000 usage rows.
    /// Run with:
    /// `cargo test --manifest-path src-tauri/Cargo.toml --release --lib -- --ignored --nocapture insights::spend::tests::bench_spend_summary_10k_usage_rows`
    #[test]
    #[ignore = "benchmark: compares paged Value parsing vs single-connection typed streaming on 10k rows"]
    fn bench_spend_summary_10k_usage_rows() {
        use crate::ledger::{query_readonly_page, EventQuery};
        use std::time::Instant;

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

        let detail = r#"{"model":"claude-sonnet-4-6","usage":{"input":1200,"output":300,"cache_read":500,"cache_creation":100},"turn":7,"provider":"anthropic"}"#;
        let mut batch = Vec::with_capacity(10_000);
        for i in 0..10_000usize {
            let sid = match i % 4 {
                0 => "sess-0",
                1 => "sess-1",
                2 => "sess-2",
                _ => "sess-3",
            };
            let ts = if i < 2_000 {
                "2026-12-31T10:00:00.000Z"
            } else {
                "2026-12-10T10:00:00.000Z"
            };
            batch.push((ts, "claude", sid, detail));
        }
        insert_usage_rows_raw(&repo_str, &batch);

        let (catalog, _) = load_pricing_catalog(Some(dir.path()));
        let period_ym = "2026-12";
        let today_prefix = "2026-12-31";

        let legacy_paged_value = || -> u64 {
            let mut month_nano: u64 = 0;
            let period_since_ts = format!("{period_ym}-01T00:00:00");
            let mut after_id: i64 = 0;
            for _ in 0..500 {
                let query = EventQuery {
                    after: after_id,
                    limit: 1000,
                    descending: false,
                    since_ts: Some(period_since_ts.clone()),
                    action: Some("session.usage".to_string()),
                    ..Default::default()
                };
                let Some(page) = query_readonly_page(&repo_str, &query, 4 * 1024 * 1024).unwrap()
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
                    if !ev.ts_utc.starts_with(period_ym) {
                        continue;
                    }
                    let Some(raw) = ev.detail_json.as_deref() else {
                        continue;
                    };
                    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) else {
                        continue;
                    };
                    let Some(u) = val.get("usage") else {
                        continue;
                    };
                    let usage = TokenUsage {
                        input: u.get("input").and_then(|v| v.as_u64()).unwrap_or(0),
                        output: u.get("output").and_then(|v| v.as_u64()).unwrap_or(0),
                        cache_read: u.get("cache_read").and_then(|v| v.as_u64()).unwrap_or(0),
                        cache_creation: u
                            .get("cache_creation")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0),
                    };
                    let model = val.get("model").and_then(|v| v.as_str());
                    let agent_kind =
                        sanitize_agent_kind(ev.actor_id.as_deref().unwrap_or(&ev.actor_kind));
                    let pricing = resolve_model_pricing(&catalog, model, &agent_kind);
                    month_nano = month_nano.saturating_add(compute_cost_nano_usd(usage, pricing));
                }
                if last_id <= after_id || (!page.more && !page.byte_capped) {
                    break;
                }
                after_id = last_id;
            }
            month_nano
        };

        let mut best_legacy = u128::MAX;
        let mut best_new = u128::MAX;
        for _ in 0..5 {
            let t0 = Instant::now();
            let old_nano = legacy_paged_value();
            best_legacy = best_legacy.min(t0.elapsed().as_micros());

            let t1 = Instant::now();
            let summary = spend_summary_in_dir(
                &repo_str,
                Some(dir.path()),
                Some(today_prefix),
                Some(period_ym),
            )
            .unwrap();
            best_new = best_new.min(t1.elapsed().as_micros());
            assert_eq!(old_nano, summary.month_cost_nano_usd);
        }
        println!(
            "SPEND_BENCH 10,000 usage rows (min of 5): legacy paged+Value = {best_legacy} us, single-conn+typed = {best_new} us (speedup {:.2}x)",
            best_legacy as f64 / best_new.max(1) as f64
        );
        assert!(best_new <= best_legacy);
    }

    #[test]
    fn run_spend_summary_isolates_run_sessions_and_tracks_latest_turn_context() {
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
                daily_cap_usd: Some(25.0),
                session_cap_usd: Some(1.0),
                active_waivers: Vec::new(),
            },
        )
        .unwrap();

        // Two turns belonging to the inspected run across its two session IDs.
        append(Draft {
            repo_path: repo_str.clone(),
            action: "session.usage".into(),
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some("claude".into()),
            session_id: Some("run-agent-1".into()),
            outcome: Some(Outcome::Ok),
            detail_json: Some(
                serde_json::json!({
                    "model": "claude-sonnet-4-6",
                    "usage": { "input": 100_000, "output": 20_000, "cache_read": 50_000, "cache_creation": 0 }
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
            actor_id: Some("claude".into()),
            session_id: Some("run-pty-1".into()),
            outcome: Some(Outcome::Ok),
            detail_json: Some(
                serde_json::json!({
                    "model": "claude-sonnet-4-6",
                    "usage": { "input": 40_000, "output": 30_000, "cache_read": 80_000, "cache_creation": 10_000 }
                })
                .to_string(),
            ),
            ..Default::default()
        })
        .unwrap();

        // Unrelated repo session that must NOT bleed into this run's spend.
        append(Draft {
            repo_path: repo_str.clone(),
            action: "session.usage".into(),
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some("claude".into()),
            session_id: Some("other-session".into()),
            outcome: Some(Outcome::Ok),
            detail_json: Some(
                serde_json::json!({
                    "model": "claude-opus-4-6",
                    "usage": { "input": 500_000, "output": 100_000, "cache_read": 0, "cache_creation": 0 }
                })
                .to_string(),
            ),
            ..Default::default()
        })
        .unwrap();

        let summary = run_spend_summary_in_dir(
            &repo_str,
            &[
                "run-agent-1".into(),
                "run-pty-1".into(),
                "run-agent-1".into(),
            ],
            Some(dir.path()),
        )
        .unwrap();

        assert_eq!(summary.session_ids, vec!["run-agent-1", "run-pty-1"]);
        assert_eq!(summary.model.as_deref(), Some("claude-sonnet-4-6"));
        assert_eq!(summary.responses, 2);
        assert_eq!(summary.input_tokens, 140_000);
        assert_eq!(summary.output_tokens, 50_000);
        assert_eq!(summary.cache_read_tokens, 130_000);
        assert_eq!(summary.cache_creation_tokens, 10_000);
        // Latest turn context = 40_000 + 80_000 + 10_000 = 130_000 (not cumulative 280_000).
        assert_eq!(summary.last_turn_context_tokens, 130_000);
        // Turn 1: 0.1*3 + 0.02*15 + 0.05*0.3 = 0.615 USD
        // Turn 2: 0.04*3 + 0.03*15 + 0.08*0.3 + 0.01*3.75 = 0.12 + 0.45 + 0.024 + 0.0375 = 0.6315 USD
        // Total = 1.2465 USD -> trips $1.00 per-session cap!
        assert_eq!(summary.cost_nano_usd, 1_246_500_000);
        assert_eq!(summary.session_cap_usd, Some(1.0));
        assert!(summary.session_tripped);
    }

    #[test]
    fn run_spend_summary_enforces_session_id_cap_and_handles_empty_ids() {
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

        let too_many: Vec<String> = (0..=MAX_RUN_SESSION_IDS)
            .map(|i| format!("s-{i}"))
            .collect();
        assert!(run_spend_summary_in_dir(&repo_str, &too_many, Some(dir.path())).is_err());

        let empty = run_spend_summary_in_dir(&repo_str, &["  ".into()], Some(dir.path())).unwrap();
        assert!(empty.session_ids.is_empty());
        assert_eq!(empty.responses, 0);
        assert_eq!(empty.cost_nano_usd, 0);
        assert!(!empty.session_tripped);
    }

    #[test]
    fn spend_summary_separates_today_tokens_and_tracks_latest_turn_per_session() {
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
            actor_id: Some("claude".into()),
            session_id: Some("s-multi".into()),
            outcome: Some(Outcome::Ok),
            detail_json: Some(
                serde_json::json!({
                    "model": "claude-sonnet-4-6",
                    "usage": { "input": 100_000, "output": 5_000, "cache_read": 20_000, "cache_creation": 0 }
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
            actor_id: Some("claude".into()),
            session_id: Some("s-multi".into()),
            outcome: Some(Outcome::Ok),
            detail_json: Some(
                serde_json::json!({
                    "model": "claude-sonnet-4-6",
                    "usage": { "input": 15_000, "output": 2_000, "cache_read": 35_000, "cache_creation": 5_000 }
                })
                .to_string(),
            ),
            ..Default::default()
        })
        .unwrap();

        let summary_today =
            spend_summary_in_dir(&repo_str, Some(dir.path()), Some(&today), Some(&period)).unwrap();
        assert_eq!(summary_today.today_input_tokens, 115_000);
        assert_eq!(summary_today.today_output_tokens, 7_000);
        assert_eq!(summary_today.today_cache_read_tokens, 55_000);
        assert_eq!(summary_today.today_cache_creation_tokens, 5_000);
        assert_eq!(summary_today.sessions.len(), 1);
        assert!(!summary_today.sessions[0].last_activity_ts.is_empty());
        // Latest turn context = 15_000 + 35_000 + 5_000 = 55_000
        assert_eq!(summary_today.sessions[0].last_turn_context_tokens, 55_000);

        // When today_override is another day in the same period, today_*_tokens are 0 while month totals remain.
        let summary_other_day = spend_summary_in_dir(
            &repo_str,
            Some(dir.path()),
            Some("1999-01-01"),
            Some(&period),
        )
        .unwrap();
        assert_eq!(summary_other_day.today_input_tokens, 0);
        assert_eq!(summary_other_day.today_output_tokens, 0);
        assert_eq!(summary_other_day.today_cost_nano_usd, 0);
        assert_eq!(summary_other_day.total_input_tokens, 115_000);
    }

    #[test]
    fn waivers_unblock_hooks_log_ledger_events_revoke_and_prune_expired() {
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

        // Save caps with audit trail
        save_breaker_config_with_audit_in_dir(
            dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(1.0),
                session_cap_usd: Some(0.5),
                active_waivers: Vec::new(),
            },
            Some(&repo_str),
        )
        .unwrap();

        let (today, period) = utc_today_and_period();
        append(Draft {
            repo_path: repo_str.clone(),
            action: "session.usage".into(),
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some("claude".into()),
            session_id: Some("sess-waive".into()),
            outcome: Some(Outcome::Ok),
            detail_json: Some(
                serde_json::json!({
                    "model": "claude-sonnet-4-6",
                    "usage": {
                        "input": 200_000,
                        "output": 50_000,
                        "cache_read": 0,
                        "cache_creation": 0
                    }
                })
                .to_string(),
            ),
            ..Default::default()
        })
        .unwrap();

        // Both daily ($1.35 >= $1.00) and session ($1.35 >= $0.50) are tripped.
        assert!(hook_refusal_in_dir(&repo_str, "sess-waive", Some(dir.path())).is_some());

        // Grant a daily snooze for 30m.
        let after_daily = grant_breaker_waiver_in_dir(
            dir.path(),
            &SpendBreakerWaiveRequest {
                repo_path: Some(repo_str.clone()),
                scope: SpendWaiverScope::Daily,
                session_id: None,
                duration_minutes: Some(30),
                until_end_of_utc_day: false,
                temp_cap_delta_usd: None,
                reason: Some("finish migration".into()),
            },
        )
        .unwrap();
        assert_eq!(after_daily.active_waivers.len(), 1);
        let daily_waiver_id = after_daily.active_waivers[0].id.clone();

        // Session is still tripped until waived.
        let still_refused = hook_refusal_in_dir(&repo_str, "sess-waive", Some(dir.path()))
            .expect("session cap should still refuse before session waiver");
        assert!(still_refused.contains("sess-waive"), "{still_refused}");

        // Grant a session waiver.
        let after_session = grant_breaker_waiver_in_dir(
            dir.path(),
            &SpendBreakerWaiveRequest {
                repo_path: Some(repo_str.clone()),
                scope: SpendWaiverScope::Session,
                session_id: Some("sess-waive".into()),
                duration_minutes: Some(60),
                until_end_of_utc_day: false,
                temp_cap_delta_usd: None,
                reason: Some("unblock edit".into()),
            },
        )
        .unwrap();
        assert_eq!(after_session.active_waivers.len(), 2);

        // Hook is now unblocked and summary reports waived=true, tripped=false.
        assert!(hook_refusal_in_dir(&repo_str, "sess-waive", Some(dir.path())).is_none());
        let waived_summary =
            spend_summary_in_dir(&repo_str, Some(dir.path()), Some(&today), Some(&period)).unwrap();
        assert!(!waived_summary.breaker_status.tripped);
        assert!(waived_summary.breaker_status.waived);
        assert!(waived_summary.breaker_status.daily_waived);
        assert_eq!(
            waived_summary.breaker_status.waived_sessions,
            vec!["sess-waive"]
        );
        assert_eq!(waived_summary.breaker_status.active_waivers.len(), 2);

        // Revoke the daily waiver -> daily breaker re-arms immediately!
        let after_revoke =
            revoke_breaker_waiver_in_dir(dir.path(), &daily_waiver_id, Some(&repo_str)).unwrap();
        assert_eq!(after_revoke.active_waivers.len(), 1);
        assert!(hook_refusal_in_dir(&repo_str, "sess-waive", Some(dir.path())).is_some());

        // Verify all three audit event types were recorded in the repository ledger.
        let final_summary =
            spend_summary_in_dir(&repo_str, Some(dir.path()), Some(&today), Some(&period)).unwrap();
        let actions: Vec<&str> = final_summary
            .recent_audit_events
            .iter()
            .map(|e| e.action.as_str())
            .collect();
        assert!(actions.contains(&SPEND_AUDIT_ACTION_UPDATED), "{actions:?}");
        assert!(actions.contains(&SPEND_AUDIT_ACTION_WAIVED), "{actions:?}");
        assert!(actions.contains(&SPEND_AUDIT_ACTION_REVOKED), "{actions:?}");

        // Expired waivers are ignored by evaluate_breakers_at and pruned on save.
        let now_ms = crate::ledger::ids::now_millis();
        let expired_waiver = SpendBreakerWaiver {
            id: "wvr_expired".into(),
            scope: SpendWaiverScope::Daily,
            session_id: None,
            temp_cap_delta_usd: None,
            expires_at_utc: crate::ledger::ids::iso8601_utc(now_ms.saturating_sub(60_000)),
            reason: None,
            created_at_utc: None,
        };
        let cfg_with_expired = SpendBreakerConfig {
            enabled: true,
            daily_cap_usd: Some(1.0),
            session_cap_usd: None,
            active_waivers: vec![expired_waiver],
        };
        let status = evaluate_breakers_at(&cfg_with_expired, 2.0, &[], now_ms);
        assert!(status.daily_tripped);
        assert!(!status.waived);
        assert!(status.active_waivers.is_empty());

        let pruned = save_breaker_config_at_in_dir(dir.path(), &cfg_with_expired, now_ms).unwrap();
        assert!(pruned.active_waivers.is_empty());
    }

    #[test]
    fn daily_temp_cap_delta_raises_effective_cap_until_expiry() {
        let now_ms = crate::ledger::ids::now_millis();
        let cfg = SpendBreakerConfig {
            enabled: true,
            daily_cap_usd: Some(25.0),
            session_cap_usd: None,
            active_waivers: vec![SpendBreakerWaiver {
                id: "wvr_bump".into(),
                scope: SpendWaiverScope::Daily,
                session_id: None,
                temp_cap_delta_usd: Some(10.0),
                expires_at_utc: crate::ledger::ids::iso8601_utc(now_ms + 3_600_000),
                reason: Some("+$10 bump".into()),
                created_at_utc: None,
            }],
        };
        let under = evaluate_breakers_at(&cfg, 30.0, &[], now_ms);
        assert!(!under.daily_tripped);
        assert!(under.waived);
        assert_eq!(under.effective_daily_cap_usd, Some(35.0));

        let over = evaluate_breakers_at(&cfg, 36.0, &[], now_ms);
        assert!(over.daily_tripped);
        assert!(over.tripped);
        assert_eq!(over.effective_daily_cap_usd, Some(35.0));
    }
}
