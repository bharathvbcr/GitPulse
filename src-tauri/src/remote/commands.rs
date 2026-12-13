//! Desktop Remote Control management logic and Tauri IPC commands.
//!
//! Pure core functions (`*_in_dir`) are compiled unconditionally so they can be
//! tested in headless builds (`--no-default-features`). The `#[tauri::command]`
//! wrappers are gated on `#[cfg(feature = "gui")]`.

use crate::remote::config::{
    probe_keychain_status, relay_running, KeychainStatus, RemoteApprovalPolicy,
    RemoteControlConfig, Tier, DEFAULT_CLOUD_RELAY_URL,
};
use crate::remote::control_socket::{
    send_control_request, RelayControlRequest, RelayControlResponse,
};
use crate::remote::pty_gate::{PtyInputConsentToken, PtyInputGate, MAX_PTY_CONSENT_TTL_SECS};
use crate::remote::revocations::{
    issue_device_certificate, issue_revocation_list, DeviceCertificate, DeviceKind,
    PlatformTrustAnchor, SignedRevocationList, TrustAnchorProvider,
};
use crate::remote::tunnel::{
    now_unix_ms, now_unix_secs, read_remote_approval_state, RemoteApprovalState,
};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use waylode_protocol::crypto::{ed25519_public_from_secret, x25519_public_from_secret};

/// Persisted non-secret paired device metadata inside `config_dir` (`0600`).
pub const PAIRED_DEVICES_FILE: &str = "remote-paired-devices.json";
/// Persisted signed revocation list cache inside `config_dir` (`0600`).
pub const REVOCATION_LIST_FILE: &str = "remote-revocations.json";
/// Maximum pairing QR code TTL (5 minutes, strictly <= mobile's 10 minute cap).
pub const PAIRING_QR_TTL_MS: i64 = 5 * 60 * 1000;

/// Non-secret metadata for a paired mobile device shown in Desktop Settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedDeviceRecord {
    pub device_id: String,
    pub name: String,
    pub kind: DeviceKind,
    pub created_at: i64,
    pub expires_at: i64,
    pub revoked: bool,
    pub certificate: DeviceCertificate,
}

/// Active local session option that can be granted a `PtyInputConsentToken` lease.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteSessionOption {
    pub session_id: String,
    pub label: String,
}

/// Full Remote Control status snapshot returned to Desktop Settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteControlStatusSnapshot {
    pub config: RemoteControlConfig,
    pub keychain_status: KeychainStatus,
    pub trust_anchors_provisioned: bool,
    pub relay_running: bool,
    pub relay_pid: Option<u32>,
    pub approval_state: RemoteApprovalState,
    pub host_id: String,
    pub host_x25519_pub_b64: Option<String>,
    pub paired_devices: Vec<PairedDeviceRecord>,
    pub revocation_version: u64,
    pub active_consents: Vec<PtyInputConsentToken>,
    pub active_sessions: Vec<RemoteSessionOption>,
}

/// Pairing QR payload matching `apps/mobile/src/protocol/types.ts:parsePairingQrPayload`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingQrPayload {
    pub v: u8,
    pub host_id: String,
    pub relay_url: String,
    pub host_x25519_pub_b64: String,
    pub pairing_token: String,
    pub safety_code: String,
    pub expires_at_ms: i64,
}

/// Response returned when generating a short-lived pairing QR payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingQrResult {
    pub payload: PairingQrPayload,
    pub payload_json: String,
}

/// Request from Desktop Settings to enroll/issue a `DeviceCertificate` v2 for a
/// mobile device.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairMobileDeviceRequest {
    pub device_id: String,
    pub name: String,
    pub ed25519_pub_b64: String,
    pub x25519_pub_b64: String,
    pub approval_pub_p256_b64: Option<String>,
    #[serde(default)]
    pub ttl_days: Option<u32>,
}

/// Response after issuing a `DeviceCertificate` v2.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairMobileDeviceResult {
    pub certificate: DeviceCertificate,
    pub status: RemoteControlStatusSnapshot,
}

