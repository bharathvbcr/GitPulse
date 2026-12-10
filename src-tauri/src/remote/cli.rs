//! CLI provisioning subcommands for `wayloded relay`:
//! - `wayloded relay init` — generates keys, writes OS Keychain / Secret Service trust
//!   anchors, saves `remote-control.json` (`0600`, `O_NOFOLLOW`), and initializes a signed
//!   version-1 `SignedRevocationList`.
//! - `wayloded relay pair` — emits a mobile-compatible pairing QR payload + terminal QR
//!   (and optionally signs & enrolls a `DeviceCertificate` v2).
//! - `wayloded relay revoke <device-id>` — signs an updated `SignedRevocationList`,
//!   persists it atomically, and pushes live eviction over `relay-control.sock`.
//! - `wayloded relay grant-pty <session-id> <device-id>` — requests an in-memory,
//!   time-boxed (`<= 15 min`) `PtyInputConsentToken` from the running daemon over
//!   `relay-control.sock` (NEVER persisted to disk).

use crate::remote::config::{
    RemoteControlConfig, Tier, DEFAULT_CLOUD_RELAY_URL, DEFAULT_KEYCHAIN_ACCESS_GROUP,
};
use crate::remote::control_socket::{
    send_control_request, RelayControlRequest, RelayControlResponse,
};
use crate::remote::pty_gate::MAX_PTY_CONSENT_TTL_SECS;
use crate::remote::qr::render_unicode_qr;
use crate::remote::revocations::{
    issue_device_certificate, issue_revocation_list, verify_device_certificate,
    verify_revocation_list, DeviceCertificate, DeviceKind, PlatformTrustAnchor, RevocationPolicy,
    SignedRevocationList, TrustAnchorError, TrustAnchorProvider,
};
use crate::remote::tunnel::{now_unix_ms, now_unix_secs};
use base64::Engine as _;
use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use waylode_protocol::crypto::x25519_public_from_secret;
use zeroize::Zeroizing;

/// Subdirectory inside `<config_dir>/wayloded/` for non-secret relay metadata
/// (`paired-devices.json`, `revocation-list.json`).
pub const RELAY_STATE_SUBDIR: &str = "relay";
pub const PAIRED_DEVICES_FILE: &str = "paired-devices.json";
pub const REVOCATION_LIST_FILE: &str = "revocation-list.json";

/// Default pairing QR TTL (5 minutes; mobile caps at 10 minutes).
pub const DEFAULT_PAIRING_TTL_SECS: i64 = 5 * 60;
/// Maximum pairing QR TTL enforced by `apps/mobile/src/protocol/types.ts`.
pub const MAX_PAIRING_TTL_SECS: i64 = 10 * 60;
/// Validity window for locally issued `SignedRevocationList` snapshots (7 days).
pub const REVOCATION_LIST_TTL_SECS: i64 = 7 * 24 * 3600;
/// Default validity window for issued mobile `DeviceCertificate`s (30 days max per protocol).
pub const DEVICE_CERT_TTL_SECS: i64 = waylode_protocol::wire::MAX_CERT_TTL_SECS;

/// Pairing QR JSON payload matching `apps/mobile/src/protocol/types.ts:parsePairingQrPayload`.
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

/// Options for `wayloded relay init`.
#[derive(Debug, Clone)]
pub struct RelayInitOptions {
    pub tier: Tier,
    pub relay_url: Option<String>,
    pub enable: bool,
    pub pty_input_entitled: bool,
    pub keychain_access_group: String,
    pub host_device_id: Option<String>,
}

impl Default for RelayInitOptions {
    fn default() -> Self {
        Self {
            tier: Tier::Pro,
            relay_url: None,
            enable: true,
            pty_input_entitled: false,
            keychain_access_group: DEFAULT_KEYCHAIN_ACCESS_GROUP.to_string(),
            host_device_id: None,
        }
    }
}

/// Result summary emitted by `wayloded relay init`.
#[derive(Debug, Clone, Serialize)]
pub struct RelayInitResult {
    pub host_device_id: String,
    pub tier: String,
    pub relay_url: String,
    pub remote_control_enabled: bool,
    pub keychain_access_group: String,
    pub identity_pub_ed25519_b64: String,
    pub host_x25519_pub_b64: String,
    pub config_path: PathBuf,
    pub revocation_version: u64,
}

