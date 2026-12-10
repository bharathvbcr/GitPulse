//! Solo AI Spend (`models.dev` pricing catalog) and Solo Runaway Circuit Breakers.
//!
//! Privacy & edition invariants (Waylode Primary):
//! - Pricing lookup, USD cost computation from ingested `session.usage` ledger
//!   events, and solo daily/session USD runaway circuit breakers run 100% locally
//!   and sign-in-free (`requires_sign_in: false`, `paywalled: false`, zero network).

use crate::ipc_error::CommandError;
use crate::ledger::{query_readonly_page, EventQuery};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{BufRead as _, BufReader, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const SPEND_BREAKERS_FILE: &str = "spend-breakers.json";
pub const SPEND_LEDGER_FILE: &str = "spend-ledger.sqlite";
pub const SPEND_LIVE_JOURNAL_FILE: &str = "spend-live.jsonl";
pub const SPEND_SNAPSHOT_FILE: &str = "spend-snapshot.json";
pub const MODELS_PRICING_CACHE_FILE: &str = "models-pricing-cache.json";
const MAX_CONFIG_BYTES: u64 = 64 * 1024;
const MAX_PRICING_CACHE_BYTES: u64 = 256 * 1024;
const MAX_LEDGER_READ_BYTES: usize = 4 * 1024 * 1024;
const MAX_TRANSCRIPT_TAIL_BYTES: usize = 2 * 1024 * 1024;
const MAX_LIVE_JOURNAL_DRAIN_BYTES: usize = 2 * 1024 * 1024;
const LEDGER_PAGE_SIZE: u32 = 1000;
const MAX_LEDGER_PAGES: usize = 500;
const MAX_CAP_USD: f64 = 100_000.0;
const NANO_PER_USD: f64 = 1_000_000_000.0;
const SQLITE_BUSY_TIMEOUT_MS: u64 = 250;
const UNATTRIBUTED_SESSION_PREFIX: &str = "unattributed:";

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
///
/// When `active_session_id` is `Some(sid)` (non-blank), a tripped session cap
/// blocks ONLY that matching `session_id` and never locks out other sessions.
/// Unattributed/blank session IDs are never merged and never trip another session.
pub fn evaluate_breakers_for_session(
    breakers: &SpendBreakerConfig,
    today_cost_usd: f64,
    sessions: &[SessionSpendRow],
    active_session_id: Option<&str>,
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
                .filter(|s| {
                    let sid = s.session_id.trim();
                    !sid.is_empty()
                        && !sid.starts_with(UNATTRIBUTED_SESSION_PREFIX)
                        && cap > 0.0
                        && s.cost_usd >= cap
                })
                .map(|s| s.session_id.clone())
                .collect()
        })
        .unwrap_or_default();

    let active_sid = active_session_id
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with(UNATTRIBUTED_SESSION_PREFIX));
    let session_tripped = match active_sid {
        Some(sid) => tripped_sessions.iter().any(|s| s == sid),
        None => !tripped_sessions.is_empty(),
    };
    let tripped = daily_tripped || session_tripped;
    let reason = if daily_tripped {
        Some(format!(
            "Daily AI spend cap reached (${:.2} / ${:.2}).",
            today_cost_usd,
            breakers.daily_cap_usd.unwrap_or(0.0)
        ))
    } else if session_tripped {
        if let Some(sid) = active_sid {
            Some(format!(
                "Session {sid} reached the ${:.2} per-session runaway cap.",
                breakers.session_cap_usd.unwrap_or(0.0)
            ))
        } else {
            Some(format!(
                "{} session(s) reached the ${:.2} per-session runaway cap.",
                tripped_sessions.len(),
                breakers.session_cap_usd.unwrap_or(0.0)
            ))
        }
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

/// Evaluates solo daily/session runaway circuit breakers (100% local & free in Primary).
pub fn evaluate_breakers(
    breakers: &SpendBreakerConfig,
    today_cost_usd: f64,
    sessions: &[SessionSpendRow],
) -> SpendBreakerStatus {
    evaluate_breakers_for_session(breakers, today_cost_usd, sessions, None)
}

/// One live spend record written directly from Mavi, Manvi, active transcript
/// tailing, or mirrored from a repository ledger.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveSpendEvent {
    pub event_key: String,
    pub ts_utc: String,
    pub repo_path: String,
    pub session_id: String,
    pub agent_kind: String,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub cost_nano_usd: u64,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SpendSnapshot {
    day_utc: String,
    today_cost_nano_usd: u64,
    sessions: BTreeMap<String, u64>,
    live_journal_offset: u64,
    updated_at_ms: u64,
}

fn now_utc_iso_and_ms() -> (String, u64) {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0));
    (crate::ledger::ids::iso8601_utc(now_ms), now_ms)
}

fn day_and_period_from_ts(ts_utc: &str) -> (String, String) {
    let trimmed = ts_utc.trim();
    if trimmed.len() >= 10 && trimmed.as_bytes()[4] == b'-' && trimmed.as_bytes()[7] == b'-' {
        return (trimmed[0..10].to_string(), trimmed[0..7].to_string());
    }
    utc_today_and_period()
}

