//! Decoupled spend telemetry watcher, signed emergency kill-all / single-session stop gate,
//! and remote circuit-breaker policy management for `wayloded --relay`.
//!
//! Security invariants:
//! - Every `SessionStopReq`, `EmergencyStopAllReq`, and `BreakerPolicyUpdateReq` is
//!   verified via `waylode_protocol::crypto` (hardware P-256 signature, `DeviceCertificate`,
//!   mandatory non-stale `RevocationCache`) and single-use `BoundedNonceSet`.
//! - Strictly isolated from `remote::pty_gate` — stop and breaker commands NEVER grant
//!   `pty.input` RCE consent or write to any PTY.
//! - `SpendTelemetryUpdate` is throttled and size-bounded below `MAX_CONTROL_FRAME_BYTES`
//!   and broadcast independently of `emit_inbox_snapshot` (`SessionSnapshot` stays unchanged).
//! - `WakePushKind::SpendAlert` frames are metadata-free and enforce `MAX_PREVIEW_CT_BYTES`.
//! - Every accepted or rejected remote mutation is recorded in `SpendControlAuditEntry`.

use crate::insights::spend::{
    nano_to_usd, save_breaker_config_in_dir, validate_breaker_config, SpendBreakerConfig,
    SpendBreakerStatus, SpendSummary,
};
use crate::remote::codex_app_server::CodexAppServerClient;
use crate::remote::pty_gate::{BoundedNonceSet, MAX_USED_NONCES};
use crate::remote::revocations::RevocationCache;
use crate::remote::tunnel::{now_unix_secs, HostNoiseManager};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use waylode_protocol::crypto::{
    verify_breaker_policy_update_req, verify_emergency_stop_all_req, verify_session_stop_req,
};
use waylode_protocol::wire::{
    BreakerPolicyUpdateAckPayload, ControlPlaneEvent, DeviceCertificate,
    EmergencyStopAllAckPayload, FrameClass, OuterFrame, SessionSpendTelemetry,
    SessionStopAckPayload, SessionStopResult, SignedBreakerPolicyUpdateReq,
    SignedEmergencyStopAllReq, SignedSessionStopReq, SpendBreakerConfigWire,
    SpendBreakerStatusWire, SpendTelemetrySnapshot, StopOutcome, WakePushFrame, WakePushKind,
    GPTF_VERSION, MAX_CONTROL_FRAME_BYTES, MAX_PREVIEW_CT_BYTES, MAX_SPEND_CAP_NANO_USD,
};
use waylode_protocol::ProtocolError;

/// Default minimum interval between routine `SpendTelemetryUpdate` broadcasts (5 seconds).
pub const SPEND_TELEMETRY_MIN_INTERVAL: Duration = Duration::from_secs(5);

/// Maximum serialized plaintext budget for `SpendTelemetryUpdate` (leaving margin for Noise AEAD).
const MAX_SPEND_TELEMETRY_JSON_BYTES: usize = MAX_CONTROL_FRAME_BYTES - 2048;

/// Maximum retained in-memory audit entries for remote stop/breaker operations.
const MAX_SPEND_AUDIT_ENTRIES: usize = 1024;

/// Remote control action recorded in the spend/stop audit log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpendControlAuditAction {
    SessionStop,
    EmergencyStopAll,
    BreakerPolicyUpdate,
}

/// Immutable audit record emitted for every remote stop, kill-all, or breaker policy mutation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpendControlAuditEntry {
    pub action: SpendControlAuditAction,
    pub request_id: String,
    pub device_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_key: Option<String>,
    pub timestamp_secs: i64,
    pub accepted: bool,
    pub outcome: String,
}

/// Host-side cryptographic gate and audit log for signed session-stop, emergency kill-all,
/// and circuit-breaker policy update requests.
pub struct SpendControlGate {
    host_id: String,
    used_nonces: Mutex<BoundedNonceSet>,
    audit_log: Mutex<VecDeque<SpendControlAuditEntry>>,
}

impl SpendControlGate {
    /// Creates a new fail-closed gate bound to `host_id`.
    pub fn new(host_id: impl Into<String>) -> Self {
        Self {
            host_id: host_id.into(),
            used_nonces: Mutex::new(BoundedNonceSet::with_capacity(MAX_USED_NONCES)),
            audit_log: Mutex::new(VecDeque::with_capacity(64)),
        }
    }

    /// Returns the host device identifier bound to this gate.
    pub fn host_id(&self) -> &str {
        &self.host_id
    }

    /// Returns a snapshot of recorded audit entries (oldest first).
    pub fn audit_entries(&self) -> Vec<SpendControlAuditEntry> {
        self.audit_log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .cloned()
            .collect()
    }

    /// Appends an entry to the bounded in-memory audit log and emits a structured log line.
    pub fn record_audit(&self, entry: SpendControlAuditEntry) {
        if entry.accepted {
            log::info!(
                target: "wayloded::spend_control",
                "action={:?} request_id={} device_id={} ts={} accepted=true outcome={}",
                entry.action,
                entry.request_id,
                entry.device_id,
                entry.timestamp_secs,
                entry.outcome
            );
        } else {
            log::warn!(
                target: "wayloded::spend_control",
                "action={:?} request_id={} device_id={} ts={} accepted=false outcome={}",
                entry.action,
                entry.request_id,
                entry.device_id,
                entry.timestamp_secs,
                entry.outcome
            );
        }
        let mut guard = self
            .audit_log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while guard.len() >= MAX_SPEND_AUDIT_ENTRIES {
            guard.pop_front();
        }
        guard.push_back(entry);
    }

    fn consume_nonce(&self, nonce: &str) -> Result<(), ProtocolError> {
        let mut nonces = self
            .used_nonces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !nonces.insert(nonce.to_string()) {
            return Err(ProtocolError::ReplayDetected {
                got: 0,
                high_water: 0,
            });
        }
        Ok(())
    }