/// Options for `wayloded relay pair`.
#[derive(Debug, Clone)]
pub struct RelayPairOptions {
    pub ttl_secs: i64,
    /// Optional non-interactive device enrollment parameters.
    pub enroll_device_id: Option<String>,
    pub enroll_noise_pub_b64: Option<String>,
    pub enroll_p256_pub_b64: Option<String>,
}

impl Default for RelayPairOptions {
    fn default() -> Self {
        Self {
            ttl_secs: DEFAULT_PAIRING_TTL_SECS,
            enroll_device_id: None,
            enroll_noise_pub_b64: None,
            enroll_p256_pub_b64: None,
        }
    }
}

/// Result of `wayloded relay pair`.
#[derive(Debug, Clone, Serialize)]
pub struct RelayPairResult {
    pub payload: PairingQrPayload,
    pub qr_json: String,
    pub qr_unicode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enrolled_cert: Option<DeviceCertificate>,
    pub daemon_notified: bool,
}

/// Result of `wayloded relay revoke <device-id>`.
#[derive(Debug, Clone, Serialize)]
pub struct RelayRevokeResult {
    pub device_id: String,
    pub revocation_version: u64,
    pub revoked_count: usize,
    pub daemon_notified: bool,
    pub evicted_sessions: usize,
}

/// Provisioning writer abstraction so unit tests can exercise `relay_init`,
/// `relay_pair`, and `relay_revoke` without requiring a live macOS Keychain or
/// Linux D-Bus Secret Service. Production ALWAYS uses [`PlatformTrustAnchor`].
pub trait TrustAnchorProvisioner: TrustAnchorProvider {
    fn provision_all(
        &self,
        identity_seed: &[u8; 32],
        identity_pub: &[u8; 32],
        host_ed25519_seed: &[u8; 32],
        host_noise_static_x25519: &[u8; 32],
    ) -> Result<(), TrustAnchorError>;

    fn identity_ed25519_seed(&self) -> Result<Zeroizing<[u8; 32]>, TrustAnchorError>;
}

impl TrustAnchorProvisioner for PlatformTrustAnchor {
    fn provision_all(
        &self,
        identity_seed: &[u8; 32],
        identity_pub: &[u8; 32],
        host_ed25519_seed: &[u8; 32],
        host_noise_static_x25519: &[u8; 32],
    ) -> Result<(), TrustAnchorError> {
        self.provision_keys(
            identity_seed,
            identity_pub,
            host_ed25519_seed,
            host_noise_static_x25519,
        )
    }

    fn identity_ed25519_seed(&self) -> Result<Zeroizing<[u8; 32]>, TrustAnchorError> {
        self.read_identity_seed()
    }
}

pub fn relay_state_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("wayloded").join(RELAY_STATE_SUBDIR)
}

/// Atomically writes `bytes` to `dest` with `0600` permissions and `O_NOFOLLOW`.
pub(crate) fn atomic_write_private(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write as _;

    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }

    if let Ok(meta) = std::fs::symlink_metadata(dest) {
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(format!(
                "refusing to overwrite symlinked or non-regular file {}",
                dest.display()
            ));
        }
    }

    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let file_name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("relay-state");
    let tmp_path = dest.with_file_name(format!(".{file_name}.tmp.{}.{nonce}", std::process::id()));

    let mut open_opts = std::fs::OpenOptions::new();
    open_opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        open_opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }

    let mut file = open_opts
        .open(&tmp_path)
        .map_err(|e| format!("failed to create temp file {}: {e}", tmp_path.display()))?;
    if let Err(e) = file.write_all(bytes).and_then(|_| file.sync_all()) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("failed to write {}: {e}", tmp_path.display()));
    }
    drop(file);

    if let Err(e) = std::fs::rename(&tmp_path, dest) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("failed to rename to {}: {e}", dest.display()));
    }
    Ok(())
}

