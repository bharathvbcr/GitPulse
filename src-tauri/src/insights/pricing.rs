//! Manvi-compatible tiered integer nano-USD pricing engine.
//!
//! Mirrors `manvi/llm/budget/prices.go` (`Rates`, `TierRates`, `Prices`,
//! `Validate()`, `RatesForTier()`, and `Charge()`) and parses
//! `pricing_catalog.json` schema v1 so GitPulse and Manvi compute identical
//! nanodollar charges across flat, long-prompt, 1-hour cache, reasoning,
//! web-search, and flex/batch service-tier pricing.

use serde::{Deserialize, Serialize};

pub const CATALOG_SCHEMA_VERSION: u32 = 1;

/// Maximum per-token rate in nano-USD ($1,000 per million tokens).
pub const MAX_RATE: i64 = 1_000_000;
/// Maximum single-request token count bound.
pub const MAX_TOKENS: i64 = 10_000_000;
/// Maximum per-search surcharge in nano-USD ($1 per search).
pub const MAX_SEARCH_REQUEST: i64 = 1_000_000_000;
/// Maximum web search requests per turn.
pub const MAX_SEARCHES: i64 = 1_000;

/// Embedded Manvi schema v1 pricing catalog (offline baseline).
pub const EMBEDDED_PRICING_CATALOG_JSON: &str = include_str!("pricing_catalog.json");

/// One price tier, in nano-USD per token.
/// $1 per million tokens equals 1,000 nano-USD per token.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rates {
    pub input: i64,
    pub output: i64,
    pub cache_write: i64,
    #[serde(default)]
    pub cache_write_1h: i64,
    pub cache_read: i64,
}

impl Rates {
    pub fn is_zero(&self) -> bool {
        self.input == 0
            && self.output == 0
            && self.cache_write == 0
            && self.cache_write_1h == 0
            && self.cache_read == 0
    }

    pub fn validate(&self) -> Result<(), String> {
        for v in [self.input, self.output, self.cache_write, self.cache_read] {
            if v <= 0 || v > MAX_RATE {
                return Err(format!(
                    "budget: rate {v} nano-USD/token outside (0, {MAX_RATE}]"
                ));
            }
        }
        if self.cache_write_1h < 0 || self.cache_write_1h > MAX_RATE {
            return Err(format!(
                "budget: 1h cache write rate {} nano-USD/token outside [0, {MAX_RATE}]",
                self.cache_write_1h
            ));
        }
        Ok(())
    }
}

/// Optional per-service-tier token rates (`flex` and `batch`).
/// A zero-valued `Rates` entry means that service tier is not priced for the model.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TierRates {
    #[serde(default)]
    pub flex: Rates,
    #[serde(default)]
    pub batch: Rates,
}

impl TierRates {
    pub fn validate(&self) -> Result<(), String> {
        if !self.flex.is_zero() {
            self.flex
                .validate()
                .map_err(|e| format!("budget: flex tier: {e}"))?;
        }
        if !self.batch.is_zero() {
            self.batch
                .validate()
                .map_err(|e| format!("budget: batch tier: {e}"))?;
        }
        Ok(())
    }
}

/// Complete pricing specification for one model, mirroring Manvi `budget.Prices`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prices {
    pub rates: Rates,
    #[serde(default)]
    pub long_prompt_above: i64,
    #[serde(default)]
    pub long_rates: Rates,
    #[serde(default)]
    pub reasoning_in_output: bool,
    #[serde(default)]
    pub search_request: i64,
    #[serde(default)]
    pub tier_rates: TierRates,
}

impl Prices {
    /// Refuses a pricing table that could not bound a charge (mirrors `Prices.Validate()`).
    pub fn validate(&self) -> Result<(), String> {
        self.rates.validate()?;
        if self.search_request < 0 || self.search_request > MAX_SEARCH_REQUEST {
            return Err(format!(
                "budget: search price {} nano-USD outside [0, {MAX_SEARCH_REQUEST}]",
                self.search_request
            ));
        }
        if self.long_prompt_above < 0 {
            return Err("budget: negative long-prompt threshold".to_string());
        }
        if self.long_prompt_above > 0 {
            self.long_rates.validate()?;
        }
        self.tier_rates.validate()
    }

    pub fn tier(&self, prompt_tokens: i64) -> Rates {
        if self.long_prompt_above > 0 && prompt_tokens > self.long_prompt_above {
            self.long_rates
        } else {
            self.rates
        }
    }

