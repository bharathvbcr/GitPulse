//! Outbound-only zero-knowledge E2EE WebSocket relay tunnel (`wayloded --relay`).
//!
//! All Noise `IK` handshakes, 1024-bit sliding replay protection, `GPTF` v1
//! outer frames, Ed25519 WS request signing, and hardware P-256 approval &
//! steering verification delegate directly to the single audited
//! `waylode-protocol` crate (Opus R1/R2/R6, #20, #23, #31).

use crate::alerts::approval_broker::ApprovalTicketSummary;
use crate::insights::spend::{
    SessionSpendRow, SpendBreakerConfig, SpendBreakerStatus, SpendSummary,
};
#[cfg(feature = "gui")]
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
use tokio::sync::{broadcast, mpsc, watch};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::Message;
pub use waylode_protocol::canonical::{
    derive_pairing_safety_code, derive_pairing_safety_code_b64, steering_text_sha256_hex,
};
pub use waylode_protocol::crypto::{
    seal_preview, sign_relay_request, verify_agent_lifecycle, verify_approval_decision,
    verify_session_stop, verify_steering_confirm, verify_workspace_tx_commit,
    EpochHandshakeReplayGuard, NoiseHandshake, RelayAuthHeaders, RevocationPolicy, TunnelSession,
    DEVICE_HEADER, NOISE_PARAMS, REPLAY_WINDOW_SIZE, SIGNATURE_HEADER, TIMESTAMP_HEADER,
};
pub use waylode_protocol::wire::{
    bound_inbox_snapshot_sessions, AgentLifecycleAction, AgentLifecycleReq, AgentLifecycleResp,
    AgentLifecycleStatus, ApprovalChannel, ApprovalDecisionKind, ApprovalOutcome,
    ApprovalResolvedEvent, ApprovalTicket, BlastRadiusSummary, CapabilitySet, ControlPlaneEvent,
    DeviceCertificate, DiffHunkFile, FrameClass, OuterFrame, SessionDiffReq, SessionDiffResp,
    SessionSnapshot, SessionSpendSnapshot, SessionStopAck, SessionStopMode, SessionStopOutcome,
    SessionStopReq, SignedAgentLifecycle, SignedApprovalDecision, SignedSessionStop,
    SignedSteeringConfirm, SignedWorkspaceTxCommit, SpendBreakerState, StopChannel,
    SubagentSummary, WakePushFrame, WakePushKind, WorkspaceFileSummary, WorkspaceInspectReq,
    WorkspaceInspectionPayload, WorkspacePlannedStep, WorkspaceRecipeKind, WorkspaceStepKind,
    WorkspaceStepReceipt, WorkspaceStepStatus, WorkspaceStreamAck, WorkspaceStreamChunk,
    WorkspaceStreamKind, WorkspaceSummary, WorkspaceTxOutcome, WorkspaceTxPlan, WorkspaceTxPlanReq,
    WorkspaceTxResult, GPTF_VERSION, MAX_CONTROL_FRAME_BYTES, MAX_PREVIEW_CT_BYTES,
    MAX_PTY_FRAME_BYTES, MAX_WORKSPACE_FRAME_BYTES,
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

/// Default interval between periodic SRL refresh & staleness checks inside an active host tunnel.
pub const DEFAULT_REVOCATION_REFRESH_INTERVAL: Duration = Duration::from_secs(60);

/// Wire overhead added by `TunnelSession::encrypt`: 8-byte big-endian sequence
/// prefix plus 16-byte Poly1305 AEAD tag.
const TUNNEL_WIRE_OVERHEAD_BYTES: usize = 8 + 16;

/// Maximum per-epoch cached msg1 digests in [`EpochHandshakeReplayGuard`].
const MSG1_REPLAY_GUARD_CAPACITY: usize = 256;

/// Inbound Noise `IK` handshake initiation sent by a paired mobile client on `/v1/tunnel/ws`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoiseIkInitFrame {
    pub v: u8,
    #[serde(rename = "type")]
    pub msg_type: String,
    pub stream_id: String,
    pub from_device: String,
    #[serde(default)]
    pub to_devices: Vec<String>,
    pub handshake_init_b64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate_b64: Option<String>,
}

/// Outbound Noise `IK` handshake response emitted by the desktop host after
/// `HostNoiseManager::accept_mobile` verifies the mobile certificate and revocations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoiseIkRespFrame {
    pub v: u8,
    #[serde(rename = "type")]
    pub msg_type: String,
    pub stream_id: String,
    pub from_device: String,
    #[serde(default)]
    pub to_devices: Vec<String>,
    pub handshake_resp_b64: String,
}

/// Wire message multiplexed on `/v1/tunnel/ws` text frames.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RelayWireMessage {
    /// Mobile-initiated Noise `IK` handshake frame (`{v: 1, type: "noise_ik_init", ...}`).
    NoiseIkInit(NoiseIkInitFrame),
    /// Host Noise `IK` handshake response (`{v: 1, type: "noise_ik_resp", ...}`).
    NoiseIkResp(NoiseIkRespFrame),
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
    /// Mavi threads are hosted only by the desktop app, so a headless build has none.
    #[cfg(feature = "gui")]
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
        #[cfg(feature = "gui")]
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
    // Temporary waivers (`insights::spend` breaker waivers) raise the effective daily
    // cap and exempt waived sessions; mirror that so mobile never shows a waived
    // session or day as tripped.
    let daily_cap_nano_usd = if breakers.enabled {
        usd_cap_to_nano_usd(
            breaker_status
                .effective_daily_cap_usd
                .or(breakers.daily_cap_usd),
        )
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
                || (!breaker_status.waived_sessions.contains(&r.session_id)
                    && session_cap_nano_usd.is_some_and(|cap| r.cost_nano_usd >= cap))
        });
    let daily_tripped = breakers.enabled
        && (breaker_status.daily_tripped
            || (!breaker_status.daily_waived
                && daily_cap_nano_usd.is_some_and(|cap| daily_cost_nano_usd >= cap)));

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

/// Compact E2EE lock-screen preview payload sealed into `WakePushFrame.preview_ct_b64` (Opus R8).
///
/// Security invariant: NEVER includes full command bodies or `canonical_input` arguments.
/// Only carries the repository label, tool name, and metadata needed for tap deep-linking
/// and lock-screen Deny signing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalWakePreview {
    pub ticket_id: String,
    pub host_id: String,
    pub input_sha256: String,
    pub expires_at: i64,
    pub title: String,
    pub subtitle: String,
    pub body: String,
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    let trimmed = input.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn repo_label_from_cwd(cwd: &str) -> String {
    Path::new(cwd)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.trim().is_empty())
        .map(|s| truncate_chars(s, 64))
        .unwrap_or_else(|| "workspace".to_string())
}