fn open_user_spend_db(config_dir: &Path) -> Result<Connection, String> {
    std::fs::create_dir_all(config_dir).map_err(|e| {
        format!(
            "Could not create spend ledger directory {}: {e}",
            config_dir.display()
        )
    })?;
    let db_path = config_dir.join(SPEND_LEDGER_FILE);
    let conn = Connection::open(&db_path).map_err(|e| {
        format!(
            "Could not open user spend ledger {}: {e}",
            db_path.display()
        )
    })?;
    conn.busy_timeout(Duration::from_millis(SQLITE_BUSY_TIMEOUT_MS))
        .map_err(|e| format!("Could not configure spend ledger timeout: {e}"))?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         CREATE TABLE IF NOT EXISTS spend_events (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             event_key TEXT NOT NULL UNIQUE,
             ts_utc TEXT NOT NULL,
             day_utc TEXT NOT NULL,
             period_ym TEXT NOT NULL,
             repo_path TEXT NOT NULL,
             session_id TEXT NOT NULL,
             agent_kind TEXT NOT NULL,
             model TEXT NOT NULL,
             input_tokens INTEGER NOT NULL DEFAULT 0,
             output_tokens INTEGER NOT NULL DEFAULT 0,
             cache_read_tokens INTEGER NOT NULL DEFAULT 0,
             cache_creation_tokens INTEGER NOT NULL DEFAULT 0,
             cost_nano_usd INTEGER NOT NULL DEFAULT 0,
             source TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_spend_events_day_utc ON spend_events(day_utc);
         CREATE INDEX IF NOT EXISTS idx_spend_events_period_ym ON spend_events(period_ym);
         CREATE INDEX IF NOT EXISTS idx_spend_events_session_id ON spend_events(session_id);
         CREATE TABLE IF NOT EXISTS spend_cursors (
             path TEXT PRIMARY KEY,
             byte_offset INTEGER NOT NULL DEFAULT 0,
             file_len INTEGER NOT NULL DEFAULT 0,
             updated_at_ms INTEGER NOT NULL DEFAULT 0
         );",
    )
    .map_err(|e| {
        format!(
            "Could not initialize user spend ledger {}: {e}",
            db_path.display()
        )
    })?;
    Ok(conn)
}

fn upsert_spend_event(conn: &Connection, ev: &LiveSpendEvent) -> Result<(), String> {
    let (day_utc, period_ym) = day_and_period_from_ts(&ev.ts_utc);
    let sid = ev.session_id.trim();
    let agent = sanitize_agent_kind(&ev.agent_kind);
    let model = ev.model.trim();
    conn.execute(
        "INSERT INTO spend_events (
             event_key, ts_utc, day_utc, period_ym, repo_path, session_id,
             agent_kind, model, input_tokens, output_tokens, cache_read_tokens,
             cache_creation_tokens, cost_nano_usd, source
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         ON CONFLICT(event_key) DO UPDATE SET
             ts_utc = excluded.ts_utc,
             day_utc = excluded.day_utc,
             period_ym = excluded.period_ym,
             input_tokens = MAX(spend_events.input_tokens, excluded.input_tokens),
             output_tokens = MAX(spend_events.output_tokens, excluded.output_tokens),
             cache_read_tokens = MAX(spend_events.cache_read_tokens, excluded.cache_read_tokens),
             cache_creation_tokens = MAX(spend_events.cache_creation_tokens, excluded.cache_creation_tokens),
             cost_nano_usd = MAX(spend_events.cost_nano_usd, excluded.cost_nano_usd)",
        params![
            ev.event_key,
            ev.ts_utc,
            day_utc,
            period_ym,
            ev.repo_path,
            sid,
            agent,
            model,
            ev.input_tokens as i64,
            ev.output_tokens as i64,
            ev.cache_read_tokens as i64,
            ev.cache_creation_tokens as i64,
            ev.cost_nano_usd as i64,
            ev.source,
        ],
    )
    .map_err(|e| format!("Could not record spend event: {e}"))?;
    Ok(())
}

fn publish_snapshot(conn: &Connection, config_dir: &Path, today_prefix: &str) {
    let today_nano: i64 = conn
        .query_row(
            "SELECT COALESCE(SUM(cost_nano_usd), 0) FROM spend_events WHERE day_utc = ?1",
            params![today_prefix],
            |row| row.get(0),
        )
        .unwrap_or(0);
    let mut sessions = BTreeMap::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT session_id, COALESCE(SUM(cost_nano_usd), 0)
         FROM spend_events
         WHERE session_id != ''
         GROUP BY session_id",
    ) {
        if let Ok(rows) = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        }) {
            for row in rows.flatten() {
                if !row.0.is_empty() && row.1 > 0 {
                    sessions.insert(row.0, row.1 as u64);
                }
            }
        }
    }
    let journal_path = config_dir.join(SPEND_LIVE_JOURNAL_FILE);
    let journal_key = journal_path.to_string_lossy().into_owned();
    let live_journal_offset: i64 = conn
        .query_row(
            "SELECT byte_offset FROM spend_cursors WHERE path = ?1",
            params![journal_key],
            |row| row.get(0),
        )
        .optional()
        .ok()
        .flatten()
        .unwrap_or(0);
    let (_, now_ms) = now_utc_iso_and_ms();
    let snap = SpendSnapshot {
        day_utc: today_prefix.to_string(),
        today_cost_nano_usd: today_nano.max(0) as u64,
        sessions,
        live_journal_offset: live_journal_offset.max(0) as u64,
        updated_at_ms: now_ms,
    };
    if let Ok(bytes) = serde_json::to_vec(&snap) {
        let _ = write_private_file_atomic(
            &config_dir.join(SPEND_SNAPSHOT_FILE),
            &bytes,
            SPEND_SNAPSHOT_FILE,
        );
    }
}

/// Records one live spend event directly into the unified user-level SQLite ledger
/// beside `spend-breakers.json` and refreshes `spend-snapshot.json`.
pub fn record_live_spend_in_dir(config_dir: &Path, ev: &LiveSpendEvent) -> Result<(), String> {
    if ev.cost_nano_usd == 0
        && ev.input_tokens == 0
        && ev.output_tokens == 0
        && ev.cache_read_tokens == 0
        && ev.cache_creation_tokens == 0
    {
        return Ok(());
    }
    let conn = open_user_spend_db(config_dir)?;
    upsert_spend_event(&conn, ev)?;
    let (today, _) = utc_today_and_period();
    publish_snapshot(&conn, config_dir, &today);
    Ok(())
}

/// Records one live spend event into the effective user-level spend ledger.
pub fn record_live_spend(ev: &LiveSpendEvent) -> Result<(), String> {
    let dir = effective_config_dir()
        .ok_or_else(|| "Could not resolve configuration directory for spend ledger.".to_string())?;
    record_live_spend_in_dir(&dir, ev)
}

