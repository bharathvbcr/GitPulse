//! Outbound-only zero-knowledge E2EE WebSocket relay tunnel (`wayloded --relay`).
//!
//! All Noise `IK` handshakes, 1024-bit sliding replay protection, `GPTF` v1
//! outer frames, Ed25519 WS request signing, and hardware P-256 approval &
//! steering verification delegate directly to the single audited
//! `waylode-protocol` crate (Opus R1/R2/R6, #20, #23, #31).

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
    sign_relay_request, verify_approval_decision, verify_steering_confirm,
    EpochHandshakeReplayGuard, NoiseHandshake, RelayAuthHeaders, RevocationPolicy, TunnelSession,
    DEVICE_HEADER, MAX_TUNNEL_PLAINTEXT_BYTES, NOISE_PARAMS, REPLAY_WINDOW_SIZE, SIGNATURE_HEADER,
    TIMESTAMP_HEADER,
};
pub use waylode_protocol::wire::{
    ApprovalChannel, ApprovalDecisionKind, ApprovalOutcome, ApprovalResolvedEvent, ApprovalTicket,
    CapabilitySet, ControlPlaneEvent, DeviceCertificate, FrameClass, OuterFrame, SessionSnapshot,
    SignedApprovalDecision, SignedRevocationList, SignedSteeringConfirm, SubagentSummary,
    WakePushFrame, GPTF_VERSION, MAX_CONTROL_FRAME_BYTES, MAX_PTY_FRAME_BYTES,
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
    /// Relay-pushed signed revocation list (`{version, issued_at, expires_at, revoked_device_ids, identity_sig_b64}`).
    RevocationUpdate(SignedRevocationList),
    /// Metadata-free wake push (`{v: 1, kind, host_device, stream_seq, expires_at, preview_ct_b64?}`).
    WakePush(WakePushFrame),
    /// Zero-knowledge encrypted GPTF v1 outer frame (`{v: 1, frame_id, stream_id, ...}`).
    Frame(OuterFrame),
}

/// Wire framing overhead added by `TunnelSession::encrypt`:
/// 8-byte big-endian `seq` prefix + 16-byte ChaCha20-Poly1305 AEAD tag.
pub const TUNNEL_WIRE_OVERHEAD_BYTES: usize = 24;

