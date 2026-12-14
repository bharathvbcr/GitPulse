//! Platform user-presence providers for the secrets vault:
//!
//! * **macOS**: CryptoKit's `SecureEnclave.P256.KeyAgreement` through
//!   `swift/VaultEnclave.swift` (`SystemEnclave`, cfg `vault_enclave`).
//! * **Windows**: Windows Hello (`UserConsentVerifier`) / DPAPI with
//!   `CRYPTPROTECT_PROMPT_ON_UNPROTECT` (`WindowsEnclave`), explicitly removing
//!   `CRYPTPROTECT_UI_FORBIDDEN` so master key decryption always requires
//!   interactive OS consent.
//! * **Linux**: Interactive Polkit authorization (`org.freedesktop.PolicyKit1`
//!   via `pkcheck --allow-user-interaction`, `LinuxEnclave`), never reading an
//!   unlocked login keyring silently via `secret-tool`.
//! * **Verified fallback (Windows & Linux)**: When Windows Hello/DPAPI prompts
//!   or a graphical Linux Polkit agent are unavailable (e.g. headless SSH),
//!   [`PassphraseProvider`] drives `master.gpk` v4 (`Argon2id` +
//!   `ChaCha20Poly1305`) instead of falling back to silent keystore reads.
//!
//! Every interactive prompt enforces its caller-supplied `deadline`
//! ([`LAUNCH_DEADLINE`] = 10 s for terminal spawns, [`DIALOG_DEADLINE`] = 60 s
//! for explicit user actions) and fails closed to [`Opened::Declined`] /
//! [`PassphrasePrompt::Declined`] on timeout.

use super::error::{Result, VaultError};
use sha2_11::{Digest, Sha256};
use std::time::Duration;
use zeroize::Zeroizing;

/// How long the dialog may stay open when the person asked (Unlock, Add,
/// Restore) before it counts as declined.
pub const DIALOG_DEADLINE: Duration = Duration::from_secs(60);

/// How long it may stay open when a launch asked. Shorter on purpose: the
/// launch is a spawn the window's start watchdog (15 s) is timing, and a session
/// that starts after the watchdog gave up is reclaimed. A person who needs longer
/// presses Unlock first, which has no such clock, and the launch then asks nothing.
pub const LAUNCH_DEADLINE: Duration = Duration::from_secs(10);

/// The reason shown when GitPulse needs the key for a launch.
pub const LAUNCH_REASON: &str = "unlock the secrets vault so this session gets its secrets";
/// The reason shown when the person asked to unlock.
pub const UNLOCK_REASON: &str = "unlock the secrets vault";
/// The reason shown when the person is changing the vault.
pub const CHANGE_REASON: &str = "change the secrets vault";

/// An X9.63 uncompressed P-256 public key (macOS) or domain-tagged X25519
/// public key envelope (Windows/Linux, leading `0x04` + 32-byte key + 32-byte
/// SHA-256 integrity tag).
pub type PublicKey = [u8; super::format::PUBLIC_LEN];

/// A new enclave key: the opaque blob only this device's presence provider can
/// use, and its public half.
pub struct EnclaveKey {
    pub blob: Vec<u8>,
    pub public: PublicKey,
}

/// The result of sealing to an enclave public key: the throwaway key's public
/// half (stored in the file) and the agreed secret (never stored).
pub struct Sealed {
    pub ephemeral: PublicKey,
    pub shared: Zeroizing<[u8; 32]>,
}

/// The answer to one [`Enclave::open`]. Each way it can go wrong is its own
/// variant: a refused prompt, a machine that cannot ask, a key this device
/// cannot use, and an unexpected failure are four different things to the
/// person, and none may be reported as another or as success.
pub enum Opened {
    /// The person passed the check and the enclave agreed a secret.
    Verified(Zeroizing<[u8; 32]>),
    /// Cancelled, failed, or timed out. Never cached.
    Declined,
    /// This machine has no supported OS presence provider, or cannot evaluate
    /// the policy (e.g. headless Linux host without a Polkit agent).
    Unavailable,
    /// The blob cannot be used on this device (another machine, reset enclave,
    /// damage). The file is intact; the key it names is not reachable.
    KeyInvalid,
    /// The enclave failed some other way; the text is an error domain and code.
    Failed(String),
}

impl std::fmt::Debug for Opened {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Verified(_) => f.write_str("Verified(<redacted>)"),
            Self::Declined => f.write_str("Declined"),
            Self::Unavailable => f.write_str("Unavailable"),
            Self::KeyInvalid => f.write_str("KeyInvalid"),
            Self::Failed(why) => write!(f, "Failed({why})"),
        }
    }
}

pub trait Enclave: Send + Sync {
    /// Makes an enclave key with a user-presence access control, readable only
    /// while this device is unlocked. Draws no prompt.
    fn create(&self) -> Result<EnclaveKey>;

    /// Agrees a secret with `public` from a fresh software key, which is then
    /// discarded. Draws no prompt (it uses only the public key).
    fn seal_to(&self, public: &PublicKey) -> Result<Sealed>;

