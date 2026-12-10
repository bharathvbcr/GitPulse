//! Outbound-only zero-knowledge E2EE WebSocket relay tunnel (`wayloded --relay`).
//!
//! All Noise `IK` handshakes, 1024-bit sliding replay protection, `GPTF` v1
//! outer frames, Ed25519 WS request signing, and hardware P-256 approval &
//! steering verification delegate directly to the single audited
//! `waylode-protocol` crate (Opus R1/R2/R6, #20, #23, #31).

use crate::insights::spend::{
    SessionSpendRow, SpendBreakerConfig, SpendBreakerStatus, SpendSummary,
};
use crate::mavi::MaviState;
use crate::remote::codex_app_server::CodexAppServerClient;
use crate::remote::config::{KeychainStatus, REMOTE_APPROVAL_STATE_FILE};
use crate::remote::pty_gate::{BoundedNonceSet, MAX_USED_NONCES};
use crate::remote::revocations::{RevocationCache, TrustAnchorError, TrustAnchorProvider};
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::Message;
pub use waylode_protocol::canonical::steering_text_sha256_hex;
pub use waylode_protocol::crypto::{
    sign_relay_request, verify_approval_decision, verify_session_stop, verify_steering_confirm,
    EpochHandshakeReplayGuard, NoiseHandshake, RelayAuthHeaders, RevocationPolicy, TunnelSession,
    DEVICE_HEADER, NOISE_PARAMS, REPLAY_WINDOW_SIZE, SIGNATURE_HEADER, TIMESTAMP_HEADER,
};
pub use waylode_protocol::wire::{
    ApprovalChannel, ApprovalDecisionKind, ApprovalOutcome, ApprovalResolvedEvent, ApprovalTicket,
    CapabilitySet, ControlPlaneEvent, DeviceCertificate, FrameClass, OuterFrame, SessionSnapshot,
    SessionSpendSnapshot, SessionStopAck, SessionStopMode, SessionStopOutcome, SessionStopReq,
    SignedApprovalDecision, SignedSessionStop, SignedSteeringConfirm, SpendBreakerState,
    StopChannel, SubagentSummary, WakePushFrame, WakePushKind, GPTF_VERSION,
    MAX_CONTROL_FRAME_BYTES, MAX_PTY_FRAME_BYTES,
};
use waylode_protocol::ProtocolError;

/// Builds the rustls client configuration for the hosted-relay `wss://` connection.
///
/// The provider is `ring`, named explicitly so no process-default install is needed
/// (rustls panics at connect time when none is set). Trust anchors are the OS root store,
/// so a CA a user or their organisation installed keeps working. An empty store is an
/// error, never an empty `RootCertStore` that would fail every handshake later, and
/// certificate verification is rustls's default WebPKI verifier: it is never disabled.
pub(crate) fn relay_tls_client_config() -> Result<Arc<rustls::ClientConfig>, String> {
    let loaded = rustls_native_certs::load_native_certs();
    if !loaded.errors.is_empty() {
        log::warn!(target: "wayloded", "relay tls: {} native root certificate load error(s): {:?}", loaded.errors.len(), loaded.errors);
    }
    relay_tls_config_from_roots(loaded.certs, &format!("{:?}", loaded.errors))
}

/// The config for a given root set, split from the OS lookup so the fail-closed refusal is
/// testable on every host. `load_errors` is only text for the refusal.
pub(super) fn relay_tls_config_from_roots(
    certs: Vec<rustls::pki_types::CertificateDer<'static>>,
    load_errors: &str,
) -> Result<Arc<rustls::ClientConfig>, String> {
    let mut roots = rustls::RootCertStore::empty();
    let (added, _ignored) = roots.add_parsable_certificates(certs);
    if added == 0 {
        return Err(format!(
            "no usable root certificates in the OS trust store (errors: {load_errors})"
        ));
    }
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| format!("protocol versions: {e}"))?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(Arc::new(config))
}

/// WS close code sent by `gitpulse-relay` on device revocation or tier downgrade.
pub const WS_CLOSE_REVOKED_OR_DOWNGRADED: u16 = 4003;

/// WS close code sent by `gitpulse-relay` on graceful server drain/restart.
pub const WS_CLOSE_GOING_AWAY: u16 = 1001;

/// Minimum reconnect backoff delay (`250ms`).
pub const RECONNECT_BACKOFF_MIN: Duration = Duration::from_millis(250);

/// Maximum reconnect backoff delay (`15s`).
pub const RECONNECT_BACKOFF_MAX: Duration = Duration::from_secs(15);

/// Maximum per-epoch cached msg1 digests in [`EpochHandshakeReplayGuard`].
const MSG1_REPLAY_GUARD_CAPACITY: usize = 256;

/// Wire message multiplexed on `/v1/tunnel/ws` text frames.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RelayWireMessage {
    /// Relay cursor-gap event (`{type: "cursor_gap", current_epoch, oldest_available_seq, latest_seq}`).
    CursorGap(Box<ControlPlaneEvent>),
    /// Metadata-free wake push (`{v: 1, kind, host_device, stream_seq, expires_at, preview_ct_b64?}`).
    WakePush(WakePushFrame),
    /// Zero-knowledge encrypted GPTF v1 outer frame (`{v: 1, frame_id, stream_id, ...}`).
    Frame(OuterFrame),
}

/// Remote steering ingress classification (Opus #23).
///
/// Unverifiable remote text MUST NEVER be deposited as `HumanConfirmed`: it is
/// either refused or downgraded to untrusted `PeerAgent` framing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SteeringIngressVerdict {
    HumanConfirmed {
        device_id: String,
        request_id: String,
        text_sha256: String,
    },
    DowngradedToPeerAgent {
        reason: String,
    },
}

/// Host-side remote steering ingress verifier (Opus #23).
///
/// Delegates P-256 + `DeviceCertificate` + mandatory `RevocationPolicy::Enforced`
/// verification directly to `waylode_protocol::crypto::verify_steering_confirm`
/// and tracks single-use nonces in memory.
pub struct SteeringIngressGate {
    host_id: String,
    used_nonces: Mutex<BoundedNonceSet>,
}

impl SteeringIngressGate {
    pub fn new(host_id: impl Into<String>) -> Self {
        Self {
            host_id: host_id.into(),
            used_nonces: Mutex::new(BoundedNonceSet::with_capacity(MAX_USED_NONCES)),
        }
    }

    /// Strictly verifies a remote [`SignedSteeringConfirm`] via `waylode-protocol`
    /// with a mandatory non-stale [`RevocationCache`].
    #[allow(clippy::too_many_arguments)]
    pub fn verify_strict(
        &self,
        signed: &SignedSteeringConfirm,
        text: &str,
        expected_session_key: &str,
        expected_request_id: &str,
        expected_route: &str,
        device_cert: &DeviceCertificate,
        revocations: &RevocationCache,
        now_secs: i64,
    ) -> Result<SteeringIngressVerdict, ProtocolError> {
        let policy = revocations.enforced_policy(now_secs)?;
        verify_steering_confirm(
            signed,
            text,
            device_cert,
            revocations.identity_pub_ed25519(),
            &self.host_id,
            expected_session_key,
            expected_request_id,
            expected_route,
            policy,
            now_secs,
        )?;

        // Commit nonce only after P-256 + cert + revocation verification succeeds.
        let mut nonces = self
            .used_nonces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !nonces.insert(signed.nonce.clone()) {
            return Err(ProtocolError::ReplayDetected {
                got: 0,
                high_water: 0,
            });
        }

        Ok(SteeringIngressVerdict::HumanConfirmed {
            device_id: signed.device_id.clone(),
            request_id: signed.request_id.clone(),
            text_sha256: steering_text_sha256_hex(text),
        })
    }