/// Loads persisted `SignedRevocationList` from `<config_dir>/wayloded/relay/revocation-list.json`.
pub fn load_persisted_revocation_list(
    config_dir: &Path,
) -> Result<Option<SignedRevocationList>, String> {
    let path = relay_state_dir(config_dir).join(REVOCATION_LIST_FILE);
    match std::fs::symlink_metadata(&path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(format!(
                    "refusing symlinked or non-regular revocation list {}",
                    path.display()
                ));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("stat {}: {e}", path.display())),
    }
    let raw = std::fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let list: SignedRevocationList =
        serde_json::from_slice(&raw).map_err(|e| format!("parse {}: {e}", path.display()))?;
    Ok(Some(list))
}

/// Persists `SignedRevocationList` atomically (`0600`, `O_NOFOLLOW`).
pub fn save_persisted_revocation_list(
    config_dir: &Path,
    list: &SignedRevocationList,
) -> Result<PathBuf, String> {
    let path = relay_state_dir(config_dir).join(REVOCATION_LIST_FILE);
    let bytes =
        serde_json::to_vec_pretty(list).map_err(|e| format!("serialize revocation list: {e}"))?;
    atomic_write_private(&path, &bytes)?;
    Ok(path)
}

/// Loads paired mobile `DeviceCertificate`s from `<config_dir>/wayloded/relay/paired-devices.json`.
pub fn load_paired_devices(config_dir: &Path) -> Result<Vec<DeviceCertificate>, String> {
    let path = relay_state_dir(config_dir).join(PAIRED_DEVICES_FILE);
    match std::fs::symlink_metadata(&path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(format!(
                    "refusing symlinked or non-regular paired devices file {}",
                    path.display()
                ));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("stat {}: {e}", path.display())),
    }
    let raw = std::fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    serde_json::from_slice(&raw).map_err(|e| format!("parse {}: {e}", path.display()))
}

/// Persists paired mobile `DeviceCertificate`s atomically (`0600`, `O_NOFOLLOW`).
pub fn save_paired_devices(
    config_dir: &Path,
    certs: &[DeviceCertificate],
) -> Result<PathBuf, String> {
    let path = relay_state_dir(config_dir).join(PAIRED_DEVICES_FILE);
    let bytes =
        serde_json::to_vec_pretty(certs).map_err(|e| format!("serialize paired devices: {e}"))?;
    atomic_write_private(&path, &bytes)?;
    Ok(path)
}

fn random_bytes_32() -> Result<Zeroizing<[u8; 32]>, String> {
    let mut buf = Zeroizing::new([0u8; 32]);
    getrandom::fill(buf.as_mut()).map_err(|e| format!("CSPRNG failure: {e}"))?;
    Ok(buf)
}

fn generate_host_device_id() -> Result<String, String> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|e| format!("CSPRNG failure: {e}"))?;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("host-{hex}"))
}

fn generate_safety_code() -> Result<String, String> {
    let mut bytes = [0u8; 4];
    getrandom::fill(&mut bytes).map_err(|e| format!("CSPRNG failure: {e}"))?;
    let n = u32::from_le_bytes(bytes) % 1_000_000;
    Ok(format!("{:03}-{:03}", n / 1000, n % 1000))
}

/// Runs `wayloded relay init` with the production [`PlatformTrustAnchor`].
pub fn run_relay_init(
    config_dir: &Path,
    opts: &RelayInitOptions,
) -> Result<RelayInitResult, String> {
    let anchor = PlatformTrustAnchor::new(&opts.keychain_access_group);
    run_relay_init_with_provisioner(config_dir, opts, &anchor)
}