    /// Reloads the key from `blob` and repeats the agreement with `ephemeral`.
    /// This is what draws the OS presence prompt, with `reason` as its text.
    /// Blocks until answered, or until `deadline`, which counts as declined
    /// and cancels the prompt.
    fn open(&self, blob: &[u8], ephemeral: &PublicKey, reason: &str, deadline: Duration) -> Opened;

    /// Whether [`Self::open`] can ever answer `Verified` on this build and host.
    fn supported(&self) -> bool;
}

/// Answer to an interactive passphrase prompt for `master.gpk` v4 (Argon2id).
pub enum PassphrasePrompt {
    /// The person entered a non-empty passphrase.
    Provided(Zeroizing<String>),
    /// Cancelled, empty, or timed out past `deadline`.
    Declined,
    /// No interactive prompt (TTY or graphical askpass) is available.
    Unavailable,
}

impl std::fmt::Debug for PassphrasePrompt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Provided(_) => f.write_str("Provided(<redacted>)"),
            Self::Declined => f.write_str("Declined"),
            Self::Unavailable => f.write_str("Unavailable"),
        }
    }
}

/// Interactive passphrase fallback used on Windows and Linux when native OS
/// presence prompts (Windows Hello / DPAPI or Linux Polkit) are unavailable.
pub trait PassphraseProvider: Send + Sync {
    fn prompt(&self, reason: &str, creating: bool, deadline: Duration) -> PassphrasePrompt;
    fn available(&self) -> bool;
}

pub(crate) fn presence_disabled_by_env() -> bool {
    crate::env_compat::is_truthy_compat(
        "WAYLODE_DISABLE_VAULT_PRESENCE",
        "GITPULSE_DISABLE_VAULT_PRESENCE",
    )
}

// ---- Shared X25519 key-agreement helpers (Windows & Linux enclaves) --------

const DOMAIN_X25519_PUB: &[u8] = b"waylode-vault/x25519-pub\0";

pub(crate) fn pack_x25519_public(pk: &[u8; 32]) -> PublicKey {
    let mut out = [0u8; super::format::PUBLIC_LEN];
    out[0] = 0x04;
    out[1..33].copy_from_slice(pk);
    let mut hasher = Sha256::new();
    hasher.update(DOMAIN_X25519_PUB);
    hasher.update(pk);
    let tag: [u8; 32] = hasher.finalize().into();
    out[33..65].copy_from_slice(&tag);
    out
}

pub(crate) fn unpack_x25519_public(public: &PublicKey) -> Option<[u8; 32]> {
    if public[0] != 0x04 {
        return None;
    }
    let mut pk = [0u8; 32];
    pk.copy_from_slice(&public[1..33]);
    let mut hasher = Sha256::new();
    hasher.update(DOMAIN_X25519_PUB);
    hasher.update(pk);
    let expected: [u8; 32] = hasher.finalize().into();
    if expected != public[33..65] {
        return None;
    }
    Some(pk)
}

pub(crate) fn x25519_seal_to(public: &PublicKey) -> Result<Sealed> {
    let peer_bytes = unpack_x25519_public(public).ok_or(VaultError::Unreadable)?;
    let peer = x25519_dalek::PublicKey::from(peer_bytes);
    let ek_bytes = Zeroizing::new(super::format::random::<32>()?);
    let ek = x25519_dalek::StaticSecret::from(*ek_bytes);
    let epk = x25519_dalek::PublicKey::from(&ek);
    let shared = Zeroizing::new(ek.diffie_hellman(&peer).to_bytes());
    Ok(Sealed {
        ephemeral: pack_x25519_public(epk.as_bytes()),
        shared,
    })
}

pub(crate) fn x25519_agree(
    secret: &[u8; 32],
    ephemeral: &PublicKey,
) -> Option<Zeroizing<[u8; 32]>> {
    let peer_bytes = unpack_x25519_public(ephemeral)?;
    let peer = x25519_dalek::PublicKey::from(peer_bytes);
    let sk = x25519_dalek::StaticSecret::from(*secret);
    Some(Zeroizing::new(sk.diffie_hellman(&peer).to_bytes()))
}

// ---- macOS Secure Enclave --------------------------------------------------

/// The operating system's Secure Enclave (macOS).
pub struct SystemEnclave;

#[cfg(vault_enclave)]
mod bridge {
    use std::ffi::{c_char, c_int};

    unsafe extern "C" {
        pub fn gitpulse_vault_enclave_available() -> c_int;
        pub fn gitpulse_vault_enclave_create(
            blob_out: *mut u8,
            blob_cap: c_int,
            blob_len: *mut c_int,
            public_out: *mut u8,
            public_cap: c_int,
            msg: *mut u8,
            msg_cap: c_int,
        ) -> c_int;
        pub fn gitpulse_vault_enclave_seal(
            public_in: *const u8,
            public_len: c_int,
            ephemeral_out: *mut u8,
            ephemeral_cap: c_int,
            shared_out: *mut u8,
            shared_cap: c_int,
            msg: *mut u8,
            msg_cap: c_int,
        ) -> c_int;
        pub fn gitpulse_vault_enclave_open(
            blob_in: *const u8,
            blob_len: c_int,
            ephemeral_in: *const u8,
            ephemeral_len: c_int,
            reason: *const c_char,
            timeout_ms: c_int,
            shared_out: *mut u8,
            shared_cap: c_int,
            msg: *mut u8,
            msg_cap: c_int,
        ) -> c_int;
    }
}

