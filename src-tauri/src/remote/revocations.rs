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

use crate::remote::config::{probe_keychain_status, KeychainStatus};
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
/// Keychain account name storing the 32-byte Account IdentityKey Ed25519 signing seed.
pub const IDENTITY_SEED_ACCOUNT: &str = "account-identity-ed25519-seed";
/// Keychain account name storing the 32-byte host device Ed25519 signing seed.
pub const HOST_ED25519_SEED_ACCOUNT: &str = "host-device-ed25519-seed";
/// Keychain account name storing the 32-byte host static X25519 Noise IK secret.
pub const HOST_NOISE_X25519_ACCOUNT: &str = "host-noise-static-x25519";
/// Keychain account name storing the 32-byte pinned Enterprise org Ed25519 verifying key.
pub const ORG_VERIFYING_KEY_ACCOUNT: &str = "enterprise-org-ed25519-pub";

/// Errors produced when loading trust anchors from the platform Keychain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustAnchorError {
    KeychainLocked(String),
    Unavailable(String),
    InvalidKeyMaterial(String),
}

impl std::fmt::Display for TrustAnchorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TrustAnchorError::KeychainLocked(msg) => write!(f, "keychain_locked: {msg}"),
            TrustAnchorError::Unavailable(msg) => write!(f, "trust_anchor_unavailable: {msg}"),
            TrustAnchorError::InvalidKeyMaterial(msg) => write!(f, "invalid key material: {msg}"),
        }
    }
}

impl std::error::Error for TrustAnchorError {}

/// Source of pinned trust anchors and host secrets (OS Keychain / Secret
/// Service in production; never an agent-writable `0600` file).
pub trait TrustAnchorProvider: Send + Sync {
    /// Non-blocking Keychain status check.
    fn keychain_status(&self) -> KeychainStatus;
    /// Pinned Account `IdentityKey` Ed25519 public key (32 bytes) to which all
    /// `DeviceCertificate`s and `SignedRevocationList`s chain.
    fn pinned_identity_key_ed25519(&self) -> Result<[u8; 32], TrustAnchorError>;
    /// This host device's Ed25519 signing seed (32 bytes) for relay WS auth.
    fn host_device_ed25519_seed(&self) -> Result<Zeroizing<[u8; 32]>, TrustAnchorError>;
    /// This host device's static X25519 secret key (32 bytes) for Noise `IK`.
    fn host_noise_static_x25519(&self) -> Result<Zeroizing<[u8; 32]>, TrustAnchorError>;
    /// Pinned Enterprise organization Ed25519 verifying key (32 bytes) used to
    /// verify offline `OrgPolicyBundle` signatures.
    fn pinned_org_key_ed25519(&self) -> Result<[u8; 32], TrustAnchorError>;

    /// Decodes the pinned Enterprise organization Ed25519 verifying key from
    /// [`Self::pinned_org_key_ed25519`].
    fn pinned_org_verifying_key(&self) -> Result<ed25519_dalek::VerifyingKey, TrustAnchorError> {
        let bytes = self.pinned_org_key_ed25519()?;
        ed25519_dalek::VerifyingKey::from_bytes(&bytes)
            .map_err(|e| TrustAnchorError::InvalidKeyMaterial(format!("org verifying key: {e}")))
    }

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
/// - On macOS: queries the Data Protection Keychain (`kSecUseDataProtectionKeychain`)
///   scoped to `access_group` via Security.framework `SecItemCopyMatching`,
///   after a non-blocking `<1ms` lock check (`probe_keychain_status`). Never
///   reads keys from an agent-writable `0600` file and never prompts.
/// - On Linux: queries the Linux Secret Service (`org.freedesktop.secrets`) via
///   [`crate::secitem::SecItems`] scoped to `service:access_group`.
/// - On Windows: queries Windows Credential Manager via [`crate::secitem::SecItems`]
///   scoped to `service:access_group`.
#[derive(Debug, Clone)]
pub struct PlatformTrustAnchor {
    access_group: String,
    service: String,
}

impl PlatformTrustAnchor {
    pub fn new(access_group: impl Into<String>) -> Self {
        Self {
            access_group: access_group.into(),
            service: TRUST_ANCHOR_SERVICE.to_string(),
        }
    }

    pub fn access_group(&self) -> &str {
        &self.access_group
    }

    #[cfg(any(target_os = "linux", target_os = "windows", test))]
    fn scoped_service(&self) -> String {
        format!("{}:{}", self.service, self.access_group)
    }