    /// Classifies an incoming remote steering message: returns `HumanConfirmed`
    /// ONLY if a valid [`SignedSteeringConfirm`] passes every `waylode-protocol`
    /// check; otherwise downgrades cleanly to `DowngradedToPeerAgent`.
    #[allow(clippy::too_many_arguments)]
    pub fn classify_remote_steering(
        &self,
        signed: Option<&SignedSteeringConfirm>,
        text: &str,
        expected_session_key: &str,
        expected_request_id: &str,
        expected_route: &str,
        device_cert: Option<&DeviceCertificate>,
        revocations: &RevocationCache,
        now_secs: i64,
    ) -> SteeringIngressVerdict {
        let (Some(signed), Some(cert)) = (signed, device_cert) else {
            return SteeringIngressVerdict::DowngradedToPeerAgent {
                reason: "missing SignedSteeringConfirm or device certificate".into(),
            };
        };
        match self.verify_strict(
            signed,
            text,
            expected_session_key,
            expected_request_id,
            expected_route,
            cert,
            revocations,
            now_secs,
        ) {
            Ok(verdict) => verdict,
            Err(err) => SteeringIngressVerdict::DowngradedToPeerAgent {
                reason: err.to_string(),
            },
        }
    }
}

/// Verified remote stop authorization produced by [`StopIngressGate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedSessionStop {
    pub device_id: String,
    pub request_id: String,
    pub session_key: String,
    pub mode: SessionStopMode,
}

/// Concrete desktop control handle targeted by a verified [`SessionStopReq`].
///
/// Standalone remote stop commands route strictly to structured harness stop APIs
/// (`CodexAppServerClient::turn_interrupt` or `MaviState::{interrupt_session, stop_session}`)
/// and never bypass `pty.input` RCE consent boundaries.
pub enum RemoteStopTarget {
    /// Active Codex app-server thread/turn controlled via `turn/interrupt`.
    Codex {
        client: Arc<CodexAppServerClient>,
        thread_id: String,
        turn_id: Option<String>,
    },
    /// Hosted Mavi session controlled via `MaviSession::interrupt` / `MaviSession::stop`.
    Mavi {
        state: MaviState,
        session_id: String,
    },
    /// Observe-only or ungated session with no desktop control handle.
    Unsupported { reason: String },
}

/// Host-side remote session stop ingress verifier mirroring [`SteeringIngressGate`].
///
/// Enforces hardware P-256 signature verification, `DeviceCertificate` chain and
/// expiry validation, mandatory non-stale `RevocationCache` (`RevocationPolicy::Enforced`),
/// and single-use nonce replay protection before any running session handle is touched.
pub struct StopIngressGate {
    host_id: String,
    used_nonces: Mutex<BoundedNonceSet>,
}

impl StopIngressGate {
    pub fn new(host_id: impl Into<String>) -> Self {
        Self {
            host_id: host_id.into(),
            used_nonces: Mutex::new(BoundedNonceSet::with_capacity(MAX_USED_NONCES)),
        }
    }

    /// Strictly verifies a remote [`SignedSessionStop`] via `waylode-protocol`
    /// with a mandatory non-stale [`RevocationCache`] and single-use nonce tracking.
    #[allow(clippy::too_many_arguments)]
    pub fn verify_strict(
        &self,
        signed: &SignedSessionStop,
        expected_session_key: &str,
        expected_request_id: &str,
        expected_mode: SessionStopMode,
        device_cert: &DeviceCertificate,
        revocations: &RevocationCache,
        now_secs: i64,
    ) -> Result<VerifiedSessionStop, ProtocolError> {
        let policy = revocations.enforced_policy(now_secs)?;
        let verified_mode = verify_session_stop(
            signed,
            device_cert,
            revocations.identity_pub_ed25519(),
            &self.host_id,
            expected_session_key,
            expected_request_id,
            expected_mode,
            policy,
            now_secs,
        )?;

        // Commit nonce only after P-256 + cert + revocation verification succeeds.
        let mut nonces = self
            .used_nonces
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !nonces.insert(signed.nonce.clone()) {
            return Err(ProtocolError::ReplayDetected {
                got: 0,
                high_water: 0,
            });
        }

        Ok(VerifiedSessionStop {
            device_id: signed.device_id.clone(),
            request_id: signed.request_id.clone(),
            session_key: signed.session_key.clone(),
            mode: verified_mode,
        })
    }

    /// Verifies an inbound [`SessionStopReq`] fail-closed, returning either the
    /// verified authorization or a ready-to-send [`SessionStopAck`] (`rejected` / `revoked`).
    pub fn verify_request(
        &self,
        req: &SessionStopReq,
        device_cert: Option<&DeviceCertificate>,
        revocations: &RevocationCache,
        now_secs: i64,
    ) -> Result<VerifiedSessionStop, SessionStopAck> {
        let reject = |outcome: SessionStopOutcome, reason: String| SessionStopAck {
            request_id: req.request_id.clone(),
            session_key: req.session_key.clone(),
            mode: req.mode,
            outcome,
            reason: Some(reason),
            resolved_at: now_secs,
        };

        let Some(signed) = req.signed.as_ref() else {
            return Err(reject(
                SessionStopOutcome::Rejected,
                "missing SignedSessionStop envelope".to_string(),
            ));
        };
        let Some(cert) = device_cert else {
            return Err(reject(
                SessionStopOutcome::Rejected,
                "missing signer device certificate".to_string(),
            ));
        };

        self.verify_strict(
            signed,
            &req.session_key,
            &req.request_id,
            req.mode,
            cert,
            revocations,
            now_secs,
        )
        .map_err(|err| {
            let outcome = match err {
                ProtocolError::Revoked(_) => SessionStopOutcome::Revoked,
                _ => SessionStopOutcome::Rejected,
            };
            reject(outcome, err.to_string())
        })
    }

    /// Verifies `req` fail-closed and, only if cryptographic + revocation + nonce
    /// checks succeed, routes the stop to `target` and returns a [`SessionStopAck`].
    pub async fn handle_stop_request(
        &self,
        req: &SessionStopReq,
        device_cert: Option<&DeviceCertificate>,
        revocations: &RevocationCache,
        target: Option<&RemoteStopTarget>,
        now_secs: i64,
    ) -> SessionStopAck {
        if let Err(ack) = self.verify_request(req, device_cert, revocations, now_secs) {
            return ack;
        }

        let Some(target) = target else {
            return SessionStopAck {
                request_id: req.request_id.clone(),
                session_key: req.session_key.clone(),
                mode: req.mode,
                outcome: SessionStopOutcome::Unsupported,
                reason: Some("Desktop has no remote stop control handle for this session.".into()),
                resolved_at: now_secs,
            };
        };

        execute_verified_stop(target, req, now_secs).await
    }
}

