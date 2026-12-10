//! Shared Rust tunnel supervisor for both desktop host (`wayloded`) and mobile
//! clients (via the `@waylode/crypto` UniFFI bridge).
//!
//! Provides a single audited implementation of:
//! - WebSocket heartbeat ping/pong watchdog (`HeartbeatWatchdog`)
//! - Handshake and read deadlines (`SupervisorConfig`)
//! - Bounded jittered exponential reconnect backoff (`ReconnectBackoff`, `250ms..15s`)
//! - Monotonic socket generation isolation (`SocketGeneration`)
//! - Epoch tracking and Noise `IK` re-handshake on `host_epoch` advance (`EpochTracker`)
//! - Fail-closed relay URL and `rustls` (`ring` + OS roots) TLS enforcement
//! - Mobile native transport owner (`MobileTransportSession`) running a dedicated
//!   single-threaded `tokio` runtime on a named background thread with clean shutdown.

use crate::crypto::{sign_relay_request, NoiseHandshake, RevocationPolicy, TunnelSession};
use crate::error::{ProtocolError, Result};
use crate::wire::{
    DeviceCertificate, FrameClass, OuterFrame, SignedRevocationList, GPTF_VERSION,
    MAX_CONTROL_FRAME_BYTES, MAX_PTY_FRAME_BYTES,
};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::Message;
use zeroize::Zeroizing;

/// WS close code sent by `gitpulse-relay` on device revocation or tier downgrade.
/// Receiving this code MUST terminate reconnects permanently.
pub const WS_CLOSE_REVOKED_OR_DOWNGRADED: u16 = 4003;

/// WS close code sent by `gitpulse-relay` on graceful server drain/restart.
pub const WS_CLOSE_GOING_AWAY: u16 = 1001;

/// Minimum reconnect backoff delay (`250ms`).
pub const RECONNECT_BACKOFF_MIN: Duration = Duration::from_millis(250);

/// Maximum reconnect backoff delay (`15s`).
pub const RECONNECT_BACKOFF_MAX: Duration = Duration::from_secs(15);

/// Default interval between outbound WebSocket `Ping` heartbeats (`15s`).
pub const DEFAULT_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);

/// Default maximum silence before treating a socket as half-open (`45s`).
pub const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(45);

/// Default deadline for TCP/TLS/WS upgrade + Noise `IK` handshake completion (`10s`).
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum number of outbound plaintext events buffered while connecting/handshaking.
const MAX_PENDING_OUTBOUND: usize = 256;

/// Shared timing and backoff configuration for both host and mobile tunnel supervisors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisorConfig {
    /// Interval between outbound WebSocket `Message::Ping` frames.
    pub heartbeat_interval: Duration,
    /// Maximum time without any inbound frame (`Pong`, `Ping`, `Text`, etc.) before
    /// declaring the connection dead / half-open.
    pub read_timeout: Duration,
    /// Maximum time allowed for WebSocket upgrade, revocation fetch, and Noise `IK`
    /// handshake completion.
    pub handshake_timeout: Duration,
    /// Minimum jittered reconnect delay.
    pub backoff_min: Duration,
    /// Maximum jittered reconnect delay.
    pub backoff_max: Duration,
}

impl Default for SupervisorConfig {
    fn default() -> Self {
        Self {
            heartbeat_interval: DEFAULT_HEARTBEAT_INTERVAL,
            read_timeout: DEFAULT_READ_TIMEOUT,
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            backoff_min: RECONNECT_BACKOFF_MIN,
            backoff_max: RECONNECT_BACKOFF_MAX,
        }
    }
}