/// The result codes of `swift/VaultEnclave.swift`.
#[cfg(vault_enclave)]
mod code {
    pub const OK: i32 = 0;
    pub const DECLINED: i32 = 1;
    pub const UNAVAILABLE: i32 = 2;
    pub const KEY_INVALID: i32 = 3;
}

#[cfg(vault_enclave)]
const MESSAGE_CAP: usize = 128;

/// The text the bridge wrote into `buffer` (up to its NUL), for an error.
#[cfg(vault_enclave)]
fn message(buffer: &[u8; MESSAGE_CAP]) -> String {
    let end = buffer.iter().position(|b| *b == 0).unwrap_or(buffer.len());
    String::from_utf8_lossy(&buffer[..end]).into_owned()
}

/// A bridge code that is not success, as a vault refusal (for the calls that
/// have no prompt to decline or key to invalidate).
#[cfg(vault_enclave)]
fn refusal(status: i32, buffer: &[u8; MESSAGE_CAP]) -> VaultError {
    if status == code::UNAVAILABLE {
        VaultError::PresenceUnavailable
    } else {
        VaultError::KeyStore(message(buffer))
    }
}

#[cfg(vault_enclave)]
impl Enclave for SystemEnclave {
    fn create(&self) -> Result<EnclaveKey> {
        let mut blob = vec![0u8; super::format::MAX_ENCLAVE_BLOB];
        let mut public = [0u8; super::format::PUBLIC_LEN];
        let mut length: std::ffi::c_int = 0;
        let mut text = [0u8; MESSAGE_CAP];
        // SAFETY: every pointer is to a live buffer of the capacity passed with
        // it, and the bridge writes within those capacities and keeps no pointer
        // past the call.
        let status = unsafe {
            bridge::gitpulse_vault_enclave_create(
                blob.as_mut_ptr(),
                std::ffi::c_int::try_from(blob.len()).unwrap_or(0),
                &mut length,
                public.as_mut_ptr(),
                std::ffi::c_int::try_from(public.len()).unwrap_or(0),
                text.as_mut_ptr(),
                std::ffi::c_int::try_from(text.len()).unwrap_or(0),
            )
        };
        if status != code::OK {
            return Err(refusal(status, &text));
        }
        let length = usize::try_from(length)
            .ok()
            .filter(|len| *len > 0 && *len <= blob.len())
            .ok_or_else(|| {
                VaultError::KeyStore("the enclave key blob has no usable size".into())
            })?;
        blob.truncate(length);
        if public[0] != 0x04 {
            return Err(VaultError::KeyStore(
                "the enclave public key is not an uncompressed point".into(),
            ));
        }
        Ok(EnclaveKey { blob, public })
    }

    fn seal_to(&self, public: &PublicKey) -> Result<Sealed> {
        let mut ephemeral = [0u8; super::format::PUBLIC_LEN];
        let mut shared = Zeroizing::new([0u8; 32]);
        let mut text = [0u8; MESSAGE_CAP];
        // SAFETY: as in `create`: live buffers, capacities passed, no retention.
        let status = unsafe {
            bridge::gitpulse_vault_enclave_seal(
                public.as_ptr(),
                std::ffi::c_int::try_from(public.len()).unwrap_or(0),
                ephemeral.as_mut_ptr(),
                std::ffi::c_int::try_from(ephemeral.len()).unwrap_or(0),
                shared.as_mut_ptr(),
                std::ffi::c_int::try_from(shared.len()).unwrap_or(0),
                text.as_mut_ptr(),
                std::ffi::c_int::try_from(text.len()).unwrap_or(0),
            )
        };
        if status != code::OK {
            return Err(refusal(status, &text));
        }
        Ok(Sealed { ephemeral, shared })
    }

    fn open(&self, blob: &[u8], ephemeral: &PublicKey, reason: &str, deadline: Duration) -> Opened {
        let (Ok(reason), Ok(blob_len)) = (
            std::ffi::CString::new(reason),
            std::ffi::c_int::try_from(blob.len()),
        ) else {
            return Opened::Declined;
        };
        if blob.is_empty() || blob.len() > super::format::MAX_ENCLAVE_BLOB {
            return Opened::KeyInvalid;
        }
        let millis = i32::try_from(deadline.as_millis()).unwrap_or(i32::MAX);
        let mut shared = Zeroizing::new([0u8; 32]);
        let mut text = [0u8; MESSAGE_CAP];
        // SAFETY: `blob`, `ephemeral` and `reason` outlive the call and the
        // bridge copies them before returning; the output buffers are live with
        // the capacities passed; nothing is retained past the call.
        let status = unsafe {
            bridge::gitpulse_vault_enclave_open(
                blob.as_ptr(),
                blob_len,
                ephemeral.as_ptr(),
                std::ffi::c_int::try_from(ephemeral.len()).unwrap_or(0),
                reason.as_ptr(),
                millis,
                shared.as_mut_ptr(),
                std::ffi::c_int::try_from(shared.len()).unwrap_or(0),
                text.as_mut_ptr(),
                std::ffi::c_int::try_from(text.len()).unwrap_or(0),
            )
        };
        match status {
            code::OK => Opened::Verified(shared),
            code::DECLINED => Opened::Declined,
            code::UNAVAILABLE => Opened::Unavailable,
            code::KEY_INVALID => Opened::KeyInvalid,
            _ => Opened::Failed(message(&text)),
        }
    }