    /// Resolves token rates for `service_tier` and `prompt_tokens`.
    /// Empty or `"default"` selects standard/long-prompt rates; `"flex"` and `"batch"`
    /// require non-zero entries in `tier_rates` so unpriced tiers fail closed.
    pub fn rates_for_tier(&self, service_tier: &str, prompt_tokens: i64) -> Result<Rates, String> {
        let tier = service_tier.trim().to_ascii_lowercase();
        match tier.as_str() {
            "" | "default" => Ok(self.tier(prompt_tokens)),
            "flex" => {
                if self.tier_rates.flex.is_zero() {
                    return Err(format!(
                        "budget: unsupported service tier {:?}",
                        service_tier
                    ));
                }
                Ok(self.tier_rates.flex)
            }
            "batch" => {
                if self.tier_rates.batch.is_zero() {
                    return Err(format!(
                        "budget: unsupported service tier {:?}",
                        service_tier
                    ));
                }
                Ok(self.tier_rates.batch)
            }
            _ => Err(format!(
                "budget: unsupported service tier {:?}",
                service_tier
            )),
        }
    }
}

/// Authoritative per-turn usage input matching Manvi `llm.Usage`.
///
/// `input_tokens` is the whole prompt (uncached + `cache_read_tokens` + `cache_write_tokens`),
/// so the uncached remainder is `input_tokens - cache_read_tokens - cache_write_tokens`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChargeUsage {
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub reasoning_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub cache_write_1h_tokens: i64,
    pub web_search_requests: i64,
    pub service_tier: String,
}

/// Computes exact cost in nano-USD, matching Manvi `Prices.Charge(u llm.Usage)`.
pub fn charge_nano_usd(prices: &Prices, u: &ChargeUsage) -> Result<i64, String> {
    prices.validate()?;
    if u.input_tokens <= 0
        || u.input_tokens > MAX_TOKENS
        || u.output_tokens < 0
        || u.output_tokens > MAX_TOKENS
        || u.reasoning_tokens < 0
        || u.reasoning_tokens > MAX_TOKENS
        || u.cache_read_tokens < 0
        || u.cache_write_tokens < 0
        || u.cache_write_1h_tokens < 0
        || u.cache_write_1h_tokens > u.cache_write_tokens
        || u.web_search_requests < 0
        || u.web_search_requests > MAX_SEARCHES
    {
        return Err(format!(
            "budget: provider usage missing or out of range: {u:?}"
        ));
    }
    let uncached = u.input_tokens - u.cache_read_tokens - u.cache_write_tokens;
    if uncached < 0 {
        return Err(format!(
            "budget: cached tokens ({} read, {} written) exceed the {}-token prompt",
            u.cache_read_tokens, u.cache_write_tokens, u.input_tokens
        ));
    }
    let r = prices.rates_for_tier(&u.service_tier, u.input_tokens)?;
    let write_5m = u.cache_write_tokens - u.cache_write_1h_tokens;
    let write_1h_rate = if r.cache_write_1h > 0 {
        r.cache_write_1h
    } else {
        r.cache_write
    };
    let mut output = u.output_tokens;
    if !prices.reasoning_in_output {
        output += u.reasoning_tokens;
    }
    Ok(uncached * r.input
        + write_5m * r.cache_write
        + u.cache_write_1h_tokens * write_1h_rate
        + u.cache_read_tokens * r.cache_read
        + output * r.output
        + u.web_search_requests * prices.search_request)
}

/// One model entry in Manvi `pricing_catalog.json` schema v1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogModelEntry {
    pub model_id: String,
    pub provider: String,
    pub rates: Rates,
    #[serde(default)]
    pub long_prompt_above: i64,
    #[serde(default)]
    pub long_rates: Rates,
    #[serde(default)]
    pub reasoning_in_output: bool,
    #[serde(default)]
    pub search_request: i64,
    #[serde(default)]
    pub tier_rates: TierRates,
}

impl CatalogModelEntry {
    pub fn prices(&self) -> Prices {
        Prices {
            rates: self.rates,
            long_prompt_above: self.long_prompt_above,
            long_rates: self.long_rates,
            reasoning_in_output: self.reasoning_in_output,
            search_request: self.search_request,
            tier_rates: self.tier_rates,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.model_id.trim().is_empty() {
            return Err("pricing catalog entry has empty model_id".to_string());
        }
        if self.provider.trim().is_empty() {
            return Err(format!(
                "pricing catalog entry '{}' has empty provider",
                self.model_id
            ));
        }
        self.prices()
            .validate()
            .map_err(|e| format!("model '{}': {e}", self.model_id))
    }
}

/// Wire representation of Manvi `pricing_catalog.json` schema v1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PricingCatalogFile {
    pub schema_version: u32,
    pub models: Vec<CatalogModelEntry>,
}