/// Core `relay init` logic parameterized over [`TrustAnchorProvisioner`].
pub fn run_relay_init_with_provisioner(
    config_dir: &Path,
    opts: &RelayInitOptions,
    provisioner: &dyn TrustAnchorProvisioner,
) -> Result<RelayInitResult, String> {
    let mut cfg = RemoteControlConfig::load_from_dir(config_dir).unwrap_or_default();

    let host_device_id = match &opts.host_device_id {
        Some(id) if !id.trim().is_empty() => id.trim().to_string(),
        _ => match &cfg.host_device_id {
            Some(existing) if !existing.trim().is_empty() => existing.clone(),
            _ => generate_host_device_id()?,
        },
    };

    let identity_seed = random_bytes_32()?;
    let identity_signing = SigningKey::from_bytes(&identity_seed);
    let identity_pub: [u8; 32] = identity_signing.verifying_key().to_bytes();
    let host_ed25519_seed = random_bytes_32()?;
    let host_noise_x25519 = random_bytes_32()?;

    provisioner
        .provision_all(
            &identity_seed,
            &identity_pub,
            &host_ed25519_seed,
            &host_noise_x25519,
        )
        .map_err(|e| format!("failed to provision OS trust anchor: {e}"))?;

    let host_x25519_pub = x25519_public_from_secret(&host_noise_x25519);

    cfg.tier = opts.tier;
    cfg.remote_control_enabled = opts.enable;
    cfg.pty_input_entitled = opts.pty_input_entitled;
    cfg.keychain_access_group = opts.keychain_access_group.clone();
    cfg.host_device_id = Some(host_device_id.clone());
    if let Some(url) = &opts.relay_url {
        if !url.trim().is_empty() {
            cfg.relay_url = Some(url.trim().to_string());
        }
    }

    let config_path = cfg.save_to_dir(config_dir)?;

    // Issue initial signed version-1 revocation list so the host starts with a
    // verified, non-stale revocation cache immediately.
    let now = now_unix_secs();
    let initial_rev = issue_revocation_list(
        &identity_seed,
        1,
        now,
        now + REVOCATION_LIST_TTL_SECS,
        Vec::new(),
    )
    .map_err(|e| format!("failed to sign initial revocation list: {e}"))?;
    save_persisted_revocation_list(config_dir, &initial_rev)?;

    let effective_relay_url = cfg
        .relay_url
        .clone()
        .unwrap_or_else(|| DEFAULT_CLOUD_RELAY_URL.to_string());

    Ok(RelayInitResult {
        host_device_id,
        tier: cfg.tier.as_str().to_string(),
        relay_url: effective_relay_url,
        remote_control_enabled: cfg.remote_control_enabled,
        keychain_access_group: cfg.keychain_access_group,
        identity_pub_ed25519_b64: base64::engine::general_purpose::STANDARD.encode(identity_pub),
        host_x25519_pub_b64: base64::engine::general_purpose::STANDARD.encode(host_x25519_pub),
        config_path,
        revocation_version: initial_rev.version,
    })
}

/// Runs `wayloded relay pair` with the production [`PlatformTrustAnchor`].
pub fn run_relay_pair(
    config_dir: &Path,
    opts: &RelayPairOptions,
) -> Result<RelayPairResult, String> {
    let cfg = RemoteControlConfig::load_from_dir(config_dir)?;
    let anchor = PlatformTrustAnchor::new(&cfg.keychain_access_group);
    run_relay_pair_with_provisioner(config_dir, &cfg, opts, &anchor)
}