    fn supported(&self) -> bool {
        // SAFETY: a call with no arguments and no memory effects.
        unsafe { bridge::gitpulse_vault_enclave_available() == 1 }
    }
}

#[cfg(not(vault_enclave))]
impl Enclave for SystemEnclave {
    fn create(&self) -> Result<EnclaveKey> {
        Err(VaultError::PresenceUnavailable)
    }

    fn seal_to(&self, _public: &PublicKey) -> Result<Sealed> {
        Err(VaultError::PresenceUnavailable)
    }

    fn open(
        &self,
        _blob: &[u8],
        _ephemeral: &PublicKey,
        _reason: &str,
        _deadline: Duration,
    ) -> Opened {
        Opened::Unavailable
    }

    fn supported(&self) -> bool {
        false
    }
}

// ---- Windows Hello / DPAPI Interactive Presence Provider -------------------

/// Result of unprotecting a Windows DPAPI / Windows Hello sealed key.
pub enum WindowsUnprotect {
    Verified(Zeroizing<[u8; 32]>),
    Declined,
    Unavailable,
    KeyInvalid,
    Failed(String),
}

/// Abstraction over Windows Hello (`UserConsentVerifier`) and interactive DPAPI
/// (`CRYPTPROTECT_PROMPT_ON_UNPROTECT`, never `CRYPTPROTECT_UI_FORBIDDEN`) so
/// the Windows enclave logic is unit-testable on every platform.
pub trait WindowsPresenceBackend: Send + Sync {
    fn is_available(&self) -> bool;
    fn protect_key(&self, plaintext: &[u8; 32], prompt: &str) -> Result<Vec<u8>>;
    fn unprotect_key(&self, blob: &[u8], reason: &str, deadline: Duration) -> WindowsUnprotect;
}

/// Windows presence provider implementing [`Enclave`] via X25519 sealed by
/// Windows Hello / interactive DPAPI (`CRYPTPROTECT_PROMPT_ON_UNPROTECT`).
pub struct WindowsPresenceEnclave<B: WindowsPresenceBackend> {
    backend: B,
}

impl<B: WindowsPresenceBackend> WindowsPresenceEnclave<B> {
    pub fn new(backend: B) -> Self {
        Self { backend }
    }
}

impl<B: WindowsPresenceBackend> Enclave for WindowsPresenceEnclave<B> {
    fn create(&self) -> Result<EnclaveKey> {
        if !self.backend.is_available() {
            return Err(VaultError::PresenceUnavailable);
        }
        let secret = Zeroizing::new(super::format::random::<32>()?);
        let sk = x25519_dalek::StaticSecret::from(*secret);
        let pk = x25519_dalek::PublicKey::from(&sk);
        let blob = self
            .backend
            .protect_key(&secret, "Waylode secrets vault master key")?;
        if blob.is_empty() || blob.len() > super::format::MAX_ENCLAVE_BLOB {
            return Err(VaultError::KeyStore(
                "Windows DPAPI sealed key blob exceeds vault limit".into(),
            ));
        }
        Ok(EnclaveKey {
            blob,
            public: pack_x25519_public(pk.as_bytes()),
        })
    }

    fn seal_to(&self, public: &PublicKey) -> Result<Sealed> {
        if !self.backend.is_available() {
            return Err(VaultError::PresenceUnavailable);
        }
        x25519_seal_to(public)
    }

    fn open(&self, blob: &[u8], ephemeral: &PublicKey, reason: &str, deadline: Duration) -> Opened {
        if !self.backend.is_available() {
            return Opened::Unavailable;
        }
        if blob.is_empty() || blob.len() > super::format::MAX_ENCLAVE_BLOB {
            return Opened::KeyInvalid;
        }
        match self.backend.unprotect_key(blob, reason, deadline) {
            WindowsUnprotect::Verified(secret) => match x25519_agree(&secret, ephemeral) {
                Some(shared) => Opened::Verified(shared),
                None => Opened::KeyInvalid,
            },
            WindowsUnprotect::Declined => Opened::Declined,
            WindowsUnprotect::Unavailable => Opened::Unavailable,
            WindowsUnprotect::KeyInvalid => Opened::KeyInvalid,
            WindowsUnprotect::Failed(why) => Opened::Failed(why),
        }
    }

    fn supported(&self) -> bool {
        self.backend.is_available()
    }
}