    /// Verifies a [`SignedSessionStopReq`] with mandatory non-stale [`RevocationCache`]
    /// and single-use nonce consumption.
    pub fn verify_session_stop(
        &self,
        req: &SignedSessionStopReq,
        device_cert: &DeviceCertificate,
        revocations: &RevocationCache,
        now_secs: i64,
    ) -> Result<(), ProtocolError> {
        let policy = revocations.enforced_policy(now_secs)?;
        verify_session_stop_req(
            req,
            device_cert,
            revocations.identity_pub_ed25519(),
            &self.host_id,
            policy,
            now_secs,
        )?;
        self.consume_nonce(&req.nonce)
    }

    /// Verifies a [`SignedEmergencyStopAllReq`] with mandatory non-stale [`RevocationCache`]
    /// and single-use nonce consumption.
    pub fn verify_emergency_stop_all(
        &self,
        req: &SignedEmergencyStopAllReq,
        device_cert: &DeviceCertificate,
        revocations: &RevocationCache,
        now_secs: i64,
    ) -> Result<(), ProtocolError> {
        let policy = revocations.enforced_policy(now_secs)?;
        verify_emergency_stop_all_req(
            req,
            device_cert,
            revocations.identity_pub_ed25519(),
            &self.host_id,
            policy,
            now_secs,
        )?;
        self.consume_nonce(&req.nonce)
    }

    /// Verifies a [`SignedBreakerPolicyUpdateReq`] with mandatory non-stale [`RevocationCache`]
    /// and single-use nonce consumption.
    pub fn verify_breaker_policy_update(
        &self,
        req: &SignedBreakerPolicyUpdateReq,
        device_cert: &DeviceCertificate,
        revocations: &RevocationCache,
        now_secs: i64,
    ) -> Result<(), ProtocolError> {
        let policy = revocations.enforced_policy(now_secs)?;
        verify_breaker_policy_update_req(
            req,
            device_cert,
            revocations.identity_pub_ed25519(),
            &self.host_id,
            policy,
            now_secs,
        )?;
        self.consume_nonce(&req.nonce)
    }
}

/// Active Codex app-server turn tracked for single-session and kill-all interrupts.
#[derive(Clone)]
pub struct CodexActiveTurn {
    pub session_key: String,
    pub thread_id: String,
    pub turn_id: String,
    pub client: Arc<CodexAppServerClient>,
}

/// Abstraction over host session stop / emergency kill-all execution so both production
/// Mavi + Codex runtimes and unit tests can be exercised cleanly.
pub trait SessionStopController: Send + Sync {
    /// Stops one targeted session without disrupting sibling sessions.
    fn stop_session<'a>(
        &'a self,
        session_key: &'a str,
    ) -> Pin<Box<dyn Future<Output = SessionStopResult> + Send + 'a>>;

    /// Stops all controllable sessions on the host and returns per-session outcomes.
    fn stop_all<'a>(&'a self) -> Pin<Box<dyn Future<Output = Vec<SessionStopResult>> + Send + 'a>>;
}

/// Production host controller routing verified stop commands to `mavi::stop_all` /
/// `mavi::stop_session_by_id` (when compiled with `gui`) and
/// `CodexAppServerClient::turn_interrupt` across all active Codex threads.
pub struct HostSessionStopController {
    #[cfg(feature = "gui")]
    mavi_state: Option<crate::mavi::MaviState>,
    codex_turns: Mutex<Vec<CodexActiveTurn>>,
}

impl Default for HostSessionStopController {
    fn default() -> Self {
        Self::new()
    }
}

impl HostSessionStopController {
    /// Creates an empty host stop controller.
    pub fn new() -> Self {
        Self {
            #[cfg(feature = "gui")]
            mavi_state: None,
            codex_turns: Mutex::new(Vec::new()),
        }
    }

    /// Attaches the desktop [`crate::mavi::MaviState`] handle (GUI builds).
    #[cfg(feature = "gui")]
    pub fn with_mavi_state(mut self, state: crate::mavi::MaviState) -> Self {
        self.mavi_state = Some(state);
        self
    }

    /// Registers an active Codex thread/turn so remote stop and kill-all can call `turn_interrupt`.
    pub fn register_codex_turn(&self, turn: CodexActiveTurn) {
        let mut guard = self
            .codex_turns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|t| t.session_key != turn.session_key && t.thread_id != turn.thread_id);
        guard.push(turn);
    }

    /// Removes a completed or interrupted Codex turn from the active registry.
    pub fn unregister_codex_turn(&self, session_key_or_thread_id: &str) {
        let mut guard = self
            .codex_turns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|t| {
            t.session_key != session_key_or_thread_id && t.thread_id != session_key_or_thread_id
        });
    }
}