/// Mirrors a `session.usage` ledger event into the user-level spend ledger (best-effort).
pub(crate) fn mirror_ledger_usage_event(
    repo_path: &str,
    ulid: &str,
    ts_utc: &str,
    actor_id: Option<&str>,
    actor_kind: &str,
    session_id: Option<&str>,
    object: Option<&str>,
    detail_json: Option<&str>,
) {
    let Some(dir) = effective_config_dir() else {
        return;
    };
    let Some((usage, model_opt)) = parse_usage_detail(detail_json) else {
        return;
    };
    let (catalog, _) = load_pricing_catalog(Some(&dir));
    let agent_kind = sanitize_agent_kind(actor_id.unwrap_or(actor_kind));
    let pricing = resolve_model_pricing(&catalog, model_opt.as_deref(), &agent_kind);
    let nano = compute_cost_nano_usd(usage, pricing);
    let sid = session_id.map(str::trim).unwrap_or("");
    let obj = object.map(str::trim).unwrap_or("");
    let event_key = if !sid.is_empty() && !obj.is_empty() {
        format!("usage:{sid}:{obj}")
    } else {
        format!("repo_ledger:{repo_path}:{ulid}")
    };
    let ev = LiveSpendEvent {
        event_key,
        ts_utc: ts_utc.to_string(),
        repo_path: repo_path.to_string(),
        session_id: sid.to_string(),
        agent_kind,
        model: model_opt.unwrap_or_else(|| pricing.model_id.clone()),
        input_tokens: usage.input,
        output_tokens: usage.output,
        cache_read_tokens: usage.cache_read,
        cache_creation_tokens: usage.cache_creation,
        cost_nano_usd: nano,
        source: "repo_ledger".to_string(),
    };
    let _ = record_live_spend_in_dir(&dir, &ev);
}

