//! Host revocation list cache and OS Keychain-backed trust anchors
//! (Opus R3, board #15, and board #31).
//!
//! All certificate, revocation-list, and signature verification delegates
//! strictly to the single audited `waylode-protocol` crate (zero local
//! crypto reimplementation).
//!
//! # Security Invariant (Opus Board #15 & #31)
//!
//! Agents run as the same UID as Waylode, so an agent-writable `0600` file
//! MUST NEVER be trusted as the root of trust for the Account `IdentityKey` or
//! paired mobile P-256 approval keys.
//! - Production (`run_relay_mode`) uses [`PlatformTrustAnchor`] backed by the
//!   macOS Data Protection Keychain Access Group (`SecItemCopyMatching` with
//!   `kSecUseDataProtectionKeychain = kCFBooleanTrue` + `kSecAttrAccessGroup`,
//!   preceded by a non-blocking `<1ms` lock check) or Linux Secret Service.
//! - If no real platform trust anchor is provisioned or the Keychain is locked,
//!   [`PlatformTrustAnchor`] fails closed (`TrustAnchorError::Unavailable` /
//!   `KeychainLocked`) and `wayloded --relay` refuses with exit code `4`.
//! - [`InMemoryTrustAnchor`] is strictly `#[cfg(test)]`-only.

use crate::remote::config::{
    probe_keychain_status_with_hardware_policy, probe_trust_anchor_backend, KeychainStatus,
    TrustAnchorBackend,
};
use std::collections::HashSet;
use std::time::Duration;
pub use waylode_protocol::crypto::{
    issue_device_certificate, issue_revocation_list, verify_device_certificate,
    verify_revocation_list, RevocationPolicy,
};
pub use waylode_protocol::wire::{DeviceCertificate, DeviceKind, SignedRevocationList};
use waylode_protocol::ProtocolError;
use zeroize::Zeroizing;

/// Default staleness ceiling for the host's cached revocation list (15 minutes).
pub const DEFAULT_REVOCATION_STALE_TTL: Duration = Duration::from_secs(15 * 60);

/// Keychain service identifier for Waylode remote-control trust anchors.
pub const TRUST_ANCHOR_SERVICE: &str = "com.gitpulse.desktop.remote-trust";
/// Keychain account name storing the 32-byte pinned Account IdentityKey Ed25519 pubkey.
pub const IDENTITY_PUB_ACCOUNT: &str = "account-identity-ed25519-pub";
/// Keychain account name storing the 32-byte host device Ed25519 signing seed.
pub const HOST_ED25519_SEED_ACCOUNT: &str = "host-device-ed25519-seed";
/// Keychain account name storing the 32-byte host static X25519 Noise IK secret.
pub const HOST_NOISE_X25519_ACCOUNT: &str = "host-noise-static-x25519";

/// Errors produced when loading trust anchors from the platform Keychain / TPM / CNG.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustAnchorError {
    KeychainLocked(String),
    Unavailable(String),
    InvalidKeyMaterial(String),
    ExportForbidden(String),
}

impl std::fmt::Display for TrustAnchorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TrustAnchorError::KeychainLocked(msg) => write!(f, "keychain_locked: {msg}"),
            TrustAnchorError::Unavailable(msg) => write!(f, "trust_anchor_unavailable: {msg}"),
            TrustAnchorError::InvalidKeyMaterial(msg) => write!(f, "invalid key material: {msg}"),
            TrustAnchorError::ExportForbidden(msg) => {
                write!(f, "trust_anchor_export_forbidden: {msg}")
            }
        }
    }
}

impl std::error::Error for TrustAnchorError {}

/// Source of pinned trust anchors and host secrets (OS Keychain / TPM 2.0 /
/// Windows CNG / Secret Service in production; never an agent-writable `0600` file).
pub trait TrustAnchorProvider: Send + Sync {
    /// Non-blocking Keychain / TPM / CNG status check.
    fn keychain_status(&self) -> KeychainStatus;
    /// Pinned Account `IdentityKey` Ed25519 public key (32 bytes) to which all
    /// `DeviceCertificate`s and `SignedRevocationList`s chain.
    fn pinned_identity_key_ed25519(&self) -> Result<[u8; 32], TrustAnchorError>;
    /// This host device's Ed25519 signing seed (32 bytes) for relay WS auth.
    fn host_device_ed25519_seed(&self) -> Result<Zeroizing<[u8; 32]>, TrustAnchorError>;
    /// This host device's static X25519 secret key (32 bytes) for Noise `IK`.
    fn host_noise_static_x25519(&self) -> Result<Zeroizing<[u8; 32]>, TrustAnchorError>;

    /// Verifies that every required trust anchor and host secret is present and
    /// readable without prompting. Fails closed on locked/missing anchors.
    fn verify_ready(&self) -> Result<(), TrustAnchorError> {
        match self.keychain_status() {
            KeychainStatus::Unlocked { .. } => {}
            KeychainStatus::KeychainLocked { reason } => {
                return Err(TrustAnchorError::KeychainLocked(reason));
            }
            KeychainStatus::Unavailable { reason } => {
                return Err(TrustAnchorError::Unavailable(reason));
            }
        }
        let _ = self.pinned_identity_key_ed25519()?;
        let _ = self.host_device_ed25519_seed()?;
        let _ = self.host_noise_static_x25519()?;
        Ok(())
    }
}

/// Production OS-backed trust anchor provider.
///
/// - **macOS**: queries the Data Protection Keychain (`kSecUseDataProtectionKeychain`)
///   scoped to `access_group` via Security.framework `SecItemCopyMatching`,
///   after a non-blocking `<1ms` lock check (`probe_keychain_status`).
/// - **Linux**: seals and unseals trust anchors via TPM 2.0 (`/dev/tpmrm0` /
///   PKCS#11) with `fixedTPM | fixedParent` (non-exportable), falling back to
///   Freedesktop Secret Service (`secret-tool`) only when `require_hardware` is
///   `false`. Never stores plaintext keys in agent-writable files.
/// - **Windows**: seals and unseals trust anchors via Windows CNG
///   `MS_PLATFORM_CRYPTO_PROVIDER` (`NCRYPT_EXPORT_POLICY_PROPERTY = 0`),
///   falling back to DPAPI (`CRYPTPROTECT_UI_FORBIDDEN`) only when
///   `require_hardware` is `false`.
#[derive(Debug, Clone)]
pub struct PlatformTrustAnchor {
    access_group: String,
    service: String,
    require_hardware: bool,
}

impl PlatformTrustAnchor {
    pub fn new(access_group: impl Into<String>) -> Self {
        Self::with_hardware_requirement(access_group, false)
    }

    pub fn with_hardware_requirement(
        access_group: impl Into<String>,
        require_hardware: bool,
    ) -> Self {
        Self {
            access_group: access_group.into(),
            service: TRUST_ANCHOR_SERVICE.to_string(),
            require_hardware,
        }
    }

    pub fn access_group(&self) -> &str {
        &self.access_group
    }

    pub fn require_hardware_trust_anchor(&self) -> bool {
        self.require_hardware
    }

    pub fn backend(&self) -> TrustAnchorBackend {
        probe_trust_anchor_backend()
    }

    /// Always rejects attempts to export raw private key material from
    /// hardware-bound trust anchors (TPM 2.0 `fixedTPM | fixedParent`,
    /// Windows CNG `NCRYPT_ALLOW_EXPORT_NONE`, macOS Data Protection).
    pub fn export_private_key(&self, account: &str) -> Result<Vec<u8>, TrustAnchorError> {
        Err(TrustAnchorError::ExportForbidden(format!(
            "private key export is forbidden for trust anchor '{account}' on backend {:?}",
            self.backend()
        )))
    }

