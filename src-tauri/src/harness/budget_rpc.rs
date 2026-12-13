//! Host-side `budget.*` reverse RPC authority for `manvi serve`.
//!
//! When `manvi serve` runs with `MANVI_HOST_BUDGET_RPC=1` and receives
//! `budget_authority: true` in `hello`, every LLM call invokes:
//! - `budget.reserve` before provider egress
//! - `budget.transport_result` after the HTTP attempt
//! - `budget.settle` on final token usage
//! - `budget.retain` when a stream ends without final usage
//!
//! All enforcement runs 100% locally and free against Waylode's `models.dev`
//! pricing catalog and solo daily/session spend breakers (`insights::spend`),
//! failing closed with `E_BUDGET_EXHAUSTED` whenever a cap would be exceeded.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde_json::Value;

use crate::insights::spend::{
    compute_cost_nano_usd, effective_config_dir, load_breaker_config_in_dir, load_pricing_catalog,
    resolve_model_pricing, TokenUsage,
};

use super::protocol::{
    HostBudgetReserveParams, HostBudgetReserveResult, HostBudgetRetainParams,
    HostBudgetRetainResult, HostBudgetSettleParams, HostBudgetSettleResult, HostBudgetTokenUsage,
    HostBudgetTransportResultParams, Response, WireError, ERR_CODE_BUDGET_EXHAUSTED,
    HOST_RPC_OP_BUDGET_RESERVE, HOST_RPC_OP_BUDGET_RETAIN, HOST_RPC_OP_BUDGET_SETTLE,
    HOST_RPC_OP_BUDGET_TRANSPORT_RESULT,
};

const NANO_PER_USD: f64 = 1_000_000_000.0;
const ERR_BAD_REQUEST: &str = "E_BAD_REQUEST";
const ERR_INTERNAL: &str = "E_INTERNAL";

#[derive(Debug, Clone)]
struct Reservation {
    reserved_nano_usd: u64,
    session_id: String,
    day_utc: String,
}

#[derive(Debug, Default)]
struct AuthorityState {
    next_attempt_id: u64,
    day_utc: String,
    daily_committed_nano: u64,
    session_committed_nano: HashMap<String, u64>,
    reservations: HashMap<u64, Reservation>,
    config_dir_override: Option<PathBuf>,
}

/// Stateful, thread-safe local pre-flight spend authorizer backing `budget.*`
/// reverse RPCs from `manvi serve`.
#[derive(Debug, Default)]
pub struct HostBudgetAuthority {
    state: Mutex<AuthorityState>,
}

fn utc_today_string() -> String {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0));
    let iso = crate::ledger::ids::iso8601_utc(now_ms);
    iso.get(0..10).unwrap_or("1970-01-01").to_string()
}

fn usd_cap_to_nano(cap_usd: f64) -> u64 {
    if !cap_usd.is_finite() || cap_usd <= 0.0 {
        return 0;
    }
    (cap_usd * NANO_PER_USD).round().clamp(0.0, u64::MAX as f64) as u64
}