async fn execute_verified_stop(
    target: &RemoteStopTarget,
    req: &SessionStopReq,
    now_secs: i64,
) -> SessionStopAck {
    match target {
        RemoteStopTarget::Codex {
            client,
            thread_id,
            turn_id,
        } => {
            let Some(active_turn_id) = turn_id.as_deref().filter(|s| !s.is_empty()) else {
                return SessionStopAck {
                    request_id: req.request_id.clone(),
                    session_key: req.session_key.clone(),
                    mode: req.mode,
                    outcome: SessionStopOutcome::AlreadyIdle,
                    reason: Some("Codex thread has no active turn to interrupt.".into()),
                    resolved_at: now_secs,
                };
            };
            match client.turn_interrupt(thread_id, active_turn_id).await {
                Ok(_) => SessionStopAck {
                    request_id: req.request_id.clone(),
                    session_key: req.session_key.clone(),
                    mode: req.mode,
                    outcome: match req.mode {
                        SessionStopMode::InterruptTurn => SessionStopOutcome::Interrupted,
                        SessionStopMode::StopSession => SessionStopOutcome::Stopped,
                    },
                    reason: None,
                    resolved_at: now_secs,
                },
                Err(err) => SessionStopAck {
                    request_id: req.request_id.clone(),
                    session_key: req.session_key.clone(),
                    mode: req.mode,
                    outcome: SessionStopOutcome::Rejected,
                    reason: Some(format!("codex turn_interrupt failed: {err}")),
                    resolved_at: now_secs,
                },
            }
        }
        RemoteStopTarget::Mavi { state, session_id } => {
            let res = match req.mode {
                SessionStopMode::InterruptTurn => state.interrupt_session(session_id),
                SessionStopMode::StopSession => state.stop_session(session_id),
            };
            match res {
                Ok(true) => SessionStopAck {
                    request_id: req.request_id.clone(),
                    session_key: req.session_key.clone(),
                    mode: req.mode,
                    outcome: match req.mode {
                        SessionStopMode::InterruptTurn => SessionStopOutcome::Interrupted,
                        SessionStopMode::StopSession => SessionStopOutcome::Stopped,
                    },
                    reason: None,
                    resolved_at: now_secs,
                },
                Ok(false) => SessionStopAck {
                    request_id: req.request_id.clone(),
                    session_key: req.session_key.clone(),
                    mode: req.mode,
                    outcome: SessionStopOutcome::AlreadyIdle,
                    reason: Some("Mavi session has already exited.".into()),
                    resolved_at: now_secs,
                },
                Err(err) => SessionStopAck {
                    request_id: req.request_id.clone(),
                    session_key: req.session_key.clone(),
                    mode: req.mode,
                    outcome: SessionStopOutcome::Rejected,
                    reason: Some(err),
                    resolved_at: now_secs,
                },
            }
        }
        RemoteStopTarget::Unsupported { reason } => SessionStopAck {
            request_id: req.request_id.clone(),
            session_key: req.session_key.clone(),
            mode: req.mode,
            outcome: SessionStopOutcome::Unsupported,
            reason: Some(reason.clone()),
            resolved_at: now_secs,
        },
    }
}

/// Default spend change threshold (`$0.05` in nano-USD) that triggers a `SessionDelta`.
pub const DEFAULT_SPEND_DELTA_THRESHOLD_NANO_USD: u64 = 50_000_000;

/// Fraction of a configured cap (80% in basis points) at which breaker state enters `Warning`.
pub const SPEND_WARNING_RATIO_BPS: u64 = 8_000;

const NANO_PER_USD_F64: f64 = 1_000_000_000.0;

/// Converts an optional positive USD cap into nano-USD (`USD * 1e9`).
pub fn usd_cap_to_nano_usd(cap_usd: Option<f64>) -> Option<u64> {
    let cap = cap_usd?;
    if !cap.is_finite() || cap <= 0.0 {
        return None;
    }
    Some((cap * NANO_PER_USD_F64).round().clamp(1.0, u64::MAX as f64) as u64)
}

/// Derives a wire [`SessionSpendSnapshot`] from host spend telemetry (`insights::spend`).
pub fn build_session_spend_snapshot(
    row: Option<&SessionSpendRow>,
    daily_cost_nano_usd: u64,
    breakers: &SpendBreakerConfig,
    breaker_status: &SpendBreakerStatus,
) -> SessionSpendSnapshot {
    let daily_cap_nano_usd = if breakers.enabled {
        usd_cap_to_nano_usd(breakers.daily_cap_usd)
    } else {
        None
    };
    let session_cap_nano_usd = if breakers.enabled {
        usd_cap_to_nano_usd(breakers.session_cap_usd)
    } else {
        None
    };

    let cost_nano_usd = row.map_or(0, |r| r.cost_nano_usd);
    let session_tripped = breakers.enabled
        && row.is_some_and(|r| {
            r.tripped
                || breaker_status.tripped_sessions.contains(&r.session_id)
                || session_cap_nano_usd.is_some_and(|cap| r.cost_nano_usd >= cap)
        });
    let daily_tripped = breakers.enabled
        && (breaker_status.daily_tripped
            || daily_cap_nano_usd.is_some_and(|cap| daily_cost_nano_usd >= cap));

    let approaching = |cost: u64, cap: Option<u64>| -> bool {
        cap.is_some_and(|c| {
            c > 0
                && u128::from(cost).saturating_mul(10_000)
                    >= u128::from(c).saturating_mul(u128::from(SPEND_WARNING_RATIO_BPS))
        })
    };

    let (breaker_state, breaker_reason) = if daily_tripped {
        (
            SpendBreakerState::TrippedDaily,
            breaker_status.reason.clone().or_else(|| {
                breakers
                    .daily_cap_usd
                    .map(|cap| format!("Daily AI spend cap reached (${cap:.2})."))
            }),
        )
    } else if session_tripped {
        (
            SpendBreakerState::TrippedSession,
            breaker_status.reason.clone().or_else(|| {
                breakers
                    .session_cap_usd
                    .map(|cap| format!("Session reached the ${cap:.2} per-session spend cap."))
            }),
        )
    } else if breakers.enabled
        && (approaching(cost_nano_usd, session_cap_nano_usd)
            || approaching(daily_cost_nano_usd, daily_cap_nano_usd))
    {
        (
            SpendBreakerState::Warning,
            Some("Approaching configured spend circuit-breaker cap.".to_string()),
        )
    } else {
        (SpendBreakerState::Ok, None)
    };

    SessionSpendSnapshot {
        cost_nano_usd,
        input_tokens: row.map_or(0, |r| r.input_tokens),
        output_tokens: row.map_or(0, |r| r.output_tokens),
        cache_read_tokens: row.map_or(0, |r| r.cache_read_tokens),
        cache_creation_tokens: row.map_or(0, |r| r.cache_creation_tokens),
        daily_cost_nano_usd,
        daily_cap_nano_usd,
        session_cap_nano_usd,
        breaker_state,
        breaker_reason,
        model: row.and_then(|r| {
            let trimmed = r.model.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }),
    }
}

/// Hydrates `session.spend` from a [`SpendSummary`] by matching `provider_session_id`
/// or `session_key` against `summary.sessions`.
pub fn hydrate_session_spend(session: &mut SessionSnapshot, summary: &SpendSummary) {
    let matched_row = summary.sessions.iter().find(|row| {
        session
            .provider_session_id
            .as_deref()
            .is_some_and(|pid| pid == row.session_id)
            || row.session_id == session.session_key
    });
    session.spend = Some(build_session_spend_snapshot(
        matched_row,
        summary.today_cost_nano_usd,
        &summary.breakers,
        &summary.breaker_status,
    ));
}