/// Core `relay pair` logic parameterized over [`TrustAnchorProvisioner`].
pub fn run_relay_pair_with_provisioner(
    config_dir: &Path,
    cfg: &RemoteControlConfig,
    opts: &RelayPairOptions,
    provisioner: &dyn TrustAnchorProvisioner,
) -> Result<RelayPairResult, String> {
    let ttl_secs = opts.ttl_secs.clamp(30, MAX_PAIRING_TTL_SECS);
    let host_id = cfg
        .host_device_id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            "host_device_id is not configured; run `wayloded relay init` first".to_string()
        })?;
    let relay_url = cfg
        .relay_url
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_CLOUD_RELAY_URL.to_string());

    let host_noise_secret = provisioner
        .host_noise_static_x25519()
        .map_err(|e| format!("cannot read host Noise static key from OS trust anchor: {e}"))?;
    let host_x25519_pub = x25519_public_from_secret(&host_noise_secret);
    let host_x25519_pub_b64 = base64::engine::general_purpose::STANDARD.encode(host_x25519_pub);

    let token_bytes = random_bytes_32()?;
    let pairing_token =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(token_bytes.as_ref());
    let safety_code = generate_safety_code()?;
    let expires_at_ms = now_unix_ms() + ttl_secs * 1000;

    let payload = PairingQrPayload {
        v: 1,
        host_id,
        relay_url,
        host_x25519_pub_b64,
        pairing_token,
        safety_code,
        expires_at_ms,
    };
    let qr_json =
        serde_json::to_string(&payload).map_err(|e| format!("serialize pairing payload: {e}"))?;
    let qr_unicode = render_unicode_qr(&qr_json)?;

    // Optional non-interactive certificate signing & enrollment.
    let mut enrolled_cert = None;
    let mut daemon_notified = false;
    if let Some(dev_id) = opts
        .enroll_device_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        let noise_b64 = opts.enroll_noise_pub_b64.as_deref().ok_or_else(|| {
            "--noise-pub-b64 is required when enrolling a device with --device-id".to_string()
        })?;
        let p256_b64 = opts.enroll_p256_pub_b64.as_deref().ok_or_else(|| {
            "--p256-pub-b64 is required when enrolling a device with --device-id".to_string()
        })?;
        let noise_raw = base64::engine::general_purpose::STANDARD
            .decode(noise_b64.trim())
            .map_err(|e| format!("invalid --noise-pub-b64: {e}"))?;
        let noise_arr: [u8; 32] = noise_raw
            .try_into()
            .map_err(|_| "--noise-pub-b64 must decode to 32 bytes".to_string())?;
        let p256_raw = base64::engine::general_purpose::STANDARD
            .decode(p256_b64.trim())
            .map_err(|e| format!("invalid --p256-pub-b64: {e}"))?;
        let identity_seed = provisioner
            .identity_ed25519_seed()
            .map_err(|e| format!("cannot read Account IdentityKey seed: {e}"))?;
        let identity_pub = provisioner
            .pinned_identity_key_ed25519()
            .map_err(|e| format!("cannot read Account IdentityKey pubkey: {e}"))?;

        let now = now_unix_secs();
        let cert = issue_device_certificate(
            &identity_seed,
            dev_id.trim(),
            DeviceKind::Mobile,
            dev_id.trim(),
            &identity_pub,
            &noise_arr,
            Some(&p256_raw),
            now,
            now + DEVICE_CERT_TTL_SECS,
        )
        .map_err(|e| format!("failed to issue DeviceCertificate: {e}"))?;

        // Verify against our persisted revocation list before saving.
        if let Some(rev) = load_persisted_revocation_list(config_dir)? {
            verify_device_certificate(
                &cert,
                &identity_pub,
                RevocationPolicy::Enforced {
                    list: &rev,
                    min_version: rev.version,
                },
                now,
            )
            .map_err(|e| format!("newly issued certificate failed verification: {e}"))?;
        }

        let mut certs = load_paired_devices(config_dir)?;
        certs.retain(|c| c.device_id != cert.device_id);
        certs.push(cert.clone());
        save_paired_devices(config_dir, &certs)?;

        if let Ok(RelayControlResponse::CertEnrolled { .. }) = send_control_request(
            config_dir,
            &RelayControlRequest::EnrollCert { cert: cert.clone() },
        ) {
            daemon_notified = true;
        }
        enrolled_cert = Some(cert);
    }

    Ok(RelayPairResult {
        payload,
        qr_json,
        qr_unicode,
        enrolled_cert,
        daemon_notified,
    })
}

/// Runs `wayloded relay revoke <device-id>` with the production [`PlatformTrustAnchor`].
pub fn run_relay_revoke(config_dir: &Path, device_id: &str) -> Result<RelayRevokeResult, String> {
    let cfg = RemoteControlConfig::load_from_dir(config_dir)?;
    let anchor = PlatformTrustAnchor::new(&cfg.keychain_access_group);
    run_relay_revoke_with_provisioner(config_dir, device_id, &anchor)
}