/// Audit host label of the in-process fallback gate (no relay daemon running).
const IN_PROCESS_PTY_GATE_HOST_ID: &str = "host-desktop-local";

/// In-process fallback `PtyInputGate` used when Desktop grants a consent lease
/// while `wayloded --relay` is not currently listening on the control socket.
/// Strictly in-memory and never persisted to disk.
fn in_process_pty_gate() -> &'static Mutex<PtyInputGate> {
    static GATE: OnceLock<Mutex<PtyInputGate>> = OnceLock::new();
    GATE.get_or_init(|| {
        Mutex::new(PtyInputGate::new(
            IN_PROCESS_PTY_GATE_HOST_ID,
            true,
            RemoteApprovalPolicy::Allow,
        ))
    })
}

/// Host device identifier `wayloded --relay` announces on the tunnel: derived
/// from the provisioned host Ed25519 key (`host-<hex>`), so the pairing QR,
/// the status panel and the daemon always name the same host.
pub fn derive_host_id(anchor: &dyn TrustAnchorProvider) -> Result<String, String> {
    anchor
        .host_device_ed25519_seed()
        .map(|seed| crate::remote::derive_host_device_id(&seed))
        .map_err(|e| e.to_string())
}

/// Process-wide lock serializing read-modify-write mutations to remote-control
/// JSON files (`remote-control.json`, `remote-paired-devices.json`,
/// `remote-revocations.json`) so concurrent IPC calls never clobber each other.
fn remote_state_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// Atomically writes a private `0600` JSON file inside `config_dir`.
fn write_private_json<T: Serialize>(
    config_dir: &Path,
    filename: &str,
    value: &T,
) -> Result<PathBuf, String> {
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    crate::fs_entry::ensure_private_dir(config_dir)?;
    let bytes =
        serde_json::to_vec_pretty(value).map_err(|e| format!("serialize {filename}: {e}"))?;
    let target = config_dir.join(filename);
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = config_dir.join(format!("{filename}.tmp.{}.{seq}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let res = opts.open(&tmp).and_then(|mut f| {
        use std::io::Write;
        f.write_all(&bytes)?;
        f.sync_all()
    });
    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("write {}: {e}", tmp.display()));
    }
    std::fs::rename(&tmp, &target).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("rename {}: {e}", target.display())
    })?;
    Ok(target)
}

/// Strictly loads paired device records, returning `Ok(vec![])` only when the
/// file does not exist and propagating read/parse errors so corrupt state is
/// never silently overwritten.
pub fn try_load_paired_devices(config_dir: &Path) -> Result<Vec<PairedDeviceRecord>, String> {
    let path = config_dir.join(PAIRED_DEVICES_FILE);
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("read {}: {e}", path.display())),
    };
    serde_json::from_str(&raw).map_err(|e| format!("parse {}: {e}", path.display()))
}

/// Loads paired device records from `config_dir/remote-paired-devices.json`.
pub fn load_paired_devices(config_dir: &Path) -> Vec<PairedDeviceRecord> {
    try_load_paired_devices(config_dir).unwrap_or_default()
}

/// Strictly loads persisted `SignedRevocationList`, returning `Ok(None)` only
/// when the file does not exist and propagating read/parse errors so corrupt
/// state is never silently overwritten.
pub fn try_load_persisted_revocation_list(
    config_dir: &Path,
) -> Result<Option<SignedRevocationList>, String> {
    let path = config_dir.join(REVOCATION_LIST_FILE);
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("read {}: {e}", path.display())),
    };
    let parsed: SignedRevocationList =
        serde_json::from_str(&raw).map_err(|e| format!("parse {}: {e}", path.display()))?;
    Ok(Some(parsed))
}

/// Loads persisted `SignedRevocationList` from `config_dir/remote-revocations.json`.
pub fn load_persisted_revocation_list(config_dir: &Path) -> Option<SignedRevocationList> {
    try_load_persisted_revocation_list(config_dir)
        .ok()
        .flatten()
}