/// Builds a short JSON preview for an opened approval ticket without full command bodies (Opus R8).
pub fn build_approval_wake_preview(ticket: &ApprovalTicketSummary) -> ApprovalWakePreview {
    let repo_label = repo_label_from_cwd(&ticket.cwd);
    let tool_name = truncate_chars(&ticket.tool_name, 64);
    ApprovalWakePreview {
        ticket_id: ticket.ticket_id.clone(),
        host_id: ticket.host_id.clone(),
        input_sha256: ticket.input_sha256.clone(),
        expires_at: ticket.expires_at,
        title: format!("Approval: {tool_name}"),
        subtitle: repo_label.clone(),
        body: format!("{tool_name} in {repo_label} — tap to inspect full command"),
    }
}

/// Manages per-mobile-device `waylode_protocol::crypto::TunnelSession`s on the
/// host, tied to a single `host_epoch`, `EpochHandshakeReplayGuard`, and
/// mandatory [`RevocationCache`].
pub struct HostNoiseManager {
    host_device_id: String,
    host_epoch: u64,
    sessions: HashMap<String, TunnelSession>,
    peer_x25519_pubs: HashMap<String, [u8; 32]>,
    enrolled_certs: HashMap<String, DeviceCertificate>,
    msg1_guard: EpochHandshakeReplayGuard,
}

impl HostNoiseManager {
    pub fn new(host_device_id: impl Into<String>, host_epoch: u64) -> Self {
        Self {
            host_device_id: host_device_id.into(),
            host_epoch,
            sessions: HashMap::new(),
            peer_x25519_pubs: HashMap::new(),
            enrolled_certs: HashMap::new(),
            msg1_guard: EpochHandshakeReplayGuard::new(host_epoch, MSG1_REPLAY_GUARD_CAPACITY),
        }
    }

    /// Registers a paired mobile peer's static X25519 public key for sealed wake push previews.
    pub fn register_peer_x25519(&mut self, device_id: impl Into<String>, x25519_pub: [u8; 32]) {
        self.peer_x25519_pubs.insert(device_id.into(), x25519_pub);
    }

    /// Builds sealed `RelayWireMessage::WakePush` frames for every paired mobile peer (Opus R8).
    pub fn build_approval_wake_frames(
        &self,
        host_ed25519_seed: &[u8; 32],
        ticket: &ApprovalTicketSummary,
        stream_seq: u64,
    ) -> Vec<RelayWireMessage> {
        let preview = build_approval_wake_preview(ticket);
        let Ok(plaintext) = serde_json::to_vec(&preview) else {
            return Vec::new();
        };

        let mut peer_ids: Vec<&String> = self.peer_x25519_pubs.keys().collect();
        peer_ids.sort();

        let mut frames = Vec::with_capacity(peer_ids.len());
        for peer_id in peer_ids {
            let Some(peer_x25519_pub) = self.peer_x25519_pubs.get(peer_id) else {
                continue;
            };
            let preview_ct_b64 = match seal_preview(
                &self.host_device_id,
                host_ed25519_seed,
                peer_x25519_pub,
                &plaintext,
            ) {
                Ok(sealed) if sealed.len() <= MAX_PREVIEW_CT_BYTES => {
                    Some(base64::engine::general_purpose::STANDARD.encode(sealed))
                }
                _ => None,
            };
            frames.push(RelayWireMessage::WakePush(WakePushFrame {
                v: GPTF_VERSION,
                kind: WakePushKind::Approval,
                host_device: self.host_device_id.clone(),
                stream_seq,
                expires_at: ticket.expires_at,
                preview_ct_b64,
            }));
        }
        frames
    }

    pub fn host_device_id(&self) -> &str {
        &self.host_device_id
    }

    pub fn host_epoch(&self) -> u64 {
        self.host_epoch
    }

    pub fn enroll_device_cert(&mut self, cert: DeviceCertificate) {
        self.enrolled_certs.insert(cert.device_id.clone(), cert);
    }

    pub fn has_session(&self, device_id: &str) -> bool {
        self.sessions.contains_key(device_id)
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
        if let Ok(raw_pub) =
            base64::engine::general_purpose::STANDARD.decode(cert.x25519_pub_b64.trim())
        {
            if let Ok(pub_arr) = <[u8; 32]>::try_from(raw_pub.as_slice()) {
                self.peer_x25519_pubs
                    .insert(cert.device_id.clone(), pub_arr);
            }
        }
        self.sessions.insert(cert.device_id.clone(), session);
        Ok(msg2)
    }

    /// Handles an inbound `GPTF` v1 [`OuterFrame`] carrying a Noise `IK` `msg1`
    /// handshake (`class == Control`, `seq == 0`) for an enrolled mobile device
    /// that does not yet have an active session, returning the `msg2` `OuterFrame`.
    pub fn handle_handshake_frame(
        &mut self,
        frame: &OuterFrame,
        host_noise_static_x25519: &[u8; 32],
        revocations: &RevocationCache,
        now_secs: i64,
    ) -> Result<OuterFrame, ProtocolError> {
        if frame.v != GPTF_VERSION {
            return Err(ProtocolError::Malformed(format!(
                "unsupported GPTF version {}",
                frame.v
            )));
        }
        if frame.class != FrameClass::Control || frame.seq != 0 {
            return Err(ProtocolError::Malformed(
                "Noise IK handshake OuterFrame must have class=control and seq=0".to_string(),
            ));
        }
        if revocations.is_revoked(&frame.from_device) {
            self.sessions.remove(&frame.from_device);
            return Err(ProtocolError::Revoked(frame.from_device.clone()));
        }
        let expected_stream_id = self.stream_id();
        if frame.stream_id != expected_stream_id {
            return Err(ProtocolError::BindingMismatch(format!(
                "stream_id mismatch: expected {expected_stream_id}, got {}",
                frame.stream_id
            )));
        }
        if !frame.to_devices.is_empty()
            && !frame.to_devices.iter().any(|d| d == &self.host_device_id)
        {
            return Err(ProtocolError::BindingMismatch(format!(
                "handshake OuterFrame not addressed to host '{}'",
                self.host_device_id
            )));
        }
        let cert = self
            .enrolled_certs
            .get(&frame.from_device)
            .cloned()
            .ok_or_else(|| {
                ProtocolError::Noise(format!(
                    "no enrolled DeviceCertificate for '{}'",
                    frame.from_device
                ))
            })?;
        if cert.device_id != frame.from_device {
            return Err(ProtocolError::BindingMismatch(format!(
                "certificate device_id '{}' != frame from_device '{}'",
                cert.device_id, frame.from_device
            )));
        }
        let msg1 = base64::engine::general_purpose::STANDARD
            .decode(frame.ciphertext_b64.trim())
            .map_err(|e| ProtocolError::Malformed(format!("handshake ciphertext_b64: {e}")))?;
        if msg1.len() > MAX_CONTROL_FRAME_BYTES {
            return Err(ProtocolError::TooLarge(format!(
                "handshake msg1 size {} exceeds {MAX_CONTROL_FRAME_BYTES}",
                msg1.len()
            )));
        }
        let msg2 = self.accept_mobile(
            host_noise_static_x25519,
            &cert,
            revocations,
            &msg1,
            now_secs,
        )?;
        Ok(OuterFrame {
            v: GPTF_VERSION,
            frame_id: format!("{expected_stream_id}:hs2"),
            stream_id: expected_stream_id,
            seq: 0,
            from_device: self.host_device_id.clone(),
            to_devices: vec![frame.from_device.clone()],
            ttl_sec: 30,
            class: FrameClass::Control,
            ciphertext_b64: base64::engine::general_purpose::STANDARD.encode(&msg2),
        })
    }