#[cfg(target_os = "windows")]
pub mod windows_backend {
    use super::*;
    use std::sync::mpsc;
    use windows_sys::Win32::Foundation::{ERROR_CANCELLED, ERROR_INVALID_DATA};
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_PROMPTSTRUCT,
        CRYPTPROTECT_PROMPT_ON_UNPROTECT, CRYPT_INTEGER_BLOB,
    };
    use windows_sys::Win32::System::Memory::LocalFree;
    use zeroize::Zeroize;

    const VAULT_DPAPI_ENTROPY: &[u8] = b"waylode-vault/windows-dpapi-v2/master-enclave\0";

    fn to_wide_nul(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Real Windows DPAPI backend with `CRYPTPROTECT_PROMPT_ON_UNPROTECT` and
    /// `dwFlags = 0` (explicitly NOT `CRYPTPROTECT_UI_FORBIDDEN`).
    pub struct SystemWindowsPresenceBackend;

    impl WindowsPresenceBackend for SystemWindowsPresenceBackend {
        fn is_available(&self) -> bool {
            !presence_disabled_by_env()
        }

        fn protect_key(&self, plaintext: &[u8; 32], prompt: &str) -> Result<Vec<u8>> {
            if !self.is_available() {
                return Err(VaultError::PresenceUnavailable);
            }
            let descr = to_wide_nul(prompt);
            let prompt_text = to_wide_nul(
                "Waylode requires your approval to unlock the encrypted secrets vault.",
            );
            let prompt_struct = CRYPTPROTECT_PROMPTSTRUCT {
                cbSize: std::mem::size_of::<CRYPTPROTECT_PROMPTSTRUCT>() as u32,
                dwPromptFlags: CRYPTPROTECT_PROMPT_ON_UNPROTECT,
                hwndApp: std::ptr::null_mut(),
                szPrompt: prompt_text.as_ptr(),
            };
            let data_in = CRYPT_INTEGER_BLOB {
                cbData: plaintext.len() as u32,
                pbData: plaintext.as_ptr() as *mut u8,
            };
            let entropy = CRYPT_INTEGER_BLOB {
                cbData: VAULT_DPAPI_ENTROPY.len() as u32,
                pbData: VAULT_DPAPI_ENTROPY.as_ptr() as *mut u8,
            };
            let mut data_out = CRYPT_INTEGER_BLOB {
                cbData: 0,
                pbData: std::ptr::null_mut(),
            };
            // SAFETY: all pointers reference live buffers for the call; `dwFlags = 0`
            // (never `CRYPTPROTECT_UI_FORBIDDEN`) with `CRYPTPROTECT_PROMPT_ON_UNPROTECT`
            // ensures Windows requires interactive user consent on unprotect.
            let ok = unsafe {
                CryptProtectData(
                    &data_in,
                    descr.as_ptr(),
                    &entropy,
                    std::ptr::null_mut(),
                    &prompt_struct,
                    0,
                    &mut data_out,
                )
            };
            if ok == 0 || data_out.pbData.is_null() || data_out.cbData == 0 {
                if !data_out.pbData.is_null() {
                    unsafe { LocalFree(data_out.pbData.cast()) };
                }
                let err = std::io::Error::last_os_error();
                return Err(VaultError::KeyStore(format!(
                    "Windows DPAPI CryptProtectData failed: {err}"
                )));
            }
            let protected =
                unsafe { std::slice::from_raw_parts(data_out.pbData, data_out.cbData as usize) }
                    .to_vec();
            unsafe { LocalFree(data_out.pbData.cast()) };
            Ok(protected)
        }

        fn unprotect_key(&self, blob: &[u8], reason: &str, deadline: Duration) -> WindowsUnprotect {
            if !self.is_available() {
                return WindowsUnprotect::Unavailable;
            }
            let blob_owned = blob.to_vec();
            let reason_owned = reason.to_owned();
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let outcome = dpapi_unprotect_interactive(&blob_owned, &reason_owned);
                let _ = tx.send(outcome);
            });
            match rx.recv_timeout(deadline) {
                Ok(outcome) => outcome,
                Err(_) => WindowsUnprotect::Declined,
            }
        }
    }

    fn dpapi_unprotect_interactive(blob: &[u8], reason: &str) -> WindowsUnprotect {
        let prompt_text = to_wide_nul(&format!("Waylode wants to {reason}."));
        let prompt_struct = CRYPTPROTECT_PROMPTSTRUCT {
            cbSize: std::mem::size_of::<CRYPTPROTECT_PROMPTSTRUCT>() as u32,
            dwPromptFlags: CRYPTPROTECT_PROMPT_ON_UNPROTECT,
            hwndApp: std::ptr::null_mut(),
            szPrompt: prompt_text.as_ptr(),
        };
        let data_in = CRYPT_INTEGER_BLOB {
            cbData: match u32::try_from(blob.len()) {
                Ok(n) => n,
                Err(_) => return WindowsUnprotect::KeyInvalid,
            },
            pbData: blob.as_ptr() as *mut u8,
        };
        let entropy = CRYPT_INTEGER_BLOB {
            cbData: VAULT_DPAPI_ENTROPY.len() as u32,
            pbData: VAULT_DPAPI_ENTROPY.as_ptr() as *mut u8,
        };
        let mut data_out = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: std::ptr::null_mut(),
        };
        // SAFETY: all pointers reference live buffers for the call; `dwFlags = 0`
        // (never `CRYPTPROTECT_UI_FORBIDDEN`) with `CRYPTPROTECT_PROMPT_ON_UNPROTECT`
        // enforces interactive Windows consent before decryption.
        let ok = unsafe {
            CryptUnprotectData(
                &data_in,
                std::ptr::null_mut(),
                &entropy,
                std::ptr::null_mut(),
                &prompt_struct,
                0,
                &mut data_out,
            )
        };
        if ok == 0 {
            let code = std::io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32;
            return match code {
                c if c == ERROR_CANCELLED => WindowsUnprotect::Declined,
                c if c == ERROR_INVALID_DATA => WindowsUnprotect::KeyInvalid,
                0x8009_000B | 0x8009_000F => WindowsUnprotect::KeyInvalid,
                0x8010_006E => WindowsUnprotect::Declined,
                other => WindowsUnprotect::Failed(format!("DPAPI error 0x{other:08x}")),
            };
        }
        if data_out.pbData.is_null() || data_out.cbData as usize != 32 {
            if !data_out.pbData.is_null() {
                unsafe {
                    let s =
                        std::slice::from_raw_parts_mut(data_out.pbData, data_out.cbData as usize);
                    s.zeroize();
                    LocalFree(data_out.pbData.cast());
                }
            }
            return WindowsUnprotect::KeyInvalid;
        }
        let mut key = Zeroizing::new([0u8; 32]);
        unsafe {
            let slice = std::slice::from_raw_parts_mut(data_out.pbData, 32);
            key.copy_from_slice(slice);
            slice.zeroize();
            LocalFree(data_out.pbData.cast());
        }
        WindowsUnprotect::Verified(key)
    }

    pub type WindowsEnclave = WindowsPresenceEnclave<SystemWindowsPresenceBackend>;

    impl WindowsEnclave {
        pub fn system() -> Self {
            Self::new(SystemWindowsPresenceBackend)
        }
    }
}