/// Hydrates `spend` on every [`SessionSnapshot`] in `sessions`.
pub fn hydrate_sessions_spend(sessions: &mut [SessionSnapshot], summary: &SpendSummary) {
    for session in sessions {
        hydrate_session_spend(session, summary);
    }
}

/// Decision returned by [`SpendDeltaTracker::evaluate`] when session spend updates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpendDeltaSignal {
    /// True when the host should broadcast a `ControlPlaneEvent::SessionDelta`.
    pub emit_delta: bool,
    /// True when the breaker newly entered a tripped state and warrants a `WakePushKind::Attention` push.
    pub emit_attention_wake_push: bool,
    /// Current breaker state observed on the session.
    pub breaker_state: SpendBreakerState,
}

/// Tracks per-session reported spend and breaker state so the host emits
/// `SessionDelta` only when breaker state changes or spend crosses a threshold.
#[derive(Debug, Clone)]
pub struct SpendDeltaTracker {
    threshold_nano_usd: u64,
    last_reported: HashMap<String, (u64, SpendBreakerState)>,
}

impl Default for SpendDeltaTracker {
    fn default() -> Self {
        Self::new(DEFAULT_SPEND_DELTA_THRESHOLD_NANO_USD)
    }
}

impl SpendDeltaTracker {
    pub fn new(threshold_nano_usd: u64) -> Self {
        Self {
            threshold_nano_usd: threshold_nano_usd.max(1),
            last_reported: HashMap::new(),
        }
    }

    /// Evaluates whether `session` should trigger a `SessionDelta` and/or an
    /// attention wake push, updating the tracker's baseline when emitted.
    pub fn evaluate(&mut self, session: &SessionSnapshot) -> Option<SpendDeltaSignal> {
        let spend = session.spend.as_ref()?;
        let is_tripped = matches!(
            spend.breaker_state,
            SpendBreakerState::TrippedSession | SpendBreakerState::TrippedDaily
        );
        match self.last_reported.get(&session.session_key).copied() {
            None => {
                self.last_reported.insert(
                    session.session_key.clone(),
                    (spend.cost_nano_usd, spend.breaker_state),
                );
                Some(SpendDeltaSignal {
                    emit_delta: true,
                    emit_attention_wake_push: is_tripped,
                    breaker_state: spend.breaker_state,
                })
            }
            Some((prev_cost, prev_state)) => {
                let state_changed = prev_state != spend.breaker_state;
                let crossed_threshold =
                    spend.cost_nano_usd.saturating_sub(prev_cost) >= self.threshold_nano_usd;
                if !state_changed && !crossed_threshold {
                    return None;
                }
                let newly_tripped = is_tripped && state_changed;
                self.last_reported.insert(
                    session.session_key.clone(),
                    (spend.cost_nano_usd, spend.breaker_state),
                );
                Some(SpendDeltaSignal {
                    emit_delta: true,
                    emit_attention_wake_push: newly_tripped,
                    breaker_state: spend.breaker_state,
                })
            }
        }
    }
}

/// Builds a metadata-free `WakePushKind::Attention` wake push when a spend circuit breaker trips.
pub fn build_breaker_attention_wake_push(
    host_device: impl Into<String>,
    stream_seq: u64,
    expires_at: i64,
    preview_ct_b64: Option<String>,
) -> WakePushFrame {
    WakePushFrame {
        v: GPTF_VERSION,
        kind: WakePushKind::Attention,
        host_device: host_device.into(),
        stream_seq,
        expires_at,
        preview_ct_b64,
    }
}

/// Persisted state file (`remote-approval.state`) read by hooks/broker to know
/// whether remote approval holds are active or must immediately release to
/// native terminal prompts (Opus R6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RemoteApprovalState {
    Active {
        host_device: String,
        host_epoch: u64,
        revocation_version: u64,
        updated_at_ms: i64,
    },
    ReleasedToNative {
        reason: String,
        updated_at_ms: i64,
    },
}

impl RemoteApprovalState {
    pub fn is_active(&self) -> bool {
        matches!(self, RemoteApprovalState::Active { .. })
    }

    pub fn is_released(&self) -> bool {
        matches!(self, RemoteApprovalState::ReleasedToNative { .. })
    }
}

/// Atomically persists `remote-approval.state` in `state_dir`.
pub fn write_remote_approval_state(
    state_dir: &Path,
    state: &RemoteApprovalState,
) -> Result<PathBuf, String> {
    crate::fs_entry::ensure_private_dir(state_dir)?;
    let target = state_dir.join(REMOTE_APPROVAL_STATE_FILE);
    let tmp = state_dir.join(format!(
        "{REMOTE_APPROVAL_STATE_FILE}.tmp.{}",
        std::process::id()
    ));
    let bytes = serde_json::to_vec_pretty(state).map_err(|e| format!("serialize state: {e}"))?;
    // A leftover or planted entry at the temp name is unlinked (never
    // followed), then the file is created exclusively with mode 0600 and
    // `O_NOFOLLOW`: nothing already there can redirect the write, and the
    // content is never readable by another user, not even briefly.
    match std::fs::remove_file(&tmp) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("clear {}: {e}", tmp.display())),
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let write = options.open(&tmp).and_then(|mut file| {
        use std::io::Write;
        file.write_all(&bytes)?;
        file.sync_all()
    });
    if let Err(e) = write {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("write {}: {e}", tmp.display()));
    }
    std::fs::rename(&tmp, &target).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("rename to {}: {e}", target.display())
    })?;
    Ok(target)
}

/// Reads `remote-approval.state` from `state_dir`. Missing file fails closed as
/// `ReleasedToNative`.
pub fn read_remote_approval_state(state_dir: &Path) -> Result<RemoteApprovalState, String> {
    let path = state_dir.join(REMOTE_APPROVAL_STATE_FILE);
    match std::fs::read_to_string(&path) {
        Ok(raw) => serde_json::from_str(&raw).map_err(|e| format!("parse {}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok(RemoteApprovalState::ReleasedToNative {
                reason: "state_missing".into(),
                updated_at_ms: now_unix_ms(),
            })
        }
        Err(e) => Err(format!("read {}: {e}", path.display())),
    }
}

/// Builds `/v1/tunnel/ws?role=host&after_epoch=...&after_seq=...` and full WS URL.
pub fn build_host_tunnel_url(
    base_relay_url: &str,
    after_epoch: u64,
    after_seq: u64,
) -> Result<(String, String), String> {
    let base = base_relay_url.trim_end_matches('/');
    let request_uri =
        format!("/v1/tunnel/ws?role=host&after_epoch={after_epoch}&after_seq={after_seq}");
    let full = format!("{base}{request_uri}");
    url::Url::parse(&full).map_err(|e| format!("invalid tunnel url {full:?}: {e}"))?;
    Ok((full, request_uri))
}

/// Manages per-mobile-device `waylode_protocol::crypto::TunnelSession`s on the
/// host, tied to a single `host_epoch`, `EpochHandshakeReplayGuard`, and
/// mandatory [`RevocationCache`].
pub struct HostNoiseManager {
    host_device_id: String,
    host_epoch: u64,
    sessions: HashMap<String, TunnelSession>,
    msg1_guard: EpochHandshakeReplayGuard,
}