/// Builds a `v: 1` pairing QR payload accepted by `parsePairingQrPayload`.
///
/// Enforces `wss://` scheme with no credentials, canonical 32-byte base64
/// `host_x25519_pub_b64`, base64url `pairing_token` (32 chars), deterministic
/// 6-digit `NNN-NNN` `safety_code` derived from `(host_id, host_x25519_pub)`
/// exactly as mobile does, and `expires_at_ms = now_ms + 5m` (`<= 10m`).
pub fn build_pairing_qr_payload(
    host_id: &str,
    relay_url: &str,
    host_x25519_pub: &[u8; 32],
    now_ms: i64,
) -> Result<PairingQrResult, String> {
    let parsed =
        url::Url::parse(relay_url).map_err(|e| format!("invalid relay_url {relay_url:?}: {e}"))?;
    if parsed.scheme() != "wss" || parsed.host_str().is_none() {
        return Err("pairing QR relay_url must use wss:// with a valid host".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("pairing QR relay_url must not contain credentials".into());
    }
    if host_id.trim().is_empty() {
        return Err("host_id must not be empty".into());
    }

    let mut token_bytes = [0u8; 24];
    getrandom::fill(&mut token_bytes)
        .map_err(|e| format!("system randomness unavailable for pairing_token: {e}"))?;
    let pairing_token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(token_bytes);
    let host_x25519_pub_b64 = base64::engine::general_purpose::STANDARD.encode(host_x25519_pub);

    // Same derivation as mobile `derivePairingSafetyCode(host_id, host_x25519_pub_b64)`.
    let safety_code =
        waylode_protocol::canonical::derive_pairing_safety_code(host_id, host_x25519_pub);

    let payload = PairingQrPayload {
        v: 1,
        host_id: host_id.to_string(),
        relay_url: relay_url.to_string(),
        host_x25519_pub_b64,
        pairing_token,
        safety_code,
        expires_at_ms: now_ms + PAIRING_QR_TTL_MS,
    };
    let payload_json =
        serde_json::to_string(&payload).map_err(|e| format!("serialize pairing QR: {e}"))?;
    Ok(PairingQrResult {
        payload,
        payload_json,
    })
}

/// Computes the full Remote Control status snapshot for `config_dir`.
pub fn remote_status_in_dir(config_dir: &Path) -> Result<RemoteControlStatusSnapshot, String> {
    let config = RemoteControlConfig::load_from_dir(config_dir)?;
    let keychain_status = probe_keychain_status(&config.keychain_access_group);
    let anchor = PlatformTrustAnchor::new(&config.keychain_access_group);
    let trust_anchors_provisioned = anchor.verify_ready().is_ok();
    let host_x25519_pub_b64 = anchor.host_noise_static_x25519().ok().map(|secret| {
        let pub_key = x25519_public_from_secret(&secret);
        base64::engine::general_purpose::STANDARD.encode(pub_key)
    });

    let lock_dir = config_dir.join("wayloded");
    let owner = relay_running(&lock_dir).ok().flatten();
    let relay_is_running = owner.is_some();
    let relay_pid = owner.and_then(|o| o.pid);

    let approval_state = read_remote_approval_state(config_dir).unwrap_or_else(|_| {
        RemoteApprovalState::ReleasedToNative {
            reason: "state_unreadable".into(),
            updated_at_ms: now_unix_ms(),
        }
    });

    let mut paired_devices = load_paired_devices(config_dir);
    let persisted_rev = load_persisted_revocation_list(config_dir);
    let mut revocation_version = persisted_rev.as_ref().map_or(0, |r| r.version);
    if let Some(ref rev) = persisted_rev {
        for dev in &mut paired_devices {
            if rev.revoked_device_ids.iter().any(|id| id == &dev.device_id) {
                dev.revoked = true;
            }
        }
    }

    let now = now_unix_secs();
    let mut active_consents = if relay_is_running {
        match send_control_request(config_dir, &RelayControlRequest::Status) {
            Ok(RelayControlResponse::Status {
                revocation_version: daemon_rev,
                active_consents,
                ..
            }) => {
                revocation_version = revocation_version.max(daemon_rev);
                active_consents
            }
            _ => Vec::new(),
        }
    } else {
        in_process_pty_gate()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .list_active_consents(now)
    };
    active_consents.retain(|c| now < c.expires_at);

    let mut active_sessions = Vec::new();
    for item in crate::alerts::standing() {
        let label = match item.detail.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(detail) => format!("{} ({})", detail, item.session),
            None => item.session.clone(),
        };
        active_sessions.push(RemoteSessionOption {
            session_id: item.session.clone(),
            label,
        });
    }

    Ok(RemoteControlStatusSnapshot {
        config,
        keychain_status,
        trust_anchors_provisioned,
        relay_running: relay_is_running,
        relay_pid,
        approval_state,
        host_id: derive_host_id(&anchor).unwrap_or_default(),
        host_x25519_pub_b64,
        paired_devices,
        revocation_version,
        active_consents,
        active_sessions,
    })
}