/// Parses and validates a Manvi schema v1 pricing catalog JSON payload.
/// Fails closed if `schema_version != 1`, `models` is empty, or any model entry
/// fails `Prices::validate()`.
pub fn parse_catalog_v1(bytes: &[u8]) -> Result<PricingCatalogFile, String> {
    let parsed: PricingCatalogFile =
        serde_json::from_slice(bytes).map_err(|e| format!("Invalid pricing catalog JSON: {e}"))?;
    if parsed.schema_version != CATALOG_SCHEMA_VERSION {
        return Err(format!(
            "Unsupported pricing catalog schema_version {} (expected {CATALOG_SCHEMA_VERSION})",
            parsed.schema_version
        ));
    }
    if parsed.models.is_empty() {
        return Err("Pricing catalog contains no models".to_string());
    }
    for entry in &parsed.models {
        entry.validate()?;
    }
    Ok(parsed)
}

/// Loads the embedded offline Manvi schema v1 pricing catalog.
pub fn embedded_catalog() -> Vec<CatalogModelEntry> {
    parse_catalog_v1(EMBEDDED_PRICING_CATALOG_JSON.as_bytes())
        .expect("embedded pricing_catalog.json must be valid schema v1")
        .models
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Golden nanodollar vectors produced directly by Manvi's Go
    /// `manvi/llm/budget.Prices.Charge()` over all 32 models in
    /// `pricing_catalog.json`, plus long-prompt boundary and flex/batch tiers.
    #[test]
    fn golden_parity_with_manvi_go_prices_charge_across_all_32_models() {
        let catalog = embedded_catalog();
        assert_eq!(
            catalog.len(),
            32,
            "embedded catalog must contain all 32 Manvi models"
        );

        let standard_vectors: &[(&str, i64)] = &[
            ("claude-fable-5-1", 650_000_000),
            ("claude-fable-5", 657_500_000),
            ("claude-opus-5-5", 273_000_000),
            ("claude-opus-5", 338_750_000),
            ("claude-opus-4-8", 338_750_000),
            ("claude-sonnet-5-5", 146_500_000),
            ("claude-sonnet-5", 147_500_000),
            ("claude-haiku-5-5", 26_375_000),
            ("claude-haiku-4-5", 83_750_000),
            ("claude-opus-4-6", 976_250_000),
            ("claude-opus-4", 976_250_000),
            ("claude-sonnet-4-6", 211_250_000),
            ("claude-sonnet-4", 211_250_000),
            ("claude-3-7-sonnet", 211_250_000),
            ("claude-3-5-sonnet", 211_250_000),
            ("claude-3-5-haiku", 71_000_000),
            ("gpt-5", 117_000_000),
            ("gpt-4.1", 117_000_000),
            ("gpt-4.1-mini", 23_400_000),
            ("gpt-4o", 152_500_000),
            ("gpt-4o-mini", 9_150_000),
            ("o3", 117_000_000),
            ("o4-mini", 64_350_000),
            ("codex-mini", 87_750_000),
            ("gemini-2.5-pro", 93_100_000),
            ("gemini-2.5-flash", 8_780_000),
            ("anthropic.claude-3-7-sonnet-20250219-v1:0", 191_250_000),
            ("anthropic.claude-3-5-sonnet-20241022-v2:0", 191_250_000),
            ("anthropic.claude-3-5-haiku-20241022-v1:0", 51_000_000),
            ("anthropic.claude-sonnet-4-20250514-v1:0", 191_250_000),
            ("anthropic.claude-opus-4-20250514-v1:0", 956_250_000),
            ("anthropic.claude-haiku-4-5-20251001-v1:0", 63_750_000),
        ];
        assert_eq!(standard_vectors.len(), 32);

        let standard_usage = ChargeUsage {
            input_tokens: 50_000,
            output_tokens: 4_000,
            reasoning_tokens: 1_000,
            cache_read_tokens: 10_000,
            cache_write_tokens: 5_000,
            cache_write_1h_tokens: 2_000,
            web_search_requests: 2,
            service_tier: String::new(),
        };

        for &(model_id, expected_nano) in standard_vectors {
            let entry = catalog
                .iter()
                .find(|m| m.model_id == model_id)
                .unwrap_or_else(|| panic!("missing model {model_id}"));
            let got = charge_nano_usd(&entry.prices(), &standard_usage)
                .unwrap_or_else(|e| panic!("{model_id}: {e}"));
            assert_eq!(got, expected_nano, "standard mismatch for {model_id}");
        }

        // Long-prompt boundary on claude-haiku-5-5 (long_prompt_above = 100_000).
        let haiku55 = catalog
            .iter()
            .find(|m| m.model_id == "claude-haiku-5-5")
            .unwrap()
            .prices();
        for (prompt, expected) in [(100_000, 20_675_000), (100_001, 63_375_500)] {
            let u = ChargeUsage {
                input_tokens: prompt,
                output_tokens: 4_000,
                reasoning_tokens: 500,
                cache_read_tokens: 20_000,
                cache_write_tokens: 10_000,
                cache_write_1h_tokens: 3_000,
                web_search_requests: 1,
                service_tier: "default".to_string(),
            };
            assert_eq!(charge_nano_usd(&haiku55, &u).unwrap(), expected);
        }

        // Bedrock flex and batch service tiers.
        let tier_vectors: &[(&str, i64, i64)] = &[
            (
                "anthropic.claude-3-7-sonnet-20250219-v1:0",
                143_439_000,
                95_625_000,
            ),
            (
                "anthropic.claude-3-5-sonnet-20241022-v2:0",
                143_439_000,
                95_625_000,
            ),
            (
                "anthropic.claude-3-5-haiku-20241022-v1:0",
                38_250_000,
                25_500_000,
            ),
            (
                "anthropic.claude-sonnet-4-20250514-v1:0",
                143_439_000,
                95_625_000,
            ),
            (
                "anthropic.claude-opus-4-20250514-v1:0",
                717_189_000,
                478_125_000,
            ),
            (
                "anthropic.claude-haiku-4-5-20251001-v1:0",
                47_814_000,
                31_875_000,
            ),
        ];
        for &(model_id, expected_flex, expected_batch) in tier_vectors {
            let prices = catalog
                .iter()
                .find(|m| m.model_id == model_id)
                .unwrap()
                .prices();
            let mut flex_u = standard_usage.clone();
            flex_u.service_tier = "flex".to_string();
            assert_eq!(
                charge_nano_usd(&prices, &flex_u).unwrap(),
                expected_flex,
                "flex mismatch for {model_id}"
            );
            let mut batch_u = standard_usage.clone();
            batch_u.service_tier = "batch".to_string();
            assert_eq!(
                charge_nano_usd(&prices, &batch_u).unwrap(),
                expected_batch,
                "batch mismatch for {model_id}"
            );
        }
    }

    #[test]
    fn reasoning_in_output_deduplication_and_validation_fail_closed() {
        let mut p = Prices {
            rates: Rates {
                input: 1_000,
                output: 5_000,
                cache_write: 1_250,
                cache_write_1h: 0,
                cache_read: 100,
            },
            reasoning_in_output: false,
            ..Prices::default()
        };
        let u = ChargeUsage {
            input_tokens: 1_000,
            output_tokens: 200,
            reasoning_tokens: 300,
            cache_read_tokens: 0,
            cache_write_tokens: 100,
            cache_write_1h_tokens: 50,
            web_search_requests: 0,
            service_tier: String::new(),
        };
        // reasoning_in_output = false -> output = 200 + 300 = 500;
        // write_1h_rate falls back to cache_write (1250) when cache_write_1h == 0.
        // 900*1000 + 50*1250 + 50*1250 + 500*5000 = 900_000 + 125_000 + 2_500_000 = 3_525_000
        assert_eq!(charge_nano_usd(&p, &u).unwrap(), 3_525_000);

        p.reasoning_in_output = true;
        // output = 200 -> 900_000 + 125_000 + 1_000_000 = 2_025_000
        assert_eq!(charge_nano_usd(&p, &u).unwrap(), 2_025_000);

        // Unsupported service tier fails closed.
        let mut bad_tier = u.clone();
        bad_tier.service_tier = "flex".to_string();
        assert!(charge_nano_usd(&p, &bad_tier).is_err());

        // Malformed schema v1 catalog fails closed.
        assert!(parse_catalog_v1(br#"{"schema_version": 2, "models": []}"#).is_err());
        assert!(parse_catalog_v1(
            br#"{"schema_version": 1, "models": [{"model_id":"x","provider":"p","rates":{"input":0,"output":10,"cache_write":10,"cache_read":10}}]}"#
        )
        .is_err());
        assert!(parse_catalog_v1(
            br#"{"schema_version": 1, "models": [{"model_id":"x","provider":"p","rates":{"input":1000001,"output":10,"cache_write":10,"cache_read":10}}]}"#
        )
        .is_err());
    }
}