// ---- Linux Polkit Interactive Presence Provider ----------------------------

/// Outcome of an interactive Linux Polkit authorization check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinuxAuthOutcome {
    Authorized,
    Declined,
    Unavailable,
    Failed(String),
}

/// Abstraction over Polkit (`org.freedesktop.PolicyKit1` via
/// `pkcheck --allow-user-interaction`) so Linux presence flows are
/// unit-testable on every platform.
pub trait LinuxPresenceGate: Send + Sync {
    fn is_available(&self) -> bool;
    fn authorize(&self, reason: &str, deadline: Duration) -> LinuxAuthOutcome;
}

const LINUX_POLKIT_BLOB_PREFIX: &[u8; 16] = b"WLX25519-POLKIT\0";
const LINUX_POLKIT_BLOB_LEN: usize = 16 + 32;

/// Linux presence provider implementing [`Enclave`] via X25519 gated behind an
/// explicit interactive Polkit authorization check. Never reads an unlocked
/// login keyring silently via `secret-tool`.
pub struct LinuxPresenceEnclave<G: LinuxPresenceGate> {
    gate: G,
}

impl<G: LinuxPresenceGate> LinuxPresenceEnclave<G> {
    pub fn new(gate: G) -> Self {
        Self { gate }
    }
}

impl<G: LinuxPresenceGate> Enclave for LinuxPresenceEnclave<G> {
    fn create(&self) -> Result<EnclaveKey> {
        if !self.gate.is_available() {
            return Err(VaultError::PresenceUnavailable);
        }
        let secret = Zeroizing::new(super::format::random::<32>()?);
        let sk = x25519_dalek::StaticSecret::from(*secret);
        let pk = x25519_dalek::PublicKey::from(&sk);
        let mut blob = Vec::with_capacity(LINUX_POLKIT_BLOB_LEN);
        blob.extend_from_slice(LINUX_POLKIT_BLOB_PREFIX);
        blob.extend_from_slice(&*secret);
        Ok(EnclaveKey {
            blob,
            public: pack_x25519_public(pk.as_bytes()),
        })
    }

    fn seal_to(&self, public: &PublicKey) -> Result<Sealed> {
        if !self.gate.is_available() {
            return Err(VaultError::PresenceUnavailable);
        }
        x25519_seal_to(public)
    }

    fn open(&self, blob: &[u8], ephemeral: &PublicKey, reason: &str, deadline: Duration) -> Opened {
        if !self.gate.is_available() {
            return Opened::Unavailable;
        }
        if blob.len() != LINUX_POLKIT_BLOB_LEN || &blob[..16] != LINUX_POLKIT_BLOB_PREFIX {
            return Opened::KeyInvalid;
        }
        // Always require explicit interactive Polkit authorization BEFORE
        // touching the key material. Never falls back to silent `secret-tool`.
        match self.gate.authorize(reason, deadline) {
            LinuxAuthOutcome::Authorized => {
                let mut secret = Zeroizing::new([0u8; 32]);
                secret.copy_from_slice(&blob[16..48]);
                match x25519_agree(&secret, ephemeral) {
                    Some(shared) => Opened::Verified(shared),
                    None => Opened::KeyInvalid,
                }
            }
            LinuxAuthOutcome::Declined => Opened::Declined,
            LinuxAuthOutcome::Unavailable => Opened::Unavailable,
            LinuxAuthOutcome::Failed(why) => Opened::Failed(why),
        }
    }