fn non_neg_u64(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

fn to_token_usage(u: HostBudgetTokenUsage) -> TokenUsage {
    TokenUsage {
        input: non_neg_u64(u.input),
        output: non_neg_u64(u.output).saturating_add(non_neg_u64(u.reasoning)),
        cache_read: non_neg_u64(u.cache_read),
        cache_creation: non_neg_u64(u.cache_creation),
    }
}

fn err_response(id: String, code: &str, message: impl Into<String>) -> Response {
    Response {
        id,
        ok: false,
        result: None,
        error: Some(WireError {
            code: code.to_string(),
            message: message.into(),
            retryable: false,
        }),
    }
}

fn ok_response(id: String, result: Option<Value>) -> Response {
    Response {
        id,
        ok: true,
        result,
        error: None,
    }
}

impl HostBudgetAuthority {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub fn with_config_dir(dir: PathBuf) -> Self {
        Self {
            state: Mutex::new(AuthorityState {
                config_dir_override: Some(dir),
                ..Default::default()
            }),
        }
    }

    fn resolve_config_dir(override_dir: Option<&Path>) -> Option<PathBuf> {
        override_dir
            .map(Path::to_path_buf)
            .or_else(effective_config_dir)
    }

    fn rollover_day_if_needed(st: &mut AuthorityState, today: &str) {
        if st.day_utc != today {
            st.day_utc = today.to_string();
            st.daily_committed_nano = 0;
        }
    }

    fn pending_daily_reserved(st: &AuthorityState, today: &str) -> u64 {
        st.reservations
            .values()
            .filter(|r| r.day_utc == today)
            .fold(0u64, |acc, r| acc.saturating_add(r.reserved_nano_usd))
    }

    fn pending_session_reserved(st: &AuthorityState, session_id: &str) -> u64 {
        if session_id.is_empty() {
            return 0;
        }
        st.reservations
            .values()
            .filter(|r| r.session_id == session_id)
            .fold(0u64, |acc, r| acc.saturating_add(r.reserved_nano_usd))
    }

    /// Pre-flight spend admission before provider HTTP egress.
    pub fn reserve(
        &self,
        params: HostBudgetReserveParams,
    ) -> Result<HostBudgetReserveResult, WireError> {
        let model = params.model.trim();
        if model.is_empty()
            || (params.prompt_tokens <= 0
                && params.output_tokens <= 0
                && params.amount_nano_usd <= 0)
        {
            return Err(WireError {
                code: ERR_BAD_REQUEST.into(),
                message: "budget.reserve requires a model and positive token or dollar bounds"
                    .into(),
                retryable: false,
            });
        }

        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let today = utc_today_string();
        Self::rollover_day_if_needed(&mut st, &today);

        let config_dir = Self::resolve_config_dir(st.config_dir_override.as_deref());
        let (catalog, _) = load_pricing_catalog(config_dir.as_deref());
        let breakers = load_breaker_config_in_dir(config_dir.as_deref());

        let pricing = resolve_model_pricing(&catalog, Some(model), &params.provider);
        let estimated_usage = TokenUsage {
            input: non_neg_u64(params.prompt_tokens),
            output: non_neg_u64(params.output_tokens),
            cache_read: 0,
            cache_creation: 0,
        };
        let catalog_nano = compute_cost_nano_usd(estimated_usage, pricing);
        let caller_nano = non_neg_u64(params.amount_nano_usd);
        let reserve_nano = catalog_nano.max(caller_nano);

        let session_id = params.session_id.trim().to_string();

        if breakers.enabled {
            if let Some(daily_cap_usd) = breakers.daily_cap_usd {
                let daily_cap_nano = usd_cap_to_nano(daily_cap_usd);
                let current_daily = st
                    .daily_committed_nano
                    .saturating_add(Self::pending_daily_reserved(&st, &today));
                let projected_daily = current_daily.saturating_add(reserve_nano);
                if daily_cap_nano > 0
                    && (current_daily >= daily_cap_nano || projected_daily > daily_cap_nano)
                {
                    return Err(WireError {
                        code: ERR_CODE_BUDGET_EXHAUSTED.into(),
                        message: format!(
                            "Daily AI spend cap reached (${:.4} projected / ${:.2} limit).",
                            projected_daily as f64 / NANO_PER_USD,
                            daily_cap_usd
                        ),
                        retryable: false,
                    });
                }
            }
            if !session_id.is_empty() {
                if let Some(session_cap_usd) = breakers.session_cap_usd {
                    let session_cap_nano = usd_cap_to_nano(session_cap_usd);
                    let current_session = st
                        .session_committed_nano
                        .get(&session_id)
                        .copied()
                        .unwrap_or(0)
                        .saturating_add(Self::pending_session_reserved(&st, &session_id));
                    let projected_session = current_session.saturating_add(reserve_nano);
                    if session_cap_nano > 0
                        && (current_session >= session_cap_nano
                            || projected_session > session_cap_nano)
                    {
                        return Err(WireError {
                            code: ERR_CODE_BUDGET_EXHAUSTED.into(),
                            message: format!(
                                "Per-session AI spend cap reached for {} (${:.4} projected / ${:.2} limit).",
                                session_id,
                                projected_session as f64 / NANO_PER_USD,
                                session_cap_usd
                            ),
                            retryable: false,
                        });
                    }
                }
            }
        }

        st.next_attempt_id = st.next_attempt_id.saturating_add(1).max(1);
        let attempt_id = st.next_attempt_id;
        st.reservations.insert(
            attempt_id,
            Reservation {
                reserved_nano_usd: reserve_nano,
                session_id,
                day_utc: today,
            },
        );
        Ok(HostBudgetReserveResult {
            attempt_id,
            reserved_nano_usd: i64::try_from(reserve_nano).unwrap_or(i64::MAX),
        })
    }

    /// Releases a reservation when an HTTP attempt was rejected unbilled or unsent.
    pub fn transport_result(
        &self,
        params: HostBudgetTransportResultParams,
    ) -> Result<(), WireError> {
        if params.attempt_id == 0 {
            return Err(WireError {
                code: ERR_BAD_REQUEST.into(),
                message: "budget.transport_result requires a positive attempt_id".into(),
                retryable: false,
            });
        }
        if params.refund {
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.reservations.remove(&params.attempt_id);
        }
        Ok(())
    }

    /// Settles authoritative stream usage against Waylode's `models.dev` pricing
    /// catalog, releases the reservation, and commits settled nano-USD spend.
    pub fn settle(
        &self,
        params: HostBudgetSettleParams,
    ) -> Result<HostBudgetSettleResult, WireError> {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let today = utc_today_string();
        Self::rollover_day_if_needed(&mut st, &today);

        let reservation = st.reservations.remove(&params.attempt_id);
        let config_dir = Self::resolve_config_dir(st.config_dir_override.as_deref());
        let (catalog, _) = load_pricing_catalog(config_dir.as_deref());

        let usage = to_token_usage(params.usage);
        let has_tokens =
            usage.input > 0 || usage.output > 0 || usage.cache_read > 0 || usage.cache_creation > 0;
        let cost_nano = if has_tokens {
            let pricing = resolve_model_pricing(
                &catalog,
                Some(params.model.trim()).filter(|s| !s.is_empty()),
                &params.provider,
            );
            compute_cost_nano_usd(usage, pricing)
        } else {
            non_neg_u64(params.charge_nano_usd)
        };

        st.daily_committed_nano = st.daily_committed_nano.saturating_add(cost_nano);
        let session_id = if !params.session_id.trim().is_empty() {
            params.session_id.trim().to_string()
        } else {
            reservation.map(|r| r.session_id).unwrap_or_default()
        };
        if !session_id.is_empty() {
            let entry = st.session_committed_nano.entry(session_id).or_insert(0);
            *entry = entry.saturating_add(cost_nano);
        }

        Ok(HostBudgetSettleResult {
            cost_nano_usd: i64::try_from(cost_nano).unwrap_or(i64::MAX),
        })
    }

    /// Retains a reservation (or tighter partial usage bound) when a stream ends
    /// without final usage.
    pub fn retain(
        &self,
        params: HostBudgetRetainParams,
    ) -> Result<HostBudgetRetainResult, WireError> {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let today = utc_today_string();
        Self::rollover_day_if_needed(&mut st, &today);

        let reservation = st.reservations.remove(&params.attempt_id);
        let reserved_nano = reservation
            .as_ref()
            .map(|r| r.reserved_nano_usd)
            .unwrap_or(0);
        let bound_nano = non_neg_u64(params.bound_nano_usd);

        let retained_nano = if let Some(partial) = params.partial_usage {
            let config_dir = Self::resolve_config_dir(st.config_dir_override.as_deref());
            let (catalog, _) = load_pricing_catalog(config_dir.as_deref());
            let pricing = resolve_model_pricing(
                &catalog,
                Some(params.model.trim()).filter(|s| !s.is_empty()),
                &params.provider,
            );
            let mut usage = to_token_usage(partial);
            if usage.output == 0 && params.output_tokens > 0 {
                usage.output = non_neg_u64(params.output_tokens);
            }
            let partial_nano = compute_cost_nano_usd(usage, pricing);
            if bound_nano > 0 {
                partial_nano.min(bound_nano)
            } else if reserved_nano > 0 {
                partial_nano.min(reserved_nano)
            } else {
                partial_nano
            }
        } else if bound_nano > 0 {
            if reserved_nano > 0 {
                bound_nano.min(reserved_nano)
            } else {
                bound_nano
            }
        } else {
            reserved_nano
        };

        st.daily_committed_nano = st.daily_committed_nano.saturating_add(retained_nano);
        let session_id = if !params.session_id.trim().is_empty() {
            params.session_id.trim().to_string()
        } else {
            reservation.map(|r| r.session_id).unwrap_or_default()
        };
        if !session_id.is_empty() {
            let entry = st.session_committed_nano.entry(session_id).or_insert(0);
            *entry = entry.saturating_add(retained_nano);
        }

        Ok(HostBudgetRetainResult {
            retained_nano_usd: i64::try_from(retained_nano).unwrap_or(i64::MAX),
        })
    }

    /// Returns total committed daily nano-USD spend tracked by this authority.
    pub fn daily_committed_nano_usd(&self) -> u64 {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let today = utc_today_string();
        Self::rollover_day_if_needed(&mut st, &today);
        st.daily_committed_nano
    }

    /// Returns total committed nano-USD spend for `session_id`.
    pub fn session_committed_nano_usd(&self, session_id: &str) -> u64 {
        let st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.session_committed_nano
            .get(session_id)
            .copied()
            .unwrap_or(0)
    }

    /// Dispatches one incoming reverse RPC request from `manvi serve`.
    pub fn handle_reverse_rpc(&self, id: String, op: &str, params: Option<Value>) -> Response {
        let raw = params.unwrap_or(Value::Null);
        match op {
            HOST_RPC_OP_BUDGET_RESERVE => {
                match serde_json::from_value::<HostBudgetReserveParams>(raw) {
                    Ok(p) => match self.reserve(p) {
                        Ok(res) => match serde_json::to_value(res) {
                            Ok(val) => ok_response(id, Some(val)),
                            Err(e) => err_response(id, ERR_INTERNAL, e.to_string()),
                        },
                        Err(e) => Response {
                            id,
                            ok: false,
                            result: None,
                            error: Some(e),
                        },
                    },
                    Err(e) => err_response(
                        id,
                        ERR_BAD_REQUEST,
                        format!("invalid budget.reserve params: {e}"),
                    ),
                }
            }
            HOST_RPC_OP_BUDGET_TRANSPORT_RESULT => {
                match serde_json::from_value::<HostBudgetTransportResultParams>(raw) {
                    Ok(p) => match self.transport_result(p) {
                        Ok(()) => ok_response(id, Some(serde_json::json!({ "ok": true }))),
                        Err(e) => Response {
                            id,
                            ok: false,
                            result: None,
                            error: Some(e),
                        },
                    },
                    Err(e) => err_response(
                        id,
                        ERR_BAD_REQUEST,
                        format!("invalid budget.transport_result params: {e}"),
                    ),
                }
            }
            HOST_RPC_OP_BUDGET_SETTLE => {
                match serde_json::from_value::<HostBudgetSettleParams>(raw) {
                    Ok(p) => match self.settle(p) {
                        Ok(res) => match serde_json::to_value(res) {
                            Ok(val) => ok_response(id, Some(val)),
                            Err(e) => err_response(id, ERR_INTERNAL, e.to_string()),
                        },
                        Err(e) => Response {
                            id,
                            ok: false,
                            result: None,
                            error: Some(e),
                        },
                    },
                    Err(e) => err_response(
                        id,
                        ERR_BAD_REQUEST,
                        format!("invalid budget.settle params: {e}"),
                    ),
                }
            }
            HOST_RPC_OP_BUDGET_RETAIN => {
                match serde_json::from_value::<HostBudgetRetainParams>(raw) {
                    Ok(p) => match self.retain(p) {
                        Ok(res) => match serde_json::to_value(res) {
                            Ok(val) => ok_response(id, Some(val)),
                            Err(e) => err_response(id, ERR_INTERNAL, e.to_string()),
                        },
                        Err(e) => Response {
                            id,
                            ok: false,
                            result: None,
                            error: Some(e),
                        },
                    },
                    Err(e) => err_response(
                        id,
                        ERR_BAD_REQUEST,
                        format!("invalid budget.retain params: {e}"),
                    ),
                }
            }
            other => err_response(
                id,
                ERR_BAD_REQUEST,
                format!("unsupported host reverse rpc op: {other}"),
            ),
        }
    }
}

/// Process-wide host budget authority shared across all `manvi serve` sidecars.
pub fn global_authority() -> &'static HostBudgetAuthority {
    static AUTHORITY: OnceLock<HostBudgetAuthority> = OnceLock::new();
    AUTHORITY.get_or_init(HostBudgetAuthority::new)
}