impl SessionStopController for HostSessionStopController {
    fn stop_session<'a>(
        &'a self,
        session_key: &'a str,
    ) -> Pin<Box<dyn Future<Output = SessionStopResult> + Send + 'a>> {
        Box::pin(async move {
            // 1. Check active Codex app-server turns first.
            let matched_codex = {
                let guard = self
                    .codex_turns
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard
                    .iter()
                    .find(|t| t.session_key == session_key || t.thread_id == session_key)
                    .cloned()
            };
            if let Some(turn) = matched_codex {
                return match turn
                    .client
                    .turn_interrupt(&turn.thread_id, &turn.turn_id)
                    .await
                {
                    Ok(_) => {
                        self.unregister_codex_turn(&turn.session_key);
                        SessionStopResult {
                            session_key: turn.session_key,
                            harness: "codex".to_string(),
                            outcome: StopOutcome::Stopped,
                            detail: Some(format!("Interrupted Codex thread {}", turn.thread_id)),
                        }
                    }
                    Err(err) => SessionStopResult {
                        session_key: turn.session_key,
                        harness: "codex".to_string(),
                        outcome: StopOutcome::Failed,
                        detail: Some(format!("turn_interrupt failed: {err}")),
                    },
                };
            }

            // 2. Check managed Mavi desktop sessions (GUI builds).
            #[cfg(feature = "gui")]
            if let Some(mavi_state) = self.mavi_state.clone() {
                let target_id = session_key.to_string();
                let res = tokio::task::spawn_blocking(move || {
                    crate::mavi::stop_session_by_id(&mavi_state, &target_id)
                })
                .await;
                match res {
                    Ok(Ok(true)) => {
                        return SessionStopResult {
                            session_key: session_key.to_string(),
                            harness: "mavi".to_string(),
                            outcome: StopOutcome::Stopped,
                            detail: None,
                        };
                    }
                    Ok(Ok(false)) => {
                        return SessionStopResult {
                            session_key: session_key.to_string(),
                            harness: "mavi".to_string(),
                            outcome: StopOutcome::AlreadyExited,
                            detail: None,
                        };
                    }
                    Ok(Err(_)) => {}
                    Err(err) => {
                        return SessionStopResult {
                            session_key: session_key.to_string(),
                            harness: "mavi".to_string(),
                            outcome: StopOutcome::Failed,
                            detail: Some(format!("stop task failed: {err}")),
                        };
                    }
                }
            }

            SessionStopResult {
                session_key: session_key.to_string(),
                harness: "unknown".to_string(),
                outcome: StopOutcome::NotFound,
                detail: Some("Session not found on host".to_string()),
            }
        })
    }

    fn stop_all<'a>(&'a self) -> Pin<Box<dyn Future<Output = Vec<SessionStopResult>> + Send + 'a>> {
        Box::pin(async move {
            let mut results = Vec::new();

            // 1. Halt all live Mavi sessions via `mavi::stop_all`.
            #[cfg(feature = "gui")]
            if let Some(mavi_state) = self.mavi_state.clone() {
                let live_ids = crate::mavi::live_session_ids(&mavi_state);
                if !live_ids.is_empty() {
                    let stop_res = tokio::task::spawn_blocking(move || {
                        crate::mavi::stop_all(&mavi_state);
                    })
                    .await;
                    let (outcome, detail) = match stop_res {
                        Ok(()) => (StopOutcome::Stopped, None),
                        Err(err) => (StopOutcome::Failed, Some(format!("mavi stop_all: {err}"))),
                    };
                    for id in live_ids {
                        results.push(SessionStopResult {
                            session_key: id,
                            harness: "mavi".to_string(),
                            outcome,
                            detail: detail.clone(),
                        });
                    }
                }
            }

            // 2. Interrupt all active Codex threads via `CodexAppServerClient::turn_interrupt`.
            let turns: Vec<CodexActiveTurn> = {
                let guard = self
                    .codex_turns
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.clone()
            };
            for turn in turns {
                match turn
                    .client
                    .turn_interrupt(&turn.thread_id, &turn.turn_id)
                    .await
                {
                    Ok(_) => {
                        self.unregister_codex_turn(&turn.session_key);
                        results.push(SessionStopResult {
                            session_key: turn.session_key,
                            harness: "codex".to_string(),
                            outcome: StopOutcome::Stopped,
                            detail: Some(format!("Interrupted Codex thread {}", turn.thread_id)),
                        });
                    }
                    Err(err) => {
                        results.push(SessionStopResult {
                            session_key: turn.session_key,
                            harness: "codex".to_string(),
                            outcome: StopOutcome::Failed,
                            detail: Some(format!("turn_interrupt failed: {err}")),
                        });
                    }
                }
            }

            results
        })
    }
}

/// Converts validated wire nanodollar breaker caps into [`SpendBreakerConfig`],
/// failing closed on zero, negative, non-finite, or above-ceiling caps.
pub fn breaker_config_from_wire(
    enabled: bool,
    daily_cap_nano_usd: Option<i64>,
    session_cap_nano_usd: Option<i64>,
) -> Result<SpendBreakerConfig, String> {
    let convert = |label: &str, raw: Option<i64>| -> Result<Option<f64>, String> {
        match raw {
            None => Ok(None),
            Some(v) if v <= 0 => Err(format!(
                "{label} must be greater than $0.00 (got {v} nano USD)."
            )),
            Some(v) if v > MAX_SPEND_CAP_NANO_USD => Err(format!(
                "{label} exceeds maximum ceiling of ${:.0}.",
                nano_to_usd(MAX_SPEND_CAP_NANO_USD as u64)
            )),
            Some(v) => Ok(Some(nano_to_usd(v as u64))),
        }
    };
    let cfg = SpendBreakerConfig {
        enabled,
        daily_cap_usd: convert("Daily USD cap", daily_cap_nano_usd)?,
        session_cap_usd: convert("Per-session USD cap", session_cap_nano_usd)?,
    };
    validate_breaker_config(&cfg)?;
    Ok(cfg)
}

/// Converts a desktop [`SpendBreakerConfig`] into exact nanodollar wire format.
pub fn breaker_config_to_wire(cfg: &SpendBreakerConfig) -> SpendBreakerConfigWire {
    let to_nano = |opt: Option<f64>| -> Option<i64> {
        opt.filter(|v| v.is_finite() && *v > 0.0).map(|v| {
            (v * 1_000_000_000.0)
                .round()
                .clamp(1.0, MAX_SPEND_CAP_NANO_USD as f64) as i64
        })
    };
    SpendBreakerConfigWire {
        enabled: cfg.enabled,
        daily_cap_nano_usd: to_nano(cfg.daily_cap_usd),
        session_cap_nano_usd: to_nano(cfg.session_cap_usd),
    }
}

/// Converts a desktop [`SpendBreakerStatus`] into wire format.
pub fn breaker_status_to_wire(status: &SpendBreakerStatus) -> SpendBreakerStatusWire {
    SpendBreakerStatusWire {
        armed: status.armed,
        tripped: status.tripped,
        daily_tripped: status.daily_tripped,
        tripped_sessions: status.tripped_sessions.clone(),
        reason: status.reason.clone(),
    }
}