    fn supported(&self) -> bool {
        self.gate.is_available()
    }
}

#[cfg(target_os = "linux")]
pub mod linux_backend {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::Instant;

    fn find_executable(name: &str, fallbacks: &[&str]) -> Option<PathBuf> {
        if let Some(path_var) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        for fb in fallbacks {
            let p = PathBuf::from(fb);
            if p.is_file() {
                return Some(p);
            }
        }
        None
    }

    fn has_graphical_session() -> bool {
        std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
            || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
    }

    fn has_system_dbus() -> bool {
        std::env::var_os("DBUS_SYSTEM_BUS_ADDRESS").is_some_and(|v| !v.is_empty())
            || Path::new("/run/dbus/system_bus_socket").exists()
    }

    /// Real Polkit presence gate using `pkcheck --allow-user-interaction`
    /// (`org.freedesktop.PolicyKit1`).
    pub struct PolkitPresenceGate;

    impl LinuxPresenceGate for PolkitPresenceGate {
        fn is_available(&self) -> bool {
            if presence_disabled_by_env() {
                return false;
            }
            has_graphical_session()
                && has_system_dbus()
                && find_executable("pkcheck", &["/usr/bin/pkcheck", "/usr/local/bin/pkcheck"])
                    .is_some()
        }

        fn authorize(&self, _reason: &str, deadline: Duration) -> LinuxAuthOutcome {
            if !self.is_available() {
                return LinuxAuthOutcome::Unavailable;
            }
            let Some(pkcheck) =
                find_executable("pkcheck", &["/usr/bin/pkcheck", "/usr/local/bin/pkcheck"])
            else {
                return LinuxAuthOutcome::Unavailable;
            };
            let pid = std::process::id().to_string();
            // `pkcheck` talks to `org.freedesktop.PolicyKit1` on the system bus
            // and prompts the desktop Polkit agent when `--allow-user-interaction`
            // is passed.
            #[allow(clippy::disallowed_methods)]
            let mut child = match Command::new(pkcheck)
                .args([
                    "--action-id",
                    "org.freedesktop.policykit.exec",
                    "--process",
                    &pid,
                    "--allow-user-interaction",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
            {
                Ok(child) => child,
                Err(_) => return LinuxAuthOutcome::Unavailable,
            };

            let start = Instant::now();
            loop {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        let mut stderr_text = String::new();
                        if let Some(mut err) = child.stderr.take() {
                            use std::io::Read;
                            let _ = err.read_to_string(&mut stderr_text);
                        }
                        let code = status.code().unwrap_or(-1);
                        if code == 0 {
                            return LinuxAuthOutcome::Authorized;
                        }
                        let lower = stderr_text.to_ascii_lowercase();
                        if code == 126
                            || code == 127
                            || lower.contains("no authentication agent")
                            || lower.contains("cannot connect")
                            || lower.contains("org.freedesktop.policykit1")
                        {
                            return LinuxAuthOutcome::Unavailable;
                        }
                        return LinuxAuthOutcome::Declined;
                    }
                    Ok(None) => {
                        if start.elapsed() >= deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            return LinuxAuthOutcome::Declined;
                        }
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    Err(e) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return LinuxAuthOutcome::Failed(e.kind().to_string());
                    }
                }
            }
        }
    }

    pub type LinuxEnclave = LinuxPresenceEnclave<PolkitPresenceGate>;

    impl LinuxEnclave {
        pub fn system() -> Self {
            Self::new(PolkitPresenceGate)
        }
    }
}

// ---- System Passphrase Fallback (Argon2id v4) ------------------------------

/// Interactive passphrase prompt used when OS presence (Windows Hello / Linux
/// Polkit) is unavailable (e.g. headless Linux SSH). Never reads silently.
pub struct SystemPassphraseProvider;

impl SystemPassphraseProvider {
    #[cfg(target_os = "linux")]
    fn find_askpass() -> Option<(&'static str, std::path::PathBuf)> {
        let has_gui = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
            || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
        if has_gui {
            for tool in ["zenity", "kdialog"] {
                if let Some(path_var) = std::env::var_os("PATH") {
                    for dir in std::env::split_paths(&path_var) {
                        let p = dir.join(tool);
                        if p.is_file() {
                            return Some((tool, p));
                        }
                    }
                }
            }
        }
        None
    }

    #[cfg(unix)]
    fn has_controlling_tty() -> bool {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .is_ok()
    }
}

impl PassphraseProvider for SystemPassphraseProvider {
    fn available(&self) -> bool {
        if presence_disabled_by_env() {
            return false;
        }
        #[cfg(target_os = "linux")]
        {
            Self::find_askpass().is_some() || Self::has_controlling_tty()
        }
        #[cfg(target_os = "windows")]
        {
            true
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            false
        }
    }