/// Mandatory jittered exponential reconnect backoff (`250ms..15s` by default).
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
    /// Creates a backoff schedule with explicit minimum and maximum bounds.
    pub fn with_bounds(min: Duration, max: Duration) -> Self {
        let clamped_max = max.max(min);
        Self {
            attempt: 0,
            min,
            max: clamped_max,
        }
    }

    /// Resets the retry counter after a successful connection or lifecycle recycle.
    pub fn reset(&mut self) {
        self.attempt = 0;
    }

    /// Returns the next jittered delay strictly within `[min, max]`.
    pub fn next_delay(&mut self) -> Duration {
        let mut entropy = [0u8; 8];
        let rand_u64 = match getrandom::fill(&mut entropy) {
            Ok(()) => u64::from_le_bytes(entropy),
            Err(_) => {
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

/// Shared WebSocket heartbeat and read-deadline watchdog used by both host and mobile tunnels.
#[derive(Debug, Clone)]
pub struct HeartbeatWatchdog {
    heartbeat_interval: Duration,
    read_timeout: Duration,
    last_activity: Instant,
    last_ping_sent: Instant,
    unanswered_pings: u32,
}

impl HeartbeatWatchdog {
    /// Creates a new watchdog anchored at `now`.
    pub fn new(heartbeat_interval: Duration, read_timeout: Duration, now: Instant) -> Self {
        let safe_heartbeat = heartbeat_interval.max(Duration::from_millis(1));
        let safe_timeout = read_timeout.max(safe_heartbeat);
        Self {
            heartbeat_interval: safe_heartbeat,
            read_timeout: safe_timeout,
            last_activity: now,
            last_ping_sent: now,
            unanswered_pings: 0,
        }
    }

    /// Creates a watchdog from a [`SupervisorConfig`] anchored at `Instant::now()`.
    pub fn from_config(config: &SupervisorConfig) -> Self {
        Self::new(
            config.heartbeat_interval,
            config.read_timeout,
            Instant::now(),
        )
    }

    /// Records inbound peer activity (`Message::Pong`, `Message::Ping`, `Message::Text`, etc.).
    pub fn record_activity(&mut self, now: Instant) {
        self.last_activity = now;
        self.unanswered_pings = 0;
    }

    /// Records that an outbound WebSocket `Message::Ping` was transmitted at `now`.
    pub fn record_ping_sent(&mut self, now: Instant) {
        self.last_ping_sent = now;
        self.unanswered_pings = self.unanswered_pings.saturating_add(1);
    }

    /// Returns the next instant at which a `Message::Ping` should be transmitted.
    pub fn next_ping_deadline(&self) -> Instant {
        self.last_ping_sent + self.heartbeat_interval
    }

    /// Returns the instant at which the socket is considered timed out / half-open.
    pub fn next_timeout_deadline(&self) -> Instant {
        self.last_activity + self.read_timeout
    }

    /// Returns `true` when elapsed silence since `last_activity` has reached `read_timeout`.
    pub fn is_timed_out(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.last_activity) >= self.read_timeout
    }

    /// Number of consecutive pings sent without intervening inbound activity.
    pub fn unanswered_pings(&self) -> u32 {
        self.unanswered_pings
    }
}

/// Monotonic generation counter that isolates stale sockets from active connections.
#[derive(Debug, Default)]
pub struct SocketGeneration {
    current: AtomicU64,
}

impl SocketGeneration {
    /// Creates a new generation counter starting at `0`.
    pub const fn new() -> Self {
        Self {
            current: AtomicU64::new(0),
        }
    }

    /// Advances to a fresh generation and returns the newly minted generation ID.
    pub fn next(&self) -> u64 {
        self.current.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Returns the currently active generation ID.
    pub fn current(&self) -> u64 {
        self.current.load(Ordering::SeqCst)
    }

    /// Returns `true` iff `generation` is still the active generation.
    pub fn is_current(&self, generation: u64) -> bool {
        self.current.load(Ordering::SeqCst) == generation
    }
}

/// Tracks `(host_id, host_epoch)` and sequence cursor for Noise `IK` stream binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpochTracker {
    host_id: String,
    host_epoch: u64,
    last_seq: u64,
}

impl EpochTracker {
    /// Creates an epoch tracker for `host_id` at `(initial_epoch, initial_last_seq)`.
    pub fn new(host_id: impl Into<String>, initial_epoch: u64, initial_last_seq: u64) -> Self {
        Self {
            host_id: host_id.into(),
            host_epoch: initial_epoch,
            last_seq: initial_last_seq,
        }
    }

    /// Returns the paired host device ID.
    pub fn host_id(&self) -> &str {
        &self.host_id
    }

    /// Returns the currently active `host_epoch`.
    pub fn host_epoch(&self) -> u64 {
        self.host_epoch
    }

    /// Returns the highest observed sequence number in the current epoch.
    pub fn last_seq(&self) -> u64 {
        self.last_seq
    }

    /// Formats the canonical Noise `IK` / `GPTF` stream identifier (`"<host_id>:<host_epoch>"`).
    pub fn stream_id(&self) -> String {
        format!("{}:{}", self.host_id, self.host_epoch)
    }

    /// Updates `host_epoch` when a new epoch is observed.
    /// Returns `true` if the epoch changed (requiring Noise `IK` re-handshake and `last_seq = 0`).
    pub fn advance_epoch(&mut self, new_epoch: u64) -> bool {
        if new_epoch != self.host_epoch {
            self.host_epoch = new_epoch;
            self.last_seq = 0;
            true
        } else {
            false
        }
    }

    /// Records an observed sequence number for `epoch`.
    /// Resets `last_seq` to `seq` when `epoch > self.host_epoch`.
    pub fn record_seq(&mut self, epoch: u64, seq: u64) {
        if epoch > self.host_epoch {
            self.host_epoch = epoch;
            self.last_seq = seq;
        } else if epoch == self.host_epoch {
            self.last_seq = self.last_seq.max(seq);
        }
    }
}

/// Enforces fail-closed relay transport URL security:
/// - Non-loopback endpoints MUST use `https://` or `wss://`.
/// - Cleartext `http://` / `ws://` is permitted ONLY for strict loopback hosts
///   (`127.0.0.1`, `localhost`, `[::1]`).
/// - Embedded credentials (`user:pass@host`) are always rejected.
pub fn assert_secure_relay_url(raw_url: &str) -> Result<url::Url> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(ProtocolError::InvalidInput(
            "SECURITY VIOLATION: Relay URL must be non-empty".to_string(),
        ));
    }
    let parsed = url::Url::parse(trimmed).map_err(|e| {
        ProtocolError::InvalidInput(format!("SECURITY VIOLATION: Malformed relay URL: {e}"))
    })?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(ProtocolError::InvalidInput(
            "SECURITY VIOLATION: Relay URL must not contain embedded credentials".to_string(),
        ));
    }
    let scheme = parsed.scheme().to_ascii_lowercase();
    match scheme.as_str() {
        "https" | "wss" => Ok(parsed),
        "http" | "ws" => {
            let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
            if matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]" | "::1") {
                Ok(parsed)
            } else {
                Err(ProtocolError::InvalidInput(format!(
                    "SECURITY VIOLATION: Cleartext {scheme}:// relay URL is forbidden for non-loopback host '{host}'"
                )))
            }
        }
        other => Err(ProtocolError::InvalidInput(format!(
            "SECURITY VIOLATION: Unsupported relay URL scheme '{other}'"
        ))),
    }
}

/// Converts a validated relay URL into its HTTP/HTTPS base origin (without `/v1/tunnel/ws`).
pub fn to_http_base_url(ws_or_http_url: &str) -> Result<String> {
    let mut parsed = assert_secure_relay_url(ws_or_http_url)?;
    let next_scheme = match parsed.scheme() {
        "wss" | "https" => "https",
        "ws" | "http" => "http",
        other => {
            return Err(ProtocolError::InvalidInput(format!(
                "unsupported relay scheme '{other}'"
            )))
        }
    };
    let _ = parsed.set_scheme(next_scheme);
    parsed.set_query(None);
    parsed.set_fragment(None);
    let stripped = parsed
        .path()
        .trim_end_matches('/')
        .strip_suffix("/v1/tunnel/ws")
        .unwrap_or_else(|| parsed.path().trim_end_matches('/'))
        .to_string();
    parsed.set_path(&stripped);
    let out = parsed.to_string().trim_end_matches('/').to_string();
    assert_secure_relay_url(&out)?;
    Ok(out)
}