/// Saves `RemoteControlConfig` atomically to `config_dir` (`0600`, `O_NOFOLLOW`).
pub fn save_remote_config_in_dir(
    config_dir: &Path,
    mut cfg: RemoteControlConfig,
) -> Result<RemoteControlStatusSnapshot, String> {
    if let Some(ref url) = cfg.relay_url {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            cfg.relay_url = None;
        } else {
            let parsed = url::Url::parse(trimmed).map_err(|e| format!("Invalid relay URL: {e}"))?;
            if parsed.scheme() != "wss" && !(parsed.scheme() == "ws" && cfg.allow_insecure_loopback)
            {
                return Err("Relay URL must use wss://".into());
            }
            if !parsed.username().is_empty() || parsed.password().is_some() {
                return Err("Relay URL must not contain credentials".into());
            }
            cfg.relay_url = Some(trimmed.to_string());
        }
    }
    if cfg.keychain_access_group.trim().is_empty() {
        cfg.keychain_access_group =
            crate::remote::config::DEFAULT_KEYCHAIN_ACCESS_GROUP.to_string();
    }
    {
        let _guard = remote_state_lock()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cfg.save_to_dir(config_dir)?;
    }
    if cfg.tier == Tier::Free || !cfg.remote_control_enabled {
        let lock_dir = config_dir.join("wayloded");
        if relay_running(&lock_dir).ok().flatten().is_some() {
            return stop_relay_sidecar_in_dir(config_dir);
        }
    }
    remote_status_in_dir(config_dir)
}

/// Generates and provisions the three 32-byte host trust anchor keys (plus the
/// Account `IdentityKey` signing seed) into macOS Data Protection Keychain or
/// Linux Secret Service via `PlatformTrustAnchor`.
pub fn provision_trust_anchors_in_dir(
    config_dir: &Path,
) -> Result<RemoteControlStatusSnapshot, String> {
    let cfg = RemoteControlConfig::load_from_dir(config_dir)?;
    let anchor = PlatformTrustAnchor::new(&cfg.keychain_access_group);

    let mut identity_seed = [0u8; 32];
    let mut host_ed25519_seed = [0u8; 32];
    let mut host_x25519_secret = [0u8; 32];
    getrandom::fill(&mut identity_seed).map_err(|e| format!("entropy error: {e}"))?;
    getrandom::fill(&mut host_ed25519_seed).map_err(|e| format!("entropy error: {e}"))?;
    getrandom::fill(&mut host_x25519_secret).map_err(|e| format!("entropy error: {e}"))?;
    let identity_pub = ed25519_public_from_secret(&identity_seed);

    anchor
        .provision_identity_seed(&identity_seed)
        .map_err(|e| e.to_string())?;
    anchor
        .provision_keys(&identity_pub, &host_ed25519_seed, &host_x25519_secret)
        .map_err(|e| e.to_string())?;

    // Initialize version-1 empty SignedRevocationList if none exists yet.
    if try_load_persisted_revocation_list(config_dir)?.is_none() {
        let now = now_unix_secs();
        if let Ok(list) = issue_revocation_list(&identity_seed, 1, now, now + 24 * 3600, Vec::new())
        {
            let _ = write_private_json(config_dir, REVOCATION_LIST_FILE, &list);
        }
    }

    remote_status_in_dir(config_dir)
}