    #[cfg(any(target_os = "linux", target_os = "windows", test))]
    pub(crate) fn read_fixed_32_from_store(
        &self,
        store: &dyn crate::secitem::GenericPasswords,
        account: &str,
    ) -> Result<Zeroizing<[u8; 32]>, TrustAnchorError> {
        let scoped = self.scoped_service();
        match store.read(&scoped, account) {
            Ok(Some(mut bytes)) => {
                use zeroize::Zeroize as _;
                if bytes.len() != 32 {
                    let len = bytes.len();
                    bytes.zeroize();
                    return Err(TrustAnchorError::InvalidKeyMaterial(format!(
                        "Keychain item '{account}' expected 32 bytes, got {len}"
                    )));
                }
                let mut key = Zeroizing::new([0u8; 32]);
                key.copy_from_slice(&bytes);
                bytes.zeroize();
                Ok(key)
            }
            Ok(None) => Err(TrustAnchorError::Unavailable(format!(
                "Keychain trust anchor '{account}' not provisioned in access group '{}'",
                self.access_group
            ))),
            Err(err) => {
                if err.to_ascii_lowercase().contains("locked") {
                    Err(TrustAnchorError::KeychainLocked(err))
                } else {
                    Err(TrustAnchorError::Unavailable(err))
                }
            }
        }
    }

    /// Replaces a 32-byte trust anchor item in `store` (Linux Secret Service /
    /// Windows Credential Manager via [`crate::secitem::SecItems`]). The store's
    /// `add` never updates, so an existing item is removed first.
    #[cfg(any(target_os = "linux", target_os = "windows", test))]
    pub(crate) fn write_fixed_32_to_store(
        &self,
        store: &dyn crate::secitem::GenericPasswords,
        account: &str,
        value: &[u8; 32],
    ) -> Result<(), TrustAnchorError> {
        let scoped = self.scoped_service();
        let map_err = |err: String| {
            if err.to_ascii_lowercase().contains("locked") {
                TrustAnchorError::KeychainLocked(err)
            } else {
                TrustAnchorError::Unavailable(err)
            }
        };
        store.delete(&scoped, account).map_err(map_err)?;
        store.add(&scoped, account, value).map_err(map_err)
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
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        {
            self.read_fixed_32_from_store(&crate::secitem::SecItems, account)
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            let _ = account;
            Err(TrustAnchorError::Unavailable(
                "OS keychain trust anchor is not supported on this platform".into(),
            ))
        }
    }

    fn write_fixed_32(&self, account: &str, value: &[u8; 32]) -> Result<(), TrustAnchorError> {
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
            macos_data_protection::write_item_32(&self.access_group, &self.service, account, value)
        }
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        {
            self.write_fixed_32_to_store(&crate::secitem::SecItems, account, value)
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            let _ = (account, value);
            Err(TrustAnchorError::Unavailable(
                "OS Secret Service trust anchor provisioning is unavailable on this platform"
                    .into(),
            ))
        }
    }

    /// Provisions the three required 32-byte host trust anchor keys into the
    /// OS Keychain (macOS Data Protection Keychain) or Linux Secret Service
    /// (`org.freedesktop.secrets`) without ever calling `/usr/bin/security` or
    /// writing key material to disk.
    pub fn provision_keys(
        &self,
        identity_pub_ed25519: &[u8; 32],
        host_ed25519_seed: &[u8; 32],
        host_noise_static_x25519: &[u8; 32],
    ) -> Result<(), TrustAnchorError> {
        self.write_fixed_32(IDENTITY_PUB_ACCOUNT, identity_pub_ed25519)?;
        self.write_fixed_32(HOST_ED25519_SEED_ACCOUNT, host_ed25519_seed)?;
        self.write_fixed_32(HOST_NOISE_X25519_ACCOUNT, host_noise_static_x25519)?;
        Ok(())
    }

    /// Provisions the 32-byte Account `IdentityKey` Ed25519 signing seed in
    /// the same OS Keychain / Secret Service so Desktop can issue
    /// `DeviceCertificate` v2 and `SignedRevocationList` without touching disk.
    pub fn provision_identity_seed(
        &self,
        identity_seed: &[u8; 32],
    ) -> Result<(), TrustAnchorError> {
        self.write_fixed_32(IDENTITY_SEED_ACCOUNT, identity_seed)
    }

    /// Reads the Account `IdentityKey` Ed25519 signing seed from the OS
    /// Keychain / Secret Service.
    pub fn identity_ed25519_seed(&self) -> Result<Zeroizing<[u8; 32]>, TrustAnchorError> {
        self.read_fixed_32(IDENTITY_SEED_ACCOUNT)
    }
}