impl HostNoiseManager {
    pub fn new(host_device_id: impl Into<String>, host_epoch: u64) -> Self {
        Self {
            host_device_id: host_device_id.into(),
            host_epoch,
            sessions: HashMap::new(),
            msg1_guard: EpochHandshakeReplayGuard::new(host_epoch, MSG1_REPLAY_GUARD_CAPACITY),
        }
    }

    pub fn host_device_id(&self) -> &str {
        &self.host_device_id
    }

    pub fn host_epoch(&self) -> u64 {
        self.host_epoch
    }

    pub fn stream_id(&self) -> String {
        format!("{}:{}", self.host_device_id, self.host_epoch)
    }

    /// Bumps `host_epoch`, drops all prior Noise sessions, and resets the
    /// per-epoch msg1 replay guard so every device performs a fresh Noise `IK`
    /// handshake (Opus R1).
    pub fn advance_epoch(&mut self) -> u64 {
        self.host_epoch += 1;
        self.sessions.clear();
        self.msg1_guard =
            EpochHandshakeReplayGuard::new(self.host_epoch, MSG1_REPLAY_GUARD_CAPACITY);
        self.host_epoch
    }

    /// Completes a Noise `IK` responder handshake via `waylode-protocol`,
    /// enforcing mandatory `RevocationPolicy::Enforced`, `DeviceCertificate`
    /// static-key pinning, empty msg1 payload, and per-epoch msg1 replay guard.
    pub fn accept_mobile(
        &mut self,
        host_noise_static_x25519: &[u8; 32],
        cert: &DeviceCertificate,
        revocations: &RevocationCache,
        msg1: &[u8],
        now_secs: i64,
    ) -> Result<Vec<u8>, ProtocolError> {
        let policy = revocations.enforced_policy(now_secs)?;
        let stream_id = self.stream_id();
        let mut hs = NoiseHandshake::new_responder(
            host_noise_static_x25519,
            cert,
            revocations.identity_pub_ed25519(),
            policy,
            now_secs,
            &stream_id,
            self.host_epoch,
        )?;
        let _ = hs.read_message_guarded(msg1, &mut self.msg1_guard)?;
        let msg2 = hs.write_message(&[])?;
        let session = hs.into_transport()?;
        self.sessions.insert(cert.device_id.clone(), session);
        Ok(msg2)
    }

    /// Drops any session whose device ID appears in `revocations`.
    pub fn evict_revoked(&mut self, revocations: &RevocationCache) -> Vec<String> {
        let revoked: Vec<String> = self
            .sessions
            .keys()
            .filter(|id| revocations.is_revoked(id))
            .cloned()
            .collect();
        for id in &revoked {
            self.sessions.remove(id);
        }
        revoked
    }

    /// Encrypts a [`ControlPlaneEvent`] into `GPTF` v1 [`OuterFrame`]s for
    /// every active paired mobile session using `TunnelSession::encrypt`.
    pub fn broadcast_event(
        &mut self,
        class: FrameClass,
        ttl_sec: u32,
        event: &ControlPlaneEvent,
    ) -> Result<Vec<OuterFrame>, ProtocolError> {
        let plaintext =
            serde_json::to_vec(event).map_err(|e| ProtocolError::Json(e.to_string()))?;
        let stream_id = self.stream_id();
        let mut frames = Vec::with_capacity(self.sessions.len());
        for (peer_id, session) in self.sessions.iter_mut() {
            let wire_ct = session.encrypt(&plaintext)?;
            let max_wire = match class {
                FrameClass::Pty => MAX_PTY_FRAME_BYTES,
                FrameClass::Control | FrameClass::Approval => MAX_CONTROL_FRAME_BYTES,
            };
            if wire_ct.len() > max_wire {
                return Err(ProtocolError::TooLarge(format!(
                    "encrypted frame {} bytes exceeds {max_wire}",
                    wire_ct.len()
                )));
            }
            let seq = session.send_seq();
            frames.push(OuterFrame {
                v: GPTF_VERSION,
                frame_id: format!("{stream_id}:{seq}"),
                stream_id: stream_id.clone(),
                seq,
                from_device: self.host_device_id.clone(),
                to_devices: vec![peer_id.clone()],
                ttl_sec,
                class,
                ciphertext_b64: base64::engine::general_purpose::STANDARD.encode(&wire_ct),
            });
        }
        Ok(frames)
    }

    /// Decrypts an inbound `GPTF` v1 [`OuterFrame`] from `frame.from_device`
    /// via `TunnelSession::decrypt` (1024-bit sliding replay window + Poly1305 AEAD).
    pub fn open_from_mobile(
        &mut self,
        frame: &OuterFrame,
        revocations: &RevocationCache,
    ) -> Result<ControlPlaneEvent, ProtocolError> {
        if frame.v != GPTF_VERSION {
            return Err(ProtocolError::Malformed(format!(
                "unsupported GPTF version {}",
                frame.v
            )));
        }
        if revocations.is_revoked(&frame.from_device) {
            self.sessions.remove(&frame.from_device);
            return Err(ProtocolError::Revoked(frame.from_device.clone()));
        }
        // A stream_id that carries no parseable epoch is refused, not skipped:
        // skipping would let a frame bypass the epoch binding by being malformed.
        let epoch = frame
            .stream_id
            .rsplit_once(':')
            .and_then(|(_, epoch)| epoch.parse::<u64>().ok())
            .ok_or_else(|| {
                ProtocolError::BindingMismatch("stream_id carries no host_epoch".to_string())
            })?;
        if epoch != self.host_epoch {
            return Err(ProtocolError::BindingMismatch(format!(
                "host_epoch mismatch: expected {}, got {epoch}",
                self.host_epoch
            )));
        }
        // The whole stream_id must be this host's `<host_device_id>:<host_epoch>`:
        // a frame addressed to another host id with a matching epoch is refused too.
        let expected_stream_id = self.stream_id();
        if frame.stream_id != expected_stream_id {
            return Err(ProtocolError::BindingMismatch(format!(
                "stream_id mismatch: expected {expected_stream_id}, got {}",
                frame.stream_id
            )));
        }
        let session = self.sessions.get_mut(&frame.from_device).ok_or_else(|| {
            ProtocolError::Noise(format!("no Noise session for '{}'", frame.from_device))
        })?;
        let wire_ct = base64::engine::general_purpose::STANDARD
            .decode(frame.ciphertext_b64.trim())
            .map_err(|e| ProtocolError::Malformed(format!("ciphertext_b64: {e}")))?;
        let max_wire = match frame.class {
            FrameClass::Pty => MAX_PTY_FRAME_BYTES,
            FrameClass::Control | FrameClass::Approval => MAX_CONTROL_FRAME_BYTES,
        };
        if wire_ct.len() > max_wire {
            return Err(ProtocolError::TooLarge(format!(
                "frame size {} exceeds {max_wire}",
                wire_ct.len()
            )));
        }
        if wire_ct.len() < 8 {
            return Err(ProtocolError::Malformed("truncated wire seq prefix".into()));
        }
        let wire_seq = u64::from_be_bytes(
            wire_ct[..8]
                .try_into()
                .map_err(|_| ProtocolError::Malformed("wire seq slice".into()))?,
        );
        if wire_seq != frame.seq {
            return Err(ProtocolError::BindingMismatch(format!(
                "outer seq {} != wire seq {wire_seq}",
                frame.seq
            )));
        }
        let plain = session.decrypt(&wire_ct)?;
        serde_json::from_slice(&plain).map_err(|e| ProtocolError::Json(e.to_string()))
    }
}