/// Generates a pairing QR payload using the host's provisioned X25519 public key.
pub fn generate_pairing_qr_in_dir(config_dir: &Path) -> Result<PairingQrResult, String> {
    let cfg = RemoteControlConfig::load_from_dir(config_dir)?;
    if !cfg.tier.allows_remote_control() || !cfg.remote_control_enabled {
        return Err(
            "Enable Remote Control on a Pro, Team, or Enterprise tier before generating a pairing QR."
                .into(),
        );
    }
    let anchor = PlatformTrustAnchor::new(&cfg.keychain_access_group);
    let host_x25519_secret = anchor
        .host_noise_static_x25519()
        .map_err(|e| format!("Trust anchors not provisioned or locked: {e}"))?;
    let host_x25519_pub = x25519_public_from_secret(&host_x25519_secret);
    let relay_url = cfg
        .relay_url
        .as_deref()
        .filter(|u| !u.trim().is_empty())
        .unwrap_or(DEFAULT_CLOUD_RELAY_URL);
    let host_id = derive_host_id(&anchor)
        .map_err(|e| format!("Trust anchors not provisioned or locked: {e}"))?;
    build_pairing_qr_payload(&host_id, relay_url, &host_x25519_pub, now_unix_ms())
}

/// Issues a `DeviceCertificate` v2 signed by the Account `IdentityKey` seed and
/// records the paired mobile device.
pub fn pair_device_with_identity_seed(
    config_dir: &Path,
    identity_seed: &[u8; 32],
    req: &PairMobileDeviceRequest,
    now_secs: i64,
) -> Result<DeviceCertificate, String> {
    let ed_raw = base64::engine::general_purpose::STANDARD
        .decode(req.ed25519_pub_b64.trim())
        .map_err(|e| format!("invalid ed25519_pub_b64: {e}"))?;
    let ed_pub: [u8; 32] = ed_raw
        .try_into()
        .map_err(|_| "ed25519_pub_b64 must decode to exactly 32 bytes".to_string())?;
    let x_raw = base64::engine::general_purpose::STANDARD
        .decode(req.x25519_pub_b64.trim())
        .map_err(|e| format!("invalid x25519_pub_b64: {e}"))?;
    let x_pub: [u8; 32] = x_raw
        .try_into()
        .map_err(|_| "x25519_pub_b64 must decode to exactly 32 bytes".to_string())?;
    let p256_bytes = match req.approval_pub_p256_b64.as_deref().map(str::trim) {
        Some(s) if !s.is_empty() => Some(
            base64::engine::general_purpose::STANDARD
                .decode(s)
                .map_err(|e| format!("invalid approval_pub_p256_b64: {e}"))?,
        ),
        _ => None,
    };

    let ttl_days = i64::from(req.ttl_days.unwrap_or(30).clamp(1, 30));
    let cert = {
        let _guard = remote_state_lock()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let device_id = req.device_id.trim();
        if let Some(rev) = try_load_persisted_revocation_list(config_dir)? {
            if rev.revoked_device_ids.iter().any(|id| id == device_id) {
                return Err(format!(
                    "device_id '{device_id}' was previously revoked; generate a new device_id to re-pair"
                ));
            }
        }
        let cert = issue_device_certificate(
            identity_seed,
            device_id,
            DeviceKind::Mobile,
            req.name.trim(),
            &ed_pub,
            &x_pub,
            p256_bytes.as_deref(),
            now_secs,
            now_secs + ttl_days * 24 * 3600,
        )
        .map_err(|e| e.to_string())?;

        let mut devices = try_load_paired_devices(config_dir)?;
        devices.retain(|d| d.device_id != cert.device_id);
        devices.push(PairedDeviceRecord {
            device_id: cert.device_id.clone(),
            name: cert.name.clone(),
            kind: cert.kind,
            created_at: cert.created_at,
            expires_at: cert.expires_at,
            revoked: false,
            certificate: cert.clone(),
        });
        write_private_json(config_dir, PAIRED_DEVICES_FILE, &devices)?;
        cert
    };

    // Best-effort notify running relay daemon so it accepts the new mobile cert immediately.
    let _ = send_control_request(
        config_dir,
        &RelayControlRequest::RegisterPairedCert { cert: cert.clone() },
    );

    Ok(cert)
}