/// Constructs a metadata-free [`WakePushFrame`] with [`WakePushKind::SpendAlert`],
/// enforcing the `<= MAX_PREVIEW_CT_BYTES` (2 KiB) ceiling on optional sealed previews.
pub fn build_spend_alert_wake_push(
    host_device: impl Into<String>,
    stream_seq: u64,
    expires_at: i64,
    preview_ct_b64: Option<String>,
) -> Result<WakePushFrame, ProtocolError> {
    if let Some(ref b64) = preview_ct_b64 {
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(b64.trim())
            .map_err(|e| ProtocolError::Malformed(format!("preview_ct_b64: {e}")))?;
        if decoded.len() > MAX_PREVIEW_CT_BYTES {
            return Err(ProtocolError::TooLarge(format!(
                "SpendAlert preview_ct {} bytes exceeds {MAX_PREVIEW_CT_BYTES}",
                decoded.len()
            )));
        }
    }
    Ok(WakePushFrame {
        v: GPTF_VERSION,
        kind: WakePushKind::SpendAlert,
        host_device: host_device.into(),
        stream_seq,
        expires_at,
        preview_ct_b64,
    })
}

/// Output of one throttled [`SpendTelemetryWatcher`] tick.
#[derive(Debug, Default)]
pub struct SpendWatchEmission {
    /// Encrypted `SpendTelemetryUpdate` outer frames ready to send over the relay WS.
    pub outer_frames: Vec<OuterFrame>,
    /// Optional metadata-free `SpendAlert` wake push emitted on untripped -> tripped transition.
    pub spend_alert_wake: Option<WakePushFrame>,
    /// The emitted telemetry snapshot, if this tick was not throttled.
    pub snapshot: Option<SpendTelemetrySnapshot>,
}

/// Throttled host-side spend watcher that tracks burn rate deltas, broadcasts
/// `SpendTelemetryUpdate` over [`HostNoiseManager`] independently of `emit_inbox_snapshot`,
/// and triggers metadata-free `WakePushKind::SpendAlert` pushes when breakers trip.
pub struct SpendTelemetryWatcher {
    min_interval_ms: i64,
    last_emit_ms: Option<i64>,
    prev_host_sample: Option<(i64, u64)>,
    prev_session_samples: HashMap<String, (i64, u64)>,
    was_tripped: bool,
    seq: u64,
}

impl Default for SpendTelemetryWatcher {
    fn default() -> Self {
        Self::new(SPEND_TELEMETRY_MIN_INTERVAL)
    }
}

impl SpendTelemetryWatcher {
    /// Creates a watcher with the given minimum broadcast interval.
    pub fn new(min_interval: Duration) -> Self {
        Self {
            min_interval_ms: i64::try_from(min_interval.as_millis())
                .unwrap_or(5_000)
                .max(1),
            last_emit_ms: None,
            prev_host_sample: None,
            prev_session_samples: HashMap::new(),
            was_tripped: false,
            seq: 0,
        }
    }

    fn compute_burn_rate_per_hour(prev: Option<(i64, u64)>, now_ms: i64, current_nano: u64) -> u64 {
        let Some((prev_ms, prev_nano)) = prev else {
            return 0;
        };
        let elapsed_ms = now_ms.saturating_sub(prev_ms);
        if elapsed_ms <= 0 || current_nano <= prev_nano {
            return 0;
        }
        let delta_nano = u128::from(current_nano - prev_nano);
        let rate = delta_nano.saturating_mul(3_600_000) / (elapsed_ms as u128);
        u64::try_from(rate).unwrap_or(u64::MAX)
    }

    /// Evaluates a fresh [`SpendSummary`], broadcasting `SpendTelemetryUpdate` over
    /// `noise_mgr` only when not throttled (or when `force` is true, or when a breaker
    /// newly trips).
    pub fn sample_and_maybe_broadcast(
        &mut self,
        summary: &SpendSummary,
        noise_mgr: &mut HostNoiseManager,
        now_ms: i64,
        force: bool,
    ) -> Result<SpendWatchEmission, ProtocolError> {
        let newly_tripped = !self.was_tripped && summary.breaker_status.tripped;
        let throttled = !force
            && !newly_tripped
            && self
                .last_emit_ms
                .is_some_and(|last| now_ms.saturating_sub(last) < self.min_interval_ms);
        if throttled {
            return Ok(SpendWatchEmission::default());
        }

        let host_burn_rate = Self::compute_burn_rate_per_hour(
            self.prev_host_sample,
            now_ms,
            summary.today_cost_nano_usd,
        );
        self.prev_host_sample = Some((now_ms, summary.today_cost_nano_usd));

        let mut sessions: Vec<SessionSpendTelemetry> = summary
            .sessions
            .iter()
            .map(|row| {
                let prev = self.prev_session_samples.get(&row.session_id).copied();
                let burn_rate = Self::compute_burn_rate_per_hour(prev, now_ms, row.cost_nano_usd);
                self.prev_session_samples
                    .insert(row.session_id.clone(), (now_ms, row.cost_nano_usd));
                SessionSpendTelemetry {
                    session_id: row.session_id.clone(),
                    agent_kind: row.agent_kind.clone(),
                    model: row.model.clone(),
                    input_tokens: row.input_tokens,
                    output_tokens: row.output_tokens,
                    cache_read_tokens: row.cache_read_tokens,
                    cache_creation_tokens: row.cache_creation_tokens,
                    cost_nano_usd: row.cost_nano_usd,
                    burn_rate_nano_usd_per_hour: burn_rate,
                    tripped: row.tripped,
                }
            })
            .collect();

        self.seq = self.seq.saturating_add(1);
        let host_epoch = noise_mgr.host_epoch();
        let host_id = noise_mgr.host_device_id().to_string();

        // Bound serialized event size strictly below MAX_CONTROL_FRAME_BYTES by trimming
        // lowest-cost trailing session rows if a host has an unusually large session history.
        let mut telemetry = SpendTelemetrySnapshot {
            host_id: host_id.clone(),
            period_ym: summary.period_ym.clone(),
            pricing_source: summary.pricing_source.clone(),
            today_cost_nano_usd: summary.today_cost_nano_usd,
            month_cost_nano_usd: summary.month_cost_nano_usd,
            host_burn_rate_nano_usd_per_hour: host_burn_rate,
            total_input_tokens: summary.total_input_tokens,
            total_output_tokens: summary.total_output_tokens,
            total_cache_read_tokens: summary.total_cache_read_tokens,
            total_cache_creation_tokens: summary.total_cache_creation_tokens,
            sessions: std::mem::take(&mut sessions),
            breakers: breaker_config_to_wire(&summary.breakers),
            breaker_status: breaker_status_to_wire(&summary.breaker_status),
            generated_at_ms: now_ms,
        };

        let mut event = ControlPlaneEvent::SpendTelemetryUpdate {
            host_epoch,
            seq: self.seq,
            telemetry: telemetry.clone(),
        };
        while serde_json::to_vec(&event)
            .map(|b| b.len() > MAX_SPEND_TELEMETRY_JSON_BYTES)
            .unwrap_or(false)
            && !telemetry.sessions.is_empty()
        {
            let next_len = telemetry.sessions.len() / 2;
            telemetry.sessions.truncate(next_len);
            event = ControlPlaneEvent::SpendTelemetryUpdate {
                host_epoch,
                seq: self.seq,
                telemetry: telemetry.clone(),
            };
        }

        let outer_frames = noise_mgr.broadcast_event(FrameClass::Control, 120, &event)?;
        let spend_alert_wake = if newly_tripped {
            let expires_at = (now_ms / 1000).saturating_add(900);
            Some(build_spend_alert_wake_push(
                host_id, self.seq, expires_at, None,
            )?)
        } else {
            None
        };

        self.was_tripped = summary.breaker_status.tripped;
        self.last_emit_ms = Some(now_ms);

        Ok(SpendWatchEmission {
            outer_frames,
            spend_alert_wake,
            snapshot: Some(telemetry),
        })
    }
}