    fn prompt(&self, reason: &str, creating: bool, deadline: Duration) -> PassphrasePrompt {
        if !self.available() {
            return PassphrasePrompt::Unavailable;
        }
        #[cfg(target_os = "linux")]
        {
            if let Some((kind, program)) = Self::find_askpass() {
                let title = if creating {
                    "Create Waylode vault passphrase"
                } else {
                    "Unlock Waylode secrets vault"
                };
                let args: Vec<String> = if kind == "zenity" {
                    vec![
                        "--password".into(),
                        format!("--title={title}"),
                        format!("--text=Enter passphrase to {reason}:"),
                    ]
                } else {
                    vec![
                        "--password".into(),
                        format!("Enter passphrase to {reason}:"),
                        "--title".into(),
                        title.into(),
                    ]
                };
                #[allow(clippy::disallowed_methods)]
                let mut child = match std::process::Command::new(program)
                    .args(&args)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                {
                    Ok(c) => c,
                    Err(_) => return PassphrasePrompt::Unavailable,
                };
                let start = std::time::Instant::now();
                loop {
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            if !status.success() {
                                return PassphrasePrompt::Declined;
                            }
                            let mut buf = Zeroizing::new(String::new());
                            if let Some(mut out) = child.stdout.take() {
                                use std::io::Read;
                                let _ = out.read_to_string(&mut buf);
                            }
                            let trimmed = buf.trim_end_matches(&['\r', '\n'][..]).to_owned();
                            if trimmed.is_empty() {
                                return PassphrasePrompt::Declined;
                            }
                            return PassphrasePrompt::Provided(Zeroizing::new(trimmed));
                        }
                        Ok(None) => {
                            if start.elapsed() >= deadline {
                                let _ = child.kill();
                                let _ = child.wait();
                                return PassphrasePrompt::Declined;
                            }
                            std::thread::sleep(Duration::from_millis(25));
                        }
                        Err(_) => {
                            let _ = child.kill();
                            let _ = child.wait();
                            return PassphrasePrompt::Declined;
                        }
                    }
                }
            }
            // Headless TTY prompt via `/dev/tty` with echo disabled, bounded by `deadline`.
            return prompt_tty_passphrase(reason, deadline);
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (reason, creating, deadline);
            PassphrasePrompt::Unavailable
        }
    }
}

#[cfg(target_os = "linux")]
fn prompt_tty_passphrase(reason: &str, deadline: Duration) -> PassphrasePrompt {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::io::AsRawFd;
    use std::sync::mpsc;

    let Ok(tty) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
    else {
        return PassphrasePrompt::Unavailable;
    };

    let reason_owned = reason.to_owned();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let fd = tty.as_raw_fd();
        let mut orig: libc::termios = unsafe { std::mem::zeroed() };
        let had_termios = unsafe { libc::tcgetattr(fd, &mut orig) == 0 };
        if had_termios {
            let mut noecho = orig;
            noecho.c_lflag &= !libc::ECHO;
            unsafe {
                let _ = libc::tcsetattr(fd, libc::TCSANOW, &noecho);
            }
        }
        let mut writer = &tty;
        let _ = write!(writer, "Waylode vault passphrase ({reason_owned}): ");
        let _ = writer.flush();
        let mut reader = BufReader::new(&tty);
        let mut line = Zeroizing::new(String::new());
        let read_res = reader.read_line(&mut line);
        let _ = writeln!(writer);
        if had_termios {
            unsafe {
                let _ = libc::tcsetattr(fd, libc::TCSANOW, &orig);
            }
        }
        let outcome = match read_res {
            Ok(n) if n > 0 => {
                let trimmed = line.trim_end_matches(&['\r', '\n'][..]).to_owned();
                if trimmed.is_empty() {
                    PassphrasePrompt::Declined
                } else {
                    PassphrasePrompt::Provided(Zeroizing::new(trimmed))
                }
            }
            _ => PassphrasePrompt::Declined,
        };
        let _ = tx.send(outcome);
    });

    match rx.recv_timeout(deadline) {
        Ok(outcome) => outcome,
        Err(_) => PassphrasePrompt::Declined,
    }
}

/// Returns the platform's native OS presence provider implementing [`Enclave`].
pub fn system_enclave() -> std::sync::Arc<dyn Enclave> {
    #[cfg(target_os = "macos")]
    {
        std::sync::Arc::new(SystemEnclave)
    }
    #[cfg(target_os = "windows")]
    {
        std::sync::Arc::new(windows_backend::WindowsEnclave::system())
    }
    #[cfg(target_os = "linux")]
    {
        std::sync::Arc::new(linux_backend::LinuxEnclave::system())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        std::sync::Arc::new(SystemEnclave)
    }
}

/// Returns the platform's Argon2id passphrase fallback provider (Windows &
/// Linux only; macOS enforces the Secure Enclave zero-fallback invariant).
pub fn system_passphrase_provider() -> Option<std::sync::Arc<dyn PassphraseProvider>> {
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    {
        Some(std::sync::Arc::new(SystemPassphraseProvider))
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        None
    }
}

/// Whether this host can unlock the vault with explicit user presence (macOS
/// Secure Enclave, Windows Hello/DPAPI prompt, Linux Polkit, or Argon2id
/// passphrase fallback on Windows/Linux). Never returns true for silent
/// `secret-tool` or `CRYPTPROTECT_UI_FORBIDDEN` reads.
pub fn is_supported() -> bool {
    if presence_disabled_by_env() {
        return false;
    }
    if system_enclave().supported() {
        return true;
    }
    system_passphrase_provider().is_some_and(|p| p.available())
}