/// Revokes a paired device by incrementing `SignedRevocationList.version`,
/// signing via `waylode-protocol`, persisting the signed list, and notifying
/// the running daemon (which evicts the active Noise session and revokes any
/// active `PtyInputConsentToken` for that device).
pub fn revoke_device_with_identity_seed(
    config_dir: &Path,
    identity_seed: &[u8; 32],
    device_id: &str,
    now_secs: i64,
) -> Result<SignedRevocationList, String> {
    let device_id = device_id.trim();
    if device_id.is_empty() {
        return Err("device_id must not be empty".into());
    }
    let list = {
        let _guard = remote_state_lock()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let prior = try_load_persisted_revocation_list(config_dir)?;
        let next_version = prior.as_ref().map_or(1, |l| l.version.saturating_add(1));
        let mut revoked_ids = prior.map(|l| l.revoked_device_ids).unwrap_or_default();
        if !revoked_ids.iter().any(|id| id == device_id) {
            revoked_ids.push(device_id.to_string());
        }
        revoked_ids.sort();
        revoked_ids.dedup();

        let list = issue_revocation_list(
            identity_seed,
            next_version,
            now_secs,
            now_secs + 24 * 3600,
            revoked_ids,
        )
        .map_err(|e| e.to_string())?;

        write_private_json(config_dir, REVOCATION_LIST_FILE, &list)?;

        let mut devices = try_load_paired_devices(config_dir)?;
        for dev in &mut devices {
            if dev.device_id == device_id {
                dev.revoked = true;
            }
        }
        write_private_json(config_dir, PAIRED_DEVICES_FILE, &devices)?;
        list
    };

    // Also revoke any in-process fallback PTY consents for this device.
    in_process_pty_gate()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .revoke_consents_for_device(device_id);

    // Notify running relay daemon immediately so it evicts the Noise session & PTY consents.
    let _ = send_control_request(
        config_dir,
        &RelayControlRequest::ApplyRevocationList { list: list.clone() },
    );

    Ok(list)
}

/// Grants an in-memory `PtyInputConsentToken` lease (`<= 15m` TTL) for a single
/// `(session_id, mobile_device_id)` pair.
pub fn grant_pty_consent_in_dir(
    config_dir: &Path,
    session_id: &str,
    mobile_device_id: &str,
    ttl_secs: i64,
) -> Result<PtyInputConsentToken, String> {
    let cfg = RemoteControlConfig::load_from_dir(config_dir)?;
    if !cfg.pty_input_entitled {
        return Err(
            "Terminal input (pty.input) entitlement is off by default; enable it in Remote Control settings first."
                .into(),
        );
    }
    if session_id.trim().is_empty() || mobile_device_id.trim().is_empty() {
        return Err("session_id and mobile_device_id are required".into());
    }
    let clamped_ttl = ttl_secs.clamp(60, MAX_PTY_CONSENT_TTL_SECS);

    let lock_dir = config_dir.join("wayloded");
    if relay_running(&lock_dir).ok().flatten().is_some() {
        match send_control_request(
            config_dir,
            &RelayControlRequest::GrantPtyConsent {
                session_id: session_id.trim().to_string(),
                mobile_device_id: mobile_device_id.trim().to_string(),
                ttl_secs: clamped_ttl,
            },
        )? {
            RelayControlResponse::PtyConsentGranted { token } => return Ok(token),
            RelayControlResponse::Error { message } => return Err(message),
            other => {
                return Err(format!(
                    "unexpected relay control response while granting consent: {other:?}"
                ));
            }
        }
    }

    in_process_pty_gate()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .grant_desktop_consent(
            session_id.trim(),
            mobile_device_id.trim(),
            clamped_ttl,
            now_unix_secs(),
        )
        .map_err(|e| e.to_string())
}