/// Converts a validated relay URL into its WS/WSS origin (without `/v1/tunnel/ws`).
pub fn to_ws_origin(ws_or_http_url: &str) -> Result<String> {
    let mut parsed = assert_secure_relay_url(ws_or_http_url)?;
    let next_scheme = match parsed.scheme() {
        "https" | "wss" => "wss",
        "http" | "ws" => "ws",
        other => {
            return Err(ProtocolError::InvalidInput(format!(
                "unsupported relay scheme '{other}'"
            )))
        }
    };
    let _ = parsed.set_scheme(next_scheme);
    parsed.set_query(None);
    parsed.set_fragment(None);
    let stripped = parsed
        .path()
        .trim_end_matches('/')
        .strip_suffix("/v1/tunnel/ws")
        .unwrap_or_else(|| parsed.path().trim_end_matches('/'))
        .to_string();
    parsed.set_path(&stripped);
    let out = parsed.to_string().trim_end_matches('/').to_string();
    assert_secure_relay_url(&out)?;
    Ok(out)
}

/// Builds the `rustls` client configuration using the explicit `ring` provider and
/// the OS native root certificate store (mobile-safe, zero OpenSSL).
pub fn relay_tls_client_config() -> std::result::Result<Arc<rustls::ClientConfig>, String> {
    let loaded = rustls_native_certs::load_native_certs();
    relay_tls_config_from_roots(loaded.certs, &format!("{:?}", loaded.errors))
}

/// Builds a `rustls::ClientConfig` from an explicit root certificate list, failing
/// closed if no usable trust anchors are present.
pub fn relay_tls_config_from_roots(
    certs: Vec<rustls::pki_types::CertificateDer<'static>>,
    load_errors: &str,
) -> std::result::Result<Arc<rustls::ClientConfig>, String> {
    let mut roots = rustls::RootCertStore::empty();
    let (added, _ignored) = roots.add_parsable_certificates(certs);
    if added == 0 {
        return Err(format!(
            "no usable root certificates in the OS trust store (errors: {load_errors})"
        ));
    }
    #[allow(deprecated)]
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| format!("protocol versions: {e}"))?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(Arc::new(config))
}

/// Connection lifecycle state emitted by [`MobileTransportSession`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportConnectionState {
    /// Transport is not connected to the relay.
    Disconnected,
    /// Opening TCP/TLS/WebSocket connection to the relay.
    Connecting,
    /// Fetching revocations and completing the Noise `IK` handshake.
    Handshaking,
    /// Noise `IK` tunnel established and ready for encrypted control-plane events.
    Connected,
    /// Relay terminated the session with close code `4003`; reconnects permanently stopped.
    Revoked,
}

impl TransportConnectionState {
    /// Canonical lowercase string representation matching TypeScript `ConnectionState`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disconnected => "disconnected",
            Self::Connecting => "connecting",
            Self::Handshaking => "handshaking",
            Self::Connected => "connected",
            Self::Revoked => "revoked",
        }
    }

    fn as_u8(self) -> u8 {
        match self {
            Self::Disconnected => 0,
            Self::Connecting => 1,
            Self::Handshaking => 2,
            Self::Connected => 3,
            Self::Revoked => 4,
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Connecting,
            2 => Self::Handshaking,
            3 => Self::Connected,
            4 => Self::Revoked,
            _ => Self::Disconnected,
        }
    }
}

/// Callback interface implemented by Swift/Kotlin UniFFI bridges (or Rust tests) to
/// receive decrypted control-plane JSON events and connection state transitions.
pub trait MobileTransportCallback: Send + Sync {
    /// Invoked whenever the native transport transitions between connection states.
    fn on_state_change(&self, state: TransportConnectionState);
    /// Invoked with each decrypted `ControlPlaneEvent` JSON string (or relay `cursor_gap` JSON).
    fn on_message(&self, decrypted_json: String);
    /// Invoked on non-fatal security or transport errors (e.g. rejected plaintext frame).
    fn on_error(&self, error_message: String);
    /// Invoked when a connection closes (including permanent close code `4003`).
    fn on_close(&self, code: u16, reason: String);
}

/// Configuration for opening a native Rust [`MobileTransportSession`].
pub struct MobileTransportConfig {
    /// Relay WebSocket or HTTPS base URL (validated fail-closed).
    pub relay_base_url: String,
    /// Local mobile device ID.
    pub device_id: String,
    /// Local mobile Ed25519 signing seed (zeroized on drop).
    pub ed25519_seed: Zeroizing<[u8; 32]>,
    /// Local mobile X25519 Noise static secret (zeroized on drop).
    pub local_x25519_secret: Zeroizing<[u8; 32]>,
    /// Keychain-pinned 32-byte Account `IdentityKey` Ed25519 public key.
    pub identity_pub_ed25519: [u8; 32],
    /// Paired desktop host device ID.
    pub host_id: String,
    /// Verified JSON-encoded `DeviceCertificate` v2 for the paired host.
    pub remote_cert_json: String,
    /// Optional JSON-encoded `DeviceCertificate` v2 for this mobile device.
    pub device_cert_json: Option<String>,
    /// Starting `host_epoch` (may be `0` on cold start).
    pub initial_host_epoch: u64,
    /// Starting `last_seq` for relay cursor replay.
    pub initial_last_seq: u64,
    /// Shared supervisor heartbeat, timeout, and backoff configuration.
    pub supervisor: SupervisorConfig,
}