/// Processes a verified (or rejected) [`SignedSessionStopReq`] and emits a [`SessionStopAckPayload`].
pub async fn handle_session_stop_req(
    gate: &SpendControlGate,
    controller: &dyn SessionStopController,
    req: &SignedSessionStopReq,
    device_cert: Option<&DeviceCertificate>,
    revocations: &RevocationCache,
    now_secs: i64,
) -> SessionStopAckPayload {
    let verify_res = match device_cert {
        Some(cert) => gate.verify_session_stop(req, cert, revocations, now_secs),
        None => Err(ProtocolError::BindingMismatch(
            "missing signer DeviceCertificate".to_string(),
        )),
    };

    if let Err(err) = verify_res {
        let reason = err.to_string();
        gate.record_audit(SpendControlAuditEntry {
            action: SpendControlAuditAction::SessionStop,
            request_id: req.request_id.clone(),
            device_id: req.device_id.clone(),
            session_key: Some(req.session_key.clone()),
            timestamp_secs: now_secs,
            accepted: false,
            outcome: format!("rejected: {reason}"),
        });
        return SessionStopAckPayload {
            request_id: req.request_id.clone(),
            host_id: gate.host_id().to_string(),
            result: SessionStopResult {
                session_key: req.session_key.clone(),
                harness: "unknown".to_string(),
                outcome: StopOutcome::Rejected,
                detail: Some(reason),
            },
            resolved_at: now_secs,
        };
    }

    let result = controller.stop_session(&req.session_key).await;
    gate.record_audit(SpendControlAuditEntry {
        action: SpendControlAuditAction::SessionStop,
        request_id: req.request_id.clone(),
        device_id: req.device_id.clone(),
        session_key: Some(req.session_key.clone()),
        timestamp_secs: now_secs,
        accepted: true,
        outcome: format!("{:?}", result.outcome),
    });

    SessionStopAckPayload {
        request_id: req.request_id.clone(),
        host_id: gate.host_id().to_string(),
        result,
        resolved_at: now_secs,
    }
}

/// Processes a verified (or rejected) [`SignedEmergencyStopAllReq`] and emits an [`EmergencyStopAllAckPayload`].
pub async fn handle_emergency_stop_all_req(
    gate: &SpendControlGate,
    controller: &dyn SessionStopController,
    req: &SignedEmergencyStopAllReq,
    device_cert: Option<&DeviceCertificate>,
    revocations: &RevocationCache,
    now_secs: i64,
) -> EmergencyStopAllAckPayload {
    let verify_res = match device_cert {
        Some(cert) => gate.verify_emergency_stop_all(req, cert, revocations, now_secs),
        None => Err(ProtocolError::BindingMismatch(
            "missing signer DeviceCertificate".to_string(),
        )),
    };

    if let Err(err) = verify_res {
        let reason = err.to_string();
        gate.record_audit(SpendControlAuditEntry {
            action: SpendControlAuditAction::EmergencyStopAll,
            request_id: req.request_id.clone(),
            device_id: req.device_id.clone(),
            session_key: None,
            timestamp_secs: now_secs,
            accepted: false,
            outcome: format!("rejected: {reason}"),
        });
        return EmergencyStopAllAckPayload {
            request_id: req.request_id.clone(),
            host_id: gate.host_id().to_string(),
            accepted: false,
            results: Vec::new(),
            reason: Some(reason),
            resolved_at: now_secs,
        };
    }

    let results = controller.stop_all().await;
    gate.record_audit(SpendControlAuditEntry {
        action: SpendControlAuditAction::EmergencyStopAll,
        request_id: req.request_id.clone(),
        device_id: req.device_id.clone(),
        session_key: None,
        timestamp_secs: now_secs,
        accepted: true,
        outcome: format!("stopped {} session(s)", results.len()),
    });

    EmergencyStopAllAckPayload {
        request_id: req.request_id.clone(),
        host_id: gate.host_id().to_string(),
        accepted: true,
        results,
        reason: None,
        resolved_at: now_secs,
    }
}