    /// Seals a 32-byte trust anchor secret into the active hardware trust anchor
    /// (TPM 2.0 / Windows CNG Platform Crypto Provider) or allowed OS keystore.
    pub fn seal_anchor_32(&self, account: &str, bytes: &[u8; 32]) -> Result<(), TrustAnchorError> {
        match self.keychain_status() {
            KeychainStatus::Unlocked { .. } => {}
            KeychainStatus::KeychainLocked { reason } => {
                return Err(TrustAnchorError::KeychainLocked(reason));
            }
            KeychainStatus::Unavailable { reason } => {
                return Err(TrustAnchorError::Unavailable(reason));
            }
        }
        #[cfg(target_os = "linux")]
        {
            linux_tpm2::seal_item_32(
                &self.access_group,
                &self.service,
                account,
                bytes,
                self.require_hardware,
            )
        }
        #[cfg(target_os = "windows")]
        {
            windows_cng::seal_item_32(
                &self.access_group,
                &self.service,
                account,
                bytes,
                self.require_hardware,
            )
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            let _ = (account, bytes);
            Err(TrustAnchorError::Unavailable(
                "seal_anchor_32 is handled by platform Keychain provisioning on this OS".into(),
            ))
        }
    }

    fn read_fixed_32(&self, account: &str) -> Result<Zeroizing<[u8; 32]>, TrustAnchorError> {
        match self.keychain_status() {
            KeychainStatus::Unlocked { .. } => {}
            KeychainStatus::KeychainLocked { reason } => {
                return Err(TrustAnchorError::KeychainLocked(reason));
            }
            KeychainStatus::Unavailable { reason } => {
                return Err(TrustAnchorError::Unavailable(reason));
            }
        }
        #[cfg(target_os = "macos")]
        {
            macos_data_protection::read_item_32(&self.access_group, &self.service, account)
        }
        #[cfg(target_os = "linux")]
        {
            linux_tpm2::unseal_item_32(
                &self.access_group,
                &self.service,
                account,
                self.require_hardware,
            )
        }
        #[cfg(target_os = "windows")]
        {
            windows_cng::unseal_item_32(
                &self.access_group,
                &self.service,
                account,
                self.require_hardware,
            )
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            let _ = account;
            Err(TrustAnchorError::Unavailable(
                "OS trust anchor is not provisioned on this platform".into(),
            ))
        }
    }
}

impl TrustAnchorProvider for PlatformTrustAnchor {
    fn keychain_status(&self) -> KeychainStatus {
        probe_keychain_status_with_hardware_policy(&self.access_group, self.require_hardware)
    }

    fn pinned_identity_key_ed25519(&self) -> Result<[u8; 32], TrustAnchorError> {
        let bytes = self.read_fixed_32(IDENTITY_PUB_ACCOUNT)?;
        Ok(*bytes)
    }

    fn host_device_ed25519_seed(&self) -> Result<Zeroizing<[u8; 32]>, TrustAnchorError> {
        self.read_fixed_32(HOST_ED25519_SEED_ACCOUNT)
    }

    fn host_noise_static_x25519(&self) -> Result<Zeroizing<[u8; 32]>, TrustAnchorError> {
        self.read_fixed_32(HOST_NOISE_X25519_ACCOUNT)
    }
}

#[cfg(target_os = "linux")]
pub mod linux_tpm2 {
    //! Pure-Rust Linux TPM 2.0 resource-manager provider (`/dev/tpmrm0`) with
    //! non-exportable `fixedTPM | fixedParent` sealing and optional Freedesktop
    //! Secret Service fallback when hardware binding is not mandatory.
    //!
    //! Security invariant: plaintext trust anchor keys are NEVER written to disk.
    //! Only TPM 2.0 hardware-encrypted (`TPM2B_PRIVATE` + `TPM2B_PUBLIC`) blobs
    //! bound to the endpoint's TPM Storage Root Key are persisted.

    use super::TrustAnchorError;
    use crate::procguard::LockedSpawn as _;
    use base64::Engine as _;
    use sha2::{Digest, Sha256};
    use std::io::{Read, Write};
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use zeroize::Zeroizing;

    pub const TPM_ST_NO_SESSIONS: u16 = 0x8001;
    pub const TPM_ST_SESSIONS: u16 = 0x8002;
    pub const TPM_CC_GET_CAPABILITY: u32 = 0x0000_017A;
    pub const TPM_CC_CREATE: u32 = 0x0000_0153;
    pub const TPM_CC_LOAD: u32 = 0x0000_0157;
    pub const TPM_CC_UNSEAL: u32 = 0x0000_015E;
    pub const TPM_CAP_TPM_PROPERTIES: u32 = 0x0000_0006;
    pub const TPM_PT_FAMILY_INDICATOR: u32 = 0x0000_0100;
    pub const TPM_RS_PW: u32 = 0x4000_0009;
    pub const TPM_SRK_HANDLE: u32 = 0x8100_0001;
    pub const TPM_ALG_KEYEDHASH: u16 = 0x0008;
    pub const TPM_ALG_SHA256: u16 = 0x000B;
    pub const TPM_ALG_NULL: u16 = 0x0010;

    /// Non-exportable TPM 2.0 object attributes: `fixedTPM` (bit 1) + `fixedParent`
    /// (bit 4) + `userWithAuth` (bit 6). Duplication / private key export is
    /// rejected by the TPM hardware.
    pub const TPMA_OBJECT_NON_EXPORTABLE: u32 = (1 << 1) | (1 << 4) | (1 << 6);

    const SEALED_BLOB_MAGIC: &[u8; 8] = b"WLTPM2S1";