/// Default periodic HTTP fallback interval for refreshing the revocation list.
const MAX_REVOCATION_REFRESH_INTERVAL: Duration = Duration::from_secs(60);
const MIN_REVOCATION_REFRESH_INTERVAL: Duration = Duration::from_millis(50);
const REVOCATION_HTTP_TIMEOUT: Duration = Duration::from_secs(10);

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
    ///
    /// Checks `plaintext.len() + 24 <= max_wire` BEFORE calling `session.encrypt`
    /// so an oversized control/PTY frame can never mutate `send_seq`.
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
        let max_plaintext = max_wire
            .saturating_sub(TUNNEL_WIRE_OVERHEAD_BYTES)
            .min(MAX_TUNNEL_PLAINTEXT_BYTES);
        if plaintext.len() > max_plaintext {
            return Err(ProtocolError::TooLarge(format!(
                "plaintext {} bytes exceeds max plaintext {} (wire limit {max_wire})",
                plaintext.len(),
                max_plaintext
            )));
        }
        let stream_id = self.stream_id();
        let mut frames = Vec::with_capacity(self.sessions.len());
        for (peer_id, session) in self.sessions.iter_mut() {
            let wire_ct = session.encrypt(&plaintext)?;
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

    /// Returns the number of active Noise sessions (useful for revocation eviction assertions).
    pub fn active_session_count(&self) -> usize {
        self.sessions.len()
    }

    /// Returns `true` if a Noise session is currently active for `device_id`.
    pub fn has_session(&self, device_id: &str) -> bool {
        self.sessions.contains_key(device_id)
    }

    /// Decrypts an inbound `GPTF` v1 [`OuterFrame`] from `frame.from_device`
    /// via `TunnelSession::decrypt` (1024-bit sliding replay window + Poly1305 AEAD),
    /// failing closed if `revocations` is stale at the current wall-clock time.
    pub fn open_from_mobile(
        &mut self,
        frame: &OuterFrame,
        revocations: &RevocationCache,
    ) -> Result<ControlPlaneEvent, ProtocolError> {
        self.open_from_mobile_at(frame, revocations, now_unix_secs())
    }

    /// Time-parameterized variant of [`Self::open_from_mobile`] that enforces
    /// `revocations.is_stale(now_secs)` before decrypting any mobile frame.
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
    {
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

    let (mut ws_sink, mut ws_source) = ws_stream.split();

    // Recheck revocation freshness and read the current version AFTER the
    // WebSocket upgrade completes so a list that expired during TLS/WS
    // handshake can never write `Active` or emit an initial snapshot.
    let (post_upgrade_stale, rev_version) = {
        let guard = revocations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            guard.should_bypass_remote_holds(now_unix_secs()),
            guard.current_version(),
        )
    };
    if post_upgrade_stale {
        release_and_close_ws(&params.state_dir, "revocation_list_stale", &mut ws_sink).await;
        return TunnelSessionEnd::RevocationStale;
    }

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

    let mut snapshot_seq: u64 = 0;

    // Periodic HTTP fallback refresh & staleness check timer so a silent relay
    // can never bypass `DEFAULT_REVOCATION_STALE_TTL`.
    let refresh_period = {
        let guard = revocations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let ttl = guard.stale_ttl();
        (ttl / 4).clamp(
            MIN_REVOCATION_REFRESH_INTERVAL,
            MAX_REVOCATION_REFRESH_INTERVAL,
        )
    };
    let http_client = match build_revocation_http_client(&params.relay_url) {
        Ok(client) => Some(client),
        Err(err) => {
            log::warn!(
                target: "wayloded",
                "revocation HTTP fallback client unavailable for {}: {err}",
                params.relay_url
            );
            None
        }
    };
    struct AbortOnDrop(Option<tokio::task::JoinHandle<()>>);
    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            if let Some(handle) = self.0.take() {
                handle.abort();
            }
        }
    }
    let (refresh_tx, mut refresh_rx) = mpsc::channel::<Result<SignedRevocationList, String>>(1);
    let mut refresh_task = AbortOnDrop(None);
    let mut revocation_tick = tokio::time::interval(refresh_period);
    revocation_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Freshness was just rechecked after the WS upgrade above; consume the
    // immediate initial tick so the first periodic poll runs after `refresh_period`.
    revocation_tick.tick().await;

    // Opus R6: Host is source of truth — emit full `inbox_snapshot` on every
    // connect/reconnect re-announcing all open approval tickets, bounded by the
    // remaining revocation freshness budget.
    snapshot_seq += 1;
    let init_budget = remaining_freshness_budget(revocations);
    if init_budget.is_zero() {
        release_and_close_ws(&params.state_dir, "revocation_list_stale", &mut ws_sink).await;
        return TunnelSessionEnd::RevocationStale;
    }
    match tokio::time::timeout(
        init_budget,
        emit_inbox_snapshot(
            &mut ws_sink,
            &params.host_device_id,
            snapshot_seq,
            noise_mgr,
            snapshot_provider,
        ),
    )
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(err)) => return TunnelSessionEnd::TransportError(err),
        Err(_) => {
            release_and_close_ws(&params.state_dir, "revocation_list_stale", &mut ws_sink).await;
            return TunnelSessionEnd::RevocationStale;
        }
    }

    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    if let Some(handle) = refresh_task.0.take() {
                        handle.abort();
                    }
                    release_and_close_ws(&params.state_dir, "daemon_shutdown", &mut ws_sink).await;
                    return TunnelSessionEnd::Shutdown;
                }
            }
            _ = revocation_tick.tick() => {
                if refresh_task.0.as_ref().is_some_and(|handle| handle.is_finished()) {
                    refresh_task.0 = None;
                }
                if refresh_task.0.is_none() {
                    if let Some(client) = &http_client {
                        let client = client.clone();
                        let relay_url = params.relay_url.clone();
                        let host_device_id = params.host_device_id.clone();
                        let seed_copy = seed.clone();
                        let tx = refresh_tx.clone();
                        refresh_task.0 = Some(tokio::spawn(async move {
                            let res = fetch_revocation_list_http(
                                &client,
                                &relay_url,
                                &host_device_id,
                                &seed_copy,
                            )
                            .await;
                            let _ = tx.send(res).await;
                        }));
                    }
                }
                let is_stale = {
                    let rev = revocations
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    rev.should_bypass_remote_holds(now_unix_secs())
                };
                if is_stale {
                    if let Some(handle) = refresh_task.0.take() {
                        handle.abort();
                    }
                    release_and_close_ws(&params.state_dir, "revocation_list_stale", &mut ws_sink).await;
                    return TunnelSessionEnd::RevocationStale;
                }
            }
            Some(refresh_res) = refresh_rx.recv() => {
                refresh_task.0 = None;
                match refresh_res {
                    Ok(list) => {
                        let now_secs = now_unix_secs();
                        let update_outcome = {
                            let mut rev = revocations
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            match rev.update(list, now_secs) {
                                Ok(()) => {
                                    let mut mgr = noise_mgr
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                    let _ = mgr.evict_revoked(&rev);
                                    Some((
                                        rev.is_revoked(&params.host_device_id),
                                        rev.current_version(),
                                        mgr.host_epoch(),
                                    ))
                                }
                                Err(err) => {
                                    log::warn!(
                                        target: "wayloded",
                                        "ignoring invalid HTTP fallback revocation list: {err}"
                                    );
                                    None
                                }
                            }
                        };
                        if let Some((host_revoked, version, epoch)) = update_outcome {
                            if host_revoked {
                                release_and_close_ws(&params.state_dir, "host_device_revoked", &mut ws_sink).await;
                                return TunnelSessionEnd::RevokedOrDowngraded(
                                    "host_device_revoked".into(),
                                );
                            }
                            let _ = write_remote_approval_state(
                                &params.state_dir,
                                &RemoteApprovalState::Active {
                                    host_device: params.host_device_id.clone(),
                                    host_epoch: epoch,
                                    revocation_version: version,
                                    updated_at_ms: now_unix_ms(),
                                },
                            );
                        }
                    }
                    Err(err) => {
                        log::warn!(
                            target: "wayloded",
                            "periodic HTTP revocation refresh failed: {err}"
                        );
                    }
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
                        let budget = remaining_freshness_budget(revocations);
                        if budget.is_zero() {
                            if let Some(handle) = refresh_task.0.take() {
                                handle.abort();
                            }
                            release_and_close_ws(&params.state_dir, "revocation_list_stale", &mut ws_sink).await;
                            return TunnelSessionEnd::RevocationStale;
                        }
                        match tokio::time::timeout(budget, ws_sink.send(Message::Text(json.into()))).await {
                            Ok(Ok(())) => {}
                            Ok(Err(e)) => return TunnelSessionEnd::TransportError(format!("ws send: {e}")),
                            Err(_) => {
                                if let Some(handle) = refresh_task.0.take() {
                                    handle.abort();
                                }
                                release_and_close_ws(&params.state_dir, "revocation_list_stale", &mut ws_sink).await;
                                return TunnelSessionEnd::RevocationStale;
                            }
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
                        let budget = remaining_freshness_budget(revocations);
                        if budget.is_zero() {
                            if let Some(handle) = refresh_task.0.take() {
                                handle.abort();
                            }
                            release_and_close_ws(&params.state_dir, "revocation_list_stale", &mut ws_sink).await;
                            return TunnelSessionEnd::RevocationStale;
                        }
                        match tokio::time::timeout(budget, ws_sink.send(Message::Pong(payload))).await {
                            Ok(Ok(())) => {}
                            Ok(Err(e)) => return TunnelSessionEnd::TransportError(format!("ws pong: {e}")),
                            Err(_) => {
                                if let Some(handle) = refresh_task.0.take() {
                                    handle.abort();
                                }
                                release_and_close_ws(&params.state_dir, "revocation_list_stale", &mut ws_sink).await;
                                return TunnelSessionEnd::RevocationStale;
                            }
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
                                RelayWireMessage::RevocationUpdate(list) => {
                                    let now_secs = now_unix_secs();
                                    let update_outcome = {
                                        let mut rev = revocations
                                            .lock()
                                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                                        match rev.update(list, now_secs) {
                                            Ok(()) => {
                                                let mut mgr = noise_mgr
                                                    .lock()
                                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                                let _ = mgr.evict_revoked(&rev);
                                                Some((
                                                    rev.is_revoked(&params.host_device_id),
                                                    rev.current_version(),
                                                    mgr.host_epoch(),
                                                ))
                                            }
                                            Err(err) => {
                                                log::warn!(
                                                    target: "wayloded",
                                                    "rejected relay-pushed RevocationUpdate: {err}"
                                                );
                                                None
                                            }
                                        }
                                    };
                                    if let Some((host_revoked, version, epoch)) = update_outcome {
                                        if host_revoked {
                                            if let Some(handle) = refresh_task.0.take() {
                                                handle.abort();
                                            }
                                            release_and_close_ws(&params.state_dir, "host_device_revoked", &mut ws_sink).await;
                                            return TunnelSessionEnd::RevokedOrDowngraded(
                                                "host_device_revoked".into(),
                                            );
                                        }
                                        let _ = write_remote_approval_state(
                                            &params.state_dir,
                                            &RemoteApprovalState::Active {
                                                host_device: params.host_device_id.clone(),
                                                host_epoch: epoch,
                                                revocation_version: version,
                                                updated_at_ms: now_unix_ms(),
                                            },
                                        );
                                    }
                                }
                                RelayWireMessage::CursorGap(event)
                                    if matches!(*event, ControlPlaneEvent::CursorGap { .. }) =>
                                {
                                    snapshot_seq += 1;
                                    let budget = remaining_freshness_budget(revocations);
                                    if budget.is_zero() {
                                        if let Some(handle) = refresh_task.0.take() {
                                            handle.abort();
                                        }
                                        release_and_close_ws(&params.state_dir, "revocation_list_stale", &mut ws_sink).await;
                                        return TunnelSessionEnd::RevocationStale;
                                    }
                                    match tokio::time::timeout(
                                        budget,
                                        emit_inbox_snapshot(
                                            &mut ws_sink,
                                            &params.host_device_id,
                                            snapshot_seq,
                                            noise_mgr,
                                            snapshot_provider,
                                        ),
                                    )
                                    .await
                                    {
                                        Ok(Ok(())) => {}
                                        Ok(Err(err)) => return TunnelSessionEnd::TransportError(err),
                                        Err(_) => {
                                            if let Some(handle) = refresh_task.0.take() {
                                                handle.abort();
                                            }
                                            release_and_close_ws(&params.state_dir, "revocation_list_stale", &mut ws_sink).await;
                                            return TunnelSessionEnd::RevocationStale;
                                        }
                                    }
                                }
                                RelayWireMessage::Frame(outer) => {
                                    let now_secs = now_unix_secs();
                                    let is_stale = {
                                        let rev = revocations
                                            .lock()
                                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                                        rev.is_stale(now_secs)
                                    };
                                    if is_stale {
                                        if let Some(handle) = refresh_task.0.take() {
                                            handle.abort();
                                        }
                                        release_and_close_ws(&params.state_dir, "revocation_list_stale", &mut ws_sink).await;
                                        return TunnelSessionEnd::RevocationStale;
                                    }
                                    let opened = {
                                        let rev = revocations
                                            .lock()
                                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                                        let mut mgr = noise_mgr
                                            .lock()
                                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                                        mgr.open_from_mobile_at(&outer, &rev, now_secs)
                                    };
                                    if let Ok(event) = opened {
                                        if matches!(event, ControlPlaneEvent::SnapshotResyncReq { .. }) {
                                            snapshot_seq += 1;
                                            let budget = remaining_freshness_budget(revocations);
                                            if budget.is_zero() {
                                                if let Some(handle) = refresh_task.0.take() {
                                                    handle.abort();
                                                }
                                                release_and_close_ws(&params.state_dir, "revocation_list_stale", &mut ws_sink).await;
                                                return TunnelSessionEnd::RevocationStale;
                                            }
                                            if tokio::time::timeout(
                                                budget,
                                                emit_inbox_snapshot(
                                                    &mut ws_sink,
                                                    &params.host_device_id,
                                                    snapshot_seq,
                                                    noise_mgr,
                                                    snapshot_provider,
                                                ),
                                            )
                                            .await
                                            .is_err()
                                            {
                                                if let Some(handle) = refresh_task.0.take() {
                                                    handle.abort();
                                                }
                                                release_and_close_ws(&params.state_dir, "revocation_list_stale", &mut ws_sink).await;
                                                return TunnelSessionEnd::RevocationStale;
                                            }
                                        }
                                        if let Some(tx) = inbound_tx {
                                            let budget = remaining_freshness_budget(revocations);
                                            if budget.is_zero()
                                                || tokio::time::timeout(
                                                    budget,
                                                    tx.send((outer.from_device, event)),
                                                )
                                                .await
                                                .is_err()
                                            {
                                                if let Some(handle) = refresh_task.0.take() {
                                                    handle.abort();
                                                }
                                                release_and_close_ws(&params.state_dir, "revocation_list_stale", &mut ws_sink).await;
                                                return TunnelSessionEnd::RevocationStale;
                                            }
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

const WS_CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

fn remaining_freshness_budget(revocations: &Arc<Mutex<RevocationCache>>) -> Duration {
    let rev = revocations
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    rev.time_until_stale(now_unix_secs())
}

async fn release_and_close_ws<S, E>(state_dir: &Path, reason: &str, ws_sink: &mut S)
where
    S: futures_util::Sink<Message, Error = E> + Unpin,
{
    // Persist ReleasedToNative BEFORE attempting a network Close frame so a
    // stalled or half-open relay socket can never block native approval handoff.
    let _ = write_remote_approval_state(
        state_dir,
        &RemoteApprovalState::ReleasedToNative {
            reason: reason.to_string(),
            updated_at_ms: now_unix_ms(),
        },
    );
    let _ = tokio::time::timeout(WS_CLOSE_TIMEOUT, ws_sink.send(Message::Close(None))).await;
}

fn is_loopback_host(host: Option<&str>) -> bool {
    matches!(
        host.map(|h| h.to_ascii_lowercase()).as_deref(),
        Some("127.0.0.1" | "localhost" | "::1" | "[::1]")
    )
}

pub(crate) fn relay_http_base_url(relay_ws_url: &str) -> Result<String, String> {
    let trimmed = relay_ws_url.trim().trim_end_matches('/');
    let parsed =
        url::Url::parse(trimmed).map_err(|e| format!("invalid relay url {relay_ws_url:?}: {e}"))?;
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| format!("relay url missing host: {relay_ws_url:?}"))?;
    let http_scheme = match parsed.scheme() {
        "wss" | "https" => "https",
        "ws" | "http" => {
            if !is_loopback_host(Some(host)) {
                return Err(format!(
                    "refusing insecure cleartext relay url for non-loopback host {host:?}"
                ));
            }
            "http"
        }
        scheme => {
            return Err(format!("unsupported relay url scheme: {scheme:?}"));
        }
    };
    let mut origin = format!("{http_scheme}://{host}");
    if let Some(port) = parsed.port() {
        origin.push_str(&format!(":{port}"));
    }
    Ok(origin)
}

fn build_revocation_http_client(relay_ws_url: &str) -> Result<reqwest::Client, String> {
    let tls = relay_tls_client_config()?;
    let base = relay_http_base_url(relay_ws_url)?;
    let https_only = base.starts_with("https://");
    reqwest::Client::builder()
        .use_preconfigured_tls(rustls::ClientConfig::clone(&tls))
        .https_only(https_only)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .timeout(REVOCATION_HTTP_TIMEOUT)
        .connect_timeout(REVOCATION_HTTP_TIMEOUT)
        .build()
        .map_err(|e| format!("build revocation http client: {e}"))
}

async fn fetch_revocation_list_http(
    client: &reqwest::Client,
    relay_ws_url: &str,
    host_device_id: &str,
    ed25519_seed: &[u8; 32],
) -> Result<SignedRevocationList, String> {
    let base = relay_http_base_url(relay_ws_url)?;
    let request_uri = "/v1/identity/revocations";
    let full_url = format!("{base}{request_uri}");
    let headers = sign_relay_request(
        host_device_id,
        ed25519_seed,
        "GET",
        request_uri,
        now_unix_ms(),
        &[],
    )
    .map_err(|e| format!("sign revocation refresh: {e}"))?;
    let mut req = client.get(&full_url);
    for (name, value) in headers.pairs() {
        req = req.header(name, value);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("fetch {request_uri}: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "fetch {request_uri} returned HTTP {}",
            resp.status()
        ));
    }
    let body = resp
        .bytes()
        .await
        .map_err(|e| format!("read {request_uri} body: {e}"))?;
    serde_json::from_slice(&body).map_err(|e| format!("parse SignedRevocationList: {e}"))
}

/// Splits an `InboxSnapshot` into one or more [`ControlPlaneEvent`] frames whose
/// serialized JSON fits strictly within `max_plaintext_bytes`.
///
/// When the complete snapshot already fits, emits a single `InboxSnapshot`.
/// Otherwise, packs as many sessions and open approvals as fit into the initial
/// `InboxSnapshot` (resetting client state cleanly) and emits the remaining items
/// as follow-up `SessionDelta` and `ApprovalCreated` events.
pub(crate) fn chunk_inbox_snapshot(
    host_id: &str,
    host_epoch: u64,
    seq: u64,
    sessions: Vec<SessionSnapshot>,
    open_approvals: Vec<ApprovalTicket>,
    generated_at_ms: i64,
    max_plaintext_bytes: usize,
) -> Result<Vec<ControlPlaneEvent>, String> {
    let full = ControlPlaneEvent::InboxSnapshot {
        host_id: host_id.to_string(),
        host_epoch,
        seq,
        sessions: sessions.clone(),
        open_approvals: open_approvals.clone(),
        generated_at_ms,
    };
    let full_len = serde_json::to_vec(&full).map_err(|e| e.to_string())?.len();
    if full_len <= max_plaintext_bytes {
        return Ok(vec![full]);
    }

    let mut initial_sessions = Vec::new();
    let mut overflow_sessions = Vec::new();
    let mut initial_approvals = Vec::new();
    let mut overflow_approvals = Vec::new();

    for session in sessions {
        initial_sessions.push(session);
        let candidate = ControlPlaneEvent::InboxSnapshot {
            host_id: host_id.to_string(),
            host_epoch,
            seq,
            sessions: initial_sessions.clone(),
            open_approvals: Vec::new(),
            generated_at_ms,
        };
        let len = serde_json::to_vec(&candidate)
            .map_err(|e| e.to_string())?
            .len();
        if len > max_plaintext_bytes {
            if let Some(popped) = initial_sessions.pop() {
                overflow_sessions.push(popped);
            }
        }
    }

    for ticket in open_approvals {
        initial_approvals.push(ticket);
        let candidate = ControlPlaneEvent::InboxSnapshot {
            host_id: host_id.to_string(),
            host_epoch,
            seq,
            sessions: initial_sessions.clone(),
            open_approvals: initial_approvals.clone(),
            generated_at_ms,
        };
        let len = serde_json::to_vec(&candidate)
            .map_err(|e| e.to_string())?
            .len();
        if len > max_plaintext_bytes {
            if let Some(popped) = initial_approvals.pop() {
                overflow_approvals.push(popped);
            }
        }
    }

    let mut events = Vec::with_capacity(1 + overflow_sessions.len() + overflow_approvals.len());
    events.push(ControlPlaneEvent::InboxSnapshot {
        host_id: host_id.to_string(),
        host_epoch,
        seq,
        sessions: initial_sessions,
        open_approvals: initial_approvals,
        generated_at_ms,
    });

    for session in overflow_sessions {
        let delta = ControlPlaneEvent::SessionDelta {
            host_id: host_id.to_string(),
            session,
        };
        let len = serde_json::to_vec(&delta).map_err(|e| e.to_string())?.len();
        if len <= max_plaintext_bytes {
            events.push(delta);
        } else {
            return Err(format!(
                "oversized SessionDelta ({len} bytes > {max_plaintext_bytes})"
            ));
        }
    }

    for ticket in overflow_approvals {
        let created = ControlPlaneEvent::ApprovalCreated { ticket };
        let len = serde_json::to_vec(&created)
            .map_err(|e| e.to_string())?
            .len();
        if len <= max_plaintext_bytes {
            events.push(created);
        } else {
            return Err(format!(
                "oversized ApprovalCreated ({len} bytes > {max_plaintext_bytes})"
            ));
        }
    }

    Ok(events)
}

pub(crate) async fn emit_inbox_snapshot<S, E>(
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
    let max_plaintext_bytes = MAX_CONTROL_FRAME_BYTES
        .saturating_sub(TUNNEL_WIRE_OVERHEAD_BYTES)
        .min(MAX_TUNNEL_PLAINTEXT_BYTES);
    let frames = {
        let mut mgr = noise_mgr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let events = chunk_inbox_snapshot(
            host_device_id,
            mgr.host_epoch(),
            seq,
            sessions,
            open_approvals,
            now_unix_ms(),
            max_plaintext_bytes,
        )?;
        let mut all_frames = Vec::new();
        for event in &events {
            let class = match event {
                ControlPlaneEvent::ApprovalCreated { .. } => FrameClass::Approval,
                _ => FrameClass::Control,
            };
            let batch = mgr
                .broadcast_event(class, 300, event)
                .map_err(|e| e.to_string())?;
            all_frames.extend(batch);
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