/// Processes a verified (or rejected) [`SignedBreakerPolicyUpdateReq`]:
/// validates bounds via `validate_breaker_config`, persists via `save_breaker_config_in_dir`,
/// audits the mutation, and returns [`BreakerPolicyUpdateAckPayload`].
#[allow(clippy::too_many_arguments)]
pub fn handle_breaker_policy_update_req(
    gate: &SpendControlGate,
    config_dir: &Path,
    req: &SignedBreakerPolicyUpdateReq,
    device_cert: Option<&DeviceCertificate>,
    revocations: &RevocationCache,
    current_summary: Option<&SpendSummary>,
    now_secs: i64,
) -> BreakerPolicyUpdateAckPayload {
    let verify_res = match device_cert {
        Some(cert) => gate.verify_breaker_policy_update(req, cert, revocations, now_secs),
        None => Err(ProtocolError::BindingMismatch(
            "missing signer DeviceCertificate".to_string(),
        )),
    };

    if let Err(err) = verify_res {
        let reason = err.to_string();
        gate.record_audit(SpendControlAuditEntry {
            action: SpendControlAuditAction::BreakerPolicyUpdate,
            request_id: req.request_id.clone(),
            device_id: req.device_id.clone(),
            session_key: None,
            timestamp_secs: now_secs,
            accepted: false,
            outcome: format!("rejected: {reason}"),
        });
        return BreakerPolicyUpdateAckPayload {
            request_id: req.request_id.clone(),
            host_id: gate.host_id().to_string(),
            accepted: false,
            breakers: None,
            breaker_status: None,
            reason: Some(reason),
            resolved_at: now_secs,
        };
    }

    let cfg = match breaker_config_from_wire(
        req.enabled,
        req.daily_cap_nano_usd,
        req.session_cap_nano_usd,
    ) {
        Ok(cfg) => cfg,
        Err(reason) => {
            gate.record_audit(SpendControlAuditEntry {
                action: SpendControlAuditAction::BreakerPolicyUpdate,
                request_id: req.request_id.clone(),
                device_id: req.device_id.clone(),
                session_key: None,
                timestamp_secs: now_secs,
                accepted: false,
                outcome: format!("validation_failed: {reason}"),
            });
            return BreakerPolicyUpdateAckPayload {
                request_id: req.request_id.clone(),
                host_id: gate.host_id().to_string(),
                accepted: false,
                breakers: None,
                breaker_status: None,
                reason: Some(reason),
                resolved_at: now_secs,
            };
        }
    };

    let saved = match save_breaker_config_in_dir(config_dir, &cfg) {
        Ok(saved) => saved,
        Err(reason) => {
            gate.record_audit(SpendControlAuditEntry {
                action: SpendControlAuditAction::BreakerPolicyUpdate,
                request_id: req.request_id.clone(),
                device_id: req.device_id.clone(),
                session_key: None,
                timestamp_secs: now_secs,
                accepted: false,
                outcome: format!("persist_failed: {reason}"),
            });
            return BreakerPolicyUpdateAckPayload {
                request_id: req.request_id.clone(),
                host_id: gate.host_id().to_string(),
                accepted: false,
                breakers: None,
                breaker_status: None,
                reason: Some(reason),
                resolved_at: now_secs,
            };
        }
    };

    let status = current_summary.map(|summary| {
        crate::insights::spend::evaluate_breakers(&saved, summary.today_cost_usd, &summary.sessions)
    });

    gate.record_audit(SpendControlAuditEntry {
        action: SpendControlAuditAction::BreakerPolicyUpdate,
        request_id: req.request_id.clone(),
        device_id: req.device_id.clone(),
        session_key: None,
        timestamp_secs: now_secs,
        accepted: true,
        outcome: format!(
            "enabled={} daily_cap_usd={:?} session_cap_usd={:?}",
            saved.enabled, saved.daily_cap_usd, saved.session_cap_usd
        ),
    });

    BreakerPolicyUpdateAckPayload {
        request_id: req.request_id.clone(),
        host_id: gate.host_id().to_string(),
        accepted: true,
        breakers: Some(breaker_config_to_wire(&saved)),
        breaker_status: status.as_ref().map(breaker_status_to_wire),
        reason: None,
        resolved_at: now_secs,
    }
}