/// Drains newly appended JSONL lines from `spend-live.jsonl` (written by Manvi or
/// external sidecars) into the unified SQLite spend ledger.
fn drain_live_journal(conn: &Connection, config_dir: &Path) -> Result<usize, String> {
    let journal_path = config_dir.join(SPEND_LIVE_JOURNAL_FILE);
    let meta = match std::fs::symlink_metadata(&journal_path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => {
            return Err(format!("Could not stat {}: {e}", journal_path.display()));
        }
    };
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", journal_path.display()));
    }
    let file_len = meta.len();
    let key = journal_path.to_string_lossy().into_owned();
    let prev_offset: u64 = conn
        .query_row(
            "SELECT byte_offset FROM spend_cursors WHERE path = ?1",
            params![key],
            |row| row.get::<_, i64>(0),
        )
        .optional()
        .map_err(|e| format!("Could not read live journal cursor: {e}"))?
        .unwrap_or(0)
        .max(0) as u64;
    let start_offset = if file_len < prev_offset {
        0
    } else {
        prev_offset
    };
    if start_offset >= file_len {
        return Ok(0);
    }

    let mut file = std::fs::File::open(&journal_path)
        .map_err(|e| format!("Could not open {}: {e}", journal_path.display()))?;
    file.seek(SeekFrom::Start(start_offset))
        .map_err(|e| format!("Could not seek {}: {e}", journal_path.display()))?;
    let mut reader = BufReader::new(file);
    let mut offset = start_offset;
    let mut bytes_read: usize = 0;
    let mut inserted: usize = 0;
    let mut line = String::new();

    conn.execute_batch("BEGIN IMMEDIATE")
        .map_err(|e| format!("Could not begin live journal transaction: {e}"))?;
    let res = (|| -> Result<(), String> {
        while bytes_read < MAX_LIVE_JOURNAL_DRAIN_BYTES {
            line.clear();
            let n = reader
                .read_line(&mut line)
                .map_err(|e| format!("Could not read {}: {e}", journal_path.display()))?;
            if n == 0 {
                break;
            }
            // Wait for complete newline-terminated records so partial concurrent writes are never skipped.
            if !line.ends_with('\n') {
                break;
            }
            offset = offset.saturating_add(n as u64);
            bytes_read = bytes_read.saturating_add(n);
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(ev) = serde_json::from_str::<LiveSpendEvent>(trimmed) {
                upsert_spend_event(conn, &ev)?;
                inserted += 1;
            }
        }
        let (_, now_ms) = now_utc_iso_and_ms();
        conn.execute(
            "INSERT INTO spend_cursors (path, byte_offset, file_len, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(path) DO UPDATE SET
                 byte_offset = excluded.byte_offset,
                 file_len = excluded.file_len,
                 updated_at_ms = excluded.updated_at_ms",
            params![key, offset as i64, file_len as i64, now_ms as i64],
        )
        .map_err(|e| format!("Could not update live journal cursor: {e}"))?;
        Ok(())
    })();
    match res {
        Ok(()) => {
            conn.execute_batch("COMMIT")
                .map_err(|e| format!("Could not commit live journal transaction: {e}"))?;
            Ok(inserted)
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

/// Parses one Claude Code or Codex JSONL transcript line for live token usage.
fn parse_live_transcript_usage_line(
    line: &str,
    default_session_id: &str,
    default_cwd: &str,
    transcript_path: &str,
    line_offset: u64,
    catalog: &[ModelPricing],
) -> Option<LiveSpendEvent> {
    let val: serde_json::Value = serde_json::from_str(line).ok()?;
    let msg = val.get("message");
    let usage_val = msg
        .and_then(|m| m.get("usage"))
        .or_else(|| val.get("usage"))?;
    let usage = TokenUsage {
        input: usage_val
            .get("input_tokens")
            .or_else(|| usage_val.get("input"))
            .map(json_token_u64)
            .unwrap_or(0),
        output: usage_val
            .get("output_tokens")
            .or_else(|| usage_val.get("output"))
            .map(json_token_u64)
            .unwrap_or(0),
        cache_read: usage_val
            .get("cache_read_input_tokens")
            .or_else(|| usage_val.get("cache_read"))
            .map(json_token_u64)
            .unwrap_or(0),
        cache_creation: usage_val
            .get("cache_creation_input_tokens")
            .or_else(|| usage_val.get("cache_creation"))
            .map(json_token_u64)
            .unwrap_or(0),
    };
    if usage.input == 0 && usage.output == 0 && usage.cache_read == 0 && usage.cache_creation == 0 {
        return None;
    }
    let model_opt = msg
        .and_then(|m| m.get("model"))
        .or_else(|| val.get("model"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let sid = val
        .get("sessionId")
        .or_else(|| val.get("session_id"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default_session_id.trim());
    let cwd = val
        .get("cwd")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default_cwd.trim());
    let ts_utc = val
        .get("timestamp")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| s.len() >= 10)
        .map(str::to_string)
        .unwrap_or_else(|| now_utc_iso_and_ms().0);
    let msg_id = msg
        .and_then(|m| m.get("id"))
        .or_else(|| val.get("uuid"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let pricing = resolve_model_pricing(catalog, model_opt, "claude");
    let cost_nano_usd = compute_cost_nano_usd(usage, pricing);
    let event_key = match (sid.is_empty(), msg_id) {
        (false, Some(mid)) => format!("usage:{sid}:{mid}"),
        _ => format!("transcript:{transcript_path}:{line_offset}"),
    };
    Some(LiveSpendEvent {
        event_key,
        ts_utc,
        repo_path: resolve_git_root_from_path(cwd).unwrap_or_else(|| cwd.to_string()),
        session_id: sid.to_string(),
        agent_kind: "claude".to_string(),
        model: model_opt
            .map(str::to_string)
            .unwrap_or_else(|| pricing.model_id.clone()),
        input_tokens: usage.input,
        output_tokens: usage.output,
        cache_read_tokens: usage.cache_read,
        cache_creation_tokens: usage.cache_creation,
        cost_nano_usd,
        source: "transcript_tail".to_string(),
    })
}

/// Incrementally tails an active session's transcript JSONL file into the unified
/// SQLite spend ledger before evaluating the breaker gate.
fn tail_active_transcript(
    conn: &Connection,
    transcript_path: &str,
    session_id: &str,
    cwd: &str,
    catalog: &[ModelPricing],
) -> Result<usize, String> {
    let trimmed = transcript_path.trim();
    if trimmed.is_empty() {
        return Ok(0);
    }
    let path = Path::new(trimmed);
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(format!("Could not stat transcript {}: {e}", path.display())),
    };
    if !meta.is_file() {
        return Ok(0);
    }
    let file_len = meta.len();
    let prev_offset: u64 = conn
        .query_row(
            "SELECT byte_offset FROM spend_cursors WHERE path = ?1",
            params![trimmed],
            |row| row.get::<_, i64>(0),
        )
        .optional()
        .map_err(|e| format!("Could not read transcript cursor: {e}"))?
        .unwrap_or(0)
        .max(0) as u64;
    let start_offset = if file_len < prev_offset {
        0
    } else {
        prev_offset
    };
    if start_offset >= file_len {
        return Ok(0);
    }

    let mut file = std::fs::File::open(path)
        .map_err(|e| format!("Could not open transcript {}: {e}", path.display()))?;
    file.seek(SeekFrom::Start(start_offset))
        .map_err(|e| format!("Could not seek transcript {}: {e}", path.display()))?;
    let mut reader = BufReader::new(file);
    let mut offset = start_offset;
    let mut bytes_read: usize = 0;
    let mut inserted: usize = 0;
    let mut line = String::new();

    conn.execute_batch("BEGIN IMMEDIATE")
        .map_err(|e| format!("Could not begin transcript tail transaction: {e}"))?;
    let res = (|| -> Result<(), String> {
        while bytes_read < MAX_TRANSCRIPT_TAIL_BYTES {
            line.clear();
            let line_start = offset;
            let n = reader
                .read_line(&mut line)
                .map_err(|e| format!("Could not read transcript {}: {e}", path.display()))?;
            if n == 0 || !line.ends_with('\n') {
                break;
            }
            offset = offset.saturating_add(n as u64);
            bytes_read = bytes_read.saturating_add(n);
            if let Some(ev) = parse_live_transcript_usage_line(
                &line, session_id, cwd, trimmed, line_start, catalog,
            ) {
                upsert_spend_event(conn, &ev)?;
                inserted += 1;
            }
        }
        let (_, now_ms) = now_utc_iso_and_ms();
        conn.execute(
            "INSERT INTO spend_cursors (path, byte_offset, file_len, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(path) DO UPDATE SET
                 byte_offset = excluded.byte_offset,
                 file_len = excluded.file_len,
                 updated_at_ms = excluded.updated_at_ms",
            params![trimmed, offset as i64, file_len as i64, now_ms as i64],
        )
        .map_err(|e| format!("Could not update transcript cursor: {e}"))?;
        Ok(())
    })();
    match res {
        Ok(()) => {
            conn.execute_batch("COMMIT")
                .map_err(|e| format!("Could not commit transcript tail transaction: {e}"))?;
            Ok(inserted)
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

/// Incrementally syncs `session.usage` rows from a repository's local ledger into
/// the unified user-level SQLite spend ledger (idempotent, cursor-tracked).
fn sync_repo_ledger_into_user_db(
    conn: &Connection,
    repo_str: &str,
    catalog: &[ModelPricing],
) -> Result<usize, String> {
    let cursor_key = format!("repo_ledger:{repo_str}");
    let mut after_id: i64 = conn
        .query_row(
            "SELECT byte_offset FROM spend_cursors WHERE path = ?1",
            params![cursor_key],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| format!("Could not read repo sync cursor: {e}"))?
        .unwrap_or(0);

    let mut inserted = 0usize;
    for _ in 0..MAX_LEDGER_PAGES {
        let query = EventQuery {
            after: after_id,
            limit: LEDGER_PAGE_SIZE,
            descending: false,
            action: Some("session.usage".to_string()),
            ..Default::default()
        };
        let Some(page) = query_readonly_page(repo_str, &query, MAX_LEDGER_READ_BYTES)
            .map_err(|e| format!("Could not read repository ledger for spend sync: {e}"))?
        else {
            break;
        };
        if page.events.is_empty() {
            break;
        }
        let mut last_id = after_id;
        conn.execute_batch("BEGIN IMMEDIATE")
            .map_err(|e| format!("Could not begin repo sync transaction: {e}"))?;
        let step_res = (|| -> Result<(), String> {
            for ev in &page.events {
                if ev.id > last_id {
                    last_id = ev.id;
                }
                let Some((usage, model_opt)) = parse_usage_detail(ev.detail_json.as_deref()) else {
                    continue;
                };
                let agent_kind =
                    sanitize_agent_kind(ev.actor_id.as_deref().unwrap_or(&ev.actor_kind));
                let pricing = resolve_model_pricing(catalog, model_opt.as_deref(), &agent_kind);
                let nano = compute_cost_nano_usd(usage, pricing);
                let sid = ev.session_id.as_deref().map(str::trim).unwrap_or("");
                let obj = ev.object.as_deref().map(str::trim).unwrap_or("");
                let event_key = if !sid.is_empty() && !obj.is_empty() {
                    format!("usage:{sid}:{obj}")
                } else {
                    format!("repo_ledger:{repo_str}:{}", ev.ulid)
                };
                upsert_spend_event(
                    conn,
                    &LiveSpendEvent {
                        event_key,
                        ts_utc: ev.ts_utc.clone(),
                        repo_path: repo_str.to_string(),
                        session_id: sid.to_string(),
                        agent_kind,
                        model: model_opt.unwrap_or_else(|| pricing.model_id.clone()),
                        input_tokens: usage.input,
                        output_tokens: usage.output,
                        cache_read_tokens: usage.cache_read,
                        cache_creation_tokens: usage.cache_creation,
                        cost_nano_usd: nano,
                        source: "repo_ledger".to_string(),
                    },
                )?;
                inserted += 1;
            }
            let (_, now_ms) = now_utc_iso_and_ms();
            conn.execute(
                "INSERT INTO spend_cursors (path, byte_offset, file_len, updated_at_ms)
                 VALUES (?1, ?2, 0, ?3)
                 ON CONFLICT(path) DO UPDATE SET
                     byte_offset = excluded.byte_offset,
                     updated_at_ms = excluded.updated_at_ms",
                params![cursor_key, last_id, now_ms as i64],
            )
            .map_err(|e| format!("Could not update repo sync cursor: {e}"))?;
            Ok(())
        })();
        match step_res {
            Ok(()) => {
                conn.execute_batch("COMMIT")
                    .map_err(|e| format!("Could not commit repo sync transaction: {e}"))?;
            }
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(e);
            }
        }
        if last_id <= after_id || (!page.more && !page.byte_capped) {
            break;
        }
        after_id = last_id;
    }
    Ok(inserted)
}

/// Computes local AI spend summary and circuit-breaker verdict from the unified
/// user-level SQLite spend ledger (`spend-ledger.sqlite` beside `spend-breakers.json`)
/// across all repositories and providers. Runs 100% locally and free in Primary.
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
    let dir = config_dir.ok_or_else(|| {
        CommandError::plain("Could not resolve configuration directory for user spend ledger.")
    })?;
    let conn = open_user_spend_db(dir).map_err(CommandError::plain)?;
    let journal_added = drain_live_journal(&conn, dir).map_err(CommandError::plain)?;
    let repo_added =
        sync_repo_ledger_into_user_db(&conn, &repo_str, &catalog).map_err(CommandError::plain)?;
    if journal_added > 0 || repo_added > 0 {
        publish_snapshot(&conn, dir, today_prefix);
    }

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

    let mut stmt = conn
        .prepare(
            "SELECT id, day_utc, session_id, agent_kind, model,
                    input_tokens, output_tokens, cache_read_tokens,
                    cache_creation_tokens, cost_nano_usd
             FROM spend_events
             WHERE period_ym = ?1
             ORDER BY id ASC",
        )
        .map_err(|e| CommandError::plain(format!("Could not query user spend ledger: {e}")))?;
    let rows = stmt
        .query_map(params![period_ym], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, i64>(9)?,
            ))
        })
        .map_err(|e| CommandError::plain(format!("Could not read user spend ledger: {e}")))?;

    for row_res in rows {
        let (id, day_utc, raw_sid, agent_kind, model, in_tok, out_tok, cr_tok, cc_tok, nano_i64) =
            row_res.map_err(|e| {
                CommandError::plain(format!("Could not decode spend ledger row: {e}"))
            })?;
        let nano = nano_i64.max(0) as u64;
        let input = in_tok.max(0) as u64;
        let output = out_tok.max(0) as u64;
        let cache_read = cr_tok.max(0) as u64;
        let cache_creation = cc_tok.max(0) as u64;

        month_nano = month_nano.saturating_add(nano);
        if day_utc == today_prefix {
            today_nano = today_nano.saturating_add(nano);
        }
        total_input = total_input.saturating_add(input);
        total_output = total_output.saturating_add(output);
        total_cache_read = total_cache_read.saturating_add(cache_read);
        total_cache_creation = total_cache_creation.saturating_add(cache_creation);

        // Isolate blank session IDs per event instead of merging them into "unknown".
        let trimmed_sid = raw_sid.trim();
        let sid = if trimmed_sid.is_empty() {
            format!("{UNATTRIBUTED_SESSION_PREFIX}{id}")
        } else {
            trimmed_sid.to_string()
        };
        let entry = by_session.entry(sid).or_default();
        if entry.agent_kind.is_empty() {
            entry.agent_kind = agent_kind;
        }
        if entry.model.is_empty() {
            entry.model = model;
        }
        entry.usage.input = entry.usage.input.saturating_add(input);
        entry.usage.output = entry.usage.output.saturating_add(output);
        entry.usage.cache_read = entry.usage.cache_read.saturating_add(cache_read);
        entry.usage.cache_creation = entry.usage.cache_creation.saturating_add(cache_creation);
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
            let tripped = !session_id.starts_with(UNATTRIBUTED_SESSION_PREFIX)
                && session_cap.is_some_and(|cap| cap > 0.0 && cost_usd >= cap);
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

fn fail_closed_message(detail: &str) -> String {
    format!(
        "spend_breaker_tripped: {detail} Repair or remove {SPEND_LEDGER_FILE}, or disable the solo spend circuit breaker in Settings to resume."
    )
}

/// Fast indexed fail-closed circuit-breaker gate against the unified user-level
/// SQLite spend ledger.
///
/// - When `breakers.enabled` is `false`, returns `None` immediately.
/// - When `breakers.enabled` is `true`, fails closed if `config_dir` cannot resolve
///   or if opening, syncing, tailing, or querying the user-level spend ledger fails.
/// - Daily cap blocks all repositories/sessions for the current UTC day.
/// - Session cap blocks ONLY the matching non-blank `session_id` and never locks
///   out other sessions or new sessions started today after an older session tripped.
pub fn hook_refusal_with_transcript_in_dir(
    cwd: &str,
    session_id: &str,
    transcript_path: &str,
    config_dir: Option<&Path>,
) -> Option<String> {
    let breakers = load_breaker_config_in_dir(config_dir);
    if !breakers.enabled {
        return None;
    }
    let Some(dir) = config_dir else {
        return Some(fail_closed_message(
            "Could not resolve user configuration directory for the spend ledger.",
        ));
    };
    let conn = match open_user_spend_db(dir) {
        Ok(c) => c,
        Err(e) => return Some(fail_closed_message(&e)),
    };
    let (catalog, _) = load_pricing_catalog(Some(dir));
    let (today, _) = utc_today_and_period();

    let mut mutated = false;
    match drain_live_journal(&conn, dir) {
        Ok(n) if n > 0 => mutated = true,
        Ok(_) => {}
        Err(e) => return Some(fail_closed_message(&e)),
    }
    if !transcript_path.trim().is_empty() {
        match tail_active_transcript(&conn, transcript_path, session_id, cwd, &catalog) {
            Ok(n) if n > 0 => mutated = true,
            Ok(_) => {}
            Err(e) => return Some(fail_closed_message(&e)),
        }
    }
    if let Some(repo_root) = resolve_git_root_from_path(cwd) {
        if let Ok(canonical) = std::fs::canonicalize(&repo_root) {
            let repo_str = canonical.to_string_lossy().into_owned();
            match sync_repo_ledger_into_user_db(&conn, &repo_str, &catalog) {
                Ok(n) if n > 0 => mutated = true,
                Ok(_) => {}
                Err(e) => return Some(fail_closed_message(&e)),
            }
        }
    }
    if mutated {
        publish_snapshot(&conn, dir, &today);
    }

    let today_nano: i64 = match conn.query_row(
        "SELECT COALESCE(SUM(cost_nano_usd), 0) FROM spend_events WHERE day_utc = ?1",
        params![today],
        |row| row.get(0),
    ) {
        Ok(v) => v,
        Err(e) => {
            return Some(fail_closed_message(&format!(
                "Could not query daily spend total: {e}"
            )));
        }
    };
    let today_cost_usd = nano_to_usd(today_nano.max(0) as u64);
    if let Some(cap) = breakers.daily_cap_usd {
        if cap > 0.0 && today_cost_usd >= cap {
            return Some(format!(
                "spend_breaker_tripped: Daily AI spend cap reached (${today_cost_usd:.2} / ${cap:.2}). Raise or disable the solo spend circuit breaker in Settings to resume."
            ));
        }
    }

    let sid = session_id.trim();
    if !sid.is_empty() && !sid.starts_with(UNATTRIBUTED_SESSION_PREFIX) {
        if let Some(cap) = breakers.session_cap_usd {
            if cap > 0.0 {
                let session_nano: i64 = match conn.query_row(
                    "SELECT COALESCE(SUM(cost_nano_usd), 0) FROM spend_events WHERE session_id = ?1",
                    params![sid],
                    |row| row.get(0),
                ) {
                    Ok(v) => v,
                    Err(e) => {
                        return Some(fail_closed_message(&format!(
                            "Could not query session spend total: {e}"
                        )));
                    }
                };
                let session_cost_usd = nano_to_usd(session_nano.max(0) as u64);
                if session_cost_usd >= cap {
                    return Some(format!(
                        "spend_breaker_tripped: Session {sid} reached the ${cap:.2} per-session AI spend circuit breaker cap (${session_cost_usd:.2}). Raise or disable the solo spend circuit breaker in Settings to resume."
                    ));
                }
            }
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
    hook_refusal_with_transcript_in_dir(cwd, session_id, "", config_dir)
}

/// Checks `cwd` first, then falls back to `file_path` if needed.
pub fn hook_refusal_for_target_in_dir(
    cwd: &str,
    file_path: &str,
    session_id: &str,
    config_dir: Option<&Path>,
) -> Option<String> {
    hook_refusal_with_transcript_in_dir(cwd, session_id, "", config_dir).or_else(|| {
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
        hook_refusal_with_transcript_in_dir(&candidate_str, session_id, "", config_dir)
    })
}

/// Production hook entry point for `waylode-hook spend-gate`, including
/// incremental active-session transcript tailing before evaluating the gate.
pub fn hook_refusal_for_hook(
    cwd: &str,
    file_path: &str,
    session_id: &str,
    transcript_path: &str,
) -> Option<String> {
    let dir = effective_config_dir();
    hook_refusal_with_transcript_in_dir(cwd, session_id, transcript_path, dir.as_deref()).or_else(
        || {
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
            hook_refusal_with_transcript_in_dir(
                &candidate_str,
                session_id,
                transcript_path,
                dir.as_deref(),
            )
        },
    )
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

/// Fail-closed gate for agent launches, turn continuations, `send_to_agent`, and
/// queue dispatches. Returns `Err(reason)` when the armed breaker is tripped or
/// unreadable.
pub fn check_launch_gate_in_dir(
    cwd: &str,
    session_id: Option<&str>,
    config_dir: Option<&Path>,
) -> Result<(), String> {
    if let Some(refusal) =
        hook_refusal_with_transcript_in_dir(cwd, session_id.unwrap_or(""), "", config_dir)
    {
        return Err(refusal);
    }
    Ok(())
}

/// Production launch/turn/dispatch gate reading `effective_config_dir()`.
pub fn check_launch_gate(cwd: &str, session_id: Option<&str>) -> Result<(), String> {
    check_launch_gate_in_dir(cwd, session_id, effective_config_dir().as_deref())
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
    fn cross_repo_daily_cap_and_session_isolation_in_user_ledger() {
        let dir = tempfile::tempdir().unwrap();
        save_breaker_config_in_dir(
            dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(25.0),
                session_cap_usd: Some(5.0),
            },
        )
        .unwrap();

        let (today, _period) = utc_today_and_period();
        let ts_today = format!("{today}T12:00:00Z");

        // Runaway session hits $6 in repo A (above $5 session cap, below $25 daily cap).
        record_live_spend_in_dir(
            dir.path(),
            &LiveSpendEvent {
                event_key: "ev-runaway".into(),
                ts_utc: ts_today.clone(),
                repo_path: "/tmp/repo-a".into(),
                session_id: "sess-runaway".into(),
                agent_kind: "claude".into(),
                model: "claude-sonnet-4-6".into(),
                input_tokens: 0,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cost_nano_usd: 6_000_000_000,
                source: "mavi_live".into(),
            },
        )
        .unwrap();

        // Runaway session is blocked; healthy session in repo B is NOT blocked.
        let runaway_refusal = hook_refusal_in_dir("/tmp/repo-a", "sess-runaway", Some(dir.path()));
        assert!(
            runaway_refusal
                .as_deref()
                .is_some_and(|r| r.contains("spend_breaker_tripped")),
            "expected runaway session refusal, got {runaway_refusal:?}"
        );
        assert!(
            hook_refusal_in_dir("/tmp/repo-b", "sess-healthy", Some(dir.path())).is_none(),
            "healthy session must not be blocked by a sibling session's cap"
        );

        // Evaluate breakers explicitly for healthy vs runaway session.
        let rows = vec![
            SessionSpendRow {
                session_id: "sess-runaway".into(),
                agent_kind: "claude".into(),
                model: "claude-sonnet-4-6".into(),
                input_tokens: 0,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cost_usd: 6.0,
                cost_nano_usd: 6_000_000_000,
                tripped: true,
            },
            SessionSpendRow {
                session_id: "sess-healthy".into(),
                agent_kind: "claude".into(),
                model: "claude-sonnet-4-6".into(),
                input_tokens: 0,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cost_usd: 1.0,
                cost_nano_usd: 1_000_000_000,
                tripped: false,
            },
        ];
        let cfg = load_breaker_config_in_dir(Some(dir.path()));
        assert!(
            !evaluate_breakers_for_session(&cfg, 7.0, &rows, Some("sess-healthy")).tripped,
            "evaluate_breakers_for_session must not trip healthy session"
        );
        assert!(
            evaluate_breakers_for_session(&cfg, 7.0, &rows, Some("sess-runaway")).tripped,
            "evaluate_breakers_for_session must trip runaway session"
        );

        // Additional $19 across repo B pushes combined daily total to $25 -> blocks ALL repos.
        record_live_spend_in_dir(
            dir.path(),
            &LiveSpendEvent {
                event_key: "ev-repo-b".into(),
                ts_utc: ts_today,
                repo_path: "/tmp/repo-b".into(),
                session_id: "sess-other".into(),
                agent_kind: "manvi".into(),
                model: "gemini-2.5-pro".into(),
                input_tokens: 0,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cost_nano_usd: 19_000_000_000,
                source: "manvi_live".into(),
            },
        )
        .unwrap();
        let daily_refusal = hook_refusal_in_dir("/tmp/repo-c", "sess-fresh", Some(dir.path()));
        assert!(
            daily_refusal
                .as_deref()
                .is_some_and(|r| r.contains("spend_breaker_tripped")),
            "daily cap must block every repo and session"
        );
    }

    #[test]
    fn yesterday_tripped_session_does_not_block_new_session_today() {
        let dir = tempfile::tempdir().unwrap();
        save_breaker_config_in_dir(
            dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(25.0),
                session_cap_usd: Some(5.0),
            },
        )
        .unwrap();

        record_live_spend_in_dir(
            dir.path(),
            &LiveSpendEvent {
                event_key: "ev-old".into(),
                ts_utc: "2020-01-01T10:00:00Z".into(),
                repo_path: "/tmp/repo-a".into(),
                session_id: "sess-yesterday".into(),
                agent_kind: "claude".into(),
                model: "claude-sonnet-4-6".into(),
                input_tokens: 0,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cost_nano_usd: 10_000_000_000,
                source: "repo_ledger".into(),
            },
        )
        .unwrap();

        // New session today is allowed because today's spend is $0 < $25.
        assert!(hook_refusal_in_dir("/tmp/repo-a", "sess-today", Some(dir.path())).is_none());
        assert!(check_launch_gate_in_dir("/tmp/repo-a", None, Some(dir.path())).is_ok());
    }

    #[test]
    fn blank_session_ids_are_isolated_and_corrupt_ledger_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        save_breaker_config_in_dir(
            dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(25.0),
                session_cap_usd: Some(5.0),
            },
        )
        .unwrap();
        let (today, _) = utc_today_and_period();
        let ts = format!("{today}T12:00:00Z");

        // Two unrelated blank-session events of $3 each: combined $6 < $25 daily,
        // must NOT merge into "unknown" to trip a session cap.
        for idx in 0..2 {
            record_live_spend_in_dir(
                dir.path(),
                &LiveSpendEvent {
                    event_key: format!("ev-blank-{idx}"),
                    ts_utc: ts.clone(),
                    repo_path: "/tmp/repo-a".into(),
                    session_id: "   ".into(),
                    agent_kind: "claude".into(),
                    model: "claude-sonnet-4-6".into(),
                    input_tokens: 0,
                    output_tokens: 0,
                    cache_read_tokens: 0,
                    cache_creation_tokens: 0,
                    cost_nano_usd: 3_000_000_000,
                    source: "repo_ledger".into(),
                },
            )
            .unwrap();
        }
        assert!(hook_refusal_in_dir("/tmp/repo-a", "", Some(dir.path())).is_none());
        assert!(hook_refusal_in_dir("/tmp/repo-a", "unknown", Some(dir.path())).is_none());

        // Missing config_dir fails closed when armed.
        let missing_dir_refusal = hook_refusal_in_dir("/tmp/repo-a", "sess-1", None);
        assert!(
            missing_dir_refusal
                .as_deref()
                .is_some_and(|r| r.contains("spend_breaker_tripped")),
            "missing config_dir must fail closed when breaker defaults to armed"
        );

        // Corrupting spend-ledger.sqlite fails closed while armed.
        std::fs::write(dir.path().join(SPEND_LEDGER_FILE), b"not-a-sqlite-database").unwrap();
        let corrupt_refusal = hook_refusal_in_dir("/tmp/repo-a", "sess-1", Some(dir.path()));
        assert!(
            corrupt_refusal
                .as_deref()
                .is_some_and(|r| r.contains("spend_breaker_tripped")),
            "corrupt ledger must fail closed: {corrupt_refusal:?}"
        );

        // Disabling the breaker in Settings immediately allows execution even with corrupt ledger.
        save_breaker_config_in_dir(
            dir.path(),
            &SpendBreakerConfig {
                enabled: false,
                daily_cap_usd: Some(25.0),
                session_cap_usd: Some(5.0),
            },
        )
        .unwrap();
        assert!(hook_refusal_in_dir("/tmp/repo-a", "sess-1", Some(dir.path())).is_none());
    }

    #[test]
    fn incremental_transcript_tailing_and_live_journal_update_breaker_immediately() {
        let dir = tempfile::tempdir().unwrap();
        save_breaker_config_in_dir(
            dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(10.0),
                session_cap_usd: Some(1.0),
            },
        )
        .unwrap();

        let (today, _) = utc_today_and_period();
        let transcript = dir.path().join("active.jsonl");
        let line1 = serde_json::json!({
            "type": "assistant",
            "sessionId": "sess-live-tail",
            "timestamp": format!("{today}T12:00:00Z"),
            "cwd": "/tmp/repo-a",
            "message": {
                "id": "msg-1",
                "model": "claude-sonnet-4-6",
                "usage": {
                    "input_tokens": 100_000,
                    "output_tokens": 10_000
                }
            }
        });
        std::fs::write(&transcript, format!("{line1}\n")).unwrap();
        let t_str = transcript.to_string_lossy().into_owned();
        // $0.30 + $0.15 = $0.45 < $1.00 session cap -> allowed.
        assert!(hook_refusal_with_transcript_in_dir(
            "/tmp/repo-a",
            "sess-live-tail",
            &t_str,
            Some(dir.path())
        )
        .is_none());

        // Append a second message pushing session over $1.00 -> immediately refused!
        let line2 = serde_json::json!({
            "type": "assistant",
            "sessionId": "sess-live-tail",
            "timestamp": format!("{today}T12:01:00Z"),
            "cwd": "/tmp/repo-a",
            "message": {
                "id": "msg-2",
                "model": "claude-sonnet-4-6",
                "usage": {
                    "input_tokens": 200_000,
                    "output_tokens": 20_000
                }
            }
        });
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        writeln!(f, "{line2}").unwrap();
        let refusal = hook_refusal_with_transcript_in_dir(
            "/tmp/repo-a",
            "sess-live-tail",
            &t_str,
            Some(dir.path()),
        );
        assert!(
            refusal
                .as_deref()
                .is_some_and(|r| r.contains("spend_breaker_tripped")),
            "transcript tailing must trip session cap within one turn: {refusal:?}"
        );

        // Live journal (Manvi) writes $9.50 -> pushes daily total over $10.00 -> blocks other sessions too.
        let journal = dir.path().join(SPEND_LIVE_JOURNAL_FILE);
        let manvi_ev = LiveSpendEvent {
            event_key: "manvi:sess-manvi:step:1".into(),
            ts_utc: format!("{today}T12:02:00Z"),
            repo_path: "/tmp/repo-b".into(),
            session_id: "sess-manvi".into(),
            agent_kind: "manvi".into(),
            model: "gemini-2.5-pro".into(),
            input_tokens: 1000,
            output_tokens: 1000,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cost_nano_usd: 9_500_000_000,
            source: "manvi_live".into(),
        };
        std::fs::write(
            &journal,
            format!("{}\n", serde_json::to_string(&manvi_ev).unwrap()),
        )
        .unwrap();
        let daily_refusal = hook_refusal_in_dir("/tmp/repo-c", "sess-brand-new", Some(dir.path()));
        assert!(
            daily_refusal
                .as_deref()
                .is_some_and(|r| r.contains("spend_breaker_tripped")),
            "Manvi live journal must drain into user ledger and trip daily cap: {daily_refusal:?}"
        );
    }
}