/// Core `relay revoke` logic parameterized over [`TrustAnchorProvisioner`].
pub fn run_relay_revoke_with_provisioner(
    config_dir: &Path,
    device_id: &str,
    provisioner: &dyn TrustAnchorProvisioner,
) -> Result<RelayRevokeResult, String> {
    let device_id = device_id.trim();
    if device_id.is_empty() {
        return Err("device-id must not be empty".into());
    }

    let identity_seed = provisioner
        .identity_ed25519_seed()
        .map_err(|e| format!("cannot read Account IdentityKey seed from OS trust anchor: {e}"))?;
    let identity_pub = provisioner
        .pinned_identity_key_ed25519()
        .map_err(|e| format!("cannot read Account IdentityKey pubkey from OS trust anchor: {e}"))?;

    let now = now_unix_secs();
    let (next_version, mut revoked_ids) = match load_persisted_revocation_list(config_dir)? {
        Some(existing) => {
            // Verify existing list before building on top of it (ignore expiry so
            // revocation still works after an offline period).
            let _ = verify_revocation_list(&existing, &identity_pub, 0, existing.issued_at);
            (existing.version + 1, existing.revoked_device_ids)
        }
        None => (1, Vec::new()),
    };

    if !revoked_ids.iter().any(|id| id == device_id) {
        revoked_ids.push(device_id.to_string());
    }

    let signed = issue_revocation_list(
        &identity_seed,
        next_version,
        now,
        now + REVOCATION_LIST_TTL_SECS,
        revoked_ids.clone(),
    )
    .map_err(|e| format!("failed to sign revocation list: {e}"))?;

    save_persisted_revocation_list(config_dir, &signed)?;

    // Also prune the revoked device from paired-devices.json.
    if let Ok(mut certs) = load_paired_devices(config_dir) {
        let before = certs.len();
        certs.retain(|c| c.device_id != device_id);
        if certs.len() != before {
            let _ = save_paired_devices(config_dir, &certs);
        }
    }

    let mut daemon_notified = false;
    let mut evicted_sessions = 0usize;
    match send_control_request(
        config_dir,
        &RelayControlRequest::RevokeDevice {
            device_id: device_id.to_string(),
            list: signed,
        },
    ) {
        Ok(RelayControlResponse::DeviceRevoked {
            evicted_sessions: evicted,
            ..
        }) => {
            daemon_notified = true;
            evicted_sessions = evicted;
        }
        Ok(RelayControlResponse::Error { message }) => {
            return Err(format!("running daemon rejected revocation: {message}"));
        }
        Ok(_) | Err(_) => {
            // Daemon is not running; persisted revocation list will take effect on next start.
        }
    }

    Ok(RelayRevokeResult {
        device_id: device_id.to_string(),
        revocation_version: next_version,
        revoked_count: revoked_ids.len(),
        daemon_notified,
        evicted_sessions,
    })
}

/// Runs `wayloded relay grant-pty <session-id> <device-id> [--ttl <secs>]`.
///
/// Communicates exclusively with the running daemon over `relay-control.sock`.
/// Consent leases are strictly in-memory and NEVER written to disk.
pub fn run_relay_grant_pty(
    config_dir: &Path,
    session_id: &str,
    device_id: &str,
    ttl_secs: i64,
) -> Result<crate::remote::pty_gate::PtyInputConsentToken, String> {
    let session_id = session_id.trim();
    let device_id = device_id.trim();
    if session_id.is_empty() {
        return Err("session-id must not be empty".into());
    }
    if device_id.is_empty() {
        return Err("device-id must not be empty".into());
    }
    if ttl_secs <= 0 || ttl_secs > MAX_PTY_CONSENT_TTL_SECS {
        return Err(format!(
            "ttl must be between 1 and {MAX_PTY_CONSENT_TTL_SECS} seconds (15 minutes), got {ttl_secs}"
        ));
    }

    match send_control_request(
        config_dir,
        &RelayControlRequest::GrantPty {
            session_id: session_id.to_string(),
            mobile_device_id: device_id.to_string(),
            ttl_secs,
        },
    )? {
        RelayControlResponse::PtyGranted { token } => Ok(token),
        RelayControlResponse::Error { message } => Err(message),
        other => Err(format!("unexpected control socket response: {other:?}")),
    }
}