    /// Drops any session whose device ID appears in `revocations`.
    pub fn evict_revoked(&mut self, revocations: &RevocationCache) -> Vec<String> {
        let revoked: Vec<String> = self
            .sessions
            .keys()
            .chain(self.peer_x25519_pubs.keys())
            .filter(|id| revocations.is_revoked(id))
            .cloned()
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect();
        for id in &revoked {
            self.sessions.remove(id);
            self.peer_x25519_pubs.remove(id);
        }
        revoked
    }

    /// Encrypts a [`ControlPlaneEvent`] into a `GPTF` v1 [`OuterFrame`] for a
    /// single active paired mobile session.
    pub fn seal_for_mobile(
        &mut self,
        peer_id: &str,
        class: FrameClass,
        ttl_sec: u32,
        event: &ControlPlaneEvent,
    ) -> Result<OuterFrame, ProtocolError> {
        let plaintext =
            serde_json::to_vec(event).map_err(|e| ProtocolError::Json(e.to_string()))?;
        let stream_id = self.stream_id();
        let session = self
            .sessions
            .get_mut(peer_id)
            .ok_or_else(|| ProtocolError::Noise(format!("no Noise session for '{peer_id}'")))?;
        let wire_ct = session.encrypt(&plaintext)?;
        let max_wire = match class {
            FrameClass::Pty => MAX_PTY_FRAME_BYTES,
            FrameClass::Control | FrameClass::Approval => MAX_CONTROL_FRAME_BYTES,
            FrameClass::Workspace => MAX_WORKSPACE_FRAME_BYTES,
        };
        if wire_ct.len() > max_wire {
            return Err(ProtocolError::TooLarge(format!(
                "encrypted frame {} bytes exceeds {max_wire}",
                wire_ct.len()
            )));
        }
        let seq = session.send_seq();
        Ok(OuterFrame {
            v: GPTF_VERSION,
            frame_id: format!("{stream_id}:{seq}"),
            stream_id,
            seq,
            from_device: self.host_device_id.clone(),
            to_devices: vec![peer_id.to_string()],
            ttl_sec,
            class,
            ciphertext_b64: base64::engine::general_purpose::STANDARD.encode(&wire_ct),
        })
    }

    /// Drops all active Noise sessions (used when failing closed on stale SRL).
    pub fn clear_sessions(&mut self) {
        self.sessions.clear();
    }