/// Mandatory jittered exponential reconnect backoff (`250ms..15s`).
#[derive(Debug, Clone)]
pub struct ReconnectBackoff {
    attempt: u32,
    min: Duration,
    max: Duration,
}

impl Default for ReconnectBackoff {
    fn default() -> Self {
        Self {
            attempt: 0,
            min: RECONNECT_BACKOFF_MIN,
            max: RECONNECT_BACKOFF_MAX,
        }
    }
}

impl ReconnectBackoff {
    pub fn reset(&mut self) {
        self.attempt = 0;
    }

    /// Returns the next jittered delay strictly within `[250ms, 15s]`.
    pub fn next_delay(&mut self) -> Duration {
        let mut entropy = [0u8; 8];
        let rand_u64 = match getrandom::fill(&mut entropy) {
            Ok(()) => u64::from_le_bytes(entropy),
            Err(err) => {
                eprintln!(
                    "waylode-remote: reconnect backoff entropy fallback after getrandom failure: {err}"
                );
                let nanos = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(0);
                nanos ^ u64::from(self.attempt).wrapping_mul(0x9E37_79B9_7F4A_7C15)
            }
        };
        self.next_delay_with_entropy(rand_u64)
    }

    /// Deterministic variant for unit testing jitter bounds.
    pub fn next_delay_with_entropy(&mut self, entropy: u64) -> Duration {
        let min_ms = self.min.as_millis() as u64;
        let max_ms = self.max.as_millis() as u64;
        let shift = self.attempt.min(16);
        let exp_ceiling = min_ms.saturating_mul(1u64 << shift).min(max_ms);
        self.attempt = self.attempt.saturating_add(1);
        let span = exp_ceiling.saturating_sub(min_ms);
        let jittered = if span == 0 {
            min_ms
        } else {
            min_ms + (entropy % (span + 1))
        };
        Duration::from_millis(jittered.clamp(min_ms, max_ms))
    }
}

/// Supplies current open approval tickets so the host can re-announce them on
/// every connect/reconnect (`inbox_snapshot`, Opus R6).
pub trait InboxSnapshotProvider: Send + Sync {
    fn open_approvals(&self) -> Vec<ApprovalTicket>;
    fn sessions(&self) -> Vec<SessionSnapshot> {
        Vec::new()
    }
}

/// Thread-safe snapshot provider backed by in-memory ticket and session lists.
#[derive(Debug, Default)]
pub struct StaticInboxSnapshotProvider {
    tickets: Mutex<Vec<ApprovalTicket>>,
    sessions: Mutex<Vec<SessionSnapshot>>,
}

impl StaticInboxSnapshotProvider {
    pub fn new(tickets: Vec<ApprovalTicket>) -> Self {
        Self {
            tickets: Mutex::new(tickets),
            sessions: Mutex::new(Vec::new()),
        }
    }

    pub fn with_sessions(tickets: Vec<ApprovalTicket>, sessions: Vec<SessionSnapshot>) -> Self {
        Self {
            tickets: Mutex::new(tickets),
            sessions: Mutex::new(sessions),
        }
    }

    pub fn set_tickets(&self, next: Vec<ApprovalTicket>) {
        if let Ok(mut guard) = self.tickets.lock() {
            *guard = next;
        }
    }

    pub fn set_sessions(&self, next: Vec<SessionSnapshot>) {
        if let Ok(mut guard) = self.sessions.lock() {
            *guard = next;
        }
    }

    /// Hydrates `spend` across all stored sessions from the given [`SpendSummary`].
    pub fn hydrate_spend(&self, summary: &SpendSummary) {
        if let Ok(mut guard) = self.sessions.lock() {
            hydrate_sessions_spend(&mut guard, summary);
        }
    }
}

impl InboxSnapshotProvider for StaticInboxSnapshotProvider {
    fn open_approvals(&self) -> Vec<ApprovalTicket> {
        self.tickets.lock().map(|g| g.clone()).unwrap_or_default()
    }

