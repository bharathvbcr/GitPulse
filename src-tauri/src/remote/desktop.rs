//! Desktop-embedded RelayRuntime host, macOS Data Protection Keychain wizard
//! bridge, and Tauri IPC commands for Waylode Remote Control.
//!
//! Compiled strictly under `#[cfg(feature = "gui")]` so headless binaries
//! (`wayloded`, `waylode-hook`, `waylode-mcp`, `waylode-ptyd`) stay free of
//! Tauri and WebView dependencies.

use base64::engine::general_purpose::{STANDARD as BASE64_STD, URL_SAFE_NO_PAD as BASE64_URL};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tauri::State;
use tokio::sync::watch;

#[cfg(unix)]
use crate::alerts::approval_broker::ApprovalBrokerServer;
use crate::alerts::approval_broker::{
    ApprovalBroker, PresenceProvider, TrustedApprovalKeyStore, UserPresence,
    SOCKET_NAME as BROKER_SOCKET_NAME,
};
use crate::alerts::control_plane::{
    ControlPlaneLock, ControlPlaneOwnerMode, ControlPlaneService, InProcessControlPlane,
};

use super::config::{
    evaluate_relay_gate, KeychainStatus, RemoteApprovalPolicy, RemoteControlConfig,
    DEFAULT_CLOUD_RELAY_URL, DEFAULT_KEYCHAIN_ACCESS_GROUP,
};
use super::manvi_tickets::ManviTicketBridge;
use super::pty_gate::{PtyInputConsentToken, PtyInputGate};
use super::revocations::{
    PlatformTrustAnchor, RevocationCache, TrustAnchorProvider, DEFAULT_REVOCATION_STALE_TTL,
};
use super::tunnel::{
    load_revoked_devices, now_unix_ms, now_unix_secs, save_revoked_devices,
    write_remote_approval_state, HostTunnelParams, RemoteApprovalState, SteeringIngressGate,
    TunnelSessionEnd,
};
use super::{derive_host_device_id, RelayRuntime};

/// Maximum pairing QR payload lifetime (10 minutes), matching
/// `apps/mobile/src/protocol/types.ts` (`MAX_PAIRING_TTL_MS`).
const PAIRING_QR_TTL_MS: i64 = 10 * 60 * 1000;