    /// Hardware-sealed TPM 2.0 object (`TPM2B_PRIVATE` + `TPM2B_PUBLIC`).
    /// Contains zero plaintext key material.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Tpm2SealedBlob {
        pub private: Vec<u8>,
        pub public: Vec<u8>,
    }

    impl Tpm2SealedBlob {
        pub fn to_bytes(&self) -> Vec<u8> {
            let mut out = Vec::with_capacity(16 + self.private.len() + self.public.len());
            out.extend_from_slice(SEALED_BLOB_MAGIC);
            out.extend_from_slice(&(self.private.len() as u32).to_be_bytes());
            out.extend_from_slice(&self.private);
            out.extend_from_slice(&(self.public.len() as u32).to_be_bytes());
            out.extend_from_slice(&self.public);
            out
        }

        pub fn from_bytes(raw: &[u8]) -> Result<Self, TrustAnchorError> {
            if raw.len() < 16 || &raw[..8] != SEALED_BLOB_MAGIC {
                return Err(TrustAnchorError::InvalidKeyMaterial(
                    "corrupt TPM 2.0 sealed blob header".into(),
                ));
            }
            let priv_len = u32::from_be_bytes(raw[8..12].try_into().unwrap()) as usize;
            let priv_end = 12usize
                .checked_add(priv_len)
                .ok_or_else(|| TrustAnchorError::InvalidKeyMaterial("blob overflow".into()))?;
            if raw.len() < priv_end + 4 {
                return Err(TrustAnchorError::InvalidKeyMaterial(
                    "truncated TPM 2.0 sealed private blob".into(),
                ));
            }
            let private = raw[12..priv_end].to_vec();
            let pub_len =
                u32::from_be_bytes(raw[priv_end..priv_end + 4].try_into().unwrap()) as usize;
            let pub_end = priv_end + 4 + pub_len;
            if raw.len() != pub_end {
                return Err(TrustAnchorError::InvalidKeyMaterial(
                    "truncated TPM 2.0 sealed public blob".into(),
                ));
            }
            let public = raw[priv_end + 4..pub_end].to_vec();
            Ok(Self { private, public })
        }
    }

    /// Transport abstraction for sending marshaled TCG TPM 2.0 commands.
    pub trait Tpm2Transport {
        fn transact(&self, command: &[u8]) -> Result<Vec<u8>, TrustAnchorError>;
    }

    /// Production transport talking directly to Linux `/dev/tpmrm0` (or `/dev/tpm0`).
    pub struct DevTpmRmTransport {
        device_path: PathBuf,
    }

    impl DevTpmRmTransport {
        pub fn open_default() -> Result<Self, TrustAnchorError> {
            let candidates = if let Ok(custom) = std::env::var("WAYLODE_TPM2_DEVICE") {
                vec![PathBuf::from(custom)]
            } else {
                vec![PathBuf::from("/dev/tpmrm0"), PathBuf::from("/dev/tpm0")]
            };
            for path in candidates {
                if std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&path)
                    .is_ok()
                {
                    return Ok(Self { device_path: path });
                }
            }
            Err(TrustAnchorError::Unavailable(
                "no accessible Linux TPM 2.0 device (/dev/tpmrm0)".into(),
            ))
        }
    }

    impl Tpm2Transport for DevTpmRmTransport {
        fn transact(&self, command: &[u8]) -> Result<Vec<u8>, TrustAnchorError> {
            let mut file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&self.device_path)
                .map_err(|e| TrustAnchorError::Unavailable(format!("open TPM device: {e}")))?;
            file.write_all(command)
                .map_err(|e| TrustAnchorError::Unavailable(format!("write TPM command: {e}")))?;
            let mut resp = vec![0u8; 4096];
            let n = file
                .read(&mut resp)
                .map_err(|e| TrustAnchorError::Unavailable(format!("read TPM response: {e}")))?;
            resp.truncate(n);
            Ok(resp)
        }
    }

    /// Builds a `TPM2_GetCapability(TPM_CAP_TPM_PROPERTIES)` probe command.
    pub fn build_get_capability_cmd() -> Vec<u8> {
        let mut cmd = Vec::with_capacity(22);
        cmd.extend_from_slice(&TPM_ST_NO_SESSIONS.to_be_bytes());
        cmd.extend_from_slice(&22u32.to_be_bytes());
        cmd.extend_from_slice(&TPM_CC_GET_CAPABILITY.to_be_bytes());
        cmd.extend_from_slice(&TPM_CAP_TPM_PROPERTIES.to_be_bytes());
        cmd.extend_from_slice(&TPM_PT_FAMILY_INDICATOR.to_be_bytes());
        cmd.extend_from_slice(&1u32.to_be_bytes());
        cmd
    }

    /// Parses the 10-byte TPM 2.0 response header and returns the response code.
    pub fn parse_tpm2_response_code(resp: &[u8]) -> Result<u32, TrustAnchorError> {
        if resp.len() < 10 {
            return Err(TrustAnchorError::Unavailable(
                "TPM 2.0 response shorter than 10-byte header".into(),
            ));
        }
        Ok(u32::from_be_bytes(resp[6..10].try_into().unwrap()))
    }

    /// Verifies that the TPM 2.0 responds with `TPM_RC_SUCCESS` to `TPM2_GetCapability`.
    pub fn probe_tpm2_transport(transport: &dyn Tpm2Transport) -> Result<(), TrustAnchorError> {
        let resp = transport.transact(&build_get_capability_cmd())?;
        let rc = parse_tpm2_response_code(&resp)?;
        if rc != 0 {
            return Err(TrustAnchorError::Unavailable(format!(
                "TPM2_GetCapability returned TPM_RC 0x{rc:08x}"
            )));
        }
        Ok(())
    }

    fn append_pw_session(buf: &mut Vec<u8>) {
        // Empty password authorization area (9 bytes):
        // handle(4) + nonceSize(2=0) + attrs(1=0) + hmacSize(2=0)
        buf.extend_from_slice(&9u32.to_be_bytes());
        buf.extend_from_slice(&TPM_RS_PW.to_be_bytes());
        buf.extend_from_slice(&0u16.to_be_bytes());
        buf.push(0);
        buf.extend_from_slice(&0u16.to_be_bytes());
    }

    /// Builds a `TPM2_Create` command that seals a 32-byte secret under the
    /// hardware Storage Root Key with `TPMA_OBJECT_NON_EXPORTABLE` (`fixedTPM | fixedParent`).
    pub fn build_seal_cmd(secret: &[u8; 32]) -> Zeroizing<Vec<u8>> {
        let mut body = Zeroizing::new(Vec::with_capacity(128));
        body.extend_from_slice(&TPM_SRK_HANDLE.to_be_bytes());
        append_pw_session(&mut body);

        // TPM2B_SENSITIVE_CREATE: userAuth(2=0) + data(2=32 + 32 bytes)
        let mut sensitive = Zeroizing::new(Vec::with_capacity(36));
        sensitive.extend_from_slice(&0u16.to_be_bytes());
        sensitive.extend_from_slice(&(secret.len() as u16).to_be_bytes());
        sensitive.extend_from_slice(secret);
        body.extend_from_slice(&(sensitive.len() as u16).to_be_bytes());
        body.extend_from_slice(&sensitive);

        // TPM2B_PUBLIC: keyedHash sealed data with fixedTPM | fixedParent (non-exportable)
        let mut public = Vec::with_capacity(20);
        public.extend_from_slice(&TPM_ALG_KEYEDHASH.to_be_bytes());
        public.extend_from_slice(&TPM_ALG_SHA256.to_be_bytes());
        public.extend_from_slice(&TPMA_OBJECT_NON_EXPORTABLE.to_be_bytes());
        public.extend_from_slice(&0u16.to_be_bytes()); // authPolicy empty
        public.extend_from_slice(&TPM_ALG_NULL.to_be_bytes()); // scheme null (sealed data)
        public.extend_from_slice(&0u16.to_be_bytes()); // unique empty
        body.extend_from_slice(&(public.len() as u16).to_be_bytes());
        body.extend_from_slice(&public);

        // outsideInfo (empty) + creationPCR (count = 0)
        body.extend_from_slice(&0u16.to_be_bytes());
        body.extend_from_slice(&0u32.to_be_bytes());

        let total_len = (10 + body.len()) as u32;
        let mut cmd = Zeroizing::new(Vec::with_capacity(total_len as usize));
        cmd.extend_from_slice(&TPM_ST_SESSIONS.to_be_bytes());
        cmd.extend_from_slice(&total_len.to_be_bytes());
        cmd.extend_from_slice(&TPM_CC_CREATE.to_be_bytes());
        cmd.extend_from_slice(&body);
        cmd
    }

    /// Seals a 32-byte secret through `transport` into a hardware-bound [`Tpm2SealedBlob`].
    pub fn tpm2_seal_32(
        transport: &dyn Tpm2Transport,
        secret: &[u8; 32],
    ) -> Result<Tpm2SealedBlob, TrustAnchorError> {
        let cmd = build_seal_cmd(secret);
        let resp = transport.transact(&cmd)?;
        let rc = parse_tpm2_response_code(&resp)?;
        if rc != 0 {
            return Err(TrustAnchorError::Unavailable(format!(
                "TPM2_Create seal failed with TPM_RC 0x{rc:08x}"
            )));
        }
        // Response layout (TPM_ST_SESSIONS): header(10) + paramSize(4) + TPM2B_PRIVATE + TPM2B_PUBLIC
        if resp.len() < 18 {
            return Err(TrustAnchorError::Unavailable(
                "TPM2_Create response truncated".into(),
            ));
        }
        let mut pos = 14usize;
        let priv_len = u16::from_be_bytes(resp[pos..pos + 2].try_into().unwrap()) as usize;
        pos += 2;
        if resp.len() < pos + priv_len + 2 {
            return Err(TrustAnchorError::Unavailable(
                "TPM2_Create response missing TPM2B_PRIVATE".into(),
            ));
        }
        let private = resp[pos..pos + priv_len].to_vec();
        pos += priv_len;
        let pub_len = u16::from_be_bytes(resp[pos..pos + 2].try_into().unwrap()) as usize;
        pos += 2;
        if resp.len() < pos + pub_len {
            return Err(TrustAnchorError::Unavailable(
                "TPM2_Create response missing TPM2B_PUBLIC".into(),
            ));
        }
        let public = resp[pos..pos + pub_len].to_vec();
        Ok(Tpm2SealedBlob { private, public })
    }

    /// Unseals a 32-byte secret from a hardware-bound [`Tpm2SealedBlob`] via `TPM2_Load` + `TPM2_Unseal`.
    pub fn tpm2_unseal_32(
        transport: &dyn Tpm2Transport,
        blob: &Tpm2SealedBlob,
    ) -> Result<Zeroizing<[u8; 32]>, TrustAnchorError> {
        // 1. TPM2_Load
        let mut load_body = Vec::with_capacity(32 + blob.private.len() + blob.public.len());
        load_body.extend_from_slice(&TPM_SRK_HANDLE.to_be_bytes());
        append_pw_session(&mut load_body);
        load_body.extend_from_slice(&(blob.private.len() as u16).to_be_bytes());
        load_body.extend_from_slice(&blob.private);
        load_body.extend_from_slice(&(blob.public.len() as u16).to_be_bytes());
        load_body.extend_from_slice(&blob.public);
        let load_len = (10 + load_body.len()) as u32;
        let mut load_cmd = Vec::with_capacity(load_len as usize);
        load_cmd.extend_from_slice(&TPM_ST_SESSIONS.to_be_bytes());
        load_cmd.extend_from_slice(&load_len.to_be_bytes());
        load_cmd.extend_from_slice(&TPM_CC_LOAD.to_be_bytes());
        load_cmd.extend_from_slice(&load_body);

        let load_resp = transport.transact(&load_cmd)?;
        let load_rc = parse_tpm2_response_code(&load_resp)?;
        if load_rc != 0 || load_resp.len() < 14 {
            return Err(TrustAnchorError::Unavailable(format!(
                "TPM2_Load failed with TPM_RC 0x{load_rc:08x}"
            )));
        }
        let obj_handle = u32::from_be_bytes(load_resp[10..14].try_into().unwrap());

        // 2. TPM2_Unseal
        let mut unseal_body = Vec::with_capacity(20);
        unseal_body.extend_from_slice(&obj_handle.to_be_bytes());
        append_pw_session(&mut unseal_body);
        let unseal_len = (10 + unseal_body.len()) as u32;
        let mut unseal_cmd = Vec::with_capacity(unseal_len as usize);
        unseal_cmd.extend_from_slice(&TPM_ST_SESSIONS.to_be_bytes());
        unseal_cmd.extend_from_slice(&unseal_len.to_be_bytes());
        unseal_cmd.extend_from_slice(&TPM_CC_UNSEAL.to_be_bytes());
        unseal_cmd.extend_from_slice(&unseal_body);

        let unseal_resp = Zeroizing::new(transport.transact(&unseal_cmd)?);
        let unseal_rc = parse_tpm2_response_code(&unseal_resp)?;
        if unseal_rc != 0 || unseal_resp.len() < 16 {
            return Err(TrustAnchorError::Unavailable(format!(
                "TPM2_Unseal failed with TPM_RC 0x{unseal_rc:08x}"
            )));
        }
        let data_len = u16::from_be_bytes(unseal_resp[14..16].try_into().unwrap()) as usize;
        if data_len != 32 || unseal_resp.len() < 16 + 32 {
            return Err(TrustAnchorError::InvalidKeyMaterial(format!(
                "TPM2_Unseal returned {data_len} bytes, expected 32"
            )));
        }
        let mut out = Zeroizing::new([0u8; 32]);
        out.copy_from_slice(&unseal_resp[16..48]);
        Ok(out)
    }

    fn sealed_blob_path(
        access_group: &str,
        service: &str,
        account: &str,
    ) -> Result<PathBuf, TrustAnchorError> {
        let base = if let Ok(dir) = std::env::var("WAYLODE_TPM2_SEAL_DIR") {
            PathBuf::from(dir)
        } else if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
            PathBuf::from(xdg).join("waylode").join("tpm2-sealed")
        } else if let Ok(home) = std::env::var("HOME") {
            PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("waylode")
                .join("tpm2-sealed")
        } else {
            return Err(TrustAnchorError::Unavailable(
                "cannot resolve TPM 2.0 sealed blob directory".into(),
            ));
        };
        let mut h = Sha256::new();
        h.update(access_group.as_bytes());
        h.update(b"|");
        h.update(service.as_bytes());
        h.update(b"|");
        h.update(account.as_bytes());
        let digest = h.finalize();
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        Ok(base.join(format!("{hex}.tpm2")))
    }

    fn secret_service_read_32(
        service: &str,
        account: &str,
    ) -> Result<Zeroizing<[u8; 32]>, TrustAnchorError> {
        let out = Command::new("secret-tool")
            .args(["lookup", "service", service, "account", account])
            .stdin(Stdio::null())
            .output_locked()
            .map_err(|e| {
                TrustAnchorError::Unavailable(format!("secret-tool lookup failed: {e}"))
            })?;
        if !out.status.success() {
            return Err(TrustAnchorError::Unavailable(format!(
                "trust anchor '{account}' not found in Linux Secret Service"
            )));
        }
        let raw = Zeroizing::new(
            String::from_utf8(out.stdout)
                .map_err(|_| TrustAnchorError::InvalidKeyMaterial("non-UTF8 secret".into()))?,
        );
        let trimmed = raw.trim();
        if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(trimmed) {
            if decoded.len() == 32 {
                let mut arr = Zeroizing::new([0u8; 32]);
                arr.copy_from_slice(&decoded);
                return Ok(arr);
            }
        }
        if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            let mut arr = Zeroizing::new([0u8; 32]);
            for i in 0..32 {
                arr[i] = u8::from_str_radix(&trimmed[i * 2..i * 2 + 2], 16).map_err(|_| {
                    TrustAnchorError::InvalidKeyMaterial("invalid hex secret".into())
                })?;
            }
            return Ok(arr);
        }
        Err(TrustAnchorError::InvalidKeyMaterial(format!(
            "Secret Service trust anchor '{account}' is not a valid 32-byte key"
        )))
    }

    fn secret_service_write_32(
        service: &str,
        account: &str,
        bytes: &[u8; 32],
    ) -> Result<(), TrustAnchorError> {
        let encoded = Zeroizing::new(base64::engine::general_purpose::STANDARD.encode(bytes));
        let mut child = Command::new("secret-tool")
            .args([
                "store",
                "--label",
                &format!("Waylode Trust Anchor ({account})"),
                "service",
                service,
                "account",
                account,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn_locked()
            .map_err(|e| TrustAnchorError::Unavailable(format!("secret-tool store failed: {e}")))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(encoded.as_bytes()).map_err(|e| {
                TrustAnchorError::Unavailable(format!("secret-tool stdin write failed: {e}"))
            })?;
        }
        let out = child
            .wait_with_output()
            .map_err(|e| TrustAnchorError::Unavailable(format!("secret-tool wait failed: {e}")))?;
        if !out.status.success() {
            return Err(TrustAnchorError::Unavailable(
                "secret-tool store exited with non-zero status".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn seal_item_32(
        access_group: &str,
        service: &str,
        account: &str,
        bytes: &[u8; 32],
        require_hardware: bool,
    ) -> Result<(), TrustAnchorError> {
        if let Ok(transport) = DevTpmRmTransport::open_default() {
            probe_tpm2_transport(&transport)?;
            let blob = tpm2_seal_32(&transport, bytes)?;
            let path = sealed_blob_path(access_group, service, account)?;
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    TrustAnchorError::Unavailable(format!("create TPM sealed dir: {e}"))
                })?;
            }
            std::fs::write(&path, blob.to_bytes()).map_err(|e| {
                TrustAnchorError::Unavailable(format!("write TPM sealed blob: {e}"))
            })?;
            return Ok(());
        }
        if require_hardware {
            return Err(TrustAnchorError::Unavailable(
                "hardware trust anchor required by policy, but Linux TPM 2.0 is unavailable".into(),
            ));
        }
        secret_service_write_32(service, account, bytes)
    }

    pub(super) fn unseal_item_32(
        access_group: &str,
        service: &str,
        account: &str,
        require_hardware: bool,
    ) -> Result<Zeroizing<[u8; 32]>, TrustAnchorError> {
        if let Ok(transport) = DevTpmRmTransport::open_default() {
            probe_tpm2_transport(&transport)?;
            let path = sealed_blob_path(access_group, service, account)?;
            let raw = std::fs::read(&path).map_err(|_| {
                TrustAnchorError::Unavailable(format!(
                    "TPM 2.0 sealed trust anchor '{account}' is not provisioned"
                ))
            })?;
            let blob = Tpm2SealedBlob::from_bytes(&raw)?;
            return tpm2_unseal_32(&transport, &blob);
        }
        if require_hardware {
            return Err(TrustAnchorError::Unavailable(
                "hardware trust anchor required by policy, but Linux TPM 2.0 is unavailable".into(),
            ));
        }
        secret_service_read_32(service, account)
    }
}

#[cfg(target_os = "windows")]
mod windows_cng {
    //! Windows CNG (`MS_PLATFORM_CRYPTO_PROVIDER`) hardware-backed trust anchor
    //! with `NCRYPT_EXPORT_POLICY_PROPERTY = 0` (non-exportable private keys)
    //! and Windows DPAPI (`CRYPTPROTECT_UI_FORBIDDEN`) fallback when hardware
    //! binding is not mandatory.

    use super::TrustAnchorError;
    use sha2::{Digest, Sha256};
    use std::ffi::c_void;
    use std::path::PathBuf;
    use zeroize::Zeroizing;

    type NCRYPT_PROV_HANDLE = usize;
    type NCRYPT_KEY_HANDLE = usize;
    type SECURITY_STATUS = i32;

    const ERROR_SUCCESS: SECURITY_STATUS = 0;
    const NCRYPT_OVERWRITE_KEY_FLAG: u32 = 0x0000_0080;
    const NCRYPT_PAD_PKCS1_FLAG: u32 = 0x0000_0002;
    const NCRYPT_ALLOW_EXPORT_NONE: u32 = 0;
    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x01;

    #[repr(C)]
    struct CryptIntegerBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    #[link(name = "ncrypt")]
    extern "system" {
        fn NCryptOpenStorageProvider(
            ph_provider: *mut NCRYPT_PROV_HANDLE,
            psz_provider_name: *const u16,
            dw_flags: u32,
        ) -> SECURITY_STATUS;
        fn NCryptOpenKey(
            h_provider: NCRYPT_PROV_HANDLE,
            ph_key: *mut NCRYPT_KEY_HANDLE,
            psz_key_name: *const u16,
            dw_legacy_key_spec: u32,
            dw_flags: u32,
        ) -> SECURITY_STATUS;
        fn NCryptCreatePersistedKey(
            h_provider: NCRYPT_PROV_HANDLE,
            ph_key: *mut NCRYPT_KEY_HANDLE,
            psz_alg_id: *const u16,
            psz_key_name: *const u16,
            dw_legacy_key_spec: u32,
            dw_flags: u32,
        ) -> SECURITY_STATUS;
        fn NCryptSetProperty(
            h_object: usize,
            psz_property: *const u16,
            pb_input: *const u8,
            cb_input: u32,
            dw_flags: u32,
        ) -> SECURITY_STATUS;
        fn NCryptFinalizeKey(h_key: NCRYPT_KEY_HANDLE, dw_flags: u32) -> SECURITY_STATUS;
        fn NCryptEncrypt(
            h_key: NCRYPT_KEY_HANDLE,
            pb_input: *const u8,
            cb_input: u32,
            p_padding_info: *const c_void,
            pb_output: *mut u8,
            cb_output: u32,
            pcb_result: *mut u32,
            dw_flags: u32,
        ) -> SECURITY_STATUS;
        fn NCryptDecrypt(
            h_key: NCRYPT_KEY_HANDLE,
            pb_input: *const u8,
            cb_input: u32,
            p_padding_info: *const c_void,
            pb_output: *mut u8,
            cb_output: u32,
            pcb_result: *mut u32,
            dw_flags: u32,
        ) -> SECURITY_STATUS;
        fn NCryptFreeObject(h_object: usize) -> SECURITY_STATUS;
    }

    #[link(name = "crypt32")]
    extern "system" {
        fn CryptProtectData(
            p_data_in: *const CryptIntegerBlob,
            sz_data_descr: *const u16,
            p_optional_entropy: *const CryptIntegerBlob,
            pv_reserved: *mut c_void,
            p_prompt_struct: *const c_void,
            dw_flags: u32,
            p_data_out: *mut CryptIntegerBlob,
        ) -> i32;
        fn CryptUnprotectData(
            p_data_in: *const CryptIntegerBlob,
            ppsz_data_descr: *mut *mut u16,
            p_optional_entropy: *const CryptIntegerBlob,
            pv_reserved: *mut c_void,
            p_prompt_struct: *const c_void,
            dw_flags: u32,
            p_data_out: *mut CryptIntegerBlob,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    struct NcryptGuard(usize);
    impl Drop for NcryptGuard {
        fn drop(&mut self) {
            if self.0 != 0 {
                // SAFETY: `self.0` is a valid CNG handle.
                unsafe {
                    let _ = NCryptFreeObject(self.0);
                }
            }
        }
    }

    fn sealed_blob_path(
        access_group: &str,
        service: &str,
        account: &str,
        ext: &str,
    ) -> Result<PathBuf, TrustAnchorError> {
        let local_app_data = std::env::var_os("LOCALAPPDATA").ok_or_else(|| {
            TrustAnchorError::Unavailable("LOCALAPPDATA is unset on Windows".into())
        })?;
        let mut h = Sha256::new();
        h.update(access_group.as_bytes());
        h.update(b"|");
        h.update(service.as_bytes());
        h.update(b"|");
        h.update(account.as_bytes());
        let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
        Ok(PathBuf::from(local_app_data)
            .join("Waylode")
            .join("trust-anchors")
            .join(format!("{hex}.{ext}")))
    }

    fn open_platform_provider() -> Option<NcryptGuard> {
        let prov_name = wide("Microsoft Platform Crypto Provider");
        let mut handle: NCRYPT_PROV_HANDLE = 0;
        // SAFETY: `handle` is a valid out-pointer and `prov_name` is NUL-terminated UTF-16.
        let status = unsafe { NCryptOpenStorageProvider(&mut handle, prov_name.as_ptr(), 0) };
        if status == ERROR_SUCCESS && handle != 0 {
            Some(NcryptGuard(handle))
        } else {
            None
        }
    }

    fn open_or_create_cng_wrapping_key(
        prov: NCRYPT_PROV_HANDLE,
        key_name: &str,
        create_if_missing: bool,
    ) -> Result<NcryptGuard, TrustAnchorError> {
        let key_w = wide(key_name);
        let mut h_key: NCRYPT_KEY_HANDLE = 0;
        // SAFETY: valid CNG handles and NUL-terminated UTF-16 key name.
        let rc = unsafe { NCryptOpenKey(prov, &mut h_key, key_w.as_ptr(), 0, 0) };
        if rc == ERROR_SUCCESS && h_key != 0 {
            return Ok(NcryptGuard(h_key));
        }
        if !create_if_missing {
            return Err(TrustAnchorError::Unavailable(format!(
                "Windows CNG Platform Crypto key '{key_name}' is not provisioned (0x{rc:08x})"
            )));
        }
        let alg_w = wide("RSA");
        let rc = unsafe {
            NCryptCreatePersistedKey(
                prov,
                &mut h_key,
                alg_w.as_ptr(),
                key_w.as_ptr(),
                0,
                NCRYPT_OVERWRITE_KEY_FLAG,
            )
        };
        if rc != ERROR_SUCCESS || h_key == 0 {
            return Err(TrustAnchorError::Unavailable(format!(
                "NCryptCreatePersistedKey failed (0x{rc:08x})"
            )));
        }
        let guard = NcryptGuard(h_key);
        // Enforce non-exportable private key policy (`NCRYPT_ALLOW_EXPORT_NONE = 0`).
        let prop_w = wide("Export Policy");
        let policy_bytes = NCRYPT_ALLOW_EXPORT_NONE.to_le_bytes();
        let rc = unsafe {
            NCryptSetProperty(
                guard.0,
                prop_w.as_ptr(),
                policy_bytes.as_ptr(),
                policy_bytes.len() as u32,
                0,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(TrustAnchorError::Unavailable(format!(
                "NCryptSetProperty(Export Policy) failed (0x{rc:08x})"
            )));
        }
        let rc = unsafe { NCryptFinalizeKey(guard.0, 0) };
        if rc != ERROR_SUCCESS {
            return Err(TrustAnchorError::Unavailable(format!(
                "NCryptFinalizeKey failed (0x{rc:08x})"
            )));
        }
        Ok(guard)
    }

    pub(super) fn seal_item_32(
        access_group: &str,
        service: &str,
        account: &str,
        bytes: &[u8; 32],
        require_hardware: bool,
    ) -> Result<(), TrustAnchorError> {
        if let Some(prov) = open_platform_provider() {
            let key_name = format!("WaylodeTrustAnchor_{access_group}");
            let key = open_or_create_cng_wrapping_key(prov.0, &key_name, true)?;
            let mut out_len: u32 = 0;
            // SAFETY: query required ciphertext buffer size.
            let rc = unsafe {
                NCryptEncrypt(
                    key.0,
                    bytes.as_ptr(),
                    bytes.len() as u32,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    0,
                    &mut out_len,
                    NCRYPT_PAD_PKCS1_FLAG,
                )
            };
            if rc != ERROR_SUCCESS || out_len == 0 {
                return Err(TrustAnchorError::Unavailable(format!(
                    "NCryptEncrypt size query failed (0x{rc:08x})"
                )));
            }
            let mut ct = vec![0u8; out_len as usize];
            let rc = unsafe {
                NCryptEncrypt(
                    key.0,
                    bytes.as_ptr(),
                    bytes.len() as u32,
                    std::ptr::null(),
                    ct.as_mut_ptr(),
                    out_len,
                    &mut out_len,
                    NCRYPT_PAD_PKCS1_FLAG,
                )
            };
            if rc != ERROR_SUCCESS {
                return Err(TrustAnchorError::Unavailable(format!(
                    "NCryptEncrypt failed (0x{rc:08x})"
                )));
            }
            ct.truncate(out_len as usize);
            let path = sealed_blob_path(access_group, service, account, "cng")?;
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    TrustAnchorError::Unavailable(format!("create CNG blob dir: {e}"))
                })?;
            }
            std::fs::write(&path, &ct)
                .map_err(|e| TrustAnchorError::Unavailable(format!("write CNG blob: {e}")))?;
            return Ok(());
        }
        if require_hardware {
            return Err(TrustAnchorError::Unavailable(
                "hardware trust anchor required by policy, but Windows CNG Platform Crypto Provider is unavailable".into(),
            ));
        }
        dpapi_seal_32(access_group, service, account, bytes)
    }

    pub(super) fn unseal_item_32(
        access_group: &str,
        service: &str,
        account: &str,
        require_hardware: bool,
    ) -> Result<Zeroizing<[u8; 32]>, TrustAnchorError> {
        if let Some(prov) = open_platform_provider() {
            let key_name = format!("WaylodeTrustAnchor_{access_group}");
            let key = open_or_create_cng_wrapping_key(prov.0, &key_name, false)?;
            let path = sealed_blob_path(access_group, service, account, "cng")?;
            let ct = std::fs::read(&path).map_err(|_| {
                TrustAnchorError::Unavailable(format!(
                    "Windows CNG trust anchor '{account}' is not provisioned"
                ))
            })?;
            let mut out_len: u32 = 0;
            let rc = unsafe {
                NCryptDecrypt(
                    key.0,
                    ct.as_ptr(),
                    ct.len() as u32,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    0,
                    &mut out_len,
                    NCRYPT_PAD_PKCS1_FLAG,
                )
            };
            if rc != ERROR_SUCCESS || out_len == 0 {
                return Err(TrustAnchorError::Unavailable(format!(
                    "NCryptDecrypt size query failed (0x{rc:08x})"
                )));
            }
            let mut plain = Zeroizing::new(vec![0u8; out_len as usize]);
            let rc = unsafe {
                NCryptDecrypt(
                    key.0,
                    ct.as_ptr(),
                    ct.len() as u32,
                    std::ptr::null(),
                    plain.as_mut_ptr(),
                    out_len,
                    &mut out_len,
                    NCRYPT_PAD_PKCS1_FLAG,
                )
            };
            if rc != ERROR_SUCCESS {
                return Err(TrustAnchorError::Unavailable(format!(
                    "NCryptDecrypt failed (0x{rc:08x})"
                )));
            }
            if out_len != 32 {
                return Err(TrustAnchorError::InvalidKeyMaterial(format!(
                    "Windows CNG trust anchor '{account}' decrypted to {out_len} bytes, expected 32"
                )));
            }
            let mut out = Zeroizing::new([0u8; 32]);
            out.copy_from_slice(&plain[..32]);
            return Ok(out);
        }
        if require_hardware {
            return Err(TrustAnchorError::Unavailable(
                "hardware trust anchor required by policy, but Windows CNG Platform Crypto Provider is unavailable".into(),
            ));
        }
        dpapi_unseal_32(access_group, service, account)
    }

    fn dpapi_entropy(service: &str, account: &str) -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(service.as_bytes());
        h.update(b"|");
        h.update(account.as_bytes());
        h.finalize().into()
    }

    fn dpapi_seal_32(
        access_group: &str,
        service: &str,
        account: &str,
        bytes: &[u8; 32],
    ) -> Result<(), TrustAnchorError> {
        let mut entropy = dpapi_entropy(service, account);
        let in_blob = CryptIntegerBlob {
            cb_data: bytes.len() as u32,
            pb_data: bytes.as_ptr() as *mut u8,
        };
        let ent_blob = CryptIntegerBlob {
            cb_data: entropy.len() as u32,
            pb_data: entropy.as_mut_ptr(),
        };
        let mut out_blob = CryptIntegerBlob {
            cb_data: 0,
            pb_data: std::ptr::null_mut(),
        };
        let ok = unsafe {
            CryptProtectData(
                &in_blob,
                std::ptr::null(),
                &ent_blob,
                std::ptr::null_mut(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out_blob,
            )
        };
        if ok == 0 || out_blob.pb_data.is_null() {
            return Err(TrustAnchorError::Unavailable(
                "Windows DPAPI CryptProtectData failed".into(),
            ));
        }
        let ct = unsafe {
            let slice = std::slice::from_raw_parts(out_blob.pb_data, out_blob.cb_data as usize);
            let copy = slice.to_vec();
            let _ = LocalFree(out_blob.pb_data as *mut c_void);
            copy
        };
        let path = sealed_blob_path(access_group, service, account, "dpapi")?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| TrustAnchorError::Unavailable(format!("create DPAPI dir: {e}")))?;
        }
        std::fs::write(&path, &ct)
            .map_err(|e| TrustAnchorError::Unavailable(format!("write DPAPI blob: {e}")))?;
        Ok(())
    }

    fn dpapi_unseal_32(
        access_group: &str,
        service: &str,
        account: &str,
    ) -> Result<Zeroizing<[u8; 32]>, TrustAnchorError> {
        let path = sealed_blob_path(access_group, service, account, "dpapi")?;
        let mut ct = std::fs::read(&path).map_err(|_| {
            TrustAnchorError::Unavailable(format!(
                "Windows DPAPI trust anchor '{account}' is not provisioned"
            ))
        })?;
        let mut entropy = dpapi_entropy(service, account);
        let in_blob = CryptIntegerBlob {
            cb_data: ct.len() as u32,
            pb_data: ct.as_mut_ptr(),
        };
        let ent_blob = CryptIntegerBlob {
            cb_data: entropy.len() as u32,
            pb_data: entropy.as_mut_ptr(),
        };
        let mut out_blob = CryptIntegerBlob {
            cb_data: 0,
            pb_data: std::ptr::null_mut(),
        };
        let ok = unsafe {
            CryptUnprotectData(
                &in_blob,
                std::ptr::null_mut(),
                &ent_blob,
                std::ptr::null_mut(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out_blob,
            )
        };
        if ok == 0 || out_blob.pb_data.is_null() {
            return Err(TrustAnchorError::Unavailable(
                "Windows DPAPI CryptUnprotectData failed".into(),
            ));
        }
        let plain = unsafe {
            let slice = std::slice::from_raw_parts(out_blob.pb_data, out_blob.cb_data as usize);
            let copy = Zeroizing::new(slice.to_vec());
            let _ = LocalFree(out_blob.pb_data as *mut c_void);
            copy
        };
        if plain.len() != 32 {
            return Err(TrustAnchorError::InvalidKeyMaterial(format!(
                "Windows DPAPI trust anchor '{account}' decrypted to {} bytes, expected 32",
                plain.len()
            )));
        }
        let mut out = Zeroizing::new([0u8; 32]);
        out.copy_from_slice(&plain);
        Ok(out)
    }
}