    fn sessions(&self) -> Vec<SessionSnapshot> {
        self.sessions.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

/// Decorates any [`InboxSnapshotProvider`] by hydrating [`SessionSnapshot::spend`]
/// from a live [`SpendSummary`] supplier on every snapshot read.
pub struct SpendHydratingSnapshotProvider<P, F> {
    inner: P,
    spend_for_repo: F,
}

impl<P, F> SpendHydratingSnapshotProvider<P, F>
where
    P: InboxSnapshotProvider,
    F: Fn(&str) -> Option<SpendSummary> + Send + Sync,
{
    pub fn new(inner: P, spend_for_repo: F) -> Self {
        Self {
            inner,
            spend_for_repo,
        }
    }
}

impl<P, F> InboxSnapshotProvider for SpendHydratingSnapshotProvider<P, F>
where
    P: InboxSnapshotProvider,
    F: Fn(&str) -> Option<SpendSummary> + Send + Sync,
{
    fn open_approvals(&self) -> Vec<ApprovalTicket> {
        self.inner.open_approvals()
    }

    fn sessions(&self) -> Vec<SessionSnapshot> {
        let mut sessions = self.inner.sessions();
        let mut cache: HashMap<String, Option<SpendSummary>> = HashMap::new();
        for session in &mut sessions {
            let summary = cache
                .entry(session.repo_path.clone())
                .or_insert_with(|| (self.spend_for_repo)(&session.repo_path));
            if let Some(summary) = summary.as_ref() {
                hydrate_session_spend(session, summary);
            }
        }
        sessions
    }
}

/// Outcome of a single outbound tunnel connection attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelSessionEnd {
    /// Relay closed with `4003` (revoked/downgraded); `remote-approval.state`
    /// has already been flipped to `ReleasedToNative`.
    RevokedOrDowngraded(String),
    /// Relay sent `CloseGoingAway (1001)` — caller must reconnect with jittered backoff.
    GoingAway(String),
    /// Keychain is locked or trust anchor unavailable — never hangs.
    KeychainLocked(String),
    /// Revocation cache is stale past TTL — remote holds released.
    RevocationStale,
    /// Graceful shutdown requested via watch channel.
    Shutdown,
    /// Transient transport/network error — caller may reconnect with jittered backoff.
    TransportError(String),
}

/// Configuration for running an outbound host WSS tunnel connection.
pub struct HostTunnelParams {
    pub relay_url: String,
    pub host_device_id: String,
    pub state_dir: PathBuf,
    pub after_epoch: u64,
    pub after_seq: u64,
}

/// Runs one outbound WSS connection to `gitpulse-relay`:
/// 1. Verifies Keychain is unlocked (non-blocking) and revocation cache is fresh.
/// 2. Signs WS upgrade headers via `waylode_protocol::crypto::sign_relay_request`.
/// 3. Connects outbound-only via `tokio-tungstenite`.
/// 4. Writes `Active` to `remote-approval.state` and emits `inbox_snapshot` to
///    all active paired Noise sessions (Opus R6).
/// 5. Processes inbound frames, `cursor_gap` (re-emitting `inbox_snapshot`),
///    and WS close `4003` (immediately flipping `remote-approval.state` to
///    `ReleasedToNative`).
#[allow(clippy::too_many_arguments)]
pub async fn run_host_tunnel_once(
    params: &HostTunnelParams,
    trust: &dyn TrustAnchorProvider,
    revocations: &Arc<Mutex<RevocationCache>>,
    noise_mgr: &Arc<Mutex<HostNoiseManager>>,
    snapshot_provider: &dyn InboxSnapshotProvider,
    inbound_tx: Option<&mpsc::Sender<(String, ControlPlaneEvent)>>,
    mut outbound_rx: Option<&mut mpsc::Receiver<RelayWireMessage>>,
    mut shutdown: watch::Receiver<bool>,
) -> TunnelSessionEnd {
    match trust.keychain_status() {
        KeychainStatus::KeychainLocked { reason } => {
            let _ = write_remote_approval_state(
                &params.state_dir,
                &RemoteApprovalState::ReleasedToNative {
                    reason: format!("keychain_locked: {reason}"),
                    updated_at_ms: now_unix_ms(),
                },
            );
            return TunnelSessionEnd::KeychainLocked(reason);
        }
        KeychainStatus::Unavailable { reason } => {
            let _ = write_remote_approval_state(
                &params.state_dir,
                &RemoteApprovalState::ReleasedToNative {
                    reason: format!("trust_anchor_unavailable: {reason}"),
                    updated_at_ms: now_unix_ms(),
                },
            );
            return TunnelSessionEnd::KeychainLocked(reason);
        }
        KeychainStatus::Unlocked { .. } => {}
    }

    let now_secs = now_unix_secs();
    let rev_version = {
        let guard = revocations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.should_bypass_remote_holds(now_secs) {
            drop(guard);
            let _ = write_remote_approval_state(
                &params.state_dir,
                &RemoteApprovalState::ReleasedToNative {
                    reason: "revocation_list_stale".into(),
                    updated_at_ms: now_unix_ms(),
                },
            );
            return TunnelSessionEnd::RevocationStale;
        }
        guard.current_version()
    };

    let seed = match trust.host_device_ed25519_seed() {
        Ok(seed) => seed,
        Err(TrustAnchorError::KeychainLocked(reason))
        | Err(TrustAnchorError::Unavailable(reason)) => {
            let _ = write_remote_approval_state(
                &params.state_dir,
                &RemoteApprovalState::ReleasedToNative {
                    reason: format!("keychain_locked: {reason}"),
                    updated_at_ms: now_unix_ms(),
                },
            );
            return TunnelSessionEnd::KeychainLocked(reason);
        }
        Err(err) => return TunnelSessionEnd::TransportError(err.to_string()),
    };

    let (full_url, request_uri) =
        match build_host_tunnel_url(&params.relay_url, params.after_epoch, params.after_seq) {
            Ok(pair) => pair,
            Err(err) => return TunnelSessionEnd::TransportError(err),
        };

    let headers = match sign_relay_request(
        &params.host_device_id,
        &seed,
        "GET",
        &request_uri,
        now_unix_ms(),
        &[],
    ) {
        Ok(h) => h,
        Err(e) => return TunnelSessionEnd::TransportError(format!("sign ws upgrade: {e}")),
    };

    let mut req = match full_url.as_str().into_client_request() {
        Ok(r) => r,
        Err(e) => return TunnelSessionEnd::TransportError(format!("build ws request: {e}")),
    };
    let hmap = req.headers_mut();
    for (name, value) in headers.pairs() {
        if let (Ok(hname), Ok(hval)) = (
            http::header::HeaderName::from_bytes(name.as_bytes()),
            value.parse(),
        ) {
            hmap.insert(hname, hval);
        }
    }

    let connector = match relay_tls_client_config() {
        Ok(cfg) => tokio_tungstenite::Connector::Rustls(cfg),
        Err(e) => return TunnelSessionEnd::TransportError(format!("relay tls config: {e}")),
    };
    let (ws_stream, _resp) =
        match tokio_tungstenite::connect_async_tls_with_config(req, None, false, Some(connector))
            .await
        {
            Ok(pair) => pair,
            Err(e) => return TunnelSessionEnd::TransportError(format!("ws connect failed: {e}")),
        };

    let host_epoch = noise_mgr
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .host_epoch();

    let _ = write_remote_approval_state(
        &params.state_dir,
        &RemoteApprovalState::Active {
            host_device: params.host_device_id.clone(),
            host_epoch,
            revocation_version: rev_version,
            updated_at_ms: now_unix_ms(),
        },
    );

    let (mut ws_sink, mut ws_source) = ws_stream.split();
    let mut snapshot_seq: u64 = 0;

    // Opus R6: Host is source of truth — emit full `inbox_snapshot` on every
    // connect/reconnect re-announcing all open approval tickets.
    snapshot_seq += 1;
    if let Err(err) = emit_inbox_snapshot(
        &mut ws_sink,
        &params.host_device_id,
        snapshot_seq,
        noise_mgr,
        snapshot_provider,
    )
    .await
    {
        return TunnelSessionEnd::TransportError(err);
    }

    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    let _ = ws_sink.send(Message::Close(None)).await;
                    let _ = write_remote_approval_state(
                        &params.state_dir,
                        &RemoteApprovalState::ReleasedToNative {
                            reason: "daemon_shutdown".into(),
                            updated_at_ms: now_unix_ms(),
                        },
                    );
                    return TunnelSessionEnd::Shutdown;
                }
            }
            maybe_out = async {
                match outbound_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                if let Some(msg) = maybe_out {
                    if let Ok(json) = serde_json::to_string(&msg) {
                        if let Err(e) = ws_sink.send(Message::Text(json.into())).await {
                            return TunnelSessionEnd::TransportError(format!("ws send: {e}"));
                        }
                    }
                }
            }
            maybe_in = ws_source.next() => {
                match maybe_in {
                    None => {
                        return TunnelSessionEnd::TransportError("ws stream closed".into());
                    }
                    Some(Err(e)) => {
                        return TunnelSessionEnd::TransportError(format!("ws read: {e}"));
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if let Err(e) = ws_sink.send(Message::Pong(payload)).await {
                            return TunnelSessionEnd::TransportError(format!("ws pong: {e}"));
                        }
                    }
                    Some(Ok(Message::Close(frame))) => {
                        let (code, reason) = frame
                            .map(|f| (u16::from(f.code), f.reason.to_string()))
                            .unwrap_or((u16::from(CloseCode::Normal), String::new()));
                        if code == WS_CLOSE_REVOKED_OR_DOWNGRADED {
                            let _ = write_remote_approval_state(
                                &params.state_dir,
                                &RemoteApprovalState::ReleasedToNative {
                                    reason: if reason.is_empty() {
                                        "relay_close_4003".into()
                                    } else {
                                        format!("relay_close_4003: {reason}")
                                    },
                                    updated_at_ms: now_unix_ms(),
                                },
                            );
                            return TunnelSessionEnd::RevokedOrDowngraded(reason);
                        }
                        if code == WS_CLOSE_GOING_AWAY {
                            return TunnelSessionEnd::GoingAway(reason);
                        }
                        return TunnelSessionEnd::TransportError(format!(
                            "ws closed ({code}): {reason}"
                        ));
                    }
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(wire) = serde_json::from_str::<RelayWireMessage>(&text) {
                            match wire {
                                RelayWireMessage::CursorGap(event)
                                    if matches!(*event, ControlPlaneEvent::CursorGap { .. }) =>
                                {
                                    snapshot_seq += 1;
                                    if let Err(err) = emit_inbox_snapshot(
                                        &mut ws_sink,
                                        &params.host_device_id,
                                        snapshot_seq,
                                        noise_mgr,
                                        snapshot_provider,
                                    )
                                    .await
                                    {
                                        return TunnelSessionEnd::TransportError(err);
                                    }
                                }
                                RelayWireMessage::Frame(outer) => {
                                    let opened = {
                                        let rev = revocations
                                            .lock()
                                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                                        let mut mgr = noise_mgr
                                            .lock()
                                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                                        mgr.open_from_mobile(&outer, &rev)
                                    };
                                    if let Ok(event) = opened {
                                        if matches!(event, ControlPlaneEvent::SnapshotResyncReq { .. }) {
                                            snapshot_seq += 1;
                                            let _ = emit_inbox_snapshot(
                                                &mut ws_sink,
                                                &params.host_device_id,
                                                snapshot_seq,
                                                noise_mgr,
                                                snapshot_provider,
                                            )
                                            .await;
                                        }
                                        if let Some(tx) = inbound_tx {
                                            let _ = tx.send((outer.from_device, event)).await;
                                        }
                                    }
                                }
                                RelayWireMessage::CursorGap(_) | RelayWireMessage::WakePush(_) => {}
                            }
                        }
                    }
                    Some(Ok(_)) => {}
                }
            }
        }
    }
}

