//! Outbound-only zero-knowledge E2EE WebSocket relay tunnel (`wayloded --relay`).
//!
//! All Noise `IK` handshakes, 1024-bit sliding replay protection, `GPTF` v1
//! outer frames, Ed25519 WS request signing, and hardware P-256 approval &
//! steering verification delegate directly to the single audited
//! `waylode-protocol` crate (Opus R1/R2/R6, #20, #23, #31).

use crate::remote::config::{KeychainStatus, REMOTE_APPROVAL_STATE_FILE};
use crate::remote::pty_gate::{BoundedNonceSet, MAX_USED_NONCES};
use crate::remote::revocations::{
    RevocationCache, RevocationRefreshClient, TrustAnchorError, TrustAnchorProvider,
    DEFAULT_REVOCATION_REFRESH_INTERVAL,
};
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
    sign_relay_request, verify_approval_decision, verify_steering_confirm,
    EpochHandshakeReplayGuard, NoiseHandshake, RelayAuthHeaders, RevocationPolicy, TunnelSession,
    DEVICE_HEADER, NOISE_PARAMS, REPLAY_WINDOW_SIZE, SIGNATURE_HEADER, TIMESTAMP_HEADER,
};
pub use waylode_protocol::wire::{
    ApprovalChannel, ApprovalDecisionKind, ApprovalOutcome, ApprovalResolvedEvent, ApprovalTicket,
    CapabilitySet, ControlPlaneEvent, DeviceCertificate, FrameClass, OuterFrame, SessionSnapshot,
    SignedApprovalDecision, SignedSteeringConfirm, SubagentSummary, WakePushFrame, GPTF_VERSION,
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

/// Default interval for checking whether the cached revocation list has gone
/// stale inside the live tunnel loop (`30s`).
pub const DEFAULT_REVOCATION_STALENESS_TICK: Duration = Duration::from_secs(30);

/// Noise `IK` transport frame wire overhead: 8-byte big-endian sequence prefix + 16-byte Poly1305 tag.
const NOISE_WIRE_OVERHEAD_BYTES: usize = 24;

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

/// Persists `RemoteApprovalState::ReleasedToNative` fail-closed. If writing the
/// replacement state fails, attempts to remove any prior `remote-approval.state`
/// file so hold consumers observe a missing file (which fails closed as
/// `ReleasedToNative`) rather than a stale `Active` state.
fn release_remote_approval_state_fail_closed(state_dir: &Path, reason: &str) {
    if let Err(err) = write_remote_approval_state(
        state_dir,
        &RemoteApprovalState::ReleasedToNative {
            reason: reason.to_string(),
            updated_at_ms: now_unix_ms(),
        },
    ) {
        log::error!(
            target: "wayloded",
            "failed to persist ReleasedToNative ({reason}) in {}: {err}; removing stale state file to fail closed",
            state_dir.display()
        );
        let path = state_dir.join(REMOTE_APPROVAL_STATE_FILE);
        if let Err(rm_err) = std::fs::remove_file(&path) {
            if rm_err.kind() != std::io::ErrorKind::NotFound {
                log::error!(
                    target: "wayloded",
                    "failed to remove stale state file {}: {rm_err}",
                    path.display()
                );
            }
        }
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

    /// Returns whether `device_id` currently has an active Noise session.
    pub fn has_session(&self, device_id: &str) -> bool {
        self.sessions.contains_key(device_id)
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
        let max_wire = match class {
            FrameClass::Pty => MAX_PTY_FRAME_BYTES,
            FrameClass::Control | FrameClass::Approval => MAX_CONTROL_FRAME_BYTES,
        };
        let wire_len = plaintext.len().saturating_add(NOISE_WIRE_OVERHEAD_BYTES);
        if wire_len > max_wire {
            return Err(ProtocolError::TooLarge(format!(
                "encrypted frame {wire_len} bytes exceeds {max_wire}"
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

    /// Decrypts an inbound `GPTF` v1 [`OuterFrame`] from `frame.from_device`
    /// via `TunnelSession::decrypt` (1024-bit sliding replay window + Poly1305 AEAD).
    ///
    /// Fails closed with [`ProtocolError::Expired`] if `revocations` is stale at
    /// the current wall-clock time.
    pub fn open_from_mobile(
        &mut self,
        frame: &OuterFrame,
        revocations: &RevocationCache,
    ) -> Result<ControlPlaneEvent, ProtocolError> {
        self.open_from_mobile_at(frame, revocations, now_unix_secs())
    }

    /// Deterministic-time variant of [`Self::open_from_mobile`].
    pub fn open_from_mobile_at(
        &mut self,
        frame: &OuterFrame,
        revocations: &RevocationCache,
        now_secs: i64,
    ) -> Result<ControlPlaneEvent, ProtocolError> {
        if revocations.is_stale(now_secs) {
            return Err(ProtocolError::Expired(
                "revocation list missing or stale past TTL; failing closed".into(),
            ));
        }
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

/// Thread-safe snapshot provider backed by an in-memory ticket list.
#[derive(Debug, Default)]
pub struct StaticInboxSnapshotProvider {
    tickets: Mutex<Vec<ApprovalTicket>>,
}

impl StaticInboxSnapshotProvider {
    pub fn new(tickets: Vec<ApprovalTicket>) -> Self {
        Self {
            tickets: Mutex::new(tickets),
        }
    }

    pub fn set_tickets(&self, next: Vec<ApprovalTicket>) {
        if let Ok(mut guard) = self.tickets.lock() {
            *guard = next;
        }
    }
}

impl InboxSnapshotProvider for StaticInboxSnapshotProvider {
    fn open_approvals(&self) -> Vec<ApprovalTicket> {
        self.tickets.lock().map(|g| g.clone()).unwrap_or_default()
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
/// 1. Verifies Keychain is unlocked (non-blocking), refreshes the signed
///    revocation list via `GET /v1/identity/revocations`, evicts any newly
///    revoked mobile sessions, and verifies the revocation cache is fresh.
/// 2. Signs WS upgrade headers via `waylode_protocol::crypto::sign_relay_request`.
/// 3. Connects outbound-only via `tokio-tungstenite`.
/// 4. Writes `Active` to `remote-approval.state` and emits chunked `inbox_snapshot`
///    frames to all active paired Noise sessions (Opus R6).
/// 5. Processes inbound frames, periodic 5-minute revocation refreshes (calling
///    `HostNoiseManager::evict_revoked` after each verified update), periodic
///    staleness checks (failing closed with `ReleasedToNative` +
///    `TunnelSessionEnd::RevocationStale`), `cursor_gap`, and WS close `4003`.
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
    run_host_tunnel_once_with_intervals(
        params,
        trust,
        revocations,
        noise_mgr,
        snapshot_provider,
        inbound_tx,
        outbound_rx,
        shutdown,
        DEFAULT_REVOCATION_REFRESH_INTERVAL,
        DEFAULT_REVOCATION_STALENESS_TICK,
    )
    .await
}

async fn refresh_revocations_and_evict(
    client: &RevocationRefreshClient,
    host_device_id: &str,
    host_ed25519_seed: &[u8; 32],
    revocations: &Arc<Mutex<RevocationCache>>,
    noise_mgr: &Arc<Mutex<HostNoiseManager>>,
) -> Result<u64, String> {
    let list = client
        .fetch_signed_list(host_device_id, host_ed25519_seed, now_unix_ms())
        .await?;
    let now_secs = now_unix_secs();
    let (new_version, evicted) = {
        let mut rev = revocations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        rev.update(list, now_secs)
            .map_err(|e| format!("verify refreshed revocation list: {e}"))?;
        let mut mgr = noise_mgr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let evicted = mgr.evict_revoked(&rev);
        (rev.current_version(), evicted)
    };
    if !evicted.is_empty() {
        log::info!(
            target: "wayloded",
            "evicted {} revoked mobile session(s) at revocation list v{new_version}: {:?}",
            evicted.len(),
            evicted
        );
    }
    Ok(new_version)
}

/// Configurable-interval variant of [`run_host_tunnel_once`] used by production
/// (5-minute refresh, 30-second staleness tick) and deterministic integration tests.
#[allow(clippy::too_many_arguments)]
pub async fn run_host_tunnel_once_with_intervals(
    params: &HostTunnelParams,
    trust: &dyn TrustAnchorProvider,
    revocations: &Arc<Mutex<RevocationCache>>,
    noise_mgr: &Arc<Mutex<HostNoiseManager>>,
    snapshot_provider: &dyn InboxSnapshotProvider,
    inbound_tx: Option<&mpsc::Sender<(String, ControlPlaneEvent)>>,
    mut outbound_rx: Option<&mut mpsc::Receiver<RelayWireMessage>>,
    mut shutdown: watch::Receiver<bool>,
    revocation_refresh_interval: Duration,
    staleness_check_interval: Duration,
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

    let refresh_client = match RevocationRefreshClient::new(&params.relay_url) {
        Ok(client) => Some(client),
        Err(err) => {
            log::warn!(
                target: "wayloded",
                "failed to initialize revocation refresh client for {}: {err}",
                params.relay_url
            );
            None
        }
    };

    // Pre-connect revocation refresh: fetch latest signed list and evict revoked sessions
    // before evaluating staleness and opening the tunnel WebSocket.
    if let Some(client) = &refresh_client {
        if let Err(err) = refresh_revocations_and_evict(
            client,
            &params.host_device_id,
            &seed,
            revocations,
            noise_mgr,
        )
        .await
        {
            log::warn!(
                target: "wayloded",
                "pre-connect revocation refresh failed (falling back to cached TTL check): {err}"
            );
        }
    }

    let now_secs = now_unix_secs();
    let rev_version = {
        let guard = revocations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.should_bypass_remote_holds(now_secs) {
            drop(guard);
            release_remote_approval_state_fail_closed(&params.state_dir, "revocation_list_stale");
            return TunnelSessionEnd::RevocationStale;
        }
        guard.current_version()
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
    if let Err(err) = emit_inbox_snapshot(
        &mut ws_sink,
        &params.host_device_id,
        &mut snapshot_seq,
        noise_mgr,
        snapshot_provider,
    )
    .await
    {
        return TunnelSessionEnd::TransportError(err);
    }

    let mut refresh_ticker = tokio::time::interval_at(
        tokio::time::Instant::now() + revocation_refresh_interval,
        revocation_refresh_interval,
    );
    refresh_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let mut staleness_ticker = tokio::time::interval_at(
        tokio::time::Instant::now() + staleness_check_interval,
        staleness_check_interval,
    );
    staleness_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    struct AbortOnDrop<T>(Option<tokio::task::JoinHandle<T>>);
    impl<T> Drop for AbortOnDrop<T> {
        fn drop(&mut self) {
            if let Some(handle) = self.0.take() {
                handle.abort();
            }
        }
    }
    let mut in_flight_refresh: AbortOnDrop<
        Result<waylode_protocol::wire::SignedRevocationList, String>,
    > = AbortOnDrop(None);

    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    let _ = ws_sink.send(Message::Close(None)).await;
                    release_remote_approval_state_fail_closed(&params.state_dir, "daemon_shutdown");
                    return TunnelSessionEnd::Shutdown;
                }
            }
            _ = refresh_ticker.tick() => {
                if in_flight_refresh.0.is_none() {
                    if let Some(client) = refresh_client.clone() {
                        let host_id = params.host_device_id.clone();
                        let refresh_seed = seed.clone();
                        in_flight_refresh.0 = Some(tokio::spawn(async move {
                            client
                                .fetch_signed_list(&host_id, &refresh_seed, now_unix_ms())
                                .await
                        }));
                    } else {
                        let is_stale = revocations
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .is_stale(now_unix_secs());
                        if is_stale {
                            let _ = ws_sink.send(Message::Close(None)).await;
                            release_remote_approval_state_fail_closed(
                                &params.state_dir,
                                "revocation_list_stale",
                            );
                            return TunnelSessionEnd::RevocationStale;
                        }
                    }
                }
            }
            refresh_join = async {
                match in_flight_refresh.0.as_mut() {
                    Some(handle) => handle.await,
                    None => std::future::pending().await,
                }
            } => {
                in_flight_refresh.0 = None;
                match refresh_join {
                    Ok(Ok(signed_list)) => {
                        let now_s = now_unix_secs();
                        let update_result = {
                            let mut rev = revocations
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            match rev.update(signed_list, now_s) {
                                Ok(()) => {
                                    let evicted = noise_mgr
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                                        .evict_revoked(&rev);
                                    if !evicted.is_empty() {
                                        log::info!(
                                            target: "wayloded",
                                            "evicted {} revoked mobile session(s) after live revocation refresh",
                                            evicted.len()
                                        );
                                    }
                                    Ok(rev.current_version())
                                }
                                Err(err) => Err(format!("verify/apply revocation list: {err}")),
                            }
                        };
                        match update_result {
                            Ok(updated_version) => {
                                let _ = write_remote_approval_state(
                                    &params.state_dir,
                                    &RemoteApprovalState::Active {
                                        host_device: params.host_device_id.clone(),
                                        host_epoch,
                                        revocation_version: updated_version,
                                        updated_at_ms: now_unix_ms(),
                                    },
                                );
                            }
                            Err(err) => {
                                log::warn!(
                                    target: "wayloded",
                                    "periodic revocation refresh failed: {err}"
                                );
                            }
                        }
                    }
                    Ok(Err(err)) => {
                        log::warn!(
                            target: "wayloded",
                            "periodic revocation refresh failed: {err}"
                        );
                    }
                    Err(join_err) => {
                        log::warn!(
                            target: "wayloded",
                            "periodic revocation refresh task panicked/cancelled: {join_err}"
                        );
                    }
                }
                let is_stale = revocations
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .is_stale(now_unix_secs());
                if is_stale {
                    let _ = ws_sink.send(Message::Close(None)).await;
                    release_remote_approval_state_fail_closed(
                        &params.state_dir,
                        "revocation_list_stale",
                    );
                    return TunnelSessionEnd::RevocationStale;
                }
            }
            _ = staleness_ticker.tick() => {
                let is_stale = revocations
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .is_stale(now_unix_secs());
                if is_stale {
                    let _ = ws_sink.send(Message::Close(None)).await;
                    release_remote_approval_state_fail_closed(
                        &params.state_dir,
                        "revocation_list_stale",
                    );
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
                                    if let Err(err) = emit_inbox_snapshot(
                                        &mut ws_sink,
                                        &params.host_device_id,
                                        &mut snapshot_seq,
                                        noise_mgr,
                                        snapshot_provider,
                                    )
                                    .await
                                    {
                                        return TunnelSessionEnd::TransportError(err);
                                    }
                                }
                                RelayWireMessage::Frame(outer) => {
                                    let (opened, cache_stale) = {
                                        let rev = revocations
                                            .lock()
                                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                                        let mut mgr = noise_mgr
                                            .lock()
                                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                                        let now = now_unix_secs();
                                        let res = mgr.open_from_mobile_at(&outer, &rev, now);
                                        let stale = matches!(res, Err(ProtocolError::Expired(_)))
                                            && rev.is_stale(now);
                                        (res, stale)
                                    };
                                    if cache_stale {
                                        let _ = ws_sink.send(Message::Close(None)).await;
                                        release_remote_approval_state_fail_closed(
                                            &params.state_dir,
                                            "revocation_list_stale",
                                        );
                                        return TunnelSessionEnd::RevocationStale;
                                    }
                                    if let Ok(event) = opened {
                                        if matches!(event, ControlPlaneEvent::SnapshotResyncReq { .. }) {
                                            let _ = emit_inbox_snapshot(
                                                &mut ws_sink,
                                                &params.host_device_id,
                                                &mut snapshot_seq,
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

/// Partitions `sessions` and `open_approvals` into an initial
/// `ControlPlaneEvent::InboxSnapshot` followed by incremental `SessionDelta`
/// and `ApprovalCreated` events whenever the full snapshot would exceed
/// `MAX_CONTROL_FRAME_BYTES`.
///
/// Using a single leading `InboxSnapshot` ensures mobile clients clear stale
/// state once and accumulate overflow entries rather than erasing earlier
/// chunks on subsequent `InboxSnapshot` frames.
pub(crate) fn build_inbox_snapshot_chunks(
    host_device_id: &str,
    host_epoch: u64,
    seq: &mut u64,
    sessions: Vec<SessionSnapshot>,
    open_approvals: Vec<ApprovalTicket>,
    generated_at_ms: i64,
) -> Result<Vec<ControlPlaneEvent>, ProtocolError> {
    let max_plain = MAX_CONTROL_FRAME_BYTES.saturating_sub(NOISE_WIRE_OVERHEAD_BYTES);
    let event_fits = |ev: &ControlPlaneEvent| -> Result<bool, ProtocolError> {
        let bytes = serde_json::to_vec(ev).map_err(|e| ProtocolError::Json(e.to_string()))?;
        Ok(bytes.len() <= max_plain)
    };
    let snapshot_fits = |s: &[SessionSnapshot],
                         a: &[ApprovalTicket],
                         candidate_seq: u64|
     -> Result<bool, ProtocolError> {
        let candidate = ControlPlaneEvent::InboxSnapshot {
            host_id: host_device_id.to_string(),
            host_epoch,
            seq: candidate_seq,
            sessions: s.to_vec(),
            open_approvals: a.to_vec(),
            generated_at_ms,
        };
        event_fits(&candidate)
    };

    // Fast path: everything fits in a single snapshot frame.
    let first_seq = *seq + 1;
    if snapshot_fits(&sessions, &open_approvals, first_seq)? {
        *seq = first_seq;
        return Ok(vec![ControlPlaneEvent::InboxSnapshot {
            host_id: host_device_id.to_string(),
            host_epoch,
            seq: first_seq,
            sessions,
            open_approvals,
            generated_at_ms,
        }]);
    }

    let mut head_sessions: Vec<SessionSnapshot> = Vec::new();
    let mut overflow_sessions: Vec<SessionSnapshot> = Vec::new();
    let mut sessions_full = false;
    for session in sessions {
        if !sessions_full {
            head_sessions.push(session);
            if !snapshot_fits(&head_sessions, &[], first_seq)? {
                let overflow = head_sessions.pop().expect("just pushed");
                overflow_sessions.push(overflow);
                sessions_full = true;
            }
        } else {
            overflow_sessions.push(session);
        }
    }

    let mut head_approvals: Vec<ApprovalTicket> = Vec::new();
    let mut overflow_approvals: Vec<ApprovalTicket> = Vec::new();
    let mut approvals_full = false;
    for ticket in open_approvals {
        if !approvals_full {
            head_approvals.push(ticket);
            if !snapshot_fits(&head_sessions, &head_approvals, first_seq)? {
                let overflow = head_approvals.pop().expect("just pushed");
                overflow_approvals.push(overflow);
                approvals_full = true;
            }
        } else {
            overflow_approvals.push(ticket);
        }
    }

    *seq = first_seq;
    let mut events = vec![ControlPlaneEvent::InboxSnapshot {
        host_id: host_device_id.to_string(),
        host_epoch,
        seq: first_seq,
        sessions: head_sessions,
        open_approvals: head_approvals,
        generated_at_ms,
    }];

    for session in overflow_sessions {
        let delta = ControlPlaneEvent::SessionDelta {
            host_id: host_device_id.to_string(),
            session,
        };
        if !event_fits(&delta)? {
            return Err(ProtocolError::TooLarge(format!(
                "single SessionSnapshot exceeds MAX_CONTROL_FRAME_BYTES ({MAX_CONTROL_FRAME_BYTES})"
            )));
        }
        events.push(delta);
    }

    for ticket in overflow_approvals {
        let created = ControlPlaneEvent::ApprovalCreated { ticket };
        if !event_fits(&created)? {
            return Err(ProtocolError::TooLarge(format!(
                "single ApprovalTicket exceeds MAX_CONTROL_FRAME_BYTES ({MAX_CONTROL_FRAME_BYTES})"
            )));
        }
        events.push(created);
    }

    Ok(events)
}

async fn emit_inbox_snapshot<S, E>(
    ws_sink: &mut S,
    host_device_id: &str,
    seq: &mut u64,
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
        let chunks = build_inbox_snapshot_chunks(
            host_device_id,
            mgr.host_epoch(),
            seq,
            sessions,
            open_approvals,
            now_unix_ms(),
        )
        .map_err(|e| e.to_string())?;
        let mut all_frames = Vec::new();
        for snapshot in chunks {
            let chunk_frames = mgr
                .broadcast_event(FrameClass::Control, 300, &snapshot)
                .map_err(|e| e.to_string())?;
            all_frames.extend(chunk_frames);
        }
        all_frames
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