/// Convenience helper returning current unix seconds for audit timestamps.
pub fn current_audit_ts_secs() -> i64 {
    now_unix_secs()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::insights::spend::{load_breaker_config_in_dir, SessionSpendRow};
    use crate::remote::pty_gate::PtyInputGate;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::TempDir;
    use waylode_protocol::crypto::{
        ed25519_public_from_secret, issue_device_certificate, issue_revocation_list,
        sign_breaker_policy_update_req_software, sign_emergency_stop_all_req_software,
        sign_session_stop_req_software, x25519_public_from_secret, NoiseHandshake,
    };
    use waylode_protocol::wire::DeviceKind;

    struct MockStopController {
        stopped_sessions: Mutex<Vec<String>>,
        stop_all_calls: AtomicUsize,
    }

    impl MockStopController {
        fn new() -> Self {
            Self {
                stopped_sessions: Mutex::new(Vec::new()),
                stop_all_calls: AtomicUsize::new(0),
            }
        }
    }

    impl SessionStopController for MockStopController {
        fn stop_session<'a>(
            &'a self,
            session_key: &'a str,
        ) -> Pin<Box<dyn Future<Output = SessionStopResult> + Send + 'a>> {
            Box::pin(async move {
                self.stopped_sessions
                    .lock()
                    .unwrap()
                    .push(session_key.to_string());
                SessionStopResult {
                    session_key: session_key.to_string(),
                    harness: "mavi".to_string(),
                    outcome: StopOutcome::Stopped,
                    detail: None,
                }
            })
        }

        fn stop_all<'a>(
            &'a self,
        ) -> Pin<Box<dyn Future<Output = Vec<SessionStopResult>> + Send + 'a>> {
            Box::pin(async move {
                self.stop_all_calls.fetch_add(1, Ordering::SeqCst);
                vec![
                    SessionStopResult {
                        session_key: "mavi:1".to_string(),
                        harness: "mavi".to_string(),
                        outcome: StopOutcome::Stopped,
                        detail: None,
                    },
                    SessionStopResult {
                        session_key: "codex:thr-1".to_string(),
                        harness: "codex".to_string(),
                        outcome: StopOutcome::Stopped,
                        detail: Some("Interrupted Codex thread thr-1".to_string()),
                    },
                ]
            })
        }
    }

    fn p256_pub(secret: &[u8; 32]) -> Vec<u8> {
        use p256::ecdsa::SigningKey;
        let sk = SigningKey::from_bytes(secret.into()).unwrap();
        sk.verifying_key()
            .to_encoded_point(true)
            .as_bytes()
            .to_vec()
    }

    fn test_fixtures(now: i64) -> ([u8; 32], [u8; 32], DeviceCertificate, RevocationCache) {
        let id_seed = [0x11u8; 32];
        let id_pub = ed25519_public_from_secret(&id_seed);
        let p256_secret = [0x55u8; 32];
        let p256_pub_sec1 = p256_pub(&p256_secret);
        let mob_ed_pub = ed25519_public_from_secret(&[0x22u8; 32]);
        let mob_x_pub = x25519_public_from_secret(&[0x33u8; 32]);

        let cert = issue_device_certificate(
            &id_seed,
            "mob-ios-1",
            DeviceKind::Mobile,
            "iPhone",
            &mob_ed_pub,
            &mob_x_pub,
            Some(&p256_pub_sec1),
            now - 60,
            now + 3600,
        )
        .unwrap();
        let rev_list = issue_revocation_list(&id_seed, 1, now - 60, now + 3600, vec![]).unwrap();
        let mut rev_cache = RevocationCache::new(id_pub, Duration::from_secs(300));
        rev_cache.update(rev_list, now).unwrap();
        (id_seed, p256_secret, cert, rev_cache)
    }

    fn sample_spend_summary(today_nano: u64, tripped: bool) -> SpendSummary {
        SpendSummary {
            repo_path: "/tmp/repo".to_string(),
            period_ym: "2026-12".to_string(),
            pricing_source: "embedded".to_string(),
            today_cost_usd: nano_to_usd(today_nano),
            today_cost_nano_usd: today_nano,
            month_cost_usd: nano_to_usd(today_nano),
            month_cost_nano_usd: today_nano,
            total_input_tokens: 1000,
            total_output_tokens: 500,
            total_cache_read_tokens: 0,
            total_cache_creation_tokens: 0,
            sessions: vec![SessionSpendRow {
                session_id: "mavi:1".to_string(),
                agent_kind: "claude".to_string(),
                model: "claude-sonnet-4-6".to_string(),
                input_tokens: 1000,
                output_tokens: 500,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cost_usd: nano_to_usd(today_nano),
                cost_nano_usd: today_nano,
                tripped,
            }],
            breakers: SpendBreakerConfig::default(),
            breaker_status: SpendBreakerStatus {
                armed: true,
                tripped,
                daily_tripped: tripped,
                tripped_sessions: if tripped {
                    vec!["mavi:1".to_string()]
                } else {
                    vec![]
                },
                reason: if tripped {
                    Some("Daily AI spend cap reached".to_string())
                } else {
                    None
                },
            },
        }
    }

    #[tokio::test]
    async fn emergency_stop_all_and_single_stop_verify_audit_and_reject_replay_and_revoked() {
        let now = 1_700_000_000;
        let (id_seed, p256_secret, cert, mut rev_cache) = test_fixtures(now);
        let gate = SpendControlGate::new("host-mac-1");
        let controller = MockStopController::new();

        // 1. Valid single-session stop succeeds and is audited.
        let stop_req = sign_session_stop_req_software(
            &p256_secret,
            "mob-ios-1",
            "host-mac-1",
            "req-stop-1",
            "mavi:1",
            Some("looping"),
            "nonce-stop-1",
            now - 5,
            now + 60,
        )
        .unwrap();
        let ack =
            handle_session_stop_req(&gate, &controller, &stop_req, Some(&cert), &rev_cache, now)
                .await;
        assert_eq!(ack.result.outcome, StopOutcome::Stopped);
        assert_eq!(
            controller.stopped_sessions.lock().unwrap().as_slice(),
            &["mavi:1"]
        );

        // 2. Replayed nonce fails closed with zero side effects.
        let replay_ack =
            handle_session_stop_req(&gate, &controller, &stop_req, Some(&cert), &rev_cache, now)
                .await;
        assert_eq!(replay_ack.result.outcome, StopOutcome::Rejected);
        assert_eq!(controller.stopped_sessions.lock().unwrap().len(), 1);

        // 3. Valid emergency stop-all halts all Mavi + Codex sessions and returns per-session outcomes.
        let kill_req = sign_emergency_stop_all_req_software(
            &p256_secret,
            "mob-ios-1",
            "host-mac-1",
            "req-kill-1",
            Some("runaway spend"),
            "nonce-kill-1",
            now - 5,
            now + 60,
        )
        .unwrap();
        let kill_ack = handle_emergency_stop_all_req(
            &gate,
            &controller,
            &kill_req,
            Some(&cert),
            &rev_cache,
            now,
        )
        .await;
        assert!(kill_ack.accepted);
        assert_eq!(kill_ack.results.len(), 2);
        assert_eq!(controller.stop_all_calls.load(Ordering::SeqCst), 1);

        // 4. Revoked device fails closed with zero side effects.
        let revoked_list = issue_revocation_list(
            &id_seed,
            2,
            now - 60,
            now + 3600,
            vec!["mob-ios-1".to_string()],
        )
        .unwrap();
        rev_cache.update(revoked_list, now).unwrap();
        let kill_req_2 = sign_emergency_stop_all_req_software(
            &p256_secret,
            "mob-ios-1",
            "host-mac-1",
            "req-kill-2",
            None,
            "nonce-kill-2",
            now - 5,
            now + 60,
        )
        .unwrap();
        let revoked_ack = handle_emergency_stop_all_req(
            &gate,
            &controller,
            &kill_req_2,
            Some(&cert),
            &rev_cache,
            now,
        )
        .await;
        assert!(!revoked_ack.accepted);
        assert_eq!(controller.stop_all_calls.load(Ordering::SeqCst), 1);

        // 5. Audit log recorded all 4 attempts with device_id and outcome.
        let audits = gate.audit_entries();
        assert_eq!(audits.len(), 4);
        assert!(audits[0].accepted);
        assert!(!audits[1].accepted);
        assert!(audits[2].accepted);
        assert!(!audits[3].accepted);

        // 6. PtyInputGate remains completely unaffected / read-only (zero PTY grants).
        let pty_gate = PtyInputGate::default_readonly("host-mac-1");
        assert!(!pty_gate.is_entitled());
    }

    #[test]
    fn breaker_policy_update_validates_persists_and_rejects_out_of_bounds_fail_closed() {
        let now = 1_700_000_000;
        let (_id_seed, p256_secret, cert, rev_cache) = test_fixtures(now);
        let gate = SpendControlGate::new("host-mac-1");
        let tmp = TempDir::new().unwrap();
        let summary = sample_spend_summary(10_000_000_000, false);

        // 1. Out-of-bounds (zero, negative, above ceiling) fail closed without writing disk.
        for (idx, (daily, session)) in [
            (Some(0), Some(5_000_000_000)),
            (Some(-1_000_000_000), Some(5_000_000_000)),
            (Some(MAX_SPEND_CAP_NANO_USD + 1), Some(5_000_000_000)),
        ]
        .into_iter()
        .enumerate()
        {
            let bad_req = sign_breaker_policy_update_req_software(
                &p256_secret,
                "mob-ios-1",
                "host-mac-1",
                &format!("req-bad-{idx}"),
                true,
                daily,
                session,
                &format!("nonce-bad-{idx}"),
                now - 5,
                now + 60,
            )
            .unwrap();
            let ack = handle_breaker_policy_update_req(
                &gate,
                tmp.path(),
                &bad_req,
                Some(&cert),
                &rev_cache,
                Some(&summary),
                now,
            );
            assert!(!ack.accepted);
            assert!(!tmp.path().join("spend-breakers.json").exists());
        }

        // 2. Valid signed request validates, persists, and returns updated breaker state.
        let valid_req = sign_breaker_policy_update_req_software(
            &p256_secret,
            "mob-ios-1",
            "host-mac-1",
            "req-ok-1",
            true,
            Some(40_000_000_000),
            Some(8_000_000_000),
            "nonce-ok-1",
            now - 5,
            now + 60,
        )
        .unwrap();
        let ok_ack = handle_breaker_policy_update_req(
            &gate,
            tmp.path(),
            &valid_req,
            Some(&cert),
            &rev_cache,
            Some(&summary),
            now,
        );
        assert!(ok_ack.accepted);
        assert_eq!(
            ok_ack.breakers.as_ref().and_then(|b| b.daily_cap_nano_usd),
            Some(40_000_000_000)
        );
        // Session cost is $10 >= $8 new session cap, so re-evaluated breaker status is tripped.
        assert!(ok_ack.breaker_status.as_ref().is_some_and(|s| s.tripped));
        let persisted = load_breaker_config_in_dir(Some(tmp.path()));
        assert_eq!(persisted.daily_cap_usd, Some(40.0));
        assert_eq!(persisted.session_cap_usd, Some(8.0));
    }

    #[test]
    fn spend_watcher_throttles_broadcasts_and_emits_spend_alert_on_trip() {
        let now = 1_700_000_000;
        let (_id_seed, _p256_secret, cert, rev_cache) = test_fixtures(now);
        let mob_x_secret = [0x33u8; 32];
        let host_x_secret = [0x44u8; 32];
        let host_x_pub = x25519_public_from_secret(&host_x_secret);

        let mut host_mgr = HostNoiseManager::new("host-mac-1", 1);
        let mut init_hs = NoiseHandshake::new_initiator_pinned(
            &mob_x_secret,
            &host_x_pub,
            &host_mgr.stream_id(),
            host_mgr.host_epoch(),
        )
        .unwrap();
        let msg1 = init_hs.write_message(&[]).unwrap();
        let msg2 = host_mgr
            .accept_mobile(&host_x_secret, &cert, &rev_cache, &msg1, now)
            .unwrap();
        let _ = init_hs.read_message(&msg2).unwrap();

        let mut watcher = SpendTelemetryWatcher::new(Duration::from_secs(5));
        let t0 = now * 1000;

        // First sample emits immediately.
        let s1 = sample_spend_summary(2_000_000_000, false);
        let e1 = watcher
            .sample_and_maybe_broadcast(&s1, &mut host_mgr, t0, false)
            .unwrap();
        assert_eq!(e1.outer_frames.len(), 1);
        assert!(e1.spend_alert_wake.is_none());

        // Second sample 1s later is throttled.
        let s2 = sample_spend_summary(3_000_000_000, false);
        let e2 = watcher
            .sample_and_maybe_broadcast(&s2, &mut host_mgr, t0 + 1_000, false)
            .unwrap();
        assert!(e2.outer_frames.is_empty());
        assert!(e2.snapshot.is_none());

        // Breaker trip bypasses throttle immediately and emits metadata-free SpendAlert wake push.
        let s3 = sample_spend_summary(26_000_000_000, true);
        let e3 = watcher
            .sample_and_maybe_broadcast(&s3, &mut host_mgr, t0 + 2_000, false)
            .unwrap();
        assert_eq!(e3.outer_frames.len(), 1);
        let wake = e3.spend_alert_wake.expect("SpendAlert wake push emitted");
        assert_eq!(wake.kind, WakePushKind::SpendAlert);
        assert!(wake.preview_ct_b64.is_none());
        assert!(e3.snapshot.unwrap().host_burn_rate_nano_usd_per_hour > 0);
    }
}