enum TransportCommand {
    SendEvent(String),
    Recycle { reason: &'static str },
    UpdateHostEpoch(u64),
    Shutdown,
}

/// Native Rust owner of the mobile WebSocket carrier, `/v1/identity/revocations` fetch,
/// Noise `IK` handshake, heartbeat watchdog, and epoch-change re-handshake state machine.
///
/// Runs a single-threaded `tokio` runtime on a dedicated OS thread (`waylode-transport`)
/// and shuts down deterministically when [`MobileTransportSession::close`] is called or
/// the handle is dropped.
pub struct MobileTransportSession {
    cmd_tx: mpsc::UnboundedSender<TransportCommand>,
    shutdown_tx: watch::Sender<bool>,
    state: Arc<AtomicU8>,
    generation: Arc<SocketGeneration>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl MobileTransportSession {
    /// Starts a supervised native Rust mobile transport session.
    pub fn start(
        config: MobileTransportConfig,
        callback: Arc<dyn MobileTransportCallback>,
    ) -> Result<Self> {
        // Validate security invariants fail-closed before spawning any background thread.
        let http_base = to_http_base_url(&config.relay_base_url)?;
        let ws_origin = to_ws_origin(&config.relay_base_url)?;
        if config.device_id.trim().is_empty() || config.device_id == "mobile-pending" {
            return Err(ProtocolError::InvalidInput(
                "Fail-closed: Hardware device keys are not initialized".to_string(),
            ));
        }
        if config.host_id.trim().is_empty() {
            return Err(ProtocolError::InvalidInput(
                "Fail-closed: Paired host_id must be non-empty".to_string(),
            ));
        }
        let remote_cert: DeviceCertificate = serde_json::from_str(&config.remote_cert_json)
            .map_err(|e| ProtocolError::Json(format!("remote_cert_json: {e}")))?;

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let state = Arc::new(AtomicU8::new(
            TransportConnectionState::Disconnected.as_u8(),
        ));
        let generation = Arc::new(SocketGeneration::new());

        let state_bg = Arc::clone(&state);
        let gen_bg = Arc::clone(&generation);

        let worker = std::thread::Builder::new()
            .name("waylode-transport".to_string())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        callback.on_error(format!("failed to start tokio runtime: {e}"));
                        return;
                    }
                };
                rt.block_on(run_mobile_supervisor(
                    config,
                    remote_cert,
                    http_base,
                    ws_origin,
                    callback,
                    cmd_rx,
                    shutdown_rx,
                    state_bg,
                    gen_bg,
                ));
            })
            .map_err(|e| ProtocolError::InvalidInput(format!("spawn transport thread: {e}")))?;

        Ok(Self {
            cmd_tx,
            shutdown_tx,
            state,
            generation,
            worker: Mutex::new(Some(worker)),
        })
    }

    /// Queues a JSON-encoded control-plane event for Noise `IK` encryption and transmission.
    pub fn send_encrypted_event(&self, payload_json: &str) -> Result<()> {
        if self.connection_state() == TransportConnectionState::Revoked {
            return Err(ProtocolError::Revoked(
                "transport permanently revoked (close 4003)".to_string(),
            ));
        }
        self.cmd_tx
            .send(TransportCommand::SendEvent(payload_json.to_string()))
            .map_err(|_| ProtocolError::Noise("mobile transport session is closed".to_string()))
    }

    /// Notifies the native supervisor that the mobile app resumed to foreground.
    /// Immediately recycles any stale socket under a fresh generation and reconnects.
    pub fn notify_foreground(&self) -> Result<()> {
        if self.connection_state() == TransportConnectionState::Revoked {
            return Ok(());
        }
        self.cmd_tx
            .send(TransportCommand::Recycle {
                reason: "app_foreground",
            })
            .map_err(|_| ProtocolError::Noise("mobile transport session is closed".to_string()))
    }

    /// Notifies the native supervisor that mobile network connectivity changed.
    /// Immediately recycles any stale socket under a fresh generation and reconnects.
    pub fn notify_network_changed(&self) -> Result<()> {
        if self.connection_state() == TransportConnectionState::Revoked {
            return Ok(());
        }
        self.cmd_tx
            .send(TransportCommand::Recycle {
                reason: "network_changed",
            })
            .map_err(|_| ProtocolError::Noise("mobile transport session is closed".to_string()))
    }

    /// Explicitly informs the native supervisor of a new `host_epoch`, triggering a
    /// Noise `IK` re-handshake if the epoch changed.
    pub fn update_host_epoch(&self, new_epoch: u64) -> Result<()> {
        if self.connection_state() == TransportConnectionState::Revoked {
            return Ok(());
        }
        self.cmd_tx
            .send(TransportCommand::UpdateHostEpoch(new_epoch))
            .map_err(|_| ProtocolError::Noise("mobile transport session is closed".to_string()))
    }

    /// Returns the current connection state.
    pub fn connection_state(&self) -> TransportConnectionState {
        TransportConnectionState::from_u8(self.state.load(Ordering::SeqCst))
    }

    /// Returns the current socket generation counter.
    pub fn generation(&self) -> u64 {
        self.generation.current()
    }

    /// Gracefully closes the WebSocket, tears down the Noise session, and joins the
    /// background runtime thread.
    pub fn close(&self) {
        let _ = self.shutdown_tx.send(true);
        let _ = self.cmd_tx.send(TransportCommand::Shutdown);
        let handle = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(handle) = handle {
            if handle.thread().id() != std::thread::current().id() {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for MobileTransportSession {
    fn drop(&mut self) {
        self.close();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttemptOutcome {
    Shutdown,
    Revoked,
    RecycleImmediate,
    ReconnectBackoff,
}

#[allow(clippy::too_many_arguments)]
async fn run_mobile_supervisor(
    config: MobileTransportConfig,
    remote_cert: DeviceCertificate,
    http_base: String,
    ws_origin: String,
    callback: Arc<dyn MobileTransportCallback>,
    mut cmd_rx: mpsc::UnboundedReceiver<TransportCommand>,
    mut shutdown_rx: watch::Receiver<bool>,
    state: Arc<AtomicU8>,
    generation: Arc<SocketGeneration>,
) {
    let mut epoch_tracker = EpochTracker::new(
        config.host_id.clone(),
        config.initial_host_epoch,
        config.initial_last_seq,
    );
    let mut backoff =
        ReconnectBackoff::with_bounds(config.supervisor.backoff_min, config.supervisor.backoff_max);
    let mut pending_outbound: VecDeque<String> = VecDeque::new();
    let mut min_revocation_version: u64 = 0;

    let set_state = |next: TransportConnectionState| {
        let prev = state.swap(next.as_u8(), Ordering::SeqCst);
        if prev != next.as_u8() {
            callback.on_state_change(next);
        }
    };

    loop {
        if *shutdown_rx.borrow() {
            set_state(TransportConnectionState::Disconnected);
            return;
        }

        let current_gen = generation.next();
        let outcome = run_mobile_attempt(
            &config,
            &remote_cert,
            &http_base,
            &ws_origin,
            &callback,
            &mut cmd_rx,
            &mut shutdown_rx,
            &mut epoch_tracker,
            &mut pending_outbound,
            &mut min_revocation_version,
            &mut backoff,
            &set_state,
            &generation,
            current_gen,
        )
        .await;

        match outcome {
            AttemptOutcome::Shutdown => {
                set_state(TransportConnectionState::Disconnected);
                return;
            }
            AttemptOutcome::Revoked => {
                set_state(TransportConnectionState::Revoked);
                return;
            }
            AttemptOutcome::RecycleImmediate => {
                backoff.reset();
                continue;
            }
            AttemptOutcome::ReconnectBackoff => {
                set_state(TransportConnectionState::Disconnected);
                let delay = backoff.next_delay();
                let sleep = tokio::time::sleep(delay);
                tokio::pin!(sleep);
                loop {
                    tokio::select! {
                        _ = &mut sleep => break,
                        _ = shutdown_rx.changed() => {
                            if *shutdown_rx.borrow() {
                                return;
                            }
                        }
                        maybe_cmd = cmd_rx.recv() => {
                            match maybe_cmd {
                                None | Some(TransportCommand::Shutdown) => return,
                                Some(TransportCommand::Recycle { .. }) => {
                                    backoff.reset();
                                    break;
                                }
                                Some(TransportCommand::UpdateHostEpoch(ep)) => {
                                    epoch_tracker.advance_epoch(ep);
                                }
                                Some(TransportCommand::SendEvent(ev)) => {
                                    enqueue_outbound(&mut pending_outbound, ev);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_mobile_attempt(
    config: &MobileTransportConfig,
    remote_cert: &DeviceCertificate,
    http_base: &str,
    ws_origin: &str,
    callback: &Arc<dyn MobileTransportCallback>,
    cmd_rx: &mut mpsc::UnboundedReceiver<TransportCommand>,
    shutdown_rx: &mut watch::Receiver<bool>,
    epoch_tracker: &mut EpochTracker,
    pending_outbound: &mut VecDeque<String>,
    min_revocation_version: &mut u64,
    backoff: &mut ReconnectBackoff,
    set_state: &impl Fn(TransportConnectionState),
    generation: &Arc<SocketGeneration>,
    my_gen: u64,
) -> AttemptOutcome {
    set_state(TransportConnectionState::Connecting);

    let request_uri = format!(
        "/v1/tunnel/ws?role=client&after_epoch={}&after_seq={}",
        epoch_tracker.host_epoch(),
        epoch_tracker.last_seq()
    );
    let full_ws_url = format!("{ws_origin}{request_uri}");

    let auth_headers = match sign_relay_request(
        &config.device_id,
        &config.ed25519_seed,
        "GET",
        &request_uri,
        now_unix_ms(),
        &[],
    ) {
        Ok(h) => h,
        Err(e) => {
            callback.on_error(format!("relay_auth_sign_failed: {e}"));
            return AttemptOutcome::ReconnectBackoff;
        }
    };

    let mut req = match full_ws_url.as_str().into_client_request() {
        Ok(r) => r,
        Err(e) => {
            callback.on_error(format!("ws request build failed: {e}"));
            return AttemptOutcome::ReconnectBackoff;
        }
    };
    let hmap = req.headers_mut();
    for (name, value) in auth_headers.pairs() {
        if let (Ok(hname), Ok(hval)) = (
            http::header::HeaderName::from_bytes(name.as_bytes()),
            value.parse(),
        ) {
            hmap.insert(hname, hval);
        }
    }

    let connector = if full_ws_url.starts_with("wss://") {
        match relay_tls_client_config() {
            Ok(cfg) => Some(tokio_tungstenite::Connector::Rustls(cfg)),
            Err(e) => {
                callback.on_error(format!("relay tls config failed: {e}"));
                return AttemptOutcome::ReconnectBackoff;
            }
        }
    } else {
        None
    };

    let connect_fut = tokio_tungstenite::connect_async_tls_with_config(req, None, false, connector);
    let ws_stream = tokio::select! {
        res = tokio::time::timeout(config.supervisor.handshake_timeout, connect_fut) => {
            match res {
                Ok(Ok((stream, _resp))) => stream,
                Ok(Err(e)) => {
                    callback.on_error(format!("ws connect failed: {e}"));
                    return AttemptOutcome::ReconnectBackoff;
                }
                Err(_) => {
                    callback.on_error("ws connect handshake_timeout".to_string());
                    return AttemptOutcome::ReconnectBackoff;
                }
            }
        }
        _ = shutdown_rx.changed() => {
            if *shutdown_rx.borrow() {
                return AttemptOutcome::Shutdown;
            }
            return AttemptOutcome::ReconnectBackoff;
        }
        maybe_cmd = cmd_rx.recv() => {
            return handle_early_cmd(maybe_cmd, epoch_tracker, pending_outbound);
        }
    };

    if !generation.is_current(my_gen) {
        return AttemptOutcome::RecycleImmediate;
    }

    let (mut ws_sink, mut ws_source) = ws_stream.split();
    let mut watchdog = HeartbeatWatchdog::from_config(&config.supervisor);
    let mut out_seq: u64 = 0;

    // Fetch revocations and start initial Noise IK handshake.
    set_state(TransportConnectionState::Handshaking);
    let mut pending_hs: Option<NoiseHandshake> = match start_noise_ik_handshake(
        config,
        remote_cert,
        http_base,
        epoch_tracker,
        min_revocation_version,
        &mut ws_sink,
    )
    .await
    {
        Ok(hs) => Some(hs),
        Err(e) => {
            callback.on_error(format!("noise_ik_handshake_failed: {e}"));
            let _ = ws_sink.send(Message::Close(None)).await;
            return AttemptOutcome::ReconnectBackoff;
        }
    };

    let mut handshake_deadline = Some(Instant::now() + config.supervisor.handshake_timeout);
    let mut tunnel_session: Option<TunnelSession> = None;

    loop {
        if !generation.is_current(my_gen) {
            let _ = ws_sink.send(Message::Close(None)).await;
            return AttemptOutcome::RecycleImmediate;
        }

        let ping_sleep = tokio::time::sleep_until(tokio::time::Instant::from_std(
            watchdog.next_ping_deadline(),
        ));
        let read_timeout_sleep = tokio::time::sleep_until(tokio::time::Instant::from_std(
            watchdog.next_timeout_deadline(),
        ));
        let hs_deadline_fut = async {
            match handshake_deadline {
                Some(dl) => tokio::time::sleep_until(tokio::time::Instant::from_std(dl)).await,
                None => std::future::pending::<()>().await,
            }
        };

        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    let _ = ws_sink.send(Message::Close(None)).await;
                    return AttemptOutcome::Shutdown;
                }
            }
            _ = hs_deadline_fut => {
                callback.on_error("noise_ik_handshake_timeout".to_string());
                let _ = ws_sink.send(Message::Close(None)).await;
                callback.on_close(1011, "noise_ik_handshake_timeout".to_string());
                return AttemptOutcome::ReconnectBackoff;
            }
            _ = ping_sleep => {
                watchdog.record_ping_sent(Instant::now());
                if let Err(e) = ws_sink.send(Message::Ping(Vec::new().into())).await {
                    callback.on_error(format!("ws ping failed: {e}"));
                    callback.on_close(1006, "ws_ping_failed".to_string());
                    return AttemptOutcome::ReconnectBackoff;
                }
            }
            _ = read_timeout_sleep => {
                if watchdog.is_timed_out(Instant::now()) {
                    callback.on_error("heartbeat_timeout".to_string());
                    let _ = ws_sink.send(Message::Close(None)).await;
                    callback.on_close(1006, "heartbeat_timeout".to_string());
                    return AttemptOutcome::ReconnectBackoff;
                }
            }
            maybe_cmd = cmd_rx.recv() => {
                match maybe_cmd {
                    None | Some(TransportCommand::Shutdown) => {
                        let _ = ws_sink.send(Message::Close(None)).await;
                        return AttemptOutcome::Shutdown;
                    }
                    Some(TransportCommand::Recycle { reason }) => {
                        let _ = ws_sink.send(Message::Close(None)).await;
                        callback.on_close(1000, reason.to_string());
                        return AttemptOutcome::RecycleImmediate;
                    }
                    Some(TransportCommand::UpdateHostEpoch(new_epoch)) => {
                        if epoch_tracker.advance_epoch(new_epoch) {
                            tunnel_session = None;
                            out_seq = 0;
                            set_state(TransportConnectionState::Handshaking);
                            match start_noise_ik_handshake(
                                config,
                                remote_cert,
                                http_base,
                                epoch_tracker,
                                min_revocation_version,
                                &mut ws_sink,
                            )
                            .await
                            {
                                Ok(hs) => {
                                    pending_hs = Some(hs);
                                    handshake_deadline =
                                        Some(Instant::now() + config.supervisor.handshake_timeout);
                                }
                                Err(e) => {
                                    callback.on_error(format!("epoch_rehandshake_failed: {e}"));
                                    let _ = ws_sink.send(Message::Close(None)).await;
                                    return AttemptOutcome::ReconnectBackoff;
                                }
                            }
                        }
                    }
                    Some(TransportCommand::SendEvent(payload_json)) => {
                        enqueue_outbound(pending_outbound, payload_json);
                        if let Some(session) = tunnel_session.as_mut() {
                            if let Err(e) = flush_outbound(
                                &config.device_id,
                                epoch_tracker,
                                session,
                                &mut out_seq,
                                pending_outbound,
                                &mut ws_sink,
                            )
                            .await
                            {
                                callback.on_error(format!("ws send failed: {e}"));
                                let _ = ws_sink.send(Message::Close(None)).await;
                                return AttemptOutcome::ReconnectBackoff;
                            }
                        }
                    }
                }
            }
            maybe_msg = ws_source.next() => {
                match maybe_msg {
                    None => {
                        callback.on_close(1006, "ws_stream_closed".to_string());
                        return AttemptOutcome::ReconnectBackoff;
                    }
                    Some(Err(e)) => {
                        callback.on_error(format!("ws read error: {e}"));
                        callback.on_close(1006, format!("ws_read_error: {e}"));
                        return AttemptOutcome::ReconnectBackoff;
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        watchdog.record_activity(Instant::now());
                        if let Err(e) = ws_sink.send(Message::Pong(payload)).await {
                            callback.on_error(format!("ws pong error: {e}"));
                            return AttemptOutcome::ReconnectBackoff;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {
                        watchdog.record_activity(Instant::now());
                    }
                    Some(Ok(Message::Close(frame))) => {
                        let (code, reason) = frame
                            .map(|f| (u16::from(f.code), f.reason.to_string()))
                            .unwrap_or((u16::from(CloseCode::Normal), String::new()));
                        callback.on_close(code, reason);
                        if code == WS_CLOSE_REVOKED_OR_DOWNGRADED {
                            return AttemptOutcome::Revoked;
                        }
                        return AttemptOutcome::ReconnectBackoff;
                    }
                    Some(Ok(Message::Text(text))) => {
                        watchdog.record_activity(Instant::now());
                        let parsed: serde_json::Value = match serde_json::from_str(&text) {
                            Ok(v) => v,
                            Err(_) => continue,
                        };
                        let Some(obj) = parsed.as_object() else {
                            continue;
                        };

                        // 1. Noise IK responder handshake message (`noise_ik_resp`).
                        if obj.get("type").and_then(|v| v.as_str()) == Some("noise_ik_resp") {
                            let resp_stream_id = obj
                                .get("stream_id")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let msg2_b64 = obj
                                .get("handshake_resp_b64")
                                .and_then(|v| v.as_str())
                                .or_else(|| obj.get("msg2_b64").and_then(|v| v.as_str()))
                                .unwrap_or("");
                            let expected_stream = epoch_tracker.stream_id();
                            let Some(mut hs) = pending_hs.take() else {
                                callback.on_error(
                                    "Fail-closed: Unexpected noise_ik_resp with no pending handshake"
                                        .to_string(),
                                );
                                let _ = ws_sink.send(Message::Close(None)).await;
                                return AttemptOutcome::ReconnectBackoff;
                            };
                            if (!resp_stream_id.is_empty() && resp_stream_id != expected_stream)
                                || msg2_b64.is_empty()
                            {
                                callback.on_error(
                                    "Fail-closed: Invalid or mismatched noise_ik_resp".to_string(),
                                );
                                let _ = ws_sink.send(Message::Close(None)).await;
                                return AttemptOutcome::ReconnectBackoff;
                            }
                            let msg2 = match STANDARD.decode(msg2_b64.trim()) {
                                Ok(b) if !b.is_empty() => b,
                                _ => {
                                    callback.on_error(
                                        "Fail-closed: Invalid base64 in noise_ik_resp".to_string(),
                                    );
                                    let _ = ws_sink.send(Message::Close(None)).await;
                                    return AttemptOutcome::ReconnectBackoff;
                                }
                            };
                            if let Err(e) = hs.read_message(&msg2) {
                                callback.on_error(format!("noise_ik_resp_failed: {e}"));
                                let _ = ws_sink.send(Message::Close(None)).await;
                                return AttemptOutcome::ReconnectBackoff;
                            }
                            let mut session = match hs.into_transport() {
                                Ok(s) => s,
                                Err(e) => {
                                    callback.on_error(format!("noise_into_transport_failed: {e}"));
                                    let _ = ws_sink.send(Message::Close(None)).await;
                                    return AttemptOutcome::ReconnectBackoff;
                                }
                            };

                            handshake_deadline = None;
                            backoff.reset();
                            out_seq = 0;
                            set_state(TransportConnectionState::Connected);

                            if let Err(e) = flush_outbound(
                                &config.device_id,
                                epoch_tracker,
                                &mut session,
                                &mut out_seq,
                                pending_outbound,
                                &mut ws_sink,
                            )
                            .await
                            {
                                callback.on_error(format!("ws flush failed: {e}"));
                                let _ = ws_sink.send(Message::Close(None)).await;
                                return AttemptOutcome::ReconnectBackoff;
                            }
                            tunnel_session = Some(session);
                            continue;
                        }

                        // 2. Relay `cursor_gap` notification (triggers Noise IK re-handshake on epoch change).
                        if obj.get("type").and_then(|v| v.as_str()) == Some("cursor_gap") {
                            let new_epoch = obj
                                .get("current_epoch")
                                .and_then(|v| v.as_u64());
                            callback.on_message(text.to_string());
                            if let Some(ep) = new_epoch {
                                if epoch_tracker.advance_epoch(ep) {
                                    tunnel_session = None;
                                    let _ = pending_hs.take();
                                    out_seq = 0;
                                    set_state(TransportConnectionState::Handshaking);
                                    match start_noise_ik_handshake(
                                        config,
                                        remote_cert,
                                        http_base,
                                        epoch_tracker,
                                        min_revocation_version,
                                        &mut ws_sink,
                                    )
                                    .await
                                    {
                                        Ok(hs) => {
                                            pending_hs = Some(hs);
                                            handshake_deadline = Some(
                                                Instant::now() + config.supervisor.handshake_timeout,
                                            );
                                        }
                                        Err(e) => {
                                            callback.on_error(format!(
                                                "cursor_gap_rehandshake_failed: {e}"
                                            ));
                                            let _ = ws_sink.send(Message::Close(None)).await;
                                            return AttemptOutcome::ReconnectBackoff;
                                        }
                                    }
                                }
                            }
                            continue;
                        }

                        // 3. Encrypted GPTF v1 OuterFrame.
                        if obj.get("v").and_then(|v| v.as_u64()) == Some(u64::from(GPTF_VERSION))
                            && obj.get("ciphertext_b64").and_then(|v| v.as_str()).is_some()
                        {
                            let frame: OuterFrame = match serde_json::from_value(parsed) {
                                Ok(f) => f,
                                Err(e) => {
                                    callback.on_error(format!("Fail-closed: Malformed OuterFrame: {e}"));
                                    continue;
                                }
                            };
                            let Some(session) = tunnel_session.as_mut() else {
                                callback.on_error(
                                    "Fail-closed: Received GPTF OuterFrame before Noise IK completed"
                                        .to_string(),
                                );
                                continue;
                            };
                            let expected_stream = epoch_tracker.stream_id();
                            if frame.stream_id != expected_stream {
                                callback.on_error(format!(
                                    "Fail-closed: OuterFrame stream_id mismatch (expected {expected_stream}, got {})",
                                    frame.stream_id
                                ));
                                continue;
                            }
                            if frame.from_device != epoch_tracker.host_id() {
                                callback.on_error(format!(
                                    "Fail-closed: OuterFrame from_device mismatch (expected {}, got {})",
                                    epoch_tracker.host_id(),
                                    frame.from_device
                                ));
                                continue;
                            }
                            let wire_ct = match STANDARD.decode(frame.ciphertext_b64.trim()) {
                                Ok(b) => b,
                                Err(e) => {
                                    callback.on_error(format!("Fail-closed: Invalid ciphertext_b64: {e}"));
                                    continue;
                                }
                            };
                            let max_wire = match frame.class {
                                FrameClass::Pty => MAX_PTY_FRAME_BYTES,
                                FrameClass::Control | FrameClass::Approval => MAX_CONTROL_FRAME_BYTES,
                            };
                            if wire_ct.len() > max_wire {
                                callback.on_error(format!(
                                    "Fail-closed: OuterFrame size {} exceeds {max_wire}",
                                    wire_ct.len()
                                ));
                                continue;
                            }
                            match session.decrypt(&wire_ct) {
                                Ok(plain) => match String::from_utf8(plain.to_vec()) {
                                    Ok(plain_json) => {
                                        if let Ok(ev) =
                                            serde_json::from_str::<serde_json::Value>(&plain_json)
                                        {
                                            if let (Some(ep), Some(seq)) = (
                                                ev.get("host_epoch").and_then(|v| v.as_u64()),
                                                ev.get("seq").and_then(|v| v.as_u64()),
                                            ) {
                                                epoch_tracker.record_seq(ep, seq);
                                            }
                                        }
                                        callback.on_message(plain_json);
                                    }
                                    Err(e) => {
                                        callback.on_error(format!(
                                            "Fail-closed: Decrypted payload was not UTF-8: {e}"
                                        ));
                                    }
                                },
                                Err(e) => {
                                    callback.on_error(format!("Fail-closed: tunnelDecrypt failed: {e}"));
                                }
                            }
                            continue;
                        }

                        // 4. Reject all other unencrypted inbound relay messages fail-closed.
                        let msg_type = obj
                            .get("type")
                            .and_then(|v| v.as_str())
                            .unwrap_or("unknown");
                        callback.on_error(format!(
                            "Fail-closed: Rejected unencrypted inbound relay message type '{msg_type}'"
                        ));
                    }
                    Some(Ok(_)) => {
                        watchdog.record_activity(Instant::now());
                    }
                }
            }
        }
    }
}

fn handle_early_cmd(
    maybe_cmd: Option<TransportCommand>,
    epoch_tracker: &mut EpochTracker,
    pending_outbound: &mut VecDeque<String>,
) -> AttemptOutcome {
    match maybe_cmd {
        None | Some(TransportCommand::Shutdown) => AttemptOutcome::Shutdown,
        Some(TransportCommand::Recycle { .. }) => AttemptOutcome::RecycleImmediate,
        Some(TransportCommand::UpdateHostEpoch(ep)) => {
            epoch_tracker.advance_epoch(ep);
            AttemptOutcome::RecycleImmediate
        }
        Some(TransportCommand::SendEvent(ev)) => {
            enqueue_outbound(pending_outbound, ev);
            AttemptOutcome::RecycleImmediate
        }
    }
}

fn enqueue_outbound(queue: &mut VecDeque<String>, payload_json: String) {
    if queue.len() >= MAX_PENDING_OUTBOUND {
        queue.pop_front();
    }
    queue.push_back(payload_json);
}

async fn start_noise_ik_handshake<S, E>(
    config: &MobileTransportConfig,
    remote_cert: &DeviceCertificate,
    http_base: &str,
    epoch_tracker: &EpochTracker,
    min_revocation_version: &mut u64,
    ws_sink: &mut S,
) -> Result<NoiseHandshake>
where
    S: futures_util::Sink<Message, Error = E> + Unpin,
    E: std::fmt::Display,
{
    let revocations = tokio::time::timeout(
        config.supervisor.handshake_timeout,
        fetch_signed_revocations(config, http_base),
    )
    .await
    .map_err(|_| ProtocolError::Noise("revocation fetch timeout".to_string()))??;

    let min_ver = (*min_revocation_version).max(revocations.version);
    let stream_id = epoch_tracker.stream_id();
    let mut hs = NoiseHandshake::new_initiator(
        &config.local_x25519_secret,
        remote_cert,
        &config.identity_pub_ed25519,
        RevocationPolicy::Enforced {
            list: &revocations,
            min_version: min_ver,
        },
        now_unix_secs(),
        &stream_id,
        epoch_tracker.host_epoch(),
    )?;
    *min_revocation_version = min_ver;

    let msg1 = hs.write_message(&[])?;
    let mut init_payload = serde_json::json!({
        "v": GPTF_VERSION,
        "type": "noise_ik_init",
        "stream_id": stream_id,
        "from_device": config.device_id,
        "to_devices": [epoch_tracker.host_id()],
        "handshake_init_b64": STANDARD.encode(&msg1),
    });
    if let Some(cert_json) = &config.device_cert_json {
        if let Some(map) = init_payload.as_object_mut() {
            map.insert(
                "certificate_b64".to_string(),
                serde_json::Value::String(STANDARD.encode(cert_json.as_bytes())),
            );
        }
    }
    let init_text =
        serde_json::to_string(&init_payload).map_err(|e| ProtocolError::Json(e.to_string()))?;
    ws_sink
        .send(Message::Text(init_text.into()))
        .await
        .map_err(|e| ProtocolError::Noise(format!("send noise_ik_init: {e}")))?;

    Ok(hs)
}

async fn fetch_signed_revocations(
    config: &MobileTransportConfig,
    http_base: &str,
) -> Result<SignedRevocationList> {
    let path = "/v1/identity/revocations";
    let target_url = format!("{http_base}{path}");
    assert_secure_relay_url(&target_url)?;

    let headers = sign_relay_request(
        &config.device_id,
        &config.ed25519_seed,
        "GET",
        path,
        now_unix_ms(),
        &[],
    )?;

    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();

    let client = if target_url.starts_with("https://") {
        let tls = relay_tls_client_config()
            .map_err(|e| ProtocolError::Noise(format!("relay tls config: {e}")))?;
        reqwest::Client::builder()
            .use_preconfigured_tls(rustls::ClientConfig::clone(&tls))
            .build()
            .map_err(|e| ProtocolError::Noise(format!("reqwest client build: {e}")))?
    } else {
        reqwest::Client::builder()
            .build()
            .map_err(|e| ProtocolError::Noise(format!("reqwest client build: {e}")))?
    };

    let mut req = client.get(&target_url);
    for (name, value) in headers.pairs() {
        req = req.header(name, value);
    }

    let resp = req
        .send()
        .await
        .map_err(|e| ProtocolError::Noise(format!("fetch revocations failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(ProtocolError::Noise(format!(
            "relay GET {path} failed ({})",
            resp.status()
        )));
    }
    let body = resp
        .text()
        .await
        .map_err(|e| ProtocolError::Noise(format!("read revocations body: {e}")))?;
    serde_json::from_str::<SignedRevocationList>(&body)
        .map_err(|e| ProtocolError::Json(format!("revocations_json: {e}")))
}

async fn flush_outbound<S, E>(
    device_id: &str,
    epoch_tracker: &EpochTracker,
    session: &mut TunnelSession,
    out_seq: &mut u64,
    pending_outbound: &mut VecDeque<String>,
    ws_sink: &mut S,
) -> Result<()>
where
    S: futures_util::Sink<Message, Error = E> + Unpin,
    E: std::fmt::Display,
{
    let stream_id = epoch_tracker.stream_id();
    while let Some(plaintext) = pending_outbound.pop_front() {
        let ct = session.encrypt(plaintext.as_bytes())?;
        *out_seq = session.send_seq();
        let frame = OuterFrame {
            v: GPTF_VERSION,
            frame_id: format!("{stream_id}:{}", *out_seq),
            stream_id: stream_id.clone(),
            seq: *out_seq,
            from_device: device_id.to_string(),
            to_devices: vec![epoch_tracker.host_id().to_string()],
            ttl_sec: 120,
            class: classify_outbound_frame(&plaintext),
            ciphertext_b64: STANDARD.encode(&ct),
        };
        let encoded =
            serde_json::to_string(&frame).map_err(|e| ProtocolError::Json(e.to_string()))?;
        ws_sink
            .send(Message::Text(encoded.into()))
            .await
            .map_err(|e| ProtocolError::Noise(format!("ws send outer frame: {e}")))?;
    }
    Ok(())
}

fn classify_outbound_frame(raw_json: &str) -> FrameClass {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(raw_json) {
        if let Some(kind) = val.get("type").and_then(|v| v.as_str()) {
            if matches!(kind, "approval_decide" | "approval_created") {
                return FrameClass::Approval;
            }
            if matches!(kind, "pty_input" | "pty_output" | "pty_resize") {
                return FrameClass::Pty;
            }
        }
    }
    FrameClass::Control
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