/// Revokes an active in-memory `PtyInputConsentToken` lease.
pub fn revoke_pty_consent_in_dir(config_dir: &Path, token_id: &str) -> Result<bool, String> {
    let lock_dir = config_dir.join("wayloded");
    if relay_running(&lock_dir).ok().flatten().is_some() {
        match send_control_request(
            config_dir,
            &RelayControlRequest::RevokePtyConsent {
                token_id: token_id.to_string(),
            },
        )? {
            RelayControlResponse::PtyConsentRevoked { revoked } => return Ok(revoked),
            RelayControlResponse::Error { message } => return Err(message),
            other => {
                return Err(format!(
                    "unexpected relay control response while revoking consent: {other:?}"
                ));
            }
        }
    }
    Ok(in_process_pty_gate()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .revoke_consent(token_id))
}

/// Locates the sibling `wayloded` binary next to the current executable (or on PATH).
fn find_wayloded_binary() -> Result<PathBuf, String> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join(if cfg!(windows) {
                "wayloded.exe"
            } else {
                "wayloded"
            });
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    crate::engine::process::find_external_tool("wayloded")
        .map(PathBuf::from)
        .ok_or_else(|| "wayloded sidecar binary not found next to Waylode or on PATH".into())
}

/// Starts the standalone `wayloded --relay` sidecar for `config_dir`.
pub fn start_relay_sidecar_in_dir(
    config_dir: &Path,
) -> Result<RemoteControlStatusSnapshot, String> {
    let cfg = RemoteControlConfig::load_from_dir(config_dir)?;
    if cfg.tier == Tier::Free || !cfg.remote_control_enabled {
        return Err(
            "Remote Control requires a Pro, Team, or Enterprise tier and opt-in enabled.".into(),
        );
    }
    let lock_dir = config_dir.join("wayloded");
    if relay_running(&lock_dir).ok().flatten().is_some() {
        return remote_status_in_dir(config_dir);
    }

    use crate::procguard::LockedSpawn;
    let bin = find_wayloded_binary()?;
    let mut cmd = std::process::Command::new(&bin);
    cmd.arg("--relay")
        .arg("--config-dir")
        .arg(config_dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = cmd
        .spawn_locked()
        .map_err(|e| format!("failed to spawn {} --relay: {e}", bin.display()))?;

    // Wait briefly for the daemon to acquire wayloded-relay.lock.
    let mut started = false;
    for _ in 0..20 {
        if relay_running(&lock_dir).ok().flatten().is_some() {
            started = true;
            break;
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!(
                "wayloded --relay exited during startup ({status}); check configuration and OS keychain trust anchors"
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    if !started && relay_running(&lock_dir).ok().flatten().is_none() {
        return Err(
            "wayloded --relay did not acquire its relay lock during startup; check logs and OS keychain status"
                .into(),
        );
    }
    remote_status_in_dir(config_dir)
}

/// Stops the running `wayloded --relay` sidecar cleanly via the private control
/// socket (falling back to SIGTERM on Unix if the control socket is unreachable).
pub fn stop_relay_sidecar_in_dir(config_dir: &Path) -> Result<RemoteControlStatusSnapshot, String> {
    let _ = send_control_request(config_dir, &RelayControlRequest::Shutdown);

    #[cfg(unix)]
    {
        let lock_dir = config_dir.join("wayloded");
        for _ in 0..10 {
            if relay_running(&lock_dir).ok().flatten().is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        if let Ok(Some(owner)) = relay_running(&lock_dir) {
            // Through the one guarded primitive: it refuses an id that is not
            // an ordinary pid or is this process, signals only while the
            // process still has the start time read here, and logs the signal.
            let start_of = |pid: i32| {
                u32::try_from(pid)
                    .ok()
                    .and_then(crate::sysload::procscan::process_start_us)
            };
            let pid = owner.pid.and_then(|pid| i32::try_from(pid).ok());
            if let Some((pid, started_us)) = pid.and_then(|pid| Some((pid, start_of(pid)?))) {
                let _ = crate::procguard::signal::signal_process(
                    pid,
                    started_us,
                    &start_of,
                    libc::SIGTERM,
                    "Remote Control relay stop",
                );
            }
        }
    }
    remote_status_in_dir(config_dir)
}

#[cfg(feature = "gui")]
fn resolve_desktop_config_dir() -> Result<PathBuf, String> {
    crate::tool_config::default_config_dir()
        .ok_or_else(|| "could not resolve Waylode config directory".into())
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_remote_status() -> Result<RemoteControlStatusSnapshot, String> {
    let dir = resolve_desktop_config_dir()?;
    remote_status_in_dir(&dir)
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_remote_config_save(
    config: RemoteControlConfig,
) -> Result<RemoteControlStatusSnapshot, String> {
    let dir = resolve_desktop_config_dir()?;
    save_remote_config_in_dir(&dir, config)
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_remote_provision_trust_anchors() -> Result<RemoteControlStatusSnapshot, String> {
    let dir = resolve_desktop_config_dir()?;
    provision_trust_anchors_in_dir(&dir)
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_remote_relay_start() -> Result<RemoteControlStatusSnapshot, String> {
    let dir = resolve_desktop_config_dir()?;
    start_relay_sidecar_in_dir(&dir)
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_remote_relay_stop() -> Result<RemoteControlStatusSnapshot, String> {
    let dir = resolve_desktop_config_dir()?;
    stop_relay_sidecar_in_dir(&dir)
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_remote_pairing_qr_generate() -> Result<PairingQrResult, String> {
    let dir = resolve_desktop_config_dir()?;
    generate_pairing_qr_in_dir(&dir)
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_remote_pair_device(
    request: PairMobileDeviceRequest,
) -> Result<PairMobileDeviceResult, String> {
    let dir = resolve_desktop_config_dir()?;
    let cfg = RemoteControlConfig::load_from_dir(&dir)?;
    let anchor = PlatformTrustAnchor::new(&cfg.keychain_access_group);
    let identity_seed = anchor
        .identity_ed25519_seed()
        .map_err(|e| format!("Identity signing key unavailable in OS Keychain: {e}"))?;
    let certificate =
        pair_device_with_identity_seed(&dir, &identity_seed, &request, now_unix_secs())?;
    let status = remote_status_in_dir(&dir)?;
    Ok(PairMobileDeviceResult {
        certificate,
        status,
    })
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_remote_revoke_device(device_id: String) -> Result<RemoteControlStatusSnapshot, String> {
    let dir = resolve_desktop_config_dir()?;
    let cfg = RemoteControlConfig::load_from_dir(&dir)?;
    let anchor = PlatformTrustAnchor::new(&cfg.keychain_access_group);
    let identity_seed = anchor
        .identity_ed25519_seed()
        .map_err(|e| format!("Identity signing key unavailable in OS Keychain: {e}"))?;
    let _ = revoke_device_with_identity_seed(&dir, &identity_seed, &device_id, now_unix_secs())?;
    remote_status_in_dir(&dir)
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_remote_pty_consent_grant(
    session_id: String,
    mobile_device_id: String,
    ttl_secs: i64,
) -> Result<PtyInputConsentToken, String> {
    let dir = resolve_desktop_config_dir()?;
    grant_pty_consent_in_dir(&dir, &session_id, &mobile_device_id, ttl_secs)
}

#[cfg(feature = "gui")]
#[tauri::command]
pub fn cmd_remote_pty_consent_revoke(token_id: String) -> Result<bool, String> {
    let dir = resolve_desktop_config_dir()?;
    revoke_pty_consent_in_dir(&dir, &token_id)
}