/// Dispatches an incoming reverse RPC frame to the process-wide authority.
pub fn handle_reverse_rpc(id: String, op: &str, params: Option<Value>) -> Response {
    global_authority().handle_reverse_rpc(id, op, params)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::insights::spend::{save_breaker_config_in_dir, SpendBreakerConfig};

    #[test]
    fn reserve_settle_and_refund_track_settled_nano_usd() {
        let dir = tempfile::TempDir::new().unwrap();
        save_breaker_config_in_dir(
            dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(10.0),
                session_cap_usd: Some(5.0),
            },
        )
        .unwrap();
        let auth = HostBudgetAuthority::with_config_dir(dir.path().to_path_buf());

        // Reserve for claude-sonnet-4-6: 1M input ($3) + 0 output.
        let r1 = auth
            .reserve(HostBudgetReserveParams {
                provider: "anthropic".into(),
                model: "claude-sonnet-4-6".into(),
                prompt_tokens: 1_000_000,
                output_tokens: 0,
                max_searches: 0,
                amount_nano_usd: 0,
                session_id: "sess-1".into(),
            })
            .expect("reserve within cap");
        assert!(r1.attempt_id > 0);
        assert_eq!(r1.reserved_nano_usd, 3_000_000_000);

        // Refund an unbilled transport failure releases the reservation.
        auth.transport_result(HostBudgetTransportResultParams {
            attempt_id: r1.attempt_id,
            state: "rejected".into(),
            status: 429,
            refund: true,
        })
        .unwrap();
        assert_eq!(auth.daily_committed_nano_usd(), 0);

        // Reserve again and settle actual usage (500k input = $1.50, 100k output = $1.50 -> $3.00).
        let r2 = auth
            .reserve(HostBudgetReserveParams {
                provider: "anthropic".into(),
                model: "claude-sonnet-4-6".into(),
                prompt_tokens: 500_000,
                output_tokens: 100_000,
                max_searches: 0,
                amount_nano_usd: 0,
                session_id: "sess-1".into(),
            })
            .unwrap();
        let settled = auth
            .settle(HostBudgetSettleParams {
                attempt_id: r2.attempt_id,
                provider: "anthropic".into(),
                model: "claude-sonnet-4-6".into(),
                usage: HostBudgetTokenUsage {
                    input: 500_000,
                    output: 100_000,
                    ..Default::default()
                },
                charge_nano_usd: 0,
                session_id: "sess-1".into(),
            })
            .unwrap();
        assert_eq!(settled.cost_nano_usd, 3_000_000_000);
        assert_eq!(auth.daily_committed_nano_usd(), 3_000_000_000);
        assert_eq!(auth.session_committed_nano_usd("sess-1"), 3_000_000_000);
    }

    #[test]
    fn tripping_session_or_daily_breaker_denies_next_reserve_before_egress() {
        let dir = tempfile::TempDir::new().unwrap();
        save_breaker_config_in_dir(
            dir.path(),
            &SpendBreakerConfig {
                enabled: true,
                daily_cap_usd: Some(4.0),
                session_cap_usd: Some(2.0),
            },
        )
        .unwrap();
        let auth = HostBudgetAuthority::with_config_dir(dir.path().to_path_buf());

        // First call spends $1.50 in sess-a -> allowed.
        let r1 = auth
            .reserve(HostBudgetReserveParams {
                provider: "anthropic".into(),
                model: "claude-sonnet-4-6".into(),
                prompt_tokens: 500_000,
                output_tokens: 0,
                max_searches: 0,
                amount_nano_usd: 0,
                session_id: "sess-a".into(),
            })
            .unwrap();
        auth.settle(HostBudgetSettleParams {
            attempt_id: r1.attempt_id,
            provider: "anthropic".into(),
            model: "claude-sonnet-4-6".into(),
            usage: HostBudgetTokenUsage {
                input: 500_000,
                ..Default::default()
            },
            charge_nano_usd: 0,
            session_id: "sess-a".into(),
        })
        .unwrap();

        // Second call in sess-a for $1.00 would push sess-a to $2.50 > $2.00 cap -> E_BUDGET_EXHAUSTED!
        let denied = auth
            .reserve(HostBudgetReserveParams {
                provider: "anthropic".into(),
                model: "claude-sonnet-4-6".into(),
                prompt_tokens: 333_334,
                output_tokens: 0,
                max_searches: 0,
                amount_nano_usd: 0,
                session_id: "sess-a".into(),
            })
            .unwrap_err();
        assert_eq!(denied.code, ERR_CODE_BUDGET_EXHAUSTED);

        // Different session sess-b can still reserve $1.50 (daily total $3.00 <= $4.00).
        let r2 = auth
            .reserve(HostBudgetReserveParams {
                provider: "anthropic".into(),
                model: "claude-sonnet-4-6".into(),
                prompt_tokens: 500_000,
                output_tokens: 0,
                max_searches: 0,
                amount_nano_usd: 0,
                session_id: "sess-b".into(),
            })
            .unwrap();
        auth.settle(HostBudgetSettleParams {
            attempt_id: r2.attempt_id,
            provider: "anthropic".into(),
            model: "claude-sonnet-4-6".into(),
            usage: HostBudgetTokenUsage {
                input: 500_000,
                ..Default::default()
            },
            charge_nano_usd: 0,
            session_id: "sess-b".into(),
        })
        .unwrap();

        // Now sess-c requesting $1.50 would push daily to $4.50 > $4.00 -> E_BUDGET_EXHAUSTED!
        let daily_denied = auth
            .reserve(HostBudgetReserveParams {
                provider: "anthropic".into(),
                model: "claude-sonnet-4-6".into(),
                prompt_tokens: 500_000,
                output_tokens: 0,
                max_searches: 0,
                amount_nano_usd: 0,
                session_id: "sess-c".into(),
            })
            .unwrap_err();
        assert_eq!(daily_denied.code, ERR_CODE_BUDGET_EXHAUSTED);
    }

    #[test]
    fn retain_commits_tighter_partial_bound_and_unknown_op_fails_closed() {
        let dir = tempfile::TempDir::new().unwrap();
        let auth = HostBudgetAuthority::with_config_dir(dir.path().to_path_buf());
        let r = auth
            .reserve(HostBudgetReserveParams {
                provider: "anthropic".into(),
                model: "claude-sonnet-4-6".into(),
                prompt_tokens: 1_000_000,
                output_tokens: 0,
                max_searches: 0,
                amount_nano_usd: 0,
                session_id: "sess-r".into(),
            })
            .unwrap();
        let retained = auth
            .retain(HostBudgetRetainParams {
                attempt_id: r.attempt_id,
                provider: "anthropic".into(),
                model: "claude-sonnet-4-6".into(),
                bound_nano_usd: 1_000_000_000,
                partial_usage: Some(HostBudgetTokenUsage {
                    input: 100_000,
                    output: 0,
                    ..Default::default()
                }),
                output_tokens: 0,
                max_searches: 0,
                session_id: "sess-r".into(),
            })
            .unwrap();
        assert_eq!(retained.retained_nano_usd, 300_000_000);
        assert_eq!(auth.session_committed_nano_usd("sess-r"), 300_000_000);

        let unknown = auth.handle_reverse_rpc("host-99".into(), "budget.unknown", None);
        assert!(!unknown.ok);
        assert_eq!(unknown.error.unwrap().code, ERR_BAD_REQUEST);
    }
}