#[cfg(target_os = "macos")]
mod macos_data_protection {
    use super::TrustAnchorError;
    use std::ffi::c_void;
    use zeroize::Zeroizing;

    type CFTypeRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFDataRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type CFBooleanRef = *const c_void;
    type CFAllocatorRef = *const c_void;
    type CFIndex = i64;
    type OSStatus = i32;

    const ERR_SEC_SUCCESS: OSStatus = 0;
    const ERR_SEC_ITEM_NOT_FOUND: OSStatus = -25300;
    const ERR_SEC_INTERACTION_NOT_ALLOWED: OSStatus = -25308;
    const ERR_SEC_MISSING_ENTITLEMENT: OSStatus = -34018;
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        static kSecClass: CFStringRef;
        static kSecClassGenericPassword: CFStringRef;
        static kSecAttrService: CFStringRef;
        static kSecAttrAccount: CFStringRef;
        static kSecAttrAccessGroup: CFStringRef;
        static kSecUseDataProtectionKeychain: CFStringRef;
        static kSecReturnData: CFStringRef;
        static kSecMatchLimit: CFStringRef;
        static kSecMatchLimitOne: CFStringRef;
        fn SecItemCopyMatching(query: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFBooleanTrue: CFBooleanRef;
        static kCFTypeDictionaryKeyCallBacks: c_void;
        static kCFTypeDictionaryValueCallBacks: c_void;
        fn CFStringCreateWithBytes(
            alloc: CFAllocatorRef,
            bytes: *const u8,
            num_bytes: CFIndex,
            encoding: u32,
            is_external_representation: u8,
        ) -> CFStringRef;
        fn CFDictionaryCreate(
            allocator: CFAllocatorRef,
            keys: *const CFTypeRef,
            values: *const CFTypeRef,
            num_values: CFIndex,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> CFDictionaryRef;
        fn CFDataGetLength(the_data: CFDataRef) -> CFIndex;
        fn CFDataGetBytePtr(the_data: CFDataRef) -> *const u8;
        fn CFRelease(cf: CFTypeRef);
    }

    struct CfGuard(CFTypeRef);
    impl Drop for CfGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is a valid owned CoreFoundation object.
                unsafe { CFRelease(self.0) };
            }
        }
    }

    fn cf_string(s: &str) -> Result<CfGuard, TrustAnchorError> {
        // SAFETY: `s.as_ptr()` is valid UTF-8 for `s.len()` bytes.
        let ptr = unsafe {
            CFStringCreateWithBytes(
                std::ptr::null(),
                s.as_ptr(),
                s.len() as CFIndex,
                K_CF_STRING_ENCODING_UTF8,
                0,
            )
        };
        if ptr.is_null() {
            return Err(TrustAnchorError::Unavailable(
                "CFStringCreateWithBytes returned null".into(),
            ));
        }
        Ok(CfGuard(ptr))
    }

    /// Reads a 32-byte key from the macOS Data Protection Keychain Access Group
    /// via `SecItemCopyMatching` without ever prompting the user.
    pub(super) fn read_item_32(
        access_group: &str,
        service: &str,
        account: &str,
    ) -> Result<Zeroizing<[u8; 32]>, TrustAnchorError> {
        let cf_service = cf_string(service)?;
        let cf_account = cf_string(account)?;
        let cf_group = cf_string(access_group)?;

        // SAFETY: Security.framework and CoreFoundation extern statics are valid
        // constant CFTypeRefs for the lifetime of the process.
        let (keys, values) = unsafe {
            (
                [
                    kSecClass as CFTypeRef,
                    kSecAttrService as CFTypeRef,
                    kSecAttrAccount as CFTypeRef,
                    kSecAttrAccessGroup as CFTypeRef,
                    kSecUseDataProtectionKeychain as CFTypeRef,
                    kSecReturnData as CFTypeRef,
                    kSecMatchLimit as CFTypeRef,
                ],
                [
                    kSecClassGenericPassword as CFTypeRef,
                    cf_service.0,
                    cf_account.0,
                    cf_group.0,
                    kCFBooleanTrue as CFTypeRef,
                    kCFBooleanTrue as CFTypeRef,
                    kSecMatchLimitOne as CFTypeRef,
                ],
            )
        };

        // SAFETY: `keys` and `values` have identical length (7) and remain alive
        // throughout `CFDictionaryCreate`.
        let dict_ptr = unsafe {
            CFDictionaryCreate(
                std::ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                keys.len() as CFIndex,
                &kCFTypeDictionaryKeyCallBacks as *const c_void,
                &kCFTypeDictionaryValueCallBacks as *const c_void,
            )
        };
        if dict_ptr.is_null() {
            return Err(TrustAnchorError::Unavailable(
                "CFDictionaryCreate returned null".into(),
            ));
        }
        let _dict = CfGuard(dict_ptr);

        let mut out: CFTypeRef = std::ptr::null();
        // SAFETY: `dict_ptr` is a valid CFDictionaryRef and `out` is a valid out-pointer.
        let status = unsafe { SecItemCopyMatching(dict_ptr, &mut out) };
        let _out_guard = CfGuard(out);

        match status {
            ERR_SEC_SUCCESS => {
                if out.is_null() {
                    return Err(TrustAnchorError::Unavailable(format!(
                        "Keychain item '{account}' returned empty data"
                    )));
                }
                // SAFETY: `kSecReturnData = true` guarantees `out` is a CFDataRef on success.
                let len = unsafe { CFDataGetLength(out as CFDataRef) };
                if len != 32 {
                    return Err(TrustAnchorError::InvalidKeyMaterial(format!(
                        "Keychain item '{account}' expected 32 bytes, got {len}"
                    )));
                }
                // SAFETY: `len == 32`, non-null CFDataRef kept alive by `_out_guard`.
                let slice = unsafe { std::slice::from_raw_parts(CFDataGetBytePtr(out as CFDataRef), 32) };
                let mut key = Zeroizing::new([0u8; 32]);
                key.copy_from_slice(slice);
                Ok(key)
            }
            ERR_SEC_INTERACTION_NOT_ALLOWED => Err(TrustAnchorError::KeychainLocked(format!(
                "Data Protection Keychain locked for '{account}' (OSStatus {status})"
            ))),
            ERR_SEC_ITEM_NOT_FOUND => Err(TrustAnchorError::Unavailable(format!(
                "Keychain trust anchor '{account}' not provisioned in access group '{access_group}'"
            ))),
            ERR_SEC_MISSING_ENTITLEMENT => Err(TrustAnchorError::Unavailable(format!(
                "Data Protection Keychain entitlement missing for access group '{access_group}' (OSStatus {status})"
            ))),
            other => Err(TrustAnchorError::Unavailable(format!(
                "Data Protection Keychain lookup for '{account}' failed (OSStatus {other})"
            ))),
        }
    }
}