impl TrustAnchorProvider for PlatformTrustAnchor {
    fn keychain_status(&self) -> KeychainStatus {
        probe_keychain_status(&self.access_group)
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

    fn pinned_org_key_ed25519(&self) -> Result<[u8; 32], TrustAnchorError> {
        let bytes = self.read_fixed_32(ORG_VERIFYING_KEY_ACCOUNT)?;
        Ok(*bytes)
    }
}

#[cfg(target_os = "macos")]
mod macos_data_protection {
    use super::TrustAnchorError;
    use crate::macos_cf::{
        cf_data_try, cf_dictionary_try, cf_string_try, kCFBooleanTrue, CFDataGetBytePtr,
        CFDataGetLength, CFTypeRef, OwnedCf,
    };
    use zeroize::Zeroizing;

    type OSStatus = i32;

    const ERR_SEC_SUCCESS: OSStatus = 0;
    const ERR_SEC_DUPLICATE_ITEM: OSStatus = -25299;
    const ERR_SEC_ITEM_NOT_FOUND: OSStatus = -25300;
    const ERR_SEC_INTERACTION_NOT_ALLOWED: OSStatus = -25308;
    const ERR_SEC_MISSING_ENTITLEMENT: OSStatus = -34018;

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        static kSecClass: CFTypeRef;
        static kSecClassGenericPassword: CFTypeRef;
        static kSecAttrService: CFTypeRef;
        static kSecAttrAccount: CFTypeRef;
        static kSecAttrAccessGroup: CFTypeRef;
        static kSecAttrAccessible: CFTypeRef;
        static kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly: CFTypeRef;
        static kSecUseDataProtectionKeychain: CFTypeRef;
        static kSecReturnData: CFTypeRef;
        static kSecValueData: CFTypeRef;
        static kSecMatchLimit: CFTypeRef;
        static kSecMatchLimitOne: CFTypeRef;
        fn SecItemCopyMatching(query: CFTypeRef, result: *mut CFTypeRef) -> OSStatus;
        fn SecItemAdd(attributes: CFTypeRef, result: *mut CFTypeRef) -> OSStatus;
        fn SecItemUpdate(query: CFTypeRef, attributes_to_update: CFTypeRef) -> OSStatus;
    }