    /// Returns the number of active paired Noise sessions.
    pub fn session_count(&self) -> usize {
        self.sessions.len()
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
        let max_wire = match class {
            FrameClass::Pty => MAX_PTY_FRAME_BYTES,
            FrameClass::Control | FrameClass::Approval => MAX_CONTROL_FRAME_BYTES,
            FrameClass::Workspace => MAX_WORKSPACE_FRAME_BYTES,
        };
        let projected_wire_len = plaintext.len().saturating_add(TUNNEL_WIRE_OVERHEAD_BYTES);
        if projected_wire_len > max_wire {
            return Err(ProtocolError::TooLarge(format!(
                "encrypted frame {projected_wire_len} bytes exceeds {max_wire}"
            )));
        }
        let stream_id = self.stream_id();
        let mut frames = Vec::with_capacity(self.sessions.len());
        for (peer_id, session) in self.sessions.iter_mut() {
            let wire_ct = session.encrypt(&plaintext)?;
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

    /// Encrypts a sequence of [`WorkspaceStreamChunk`]s as [`FrameClass::Workspace`]
    /// outer frames for every active paired mobile session, enforcing per-frame
    /// `MAX_WORKSPACE_FRAME_BYTES` and replay-protected Noise transport sequences.
    pub fn broadcast_workspace_chunks(
        &mut self,
        ttl_sec: u32,
        chunks: &[WorkspaceStreamChunk],
    ) -> Result<Vec<OuterFrame>, ProtocolError> {
        let mut out = Vec::with_capacity(chunks.len() * self.sessions.len());
        for chunk in chunks {
            let event = ControlPlaneEvent::WorkspaceStreamChunk {
                chunk: chunk.clone(),
            };
            let frames = self.broadcast_event(FrameClass::Workspace, ttl_sec, &event)?;
            out.extend(frames);
        }
        Ok(out)
    }

    /// Decrypts an inbound `GPTF` v1 [`OuterFrame`] from `frame.from_device`
    /// via `TunnelSession::decrypt` (1024-bit sliding replay window + Poly1305 AEAD),
    /// failing closed if `revocations` is stale past `DEFAULT_REVOCATION_STALE_TTL`.
    pub fn open_from_mobile(
        &mut self,
        frame: &OuterFrame,
        revocations: &RevocationCache,
    ) -> Result<ControlPlaneEvent, ProtocolError> {
        self.open_from_mobile_at(frame, revocations, now_unix_secs())
    }

    /// Deterministic timestamp variant of [`Self::open_from_mobile`].
    pub fn open_from_mobile_at(
        &mut self,
        frame: &OuterFrame,
        revocations: &RevocationCache,
        now_secs: i64,
    ) -> Result<ControlPlaneEvent, ProtocolError> {
        if frame.v != GPTF_VERSION {
            return Err(ProtocolError::Malformed(format!(
                "unsupported GPTF version {}",
                frame.v
            )));
        }
        if revocations.is_stale(now_secs) {
            return Err(ProtocolError::Expired(
                "revocation list missing or stale past TTL; failing closed".into(),
            ));
        }
        if revocations.is_revoked(&frame.from_device) {
            self.sessions.remove(&frame.from_device);
            self.peer_x25519_pubs.remove(&frame.from_device);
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
            FrameClass::Workspace => MAX_WORKSPACE_FRAME_BYTES,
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

/// Default interval between outbound WebSocket `Ping` frames on the host tunnel.
pub const DEFAULT_HOST_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
/// Default maximum silence window without any inbound WebSocket frame or `Pong`
/// before closing a half-open host tunnel and releasing approvals to native prompts.
pub const DEFAULT_HOST_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Configuration for running an outbound host WSS tunnel connection.
pub struct HostTunnelParams {
    pub relay_url: String,
    pub host_device_id: String,
    pub state_dir: PathBuf,
    pub after_epoch: u64,
    pub after_seq: u64,
    /// Optional override for the outbound WebSocket `Ping` interval (defaults to
    /// [`DEFAULT_HOST_HEARTBEAT_INTERVAL`]).
    pub heartbeat_interval: Option<Duration>,
    /// Optional override for the inbound read / `Pong` deadline (defaults to
    /// [`DEFAULT_HOST_READ_TIMEOUT`]).
    pub read_timeout: Option<Duration>,
}

fn release_remote_approvals(state_dir: &Path, reason: impl Into<String>) {
    let _ = write_remote_approval_state(
        state_dir,
        &RemoteApprovalState::ReleasedToNative {
            reason: reason.into(),
            updated_at_ms: now_unix_ms(),
        },
    );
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
    outbound_rx: Option<&mut mpsc::Receiver<RelayWireMessage>>,
    shutdown: watch::Receiver<bool>,
) -> TunnelSessionEnd {
    run_host_tunnel_once_with_tickets(
        params,
        trust,
        revocations,
        noise_mgr,
        snapshot_provider,
        inbound_tx,
        outbound_rx,
        None,
        shutdown,
    )
    .await
}

/// Runs one outbound WSS connection to `gitpulse-relay` and emits sealed
/// `RelayWireMessage::WakePush` frames whenever `ApprovalBroker` opens a ticket
/// on `ticket_opened_rx`.
#[allow(clippy::too_many_arguments)]
pub async fn run_host_tunnel_once_with_tickets(
    params: &HostTunnelParams,
    trust: &dyn TrustAnchorProvider,
    revocations: &Arc<Mutex<RevocationCache>>,
    noise_mgr: &Arc<Mutex<HostNoiseManager>>,
    snapshot_provider: &dyn InboxSnapshotProvider,
    inbound_tx: Option<&mpsc::Sender<(String, ControlPlaneEvent)>>,
    outbound_rx: Option<&mut mpsc::Receiver<RelayWireMessage>>,
    ticket_opened_rx: Option<&mut broadcast::Receiver<ApprovalTicketSummary>>,
    shutdown: watch::Receiver<bool>,
) -> TunnelSessionEnd {
    run_host_tunnel_once_with_refresh_interval(
        params,
        trust,
        revocations,
        noise_mgr,
        snapshot_provider,
        inbound_tx,
        outbound_rx,
        ticket_opened_rx,
        shutdown,
        DEFAULT_REVOCATION_REFRESH_INTERVAL,
    )
    .await
}

/// Same as [`run_host_tunnel_once_with_tickets`] with an explicit periodic SRL
/// refresh/staleness interval (used by tests to exercise TTL expiry without
/// waiting 60 seconds).
#[allow(clippy::too_many_arguments)]
pub async fn run_host_tunnel_once_with_refresh_interval(
    params: &HostTunnelParams,
    trust: &dyn TrustAnchorProvider,
    revocations: &Arc<Mutex<RevocationCache>>,
    noise_mgr: &Arc<Mutex<HostNoiseManager>>,
    snapshot_provider: &dyn InboxSnapshotProvider,
    inbound_tx: Option<&mpsc::Sender<(String, ControlPlaneEvent)>>,
    mut outbound_rx: Option<&mut mpsc::Receiver<RelayWireMessage>>,
    mut ticket_opened_rx: Option<&mut broadcast::Receiver<ApprovalTicketSummary>>,
    mut shutdown: watch::Receiver<bool>,
    revocation_refresh_interval: Duration,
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

    if let Err(err) = crate::offline::ensure_online("connect to remote relay") {
        return TunnelSessionEnd::TransportError(err.message().to_string());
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
        release_remote_approvals(&params.state_dir, format!("ws_snapshot_send_error: {err}"));
        return TunnelSessionEnd::TransportError(err);
    }

    let heartbeat_interval = params
        .heartbeat_interval
        .unwrap_or(DEFAULT_HOST_HEARTBEAT_INTERVAL)
        .max(Duration::from_millis(1));
    let read_timeout = params
        .read_timeout
        .unwrap_or(DEFAULT_HOST_READ_TIMEOUT)
        .max(Duration::from_millis(1));

    let mut ping_interval = tokio::time::interval(heartbeat_interval);
    ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Consume the immediate tick so the first Ping fires after `heartbeat_interval`.
    ping_interval.tick().await;

    let read_deadline = tokio::time::sleep(read_timeout);
    tokio::pin!(read_deadline);

    // Periodic in-tunnel SRL refresh & staleness guard, using the single relay
    // HTTP client (`build_relay_http_client`, preconfigured rustls).
    let rev_http = relay_ws_to_http_base(&params.relay_url)
        .and_then(|base| build_relay_http_client(&base).map(|client| (base, client)));
    let mut rev_interval = tokio::time::interval_at(
        tokio::time::Instant::now() + revocation_refresh_interval,
        revocation_refresh_interval,
    );
    rev_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    let _ = ws_sink.send(Message::Close(None)).await;
                    release_remote_approvals(&params.state_dir, "daemon_shutdown");
                    return TunnelSessionEnd::Shutdown;
                }
            }
            _ = ping_interval.tick() => {
                if let Err(e) = ws_sink.send(Message::Ping(Vec::new().into())).await {
                    release_remote_approvals(&params.state_dir, format!("ws_ping_error: {e}"));
                    return TunnelSessionEnd::TransportError(format!("ws ping: {e}"));
                }
            }
            _ = &mut read_deadline => {
                let _ = ws_sink.send(Message::Close(None)).await;
                release_remote_approvals(&params.state_dir, "ws_heartbeat_timeout");
                return TunnelSessionEnd::TransportError("ws heartbeat timeout".into());
            }
            _ = rev_interval.tick() => {
                let fetched = match &rev_http {
                    Ok((http_base, http)) => {
                        fetch_signed_revocation_list(
                            http,
                            http_base,
                            &params.host_device_id,
                            &seed,
                        )
                        .await
                    }
                    Err(err) => Err(err.clone()),
                };
                match fetched {
                    Ok(list) => {
                        let now_s = now_unix_secs();
                        let mut rev = revocations
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if let Err(err) = rev.update(list, now_s) {
                            log::warn!(target: "wayloded", "periodic SRL update rejected: {err}");
                        } else {
                            let mut mgr = noise_mgr
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            let evicted = mgr.evict_revoked(&rev);
                            if !evicted.is_empty() {
                                log::info!(
                                    target: "wayloded",
                                    "evicted revoked Noise sessions: {evicted:?}"
                                );
                            }
                            // Keep `remote-approval.state` in step with the refreshed SRL version.
                            let next_version = rev.current_version();
                            let cur_epoch = mgr.host_epoch();
                            drop(mgr);
                            drop(rev);
                            let _ = write_remote_approval_state(
                                &params.state_dir,
                                &RemoteApprovalState::Active {
                                    host_device: params.host_device_id.clone(),
                                    host_epoch: cur_epoch,
                                    revocation_version: next_version,
                                    updated_at_ms: now_unix_ms(),
                                },
                            );
                        }
                    }
                    Err(err) => {
                        log::warn!(target: "wayloded", "periodic SRL refresh failed: {err}");
                    }
                }
                let is_stale = {
                    let rev = revocations
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    rev.should_bypass_remote_holds(now_unix_secs())
                };
                if is_stale {
                    noise_mgr
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clear_sessions();
                    let _ = ws_sink.send(Message::Close(None)).await;
                    release_remote_approvals(&params.state_dir, "revocation_list_stale");
                    return TunnelSessionEnd::RevocationStale;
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
                            release_remote_approvals(
                                &params.state_dir,
                                format!("ws_send_error: {e}"),
                            );
                            return TunnelSessionEnd::TransportError(format!("ws send: {e}"));
                        }
                    }
                }
            }
            maybe_ticket = async {
                match ticket_opened_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                match maybe_ticket {
                    Ok(ticket) => {
                        snapshot_seq = snapshot_seq.saturating_add(1);
                        let wake_frames = {
                            let mgr = noise_mgr
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            mgr.build_approval_wake_frames(&seed, &ticket, snapshot_seq)
                        };
                        for wake_msg in wake_frames {
                            if let Ok(json) = serde_json::to_string(&wake_msg) {
                                if let Err(e) = ws_sink.send(Message::Text(json.into())).await {
                                    return TunnelSessionEnd::TransportError(format!("ws send wake_push: {e}"));
                                }
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => {
                        ticket_opened_rx = None;
                    }
                }
            }
            maybe_in = ws_source.next() => {
                match maybe_in {
                    None => {
                        release_remote_approvals(&params.state_dir, "ws_stream_closed");
                        return TunnelSessionEnd::TransportError("ws stream closed".into());
                    }
                    Some(Err(e)) => {
                        release_remote_approvals(&params.state_dir, format!("ws_read_error: {e}"));
                        return TunnelSessionEnd::TransportError(format!("ws read: {e}"));
                    }
                    Some(Ok(msg)) => {
                        read_deadline
                            .as_mut()
                            .reset(tokio::time::Instant::now() + read_timeout);
                        match msg {
                            Message::Ping(payload) => {
                                if let Err(e) = ws_sink.send(Message::Pong(payload)).await {
                                    release_remote_approvals(
                                        &params.state_dir,
                                        format!("ws_pong_error: {e}"),
                                    );
                                    return TunnelSessionEnd::TransportError(format!("ws pong: {e}"));
                                }
                            }
                            Message::Pong(_) => {}
                            Message::Close(frame) => {
                                let (code, reason) = frame
                                    .map(|f| (u16::from(f.code), f.reason.to_string()))
                                    .unwrap_or((u16::from(CloseCode::Normal), String::new()));
                                if code == WS_CLOSE_REVOKED_OR_DOWNGRADED {
                                    release_remote_approvals(
                                        &params.state_dir,
                                        if reason.is_empty() {
                                            "relay_close_4003".to_string()
                                        } else {
                                            format!("relay_close_4003: {reason}")
                                        },
                                    );
                                    return TunnelSessionEnd::RevokedOrDowngraded(reason);
                                }
                                if code == WS_CLOSE_GOING_AWAY {
                                    release_remote_approvals(
                                        &params.state_dir,
                                        if reason.is_empty() {
                                            "relay_going_away".to_string()
                                        } else {
                                            format!("relay_going_away: {reason}")
                                        },
                                    );
                                    return TunnelSessionEnd::GoingAway(reason);
                                }
                                release_remote_approvals(
                                    &params.state_dir,
                                    format!("ws_closed_{code}: {reason}"),
                                );
                                return TunnelSessionEnd::TransportError(format!(
                                    "ws closed ({code}): {reason}"
                                ));
                            }
                            Message::Text(text) => {
                                if let Ok(wire) = serde_json::from_str::<RelayWireMessage>(&text) {
                                    match wire {
                                        RelayWireMessage::NoiseIkInit(init)
                                            if init.msg_type == "noise_ik_init" =>
                                        {
                                            if init.v != GPTF_VERSION {
                                                log::warn!(
                                                    target: "wayloded",
                                                    "rejecting noise_ik_init with unsupported version {}",
                                                    init.v
                                                );
                                                continue;
                                            }
                                            let expected_stream_id = noise_mgr
                                                .lock()
                                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                                .stream_id();
                                            if init.stream_id != expected_stream_id {
                                                log::warn!(
                                                    target: "wayloded",
                                                    "rejecting noise_ik_init stream_id mismatch: expected {expected_stream_id}, got {}",
                                                    init.stream_id
                                                );
                                                continue;
                                            }
                                            let Some(cert_b64) = init.certificate_b64.as_deref() else {
                                                log::warn!(
                                                    target: "wayloded",
                                                    "rejecting noise_ik_init from '{}' without DeviceCertificate v2",
                                                    init.from_device
                                                );
                                                continue;
                                            };
                                            let cert_bytes = match base64::engine::general_purpose::STANDARD
                                                .decode(cert_b64.trim())
                                            {
                                                Ok(b) => b,
                                                Err(e) => {
                                                    log::warn!(
                                                        target: "wayloded",
                                                        "rejecting noise_ik_init with invalid certificate_b64: {e}"
                                                    );
                                                    continue;
                                                }
                                            };
                                            let cert: DeviceCertificate =
                                                match serde_json::from_slice(&cert_bytes) {
                                                    Ok(c) => c,
                                                    Err(e) => {
                                                        log::warn!(
                                                            target: "wayloded",
                                                            "rejecting noise_ik_init with malformed DeviceCertificate JSON: {e}"
                                                        );
                                                        continue;
                                                    }
                                                };
                                            if cert.device_id != init.from_device {
                                                log::warn!(
                                                    target: "wayloded",
                                                    "rejecting noise_ik_init device_id mismatch: frame={}, cert={}",
                                                    init.from_device,
                                                    cert.device_id
                                                );
                                                continue;
                                            }
                                            let msg1 = match base64::engine::general_purpose::STANDARD
                                                .decode(init.handshake_init_b64.trim())
                                            {
                                                Ok(b) => b,
                                                Err(e) => {
                                                    log::warn!(
                                                        target: "wayloded",
                                                        "rejecting noise_ik_init with invalid handshake_init_b64: {e}"
                                                    );
                                                    continue;
                                                }
                                            };
                                            let host_x25519 = match trust.host_noise_static_x25519() {
                                                Ok(secret) => secret,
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
                                                Err(err) => {
                                                    log::warn!(
                                                        target: "wayloded",
                                                        "failed to read host Noise X25519 static key: {err}"
                                                    );
                                                    continue;
                                                }
                                            };
                                            let accepted = {
                                                let rev = revocations
                                                    .lock()
                                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                                let mut mgr = noise_mgr
                                                    .lock()
                                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                                mgr.accept_mobile(
                                                    &host_x25519,
                                                    &cert,
                                                    &rev,
                                                    &msg1,
                                                    now_unix_secs(),
                                                )
                                            };
                                            match accepted {
                                                Ok(msg2) => {
                                                    let resp = NoiseIkRespFrame {
                                                        v: GPTF_VERSION,
                                                        msg_type: "noise_ik_resp".into(),
                                                        stream_id: expected_stream_id,
                                                        from_device: params.host_device_id.clone(),
                                                        to_devices: vec![init.from_device],
                                                        handshake_resp_b64:
                                                            base64::engine::general_purpose::STANDARD
                                                                .encode(&msg2),
                                                    };
                                                    if let Ok(resp_json) = serde_json::to_string(&resp) {
                                                        if let Err(e) =
                                                            ws_sink.send(Message::Text(resp_json.into())).await
                                                        {
                                                            release_remote_approvals(
                                                                &params.state_dir,
                                                                format!("ws_noise_ik_resp_send_error: {e}"),
                                                            );
                                                            return TunnelSessionEnd::TransportError(
                                                                format!("send noise_ik_resp: {e}"),
                                                            );
                                                        }
                                                    }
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
                                                        release_remote_approvals(
                                                            &params.state_dir,
                                                            format!("ws_snapshot_send_error: {err}"),
                                                        );
                                                        return TunnelSessionEnd::TransportError(err);
                                                    }
                                                }
                                                Err(err) => {
                                                    log::warn!(
                                                        target: "wayloded",
                                                        "HostNoiseManager::accept_mobile rejected '{}': {err}",
                                                        cert.device_id
                                                    );
                                                }
                                            }
                                        }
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
                                                release_remote_approvals(
                                                    &params.state_dir,
                                                    format!("ws_snapshot_send_error: {err}"),
                                                );
                                                return TunnelSessionEnd::TransportError(err);
                                            }
                                        }
                                        RelayWireMessage::Frame(outer) => {
                                            // GPTF v1 OuterFrame-wrapped Noise IK msg1 (`class: control`,
                                            // `seq: 0`) from a device without a session yet. This is the
                                            // alternative to `noise_ik_init` for devices whose
                                            // DeviceCertificate was enrolled via `enroll_device_cert`.
                                            let needs_handshake = outer.class == FrameClass::Control
                                                && outer.seq == 0
                                                && !noise_mgr
                                                    .lock()
                                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                                    .has_session(&outer.from_device);
                                            if needs_handshake {
                                                let hs_reply = match trust.host_noise_static_x25519() {
                                                    Ok(host_x_secret) => {
                                                        let rev = revocations
                                                            .lock()
                                                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                                                        let mut mgr = noise_mgr
                                                            .lock()
                                                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                                                        mgr.handle_handshake_frame(
                                                            &outer,
                                                            &host_x_secret,
                                                            &rev,
                                                            now_unix_secs(),
                                                        )
                                                    }
                                                    Err(err) => Err(ProtocolError::Noise(err.to_string())),
                                                };
                                                match hs_reply {
                                                    Ok(hs2_frame) => {
                                                        if let Ok(text) = serde_json::to_string(&hs2_frame) {
                                                            if let Err(e) =
                                                                ws_sink.send(Message::Text(text.into())).await
                                                            {
                                                                release_remote_approvals(
                                                                    &params.state_dir,
                                                                    format!("ws_noise_hs2_send_error: {e}"),
                                                                );
                                                                return TunnelSessionEnd::TransportError(
                                                                    format!("send noise hs2: {e}"),
                                                                );
                                                            }
                                                        }
                                                    }
                                                    Err(err) => {
                                                        log::warn!(
                                                            target: "wayloded",
                                                            "rejecting OuterFrame Noise IK handshake from '{}': {err}",
                                                            outer.from_device
                                                        );
                                                    }
                                                }
                                                continue;
                                            }
                                            let (opened, stale_now) = {
                                                let rev = revocations
                                                    .lock()
                                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                                let mut mgr = noise_mgr
                                                    .lock()
                                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                                let res = mgr.open_from_mobile(&outer, &rev);
                                                let stale = rev.should_bypass_remote_holds(now_unix_secs());
                                                (res, stale)
                                            };
                                            if stale_now && matches!(opened, Err(ProtocolError::Expired(_))) {
                                                // Mid-session SRL staleness: fail closed, drop every
                                                // Noise session and release holds to native prompts.
                                                noise_mgr
                                                    .lock()
                                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                                    .clear_sessions();
                                                let _ = ws_sink.send(Message::Close(None)).await;
                                                release_remote_approvals(
                                                    &params.state_dir,
                                                    "revocation_list_stale",
                                                );
                                                return TunnelSessionEnd::RevocationStale;
                                            }
                                            if let Ok(event) = opened {
                                                if let ControlPlaneEvent::Ping { ts_ms } = &event {
                                                    let pong_frame = {
                                                        let mut mgr = noise_mgr
                                                            .lock()
                                                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                                                        mgr.seal_for_mobile(
                                                            &outer.from_device,
                                                            FrameClass::Control,
                                                            60,
                                                            &ControlPlaneEvent::Pong {
                                                                ts_ms: *ts_ms,
                                                            },
                                                        )
                                                    };
                                                    if let Ok(frame) = pong_frame {
                                                        if let Ok(json) = serde_json::to_string(&frame) {
                                                            if let Err(e) = ws_sink
                                                                .send(Message::Text(json.into()))
                                                                .await
                                                            {
                                                                release_remote_approvals(
                                                                    &params.state_dir,
                                                                    format!("ws_pong_event_error: {e}"),
                                                                );
                                                                return TunnelSessionEnd::TransportError(
                                                                    format!("ws pong event: {e}"),
                                                                );
                                                            }
                                                        }
                                                    }
                                                }
                                                if matches!(event, ControlPlaneEvent::SnapshotResyncReq { .. }) {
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
                                                        release_remote_approvals(
                                                            &params.state_dir,
                                                            format!("ws_snapshot_send_error: {err}"),
                                                        );
                                                        return TunnelSessionEnd::TransportError(err);
                                                    }
                                                }
                                                if let Some(tx) = inbound_tx {
                                                    let _ = tx.send((outer.from_device, event)).await;
                                                }
                                            }
                                        }
                                        RelayWireMessage::NoiseIkInit(_)
                                        | RelayWireMessage::NoiseIkResp(_)
                                        | RelayWireMessage::CursorGap(_)
                                        | RelayWireMessage::WakePush(_) => {}
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
    }
}

fn fits_control_frame(event: &ControlPlaneEvent) -> bool {
    serde_json::to_vec(event).is_ok_and(|bytes| {
        bytes.len().saturating_add(TUNNEL_WIRE_OVERHEAD_BYTES) <= MAX_CONTROL_FRAME_BYTES
    })
}

/// Constructs an [`ControlPlaneEvent::InboxSnapshot`] guaranteed to fit within
/// [`MAX_CONTROL_FRAME_BYTES`] after Noise framing overhead (`+24` bytes).
///
/// Open approval tickets are prioritized over session snapshots: if the full
/// snapshot exceeds `MAX_CONTROL_FRAME_BYTES`, `sessions` is trimmed first via
/// binary search, and `open_approvals` is trimmed only if needed.
pub(crate) fn build_bounded_inbox_snapshot(
    host_device_id: &str,
    host_epoch: u64,
    seq: u64,
    sessions: Vec<SessionSnapshot>,
    open_approvals: Vec<ApprovalTicket>,
    generated_at_ms: i64,
) -> ControlPlaneEvent {
    let make_snapshot =
        |sess: &[SessionSnapshot], appr: &[ApprovalTicket]| ControlPlaneEvent::InboxSnapshot {
            host_id: host_device_id.to_string(),
            host_epoch,
            seq,
            sessions: sess.to_vec(),
            open_approvals: appr.to_vec(),
            generated_at_ms,
        };

    let full = make_snapshot(&sessions, &open_approvals);
    if fits_control_frame(&full) {
        return full;
    }

    let total_sessions = sessions.len();
    let total_approvals = open_approvals.len();

    // First, find the largest prefix of `open_approvals` that fits with zero sessions.
    let kept_approvals = if fits_control_frame(&make_snapshot(&[], &open_approvals)) {
        total_approvals
    } else {
        let mut lo = 0usize;
        let mut hi = total_approvals;
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            if fits_control_frame(&make_snapshot(&[], &open_approvals[..mid])) {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        lo
    };

    // Next, if all approvals fit, pack as many `sessions` as fit alongside them.
    let kept_sessions = if kept_approvals == total_approvals && total_sessions > 0 {
        let mut lo = 0usize;
        let mut hi = total_sessions;
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            if fits_control_frame(&make_snapshot(&sessions[..mid], &open_approvals)) {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        lo
    } else {
        0
    };

    log::warn!(
        target: "wayloded",
        "bounded inbox_snapshot to fit MAX_CONTROL_FRAME_BYTES: kept {kept_approvals}/{total_approvals} approvals and {kept_sessions}/{total_sessions} sessions"
    );

    make_snapshot(
        &sessions[..kept_sessions],
        &open_approvals[..kept_approvals],
    )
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
    let mut sessions = snapshot_provider.sessions();
    bound_inbox_snapshot_sessions(&mut sessions);
    let frames = {
        let mut mgr = noise_mgr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let snapshot = build_bounded_inbox_snapshot(
            host_device_id,
            mgr.host_epoch(),
            seq,
            sessions,
            open_approvals,
            now_unix_ms(),
        );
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

/// Converts a relay WebSocket or HTTP URL into its normalized HTTP(S) origin
/// for signed REST endpoints (`/v1/identity/revocations`, `/v1/enrolments`, etc.).
pub fn relay_ws_to_http_base(relay_url: &str) -> Result<String, String> {
    let trimmed = relay_url.trim().trim_end_matches('/');
    let stripped = trimmed
        .strip_suffix("/v1/tunnel/ws")
        .unwrap_or(trimmed)
        .trim_end_matches('/');
    let converted = if let Some(rest) = stripped.strip_prefix("wss://") {
        format!("https://{rest}")
    } else if let Some(rest) = stripped.strip_prefix("ws://") {
        format!("http://{rest}")
    } else if stripped.starts_with("https://") || stripped.starts_with("http://") {
        stripped.to_string()
    } else {
        return Err(format!("unsupported relay URL scheme: {relay_url:?}"));
    };
    let parsed = url::Url::parse(&converted).map_err(|e| format!("invalid relay URL: {e}"))?;
    if parsed.scheme() == "http" {
        let host = parsed.host_str().unwrap_or_default();
        if !matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]") {
            return Err(format!(
                "refusing cleartext HTTP relay URL for non-loopback host {host:?}"
            ));
        }
    }
    Ok(converted)
}

/// Builds a fail-closed `reqwest::Client` using the relay's explicit `ring`-backed
/// rustls config. Enforces `https_only(true)` for all non-loopback URLs.
pub fn build_relay_http_client(http_base: &str) -> Result<reqwest::Client, String> {
    let parsed = url::Url::parse(http_base).map_err(|e| format!("invalid http_base: {e}"))?;
    let is_loopback = matches!(
        parsed.host_str().unwrap_or_default(),
        "127.0.0.1" | "localhost" | "::1" | "[::1]"
    );
    let tls = relay_tls_client_config()?;
    reqwest::Client::builder()
        .use_preconfigured_tls(rustls::ClientConfig::clone(&tls))
        .https_only(!is_loopback)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| format!("build relay http client: {e}"))
}

/// Pending mobile enrollment returned by `GET /v1/enrolments`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingEnrollment {
    pub device_id: String,
    pub x25519_public_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_pub_p256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing_token: Option<String>,
}

/// Signed `DeviceCertificate` v2 + payload submitted to `POST /v1/enrolments/{id}/approve`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnrollmentApprovalPayload {
    pub certificate_b64: String,
    pub payload_b64: String,
}

/// Policy hook invoked by the relay supervisor to decide whether a pending mobile
/// enrollment should be approved with a signed `DeviceCertificate` v2.
pub trait EnrollmentApprover: Send + Sync {
    fn approve_pending(&self, pending: &PendingEnrollment) -> Option<EnrollmentApprovalPayload>;
}

/// Default no-op enrollment approver when no interactive desktop approval is queued.
#[derive(Debug, Default)]
pub struct NoopEnrollmentApprover;

impl EnrollmentApprover for NoopEnrollmentApprover {
    fn approve_pending(&self, _pending: &PendingEnrollment) -> Option<EnrollmentApprovalPayload> {
        None
    }
}

/// Fetches the Account IdentityKey-signed [`waylode_protocol::wire::SignedRevocationList`]
/// via Ed25519-signed `GET /v1/identity/revocations`.
pub async fn fetch_signed_revocation_list(
    http: &reqwest::Client,
    http_base: &str,
    host_device_id: &str,
    host_ed25519_seed: &[u8; 32],
) -> Result<waylode_protocol::wire::SignedRevocationList, String> {
    let path = "/v1/identity/revocations";
    let headers = sign_relay_request(
        host_device_id,
        host_ed25519_seed,
        "GET",
        path,
        now_unix_ms(),
        &[],
    )
    .map_err(|e| format!("sign GET {path}: {e}"))?;

    let mut req = http.get(format!("{http_base}{path}"));
    for (name, value) in headers.pairs() {
        req = req.header(name, value);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("GET {path} failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("GET {path} returned HTTP {}", resp.status()));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("read GET {path} body: {e}"))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("parse SignedRevocationList: {e}"))
}

/// Lists pending mobile enrollments via Ed25519-signed `GET /v1/enrolments`.
pub async fn fetch_pending_enrollments(
    http: &reqwest::Client,
    http_base: &str,
    host_device_id: &str,
    host_ed25519_seed: &[u8; 32],
) -> Result<Vec<PendingEnrollment>, String> {
    let path = "/v1/enrolments";
    let headers = sign_relay_request(
        host_device_id,
        host_ed25519_seed,
        "GET",
        path,
        now_unix_ms(),
        &[],
    )
    .map_err(|e| format!("sign GET {path}: {e}"))?;

    let mut req = http.get(format!("{http_base}{path}"));
    for (name, value) in headers.pairs() {
        req = req.header(name, value);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("GET {path} failed: {e}"))?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(Vec::new());
    }
    if !resp.status().is_success() {
        return Err(format!("GET {path} returned HTTP {}", resp.status()));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("read GET {path} body: {e}"))?;
    if let Ok(list) = serde_json::from_slice::<Vec<PendingEnrollment>>(&bytes) {
        return Ok(list);
    }
    #[derive(Deserialize)]
    struct Wrapped {
        #[serde(default)]
        enrolments: Vec<PendingEnrollment>,
    }
    serde_json::from_slice::<Wrapped>(&bytes)
        .map(|w| w.enrolments)
        .map_err(|e| format!("parse GET {path}: {e}"))
}

/// Approves a pending mobile enrollment via Ed25519-signed `POST /v1/enrolments/{id}/approve`.
pub async fn approve_relay_enrollment(
    http: &reqwest::Client,
    http_base: &str,
    host_device_id: &str,
    host_ed25519_seed: &[u8; 32],
    target_device_id: &str,
    approval: &EnrollmentApprovalPayload,
) -> Result<(), String> {
    let path = format!("/v1/enrolments/{target_device_id}/approve");
    let body = serde_json::to_vec(&serde_json::json!({
        "certificate": approval.certificate_b64,
        "payload": approval.payload_b64,
    }))
    .map_err(|e| format!("serialize approve body: {e}"))?;

    let headers = sign_relay_request(
        host_device_id,
        host_ed25519_seed,
        "POST",
        &path,
        now_unix_ms(),
        &body,
    )
    .map_err(|e| format!("sign POST {path}: {e}"))?;

    let mut req = http
        .post(format!("{http_base}{path}"))
        .header("Content-Type", "application/json")
        .body(body);
    for (name, value) in headers.pairs() {
        req = req.header(name, value);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("POST {path} failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("POST {path} returned HTTP {}", resp.status()));
    }
    Ok(())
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

    #[test]
    fn approval_wake_frame_seals_short_preview_without_full_command_body() {
        use waylode_protocol::crypto::open_preview;

        let host_ed_seed = [0x55u8; 32];
        let host_ed_pub = ed25519_public_from_secret(&host_ed_seed);
        let mob_x_secret = [0x66u8; 32];
        let mob_x_pub = x25519_public_from_secret(&mob_x_secret);

        let mut host_mgr = HostNoiseManager::new("host-mac-1", 7);
        host_mgr.register_peer_x25519("mob-iphone-1", mob_x_pub);

        let sensitive_command_arg =
            "rm -rf /tmp/waylode-test-fixture --verbose --dry-run --target=staging";
        let ticket = ApprovalTicketSummary {
            ticket_id: "host-mac-1:tkt-42".into(),
            host_id: "host-mac-1".into(),
            session_id: "sess-1".into(),
            dedup_key: "dedup-1".into(),
            tool_name: "Bash".into(),
            tool_summary: sensitive_command_arg.into(),
            cwd: "/Users/dev/src/GitPulse".into(),
            input_sha256: "a".repeat(64),
            canonical_input: format!("{{\"command\":\"{sensitive_command_arg}\"}}"),
            waiter_count: 1,
            issued_at: 1_800_000_000,
            expires_at: 1_800_000_300,
            requester_sub: None,
        };

        let frames = host_mgr.build_approval_wake_frames(&host_ed_seed, &ticket, 11);
        assert_eq!(frames.len(), 1);
        let RelayWireMessage::WakePush(wake) = &frames[0] else {
            panic!("expected RelayWireMessage::WakePush");
        };
        assert_eq!(wake.v, GPTF_VERSION);
        assert_eq!(wake.kind, WakePushKind::Approval);
        assert_eq!(wake.host_device, "host-mac-1");
        assert_eq!(wake.stream_seq, 11);
        assert_eq!(wake.expires_at, ticket.expires_at);

        let ct_b64 = wake
            .preview_ct_b64
            .as_deref()
            .expect("wake frame must carry sealed preview_ct_b64");
        let ct_bytes = base64::engine::general_purpose::STANDARD
            .decode(ct_b64)
            .expect("valid base64 preview_ct");
        assert!(
            ct_bytes.len() <= MAX_PREVIEW_CT_BYTES,
            "sealed preview {} exceeds {} bytes",
            ct_bytes.len(),
            MAX_PREVIEW_CT_BYTES
        );

        let opened = open_preview(&ct_bytes, &mob_x_secret, &host_ed_pub, "host-mac-1")
            .expect("mobile device must open sealed preview with pinned host Ed25519 pubkey");
        let opened_str = String::from_utf8(opened.to_vec()).expect("utf8 preview json");
        assert!(
            !opened_str.contains("waylode-test-fixture") && !opened_str.contains("--dry-run"),
            "Opus R8 violation: preview plaintext must never include full command arguments"
        );

        let preview: ApprovalWakePreview =
            serde_json::from_str(&opened_str).expect("valid ApprovalWakePreview JSON");
        assert_eq!(preview.ticket_id, "host-mac-1:tkt-42");
        assert_eq!(preview.host_id, "host-mac-1");
        assert_eq!(preview.input_sha256, "a".repeat(64));
        assert_eq!(preview.subtitle, "GitPulse");
        assert!(preview.title.contains("Bash"));
        assert!(preview.body.contains("Bash"));
        assert!(preview.body.contains("GitPulse"));
    }
}