/// Test-only in-memory trust anchor provider.
///
/// Strictly `#[cfg(test)]` so production binaries can NEVER silently run on an
/// in-memory or file-loaded trust anchor (Opus board #15 & #31).
#[cfg(test)]
#[derive(Clone)]
pub struct InMemoryTrustAnchor {
    pub status: KeychainStatus,
    pub identity_pub_ed25519: [u8; 32],
    pub host_ed25519_seed: Zeroizing<[u8; 32]>,
    pub host_noise_static_x25519: Zeroizing<[u8; 32]>,
}

#[cfg(test)]
impl InMemoryTrustAnchor {
    pub fn unlocked(
        identity_pub_ed25519: [u8; 32],
        host_ed25519_seed: [u8; 32],
        host_noise_static_x25519: [u8; 32],
    ) -> Self {
        Self {
            status: KeychainStatus::Unlocked {
                access_group: crate::remote::config::DEFAULT_KEYCHAIN_ACCESS_GROUP.to_string(),
            },
            identity_pub_ed25519,
            host_ed25519_seed: Zeroizing::new(host_ed25519_seed),
            host_noise_static_x25519: Zeroizing::new(host_noise_static_x25519),
        }
    }

    pub fn locked(reason: impl Into<String>) -> Self {
        Self {
            status: KeychainStatus::KeychainLocked {
                reason: reason.into(),
            },
            identity_pub_ed25519: [0u8; 32],
            host_ed25519_seed: Zeroizing::new([0u8; 32]),
            host_noise_static_x25519: Zeroizing::new([0u8; 32]),
        }
    }
}