    fn cf_string(s: &str) -> Result<OwnedCf, TrustAnchorError> {
        cf_string_try(s, || {
            TrustAnchorError::Unavailable("CFStringCreateWithBytes returned null".into())
        })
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
        let dict = unsafe {
            cf_dictionary_try(
                &[
                    (kSecClass, kSecClassGenericPassword),
                    (kSecAttrService, cf_service.as_ptr()),
                    (kSecAttrAccount, cf_account.as_ptr()),
                    (kSecAttrAccessGroup, cf_group.as_ptr()),
                    (kSecUseDataProtectionKeychain, kCFBooleanTrue),
                    (kSecReturnData, kCFBooleanTrue),
                    (kSecMatchLimit, kSecMatchLimitOne),
                ],
                || TrustAnchorError::Unavailable("CFDictionaryCreate returned null".into()),
            )?
        };

        let mut out: CFTypeRef = std::ptr::null();
        // SAFETY: `dict` is a valid CFDictionaryRef and `out` is a valid out-pointer.
        let status = unsafe { SecItemCopyMatching(dict.as_ptr(), &mut out) };
        let _out_guard = OwnedCf::new(out);

        match status {
            ERR_SEC_SUCCESS => {
                if out.is_null() {
                    return Err(TrustAnchorError::Unavailable(format!(
                        "Keychain item '{account}' returned empty data"
                    )));
                }
                // SAFETY: `kSecReturnData = true` guarantees `out` is a CFDataRef on success.
                let len = unsafe { CFDataGetLength(out) };
                if len != 32 {
                    return Err(TrustAnchorError::InvalidKeyMaterial(format!(
                        "Keychain item '{account}' expected 32 bytes, got {len}"
                    )));
                }
                // SAFETY: `len == 32`, non-null CFDataRef kept alive by `_out_guard`.
                let slice = unsafe { std::slice::from_raw_parts(CFDataGetBytePtr(out), 32) };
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

    /// Writes or updates a 32-byte key in the macOS Data Protection Keychain
    /// Access Group via `SecItemAdd` / `SecItemUpdate` with
    /// `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly` (never calling
    /// `/usr/bin/security`).
    pub(super) fn write_item_32(
        access_group: &str,
        service: &str,
        account: &str,
        secret: &[u8; 32],
    ) -> Result<(), TrustAnchorError> {
        let cf_service = cf_string(service)?;
        let cf_account = cf_string(account)?;
        let cf_group = cf_string(access_group)?;
        let cf_secret = cf_data_try(secret, || {
            TrustAnchorError::Unavailable("CFDataCreate returned null".into())
        })?;

        // SAFETY: Security.framework and CoreFoundation extern statics are valid
        // constant CFTypeRefs for the lifetime of the process.
        let add_dict = unsafe {
            cf_dictionary_try(
                &[
                    (kSecClass, kSecClassGenericPassword),
                    (kSecAttrService, cf_service.as_ptr()),
                    (kSecAttrAccount, cf_account.as_ptr()),
                    (kSecAttrAccessGroup, cf_group.as_ptr()),
                    (kSecUseDataProtectionKeychain, kCFBooleanTrue),
                    (
                        kSecAttrAccessible,
                        kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
                    ),
                    (kSecValueData, cf_secret.as_ptr()),
                ],
                || TrustAnchorError::Unavailable("CFDictionaryCreate returned null".into()),
            )?
        };

        // SAFETY: `add_dict` is a valid CFDictionaryRef.
        let status = unsafe { SecItemAdd(add_dict.as_ptr(), std::ptr::null_mut()) };
        if status == ERR_SEC_SUCCESS {
            return Ok(());
        }
        if status == ERR_SEC_DUPLICATE_ITEM {
            // SAFETY: see above; all values are live CFTypeRefs.
            let query = unsafe {
                cf_dictionary_try(
                    &[
                        (kSecClass, kSecClassGenericPassword),
                        (kSecAttrService, cf_service.as_ptr()),
                        (kSecAttrAccount, cf_account.as_ptr()),
                        (kSecAttrAccessGroup, cf_group.as_ptr()),
                        (kSecUseDataProtectionKeychain, kCFBooleanTrue),
                    ],
                    || {
                        TrustAnchorError::Unavailable(
                            "CFDictionaryCreate returned null for update query".into(),
                        )
                    },
                )?
            };
            // SAFETY: see above; all values are live CFTypeRefs.
            let update = unsafe {
                cf_dictionary_try(
                    &[
                        (kSecValueData, cf_secret.as_ptr()),
                        (
                            kSecAttrAccessible,
                            kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
                        ),
                    ],
                    || {
                        TrustAnchorError::Unavailable(
                            "CFDictionaryCreate returned null for update attrs".into(),
                        )
                    },
                )?
            };

            // SAFETY: Both `query` and `update` are valid CFDictionaryRefs.
            let upd_status = unsafe { SecItemUpdate(query.as_ptr(), update.as_ptr()) };
            return match upd_status {
                ERR_SEC_SUCCESS => Ok(()),
                ERR_SEC_INTERACTION_NOT_ALLOWED => Err(TrustAnchorError::KeychainLocked(format!(
                    "Data Protection Keychain locked while updating '{account}' (OSStatus {upd_status})"
                ))),
                ERR_SEC_MISSING_ENTITLEMENT => Err(TrustAnchorError::Unavailable(format!(
                    "Data Protection Keychain entitlement missing for access group '{access_group}' (OSStatus {upd_status})"
                ))),
                other => Err(TrustAnchorError::Unavailable(format!(
                    "Data Protection Keychain update for '{account}' failed (OSStatus {other})"
                ))),
            };
        }

        match status {
            ERR_SEC_INTERACTION_NOT_ALLOWED => Err(TrustAnchorError::KeychainLocked(format!(
                "Data Protection Keychain locked while writing '{account}' (OSStatus {status})"
            ))),
            ERR_SEC_MISSING_ENTITLEMENT => Err(TrustAnchorError::Unavailable(format!(
                "Data Protection Keychain entitlement missing for access group '{access_group}' (OSStatus {status})"
            ))),
            other => Err(TrustAnchorError::Unavailable(format!(
                "Data Protection Keychain write for '{account}' failed (OSStatus {other})"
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
    pub org_pub_ed25519: Option<[u8; 32]>,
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
            org_pub_ed25519: None,
        }
    }

    pub fn with_org_key(mut self, org_pub_ed25519: [u8; 32]) -> Self {
        self.org_pub_ed25519 = Some(org_pub_ed25519);
        self
    }

    pub fn locked(reason: impl Into<String>) -> Self {
        Self {
            status: KeychainStatus::KeychainLocked {
                reason: reason.into(),
            },
            identity_pub_ed25519: [0u8; 32],
            host_ed25519_seed: Zeroizing::new([0u8; 32]),
            host_noise_static_x25519: Zeroizing::new([0u8; 32]),
            org_pub_ed25519: None,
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

    fn pinned_org_key_ed25519(&self) -> Result<[u8; 32], TrustAnchorError> {
        match &self.status {
            KeychainStatus::Unlocked { .. } => self.org_pub_ed25519.ok_or_else(|| {
                TrustAnchorError::Unavailable("enterprise org verifying key not provisioned".into())
            }),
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

    pub fn current_list(&self) -> Option<&SignedRevocationList> {
        self.current_list.as_ref()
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