async fn emit_inbox_snapshot<S, E>(
    ws_sink: &mut S,
    host_device_id: &str,
    seq: u64,
    noise_mgr: &Arc<Mutex<HostNoiseManager>>,
    snapshot_provider: &dyn InboxSnapshotProvider,
) -> Result<(), String>
where
    S: futures_util::Sink<Message, Error = E> + Unpin,
    E: std::fmt::Display,
{
    let open_approvals = snapshot_provider.open_approvals();
    let sessions = snapshot_provider.sessions();
    let frames = {
        let mut mgr = noise_mgr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let snapshot = ControlPlaneEvent::InboxSnapshot {
            host_id: host_device_id.to_string(),
            host_epoch: mgr.host_epoch(),
            seq,
            sessions,
            open_approvals,
            generated_at_ms: now_unix_ms(),
        };
        mgr.broadcast_event(FrameClass::Control, 300, &snapshot)
            .map_err(|e| e.to_string())?
    };

    for frame in frames {
        let text = serde_json::to_string(&frame).map_err(|e| e.to_string())?;
        ws_sink
            .send(Message::Text(text.into()))
            .await
            .map_err(|e| format!("send inbox_snapshot: {e}"))?;
    }
    Ok(())
}

/// Broadcasts an incremental [`ControlPlaneEvent::SessionDelta`] to all active paired mobile sessions.
pub async fn emit_session_delta<S, E>(
    ws_sink: &mut S,
    host_device_id: &str,
    session: SessionSnapshot,
    noise_mgr: &Arc<Mutex<HostNoiseManager>>,
) -> Result<(), String>
where
    S: futures_util::Sink<Message, Error = E> + Unpin,
    E: std::fmt::Display,
{
    let frames = {
        let mut mgr = noise_mgr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let delta = ControlPlaneEvent::SessionDelta {
            host_id: host_device_id.to_string(),
            session,
        };
        mgr.broadcast_event(FrameClass::Control, 300, &delta)
            .map_err(|e| e.to_string())?
    };

    for frame in frames {
        let text = serde_json::to_string(&frame).map_err(|e| e.to_string())?;
        ws_sink
            .send(Message::Text(text.into()))
            .await
            .map_err(|e| format!("send session_delta: {e}"))?;
    }
    Ok(())
}

pub(crate) fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub(crate) fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use waylode_protocol::crypto::{
        ed25519_public_from_secret, issue_device_certificate, issue_revocation_list,
        x25519_public_from_secret,
    };
    use waylode_protocol::wire::DeviceKind;

    #[test]
    fn open_from_mobile_rejects_mismatched_and_malformed_stream_id() {
        let now = now_unix_secs();
        let identity_seed = [0x11u8; 32];
        let identity_pub = ed25519_public_from_secret(&identity_seed);
        let mob_ed_pub = ed25519_public_from_secret(&[0x22u8; 32]);
        let mob_x_secret = [0x33u8; 32];
        let mob_x_pub = x25519_public_from_secret(&mob_x_secret);
        let host_x_secret = [0x44u8; 32];
        let host_x_pub = x25519_public_from_secret(&host_x_secret);

        let mob_cert = issue_device_certificate(
            &identity_seed,
            "mob-iphone-1",
            DeviceKind::Mobile,
            "iPhone",
            &mob_ed_pub,
            &mob_x_pub,
            None,
            now - 60,
            now + 3600,
        )
        .unwrap();
        let rev_list =
            issue_revocation_list(&identity_seed, 1, now - 60, now + 3600, vec![]).unwrap();
        let mut rev_cache = RevocationCache::new(identity_pub, Duration::from_secs(300));
        rev_cache.update(rev_list, now).unwrap();

        let mut host_mgr = HostNoiseManager::new("host-mac-1", 42);
        let expected_stream_id = host_mgr.stream_id();
        assert_eq!(expected_stream_id, "host-mac-1:42");

        let mut init_hs = NoiseHandshake::new_initiator_pinned(
            &mob_x_secret,
            &host_x_pub,
            &expected_stream_id,
            host_mgr.host_epoch(),
        )
        .unwrap();
        let msg1 = init_hs.write_message(&[]).unwrap();
        let msg2 = host_mgr
            .accept_mobile(&host_x_secret, &mob_cert, &rev_cache, &msg1, now)
            .unwrap();
        let _ = init_hs.read_message(&msg2).unwrap();
        let mut mob_session = init_hs.into_transport().unwrap();

        let event = ControlPlaneEvent::Ping { ts_ms: 1234 };
        let wire_ct = mob_session
            .encrypt(&serde_json::to_vec(&event).unwrap())
            .unwrap();
        let seq = mob_session.send_seq();
        let valid_frame = OuterFrame {
            v: GPTF_VERSION,
            frame_id: format!("{expected_stream_id}:{seq}"),
            stream_id: expected_stream_id.clone(),
            seq,
            from_device: "mob-iphone-1".into(),
            to_devices: vec!["host-mac-1".into()],
            ttl_sec: 60,
            class: FrameClass::Control,
            ciphertext_b64: base64::engine::general_purpose::STANDARD.encode(wire_ct),
        };

        for bad_stream_id in [
            "host-mac-1:41",
            "host-mac-1:43",
            "other-host:42",
            "malformed_no_colon",
            "host-mac-1:not_a_u64",
            "",
        ] {
            let mut bad_frame = valid_frame.clone();
            bad_frame.stream_id = bad_stream_id.to_string();
            let err = host_mgr
                .open_from_mobile(&bad_frame, &rev_cache)
                .expect_err("mismatched or malformed stream_id must fail closed");
            assert!(
                matches!(err, ProtocolError::BindingMismatch(_)),
                "expected BindingMismatch for stream_id={bad_stream_id:?}, got {err:?}"
            );
        }

        // Genuine frame still opens cleanly (rejected frames did not consume seq in replay window).
        assert_eq!(
            host_mgr.open_from_mobile(&valid_frame, &rev_cache).unwrap(),
            event
        );
    }
}