#[cfg(test)]
impl TrustAnchorProvider for InMemoryTrustAnchor {
    fn keychain_status(&self) -> KeychainStatus {
        self.status.clone()
    }

    fn pinned_identity_key_ed25519(&self) -> Result<[u8; 32], TrustAnchorError> {
        match &self.status {
            KeychainStatus::Unlocked { .. } => Ok(self.identity_pub_ed25519),
            KeychainStatus::KeychainLocked { reason } => {
                Err(TrustAnchorError::KeychainLocked(reason.clone()))
            }
            KeychainStatus::Unavailable { reason } => {
                Err(TrustAnchorError::Unavailable(reason.clone()))
            }
        }
    }

    fn host_device_ed25519_seed(&self) -> Result<Zeroizing<[u8; 32]>, TrustAnchorError> {
        match &self.status {
            KeychainStatus::Unlocked { .. } => Ok(self.host_ed25519_seed.clone()),
            KeychainStatus::KeychainLocked { reason } => {
                Err(TrustAnchorError::KeychainLocked(reason.clone()))
            }
            KeychainStatus::Unavailable { reason } => {
                Err(TrustAnchorError::Unavailable(reason.clone()))
            }
        }
    }

    fn host_noise_static_x25519(&self) -> Result<Zeroizing<[u8; 32]>, TrustAnchorError> {
        match &self.status {
            KeychainStatus::Unlocked { .. } => Ok(self.host_noise_static_x25519.clone()),
            KeychainStatus::KeychainLocked { reason } => {
                Err(TrustAnchorError::KeychainLocked(reason.clone()))
            }
            KeychainStatus::Unavailable { reason } => {
                Err(TrustAnchorError::Unavailable(reason.clone()))
            }
        }
    }
}