/// Clear notice displayed on non-macOS hosts where the macOS Data Protection
/// Keychain is unavailable and remote control fails closed.
const NON_MACOS_KEYCHAIN_NOTICE: &str = "Remote Control requires the macOS Data Protection Keychain to store host trust anchors securely. On this platform, Remote Control remains disabled and fail-closed.";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairedDeviceDto {
    pub device_id: String,
    pub label: String,
    pub connected: bool,
    pub revoked: bool,
    pub last_seen_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PtyConsentDto {
    pub token_id: String,
    pub session_id: String,
    pub mobile_device_id: String,
    pub granted_at: i64,
    pub expires_at: i64,
}

impl From<PtyInputConsentToken> for PtyConsentDto {
    fn from(tok: PtyInputConsentToken) -> Self {
        Self {
            token_id: tok.token_id,
            session_id: tok.session_id,
            mobile_device_id: tok.mobile_device_id,
            granted_at: tok.granted_at,
            expires_at: tok.expires_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteControlStatusDto {
    pub platform_supported: bool,
    pub platform_notice: Option<String>,
    pub keychain_status: KeychainStatus,
    pub keychain_provisioned: bool,
    pub config: RemoteControlConfig,
    pub gate_allowed: bool,
    pub gate_reason: Option<String>,
    pub tunnel_state: String,
    pub host_device_id: Option<String>,
    pub paired_devices: Vec<PairedDeviceDto>,
    pub active_pty_consents: Vec<PtyConsentDto>,
    pub pty_input_entitled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeychainProvisionResultDto {
    pub host_device_id: String,
    pub host_x25519_pub_b64: String,
    pub identity_pub_b64: String,
    pub status: RemoteControlStatusDto,
}

/// Pairing QR payload matching `apps/mobile/src/protocol/types.ts` (`PairingQrPayload`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingQrPayloadDto {
    pub v: u8,
    pub host_id: String,
    pub relay_url: String,
    pub host_x25519_pub_b64: String,
    pub pairing_token: String,
    pub safety_code: String,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingQrResultDto {
    pub payload: PairingQrPayloadDto,
    pub payload_json: String,
    pub safety_code: String,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RevokeDeviceResultDto {
    pub device_id: String,
    pub session_evicted: bool,
    pub revoked_consents: usize,
    pub status: RemoteControlStatusDto,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RuntimeFingerprint {
    relay_url: String,
    host_device_id: String,
    identity_pub: [u8; 32],
    host_noise_x25519_pub: [u8; 32],
    remote_approval_policy: RemoteApprovalPolicy,
    keychain_access_group: String,
}

struct ActiveRelayHandle {
    fingerprint: RuntimeFingerprint,
    runtime: Arc<RelayRuntime>,
    shutdown_tx: watch::Sender<bool>,
    task: tauri::async_runtime::JoinHandle<TunnelSessionEnd>,
}

fn trust_anchor_for_config(config: &RemoteControlConfig) -> PlatformTrustAnchor {
    let group = if config.keychain_access_group.trim().is_empty() {
        DEFAULT_KEYCHAIN_ACCESS_GROUP
    } else {
        config.keychain_access_group.trim()
    };
    PlatformTrustAnchor::new(group)
}

/// Tauri-managed state hosting Desktop's embedded [`RelayRuntime`], shared
/// [`InProcessControlPlane`], and in-memory [`PtyInputGate`].
pub struct DesktopRemoteState {
    config_dir: PathBuf,
    control_plane: Option<Arc<InProcessControlPlane>>,
    #[cfg(unix)]
    _broker_server: Mutex<Option<ApprovalBrokerServer>>,
    pty_gate: Arc<PtyInputGate>,
    paired_devices: Mutex<Vec<PairedDeviceDto>>,
    active_pairing_token: Mutex<Option<(String, i64)>>,
    active_relay: Mutex<Option<ActiveRelayHandle>>,
}

impl DesktopRemoteState {
    pub fn new() -> Self {
        let config_dir = crate::tool_config::default_config_dir()
            .unwrap_or_else(|| std::env::temp_dir().join("waylode"));
        Self::new_in_dir(config_dir)
    }

    pub fn new_in_dir(config_dir: PathBuf) -> Self {
        let config = RemoteControlConfig::load_from_dir(&config_dir).unwrap_or_default();
        let broker_socket = config_dir.join(BROKER_SOCKET_NAME);
        let trust = trust_anchor_for_config(&config);
        let host_id = trust
            .host_device_ed25519_seed()
            .ok()
            .map(|seed| {
                let pubkey = waylode_protocol::crypto::ed25519_public_from_secret(&seed);
                derive_host_device_id(&pubkey)
            })
            .unwrap_or_else(|| "waylode-desktop".to_string());

        let keys = Arc::new(TrustedApprovalKeyStore::new());
        if let Ok(identity_pub) = trust.pinned_identity_key_ed25519() {
            keys.set_identity_pub_ed25519(identity_pub);
        }

        let presence: Arc<dyn PresenceProvider> = {
            #[cfg(target_os = "macos")]
            {
                Arc::new(crate::alerts::approval_broker::MacOsPresenceProvider::new(
                    crate::alerts::approval_broker::DEFAULT_IDLE_THRESHOLD,
                ))
            }
            #[cfg(not(target_os = "macos"))]
            {
                Arc::new(crate::alerts::approval_broker::MockPresenceProvider::new(
                    UserPresence::Unknown,
                ))
            }
        };

        let (control_plane, broker_server) = match ControlPlaneLock::try_acquire(
            &config_dir,
            ControlPlaneOwnerMode::Desktop,
            &broker_socket,
        ) {
            Ok(Some(lock)) => {
                let mailbox_root = config_dir.join("mailbox");
                let broker = Arc::new(ApprovalBroker::new(
                    host_id.clone(),
                    mailbox_root,
                    presence,
                    keys,
                ));
                #[cfg(unix)]
                let server = match ApprovalBrokerServer::bind_and_start(
                    broker_socket,
                    Arc::clone(&broker),
                ) {
                    Ok(s) => Some(s),
                    Err(err) => {
                        log::warn!(
                            target: "remote",
                            "approval broker socket not started in desktop: {err}"
                        );
                        None
                    }
                };
                #[cfg(not(unix))]
                let server: Option<()> = None;
                let cp = Arc::new(InProcessControlPlane::new(lock, broker, None));
                (Some(cp), server)
            }
            Ok(None) => {
                log::info!(
                    target: "remote",
                    "control-plane.lock already held by another process; desktop remote runtime will run without local broker lock"
                );
                (None, None)
            }
            Err(err) => {
                log::warn!(
                    target: "remote",
                    "failed to acquire control-plane.lock for desktop remote runtime: {err}"
                );
                (None, None)
            }
        };

        #[cfg(not(unix))]
        let _ = broker_server;

        let pty_gate = Arc::new(PtyInputGate::default_readonly(host_id));
        let mut initial_devices: Vec<PairedDeviceDto> = load_revoked_devices(&config_dir)
            .into_iter()
            .map(|device_id| PairedDeviceDto {
                label: device_id.clone(),
                device_id,
                connected: false,
                revoked: true,
                last_seen_ms: None,
            })
            .collect();
        initial_devices.sort_by(|a, b| a.device_id.cmp(&b.device_id));

        Self {
            config_dir,
            control_plane,
            #[cfg(unix)]
            _broker_server: Mutex::new(broker_server),
            pty_gate,
            paired_devices: Mutex::new(initial_devices),
            active_pairing_token: Mutex::new(None),
            active_relay: Mutex::new(None),
        }
    }

    pub fn pty_gate(&self) -> &Arc<PtyInputGate> {
        &self.pty_gate
    }

    pub fn control_plane(&self) -> Option<&Arc<InProcessControlPlane>> {
        self.control_plane.as_ref()
    }

    /// Starts or stops the embedded [`RelayRuntime`] to match the current
    /// persisted config and trust anchor state. Never opens a socket when
    /// `evaluate_relay_gate` refuses (`free` tier or disabled).
    pub fn reconcile_runtime(&self) {
        let config = RemoteControlConfig::load_from_dir(&self.config_dir).unwrap_or_default();
        let trust = trust_anchor_for_config(&config);

        let gate = evaluate_relay_gate(&config, None, now_unix_secs());
        let Ok(effective) = gate else {
            self.pty_gate.set_entitled(false);
            self.stop_runtime("gate_disabled_or_unentitled");
            return;
        };

        self.pty_gate.set_entitled(effective.pty_input_entitled);

        let Ok(seed) = trust.host_device_ed25519_seed() else {
            self.pty_gate.set_entitled(false);
            self.stop_runtime("keychain_anchors_missing");
            return;
        };
        let Ok(identity_pub) = trust.pinned_identity_key_ed25519() else {
            self.pty_gate.set_entitled(false);
            self.stop_runtime("keychain_anchors_incomplete");
            return;
        };
        let Ok(noise_secret) = trust.host_noise_static_x25519() else {
            self.pty_gate.set_entitled(false);
            self.stop_runtime("keychain_anchors_incomplete");
            return;
        };

        let host_ed25519_pub = waylode_protocol::crypto::ed25519_public_from_secret(&seed);
        let host_noise_x25519_pub =
            waylode_protocol::crypto::x25519_public_from_secret(&noise_secret);
        let host_device_id = derive_host_device_id(&host_ed25519_pub);

        // Keep ApprovalBroker and PtyInputGate host_id and identity pubkey in
        // sync with the currently provisioned Keychain material.
        self.pty_gate.set_host_id(host_device_id.clone());
        if let Some(cp) = &self.control_plane {
            cp.broker().set_host_id(host_device_id.clone());
            cp.broker().keys().set_identity_pub_ed25519(identity_pub);
        }

        let desired_fingerprint = RuntimeFingerprint {
            relay_url: effective.relay_url.clone(),
            host_device_id: host_device_id.clone(),
            identity_pub,
            host_noise_x25519_pub,
            remote_approval_policy: effective.remote_approval_policy,
            keychain_access_group: trust.access_group().to_string(),
        };

        let mut active = self
            .active_relay
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = active.as_ref() {
            if !existing.task.inner().is_finished() && existing.fingerprint == desired_fingerprint {
                return;
            }
        }
        // Stop any stale runtime whose config, policy, or rotated keys changed
        // before spawning the replacement task.
        if let Some(stale) = active.take() {
            let _ = stale.shutdown_tx.send(true);
            stale.task.abort();
            if let Some(cp) = &self.control_plane {
                let _ = cp.set_remote_approval_active(false);
                let _ = cp.release_all_holds("runtime_reconfigured");
            }
        }

        let params = HostTunnelParams {
            relay_url: effective.relay_url,
            host_device_id: host_device_id.clone(),
            after_epoch: 1,
            after_seq: 0,
            state_dir: self.config_dir.clone(),
        };
        let revocations = Arc::new(Mutex::new(RevocationCache::load_from_dir(
            &self.config_dir,
            identity_pub,
            DEFAULT_REVOCATION_STALE_TTL,
            now_unix_secs(),
        )));
        let cp_trait: Option<Arc<dyn ControlPlaneService>> = self
            .control_plane
            .as_ref()
            .map(|cp| Arc::clone(cp) as Arc<dyn ControlPlaneService>);
        let runtime = Arc::new(RelayRuntime::new(
            params,
            revocations,
            Arc::clone(&self.pty_gate),
            Arc::new(ManviTicketBridge::new(
                host_device_id.clone(),
                effective.remote_approval_policy,
            )),
            Arc::new(SteeringIngressGate::new(host_device_id)),
            cp_trait,
            None,
        ));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let rt_clone = Arc::clone(&runtime);
        let trust_arc: Arc<dyn TrustAnchorProvider> = Arc::new(trust);
        let task = tauri::async_runtime::spawn(async move {
            rt_clone.run_until_shutdown(trust_arc, shutdown_rx).await
        });
        *active = Some(ActiveRelayHandle {
            fingerprint: desired_fingerprint,
            runtime,
            shutdown_tx,
            task,
        });
    }

    fn stop_runtime(&self, reason: &str) {
        let handle = self
            .active_relay
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(h) = handle {
            let _ = h.shutdown_tx.send(true);
            h.task.abort();
        }
        if let Some(cp) = &self.control_plane {
            let _ = cp.set_remote_approval_active(false);
            let _ = cp.release_all_holds(reason);
        }
        let _ = write_remote_approval_state(
            &self.config_dir,
            &RemoteApprovalState::ReleasedToNative {
                reason: reason.to_string(),
                updated_at_ms: now_unix_ms(),
            },
        );
    }

    /// Cleanly shuts down the embedded relay runtime on Desktop exit,
    /// releasing any held approvals and writing `ReleasedToNative` to
    /// `remote-approval.state`.
    pub fn shutdown(&self) {
        self.active_pairing_token
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        self.stop_runtime("desktop_exit");
        #[cfg(unix)]
        {
            let mut guard = self
                ._broker_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.take();
        }
    }

    pub fn snapshot_status(&self) -> RemoteControlStatusDto {
        let platform_supported = cfg!(target_os = "macos");
        let platform_notice = if platform_supported {
            None
        } else {
            Some(NON_MACOS_KEYCHAIN_NOTICE.to_string())
        };
        let config = RemoteControlConfig::load_from_dir(&self.config_dir).unwrap_or_default();
        let trust = trust_anchor_for_config(&config);
        let keychain_status = trust.keychain_status();

        let host_seed = trust.host_device_ed25519_seed().ok();
        let host_device_id = host_seed.as_ref().map(|s| {
            let pubkey = waylode_protocol::crypto::ed25519_public_from_secret(s);
            derive_host_device_id(&pubkey)
        });
        let keychain_provisioned = host_seed.is_some()
            && trust.host_noise_static_x25519().is_ok()
            && trust.pinned_identity_key_ed25519().is_ok();

        let (gate_allowed, gate_reason) = match evaluate_relay_gate(&config, None, now_unix_secs())
        {
            Ok(_) => (true, None),
            Err(block) => (false, Some(block.to_string())),
        };

        let active_sessions: Vec<String> = {
            let guard = self
                .active_relay
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match guard.as_ref() {
                Some(h) if !h.task.inner().is_finished() => h
                    .runtime
                    .noise_manager()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .active_session_ids(),
                _ => Vec::new(),
            }
        };

        let tunnel_state = {
            let guard = self
                .active_relay
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match guard.as_ref() {
                Some(h) if !h.task.inner().is_finished() => "running".to_string(),
                _ if !gate_allowed || !keychain_provisioned => "blocked".to_string(),
                _ => "stopped".to_string(),
            }
        };

        let mut devices = self
            .paired_devices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for sess_id in &active_sessions {
            if let Some(existing) = devices.iter_mut().find(|d| &d.device_id == sess_id) {
                existing.connected = !existing.revoked;
                existing.last_seen_ms = Some(now_unix_ms());
            } else {
                devices.push(PairedDeviceDto {
                    device_id: sess_id.clone(),
                    label: sess_id.clone(),
                    connected: true,
                    revoked: false,
                    last_seen_ms: Some(now_unix_ms()),
                });
            }
        }
        for dev in &mut devices {
            if !active_sessions.contains(&dev.device_id) {
                dev.connected = false;
            }
        }

        let active_pty_consents = self
            .pty_gate
            .active_consents(now_unix_secs())
            .into_iter()
            .map(PtyConsentDto::from)
            .collect();

        RemoteControlStatusDto {
            platform_supported,
            platform_notice,
            keychain_status,
            keychain_provisioned,
            config,
            gate_allowed,
            gate_reason,
            tunnel_state,
            host_device_id,
            paired_devices: devices,
            active_pty_consents,
            pty_input_entitled: self.pty_gate.is_entitled(),
        }
    }
}

impl Default for DesktopRemoteState {
    fn default() -> Self {
        Self::new()
    }
}

/// Computes a 6-digit `DDD-DDD` safety code from the host Noise X25519 public
/// key and the ephemeral pairing token.
pub fn compute_safety_code(host_x25519_pub: &[u8; 32], pairing_token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"waylode-pairing-safety-code-v1:");
    hasher.update(host_x25519_pub);
    hasher.update(pairing_token.as_bytes());
    let digest = hasher.finalize();
    let num = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_000_000;
    format!("{:03}-{:03}", num / 1000, num % 1000)
}

/// Invoked from `RunEvent::Exit` in `src-tauri/src/lib.rs`.
pub fn shutdown(state: &DesktopRemoteState) {
    state.shutdown();
}

#[tauri::command]
pub fn cmd_remote_status(
    state: State<'_, DesktopRemoteState>,
) -> Result<RemoteControlStatusDto, String> {
    Ok(state.snapshot_status())
}

#[tauri::command]
pub fn cmd_remote_save_config(
    state: State<'_, DesktopRemoteState>,
    config: RemoteControlConfig,
) -> Result<RemoteControlStatusDto, String> {
    if let Some(ref url) = config.relay_url {
        let trimmed = url.trim();
        if !trimmed.is_empty() && !trimmed.starts_with("wss://") {
            return Err("Relay URL must use wss://".to_string());
        }
    }
    config.save_to_dir(&state.config_dir)?;
    state.reconcile_runtime();
    Ok(state.snapshot_status())
}

#[tauri::command]
pub fn cmd_remote_provision_keychain(
    state: State<'_, DesktopRemoteState>,
    rotate: Option<bool>,
) -> Result<KeychainProvisionResultDto, String> {
    let config = RemoteControlConfig::load_from_dir(&state.config_dir).unwrap_or_default();
    let trust = trust_anchor_for_config(&config);
    let rotate_flag = rotate.unwrap_or(false);
    let provisioned = trust
        .provision_trust_anchors(rotate_flag)
        .map_err(|e| e.to_string())?;
    if rotate_flag {
        state
            .active_pairing_token
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }
    if let Some(cp) = &state.control_plane {
        cp.broker()
            .keys()
            .set_identity_pub_ed25519(provisioned.identity_pub_ed25519);
    }
    state.reconcile_runtime();
    let status = state.snapshot_status();
    let host_device_id = derive_host_device_id(&provisioned.host_ed25519_pub);
    Ok(KeychainProvisionResultDto {
        host_device_id,
        host_x25519_pub_b64: BASE64_STD.encode(provisioned.host_noise_x25519_pub),
        identity_pub_b64: BASE64_STD.encode(provisioned.identity_pub_ed25519),
        status,
    })
}

#[tauri::command]
pub fn cmd_remote_generate_pairing_qr(
    state: State<'_, DesktopRemoteState>,
) -> Result<PairingQrResultDto, String> {
    let config = RemoteControlConfig::load_from_dir(&state.config_dir).unwrap_or_default();
    let trust = trust_anchor_for_config(&config);
    let effective =
        evaluate_relay_gate(&config, None, now_unix_secs()).map_err(|block| block.to_string())?;

    let seed = trust
        .host_device_ed25519_seed()
        .map_err(|e| format!("Host Ed25519 key unavailable in Data Protection Keychain: {e}"))?;
    let noise_secret = trust.host_noise_static_x25519().map_err(|e| {
        format!("Host Noise X25519 key unavailable in Data Protection Keychain: {e}")
    })?;
    let host_ed25519_pub = waylode_protocol::crypto::ed25519_public_from_secret(&seed);
    let host_x25519_pub = waylode_protocol::crypto::x25519_public_from_secret(&noise_secret);
    let host_id = derive_host_device_id(&host_ed25519_pub);

    let mut token_bytes = [0u8; 32];
    getrandom::fill(&mut token_bytes)
        .map_err(|e| format!("Failed to generate pairing token entropy: {e}"))?;
    let pairing_token = BASE64_URL.encode(token_bytes);
    let safety_code = compute_safety_code(&host_x25519_pub, &pairing_token);
    let expires_at_ms = now_unix_ms() + PAIRING_QR_TTL_MS;
    *state
        .active_pairing_token
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        Some((pairing_token.clone(), expires_at_ms));

    let relay_url = if effective.relay_url.trim().is_empty() {
        DEFAULT_CLOUD_RELAY_URL.to_string()
    } else {
        effective.relay_url
    };

    let payload = PairingQrPayloadDto {
        v: 1,
        host_id,
        relay_url,
        host_x25519_pub_b64: BASE64_STD.encode(host_x25519_pub),
        pairing_token,
        safety_code: safety_code.clone(),
        expires_at_ms,
    };
    let payload_json = serde_json::to_string(&payload)
        .map_err(|e| format!("Failed to serialize pairing QR payload: {e}"))?;

    Ok(PairingQrResultDto {
        payload,
        payload_json,
        safety_code,
        expires_at_ms,
    })
}

#[tauri::command]
pub fn cmd_remote_revoke_device(
    state: State<'_, DesktopRemoteState>,
    device_id: String,
) -> Result<RevokeDeviceResultDto, String> {
    let trimmed = device_id.trim();
    if trimmed.is_empty() {
        return Err("device_id must not be empty".to_string());
    }

    let (session_evicted, mut revoked_consents) = {
        let guard = state
            .active_relay
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match guard.as_ref() {
            Some(h) => h.runtime.revoke_device(trimmed),
            None => {
                // Persist revocation even when the relay tunnel is currently stopped
                // so the revoked device cannot reconnect on next start.
                let mut denylist = load_revoked_devices(&state.config_dir);
                denylist.insert(trimmed.to_string());
                if let Err(err) = save_revoked_devices(&state.config_dir, &denylist) {
                    log::warn!(
                        target: "remote",
                        "failed to persist revoked device while tunnel stopped: {err}"
                    );
                }
                (false, 0)
            }
        }
    };
    revoked_consents += state.pty_gate.revoke_device_consents(trimmed);

    {
        let mut devices = state
            .paired_devices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = devices.iter_mut().find(|d| d.device_id == trimmed) {
            existing.revoked = true;
            existing.connected = false;
        } else {
            devices.push(PairedDeviceDto {
                device_id: trimmed.to_string(),
                label: trimmed.to_string(),
                connected: false,
                revoked: true,
                last_seen_ms: None,
            });
        }
    }

    Ok(RevokeDeviceResultDto {
        device_id: trimmed.to_string(),
        session_evicted,
        revoked_consents,
        status: state.snapshot_status(),
    })
}

#[tauri::command]
pub fn cmd_remote_grant_pty_consent(
    state: State<'_, DesktopRemoteState>,
    session_id: String,
    mobile_device_id: String,
    ttl_secs: i64,
) -> Result<PtyConsentDto, String> {
    let token = state
        .pty_gate
        .grant_desktop_consent(session_id, mobile_device_id, ttl_secs, now_unix_secs())
        .map_err(|e| e.to_string())?;
    Ok(PtyConsentDto::from(token))
}

#[tauri::command]
pub fn cmd_remote_revoke_pty_consent(
    state: State<'_, DesktopRemoteState>,
    token_id: String,
) -> Result<bool, String> {
    Ok(state.pty_gate.revoke_consent(&token_id))
}