/// Host-side cache for the Account IdentityKey-signed [`SignedRevocationList`]
/// (Opus R3). Delegates all cryptographic verification to `waylode-protocol`.
#[derive(Debug, Clone)]
pub struct RevocationCache {
    identity_pub_ed25519: [u8; 32],
    stale_ttl: Duration,
    current_list: Option<SignedRevocationList>,
    current_version: u64,
    last_refreshed_at: Option<i64>,
    revoked_ids: HashSet<String>,
}

impl RevocationCache {
    /// Creates a new fail-closed cache pinned to the IdentityKey loaded from
    /// a [`TrustAnchorProvider`]. Starts empty/stale until a valid signed list
    /// is ingested.
    pub fn from_trust_anchor(
        provider: &dyn TrustAnchorProvider,
        stale_ttl: Duration,
    ) -> Result<Self, TrustAnchorError> {
        let pub_bytes = provider.pinned_identity_key_ed25519()?;
        Ok(Self::new(pub_bytes, stale_ttl))
    }

    pub fn new(identity_pub_ed25519: [u8; 32], stale_ttl: Duration) -> Self {
        Self {
            identity_pub_ed25519,
            stale_ttl,
            current_list: None,
            current_version: 0,
            last_refreshed_at: None,
            revoked_ids: HashSet::new(),
        }
    }

    pub fn identity_pub_ed25519(&self) -> &[u8; 32] {
        &self.identity_pub_ed25519
    }

    pub fn current_version(&self) -> u64 {
        self.current_version
    }

    /// Ingests a freshly fetched [`SignedRevocationList`] via
    /// `waylode_protocol::crypto::verify_revocation_list`, enforcing strict
    /// Ed25519 verification, monotonic version progression, and expiry bounds.
    pub fn update(
        &mut self,
        list: SignedRevocationList,
        now_secs: i64,
    ) -> Result<(), ProtocolError> {
        let min_version = if self.last_refreshed_at.is_some() {
            self.current_version
        } else {
            0
        };
        verify_revocation_list(&list, &self.identity_pub_ed25519, min_version, now_secs)?;

        self.current_version = list.version;
        self.revoked_ids = list.revoked_device_ids.iter().cloned().collect();
        self.current_list = Some(list);
        self.last_refreshed_at = Some(now_secs);
        Ok(())
    }

    /// Returns `true` when no valid list has been loaded, the list is expired,
    /// or `stale_ttl` has elapsed since the last verified refresh.
    pub fn is_stale(&self, now_secs: i64) -> bool {
        let (Some(refreshed), Some(list)) = (self.last_refreshed_at, &self.current_list) else {
            return true;
        };
        if now_secs >= list.expires_at {
            return true;
        }
        let age = now_secs.saturating_sub(refreshed);
        age > i64::try_from(self.stale_ttl.as_secs()).unwrap_or(i64::MAX)
    }

    /// Opus R3: if the host cannot refresh its IdentityKey-signed revocation
    /// list within TTL, it MUST fail closed and bypass remote approval holds.
    pub fn should_bypass_remote_holds(&self, now_secs: i64) -> bool {
        self.is_stale(now_secs)
    }

    pub fn is_revoked(&self, device_id: &str) -> bool {
        self.revoked_ids.contains(device_id)
    }

    /// Produces a mandatory [`RevocationPolicy::Enforced`] for `waylode-protocol`
    /// verifiers. Fails closed with [`ProtocolError::Expired`] whenever the
    /// cache is missing or stale past TTL.
    pub fn enforced_policy(&self, now_secs: i64) -> Result<RevocationPolicy<'_>, ProtocolError> {
        if self.is_stale(now_secs) {
            return Err(ProtocolError::Expired(
                "revocation list missing or stale past TTL; failing closed".into(),
            ));
        }
        let list = self.current_list.as_ref().ok_or_else(|| {
            ProtocolError::Expired("revocation list not loaded; failing closed".into())
        })?;
        Ok(RevocationPolicy::Enforced {
            list,
            min_version: self.current_version,
        })
    }

    /// Verifies a `DeviceCertificate` v2 through `waylode_protocol::crypto::verify_device_certificate`
    /// using our mandatory non-stale [`RevocationPolicy::Enforced`].
    pub fn verify_device_certificate(
        &self,
        cert: &DeviceCertificate,
        now_secs: i64,
    ) -> Result<(), ProtocolError> {
        let policy = self.enforced_policy(now_secs)?;
        verify_device_certificate(cert, &self.identity_pub_ed25519, policy, now_secs)
    }
}
