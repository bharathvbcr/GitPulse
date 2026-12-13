//! Offline Ed25519 referral activation receipts for Waylode Primary.
//!
//! Strictly opt-in and air-gapped:
//! - Reading status never creates a keypair, writes disk state, or touches the network.
//! - Generating a receipt validates an opaque alphanumeric referral code, verifies local
//!   installation state, lazily creates or loads an installation-scoped Ed25519 keypair
//!   stored via [`crate::secitem::GenericPasswords`], and signs a canonical JSON payload
//!   containing zero PII, repository paths, Git identities, or hardware fingerprints.
//! - Receipts are formatted as `wlr1.<base64url(canonical_json)>.<base64url(signature)>`
//!   so users can inspect every signed field and paste the receipt manually.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use waylode_protocol::canonical::{canonical_json_bytes, hex_encode};
use zeroize::Zeroize;

use crate::secitem::GenericPasswords;

/// Receipt token version prefix.
pub const RECEIPT_PREFIX: &str = "wlr1";

/// Domain separator hashed ahead of the canonical JSON payload before Ed25519 signing.
pub const RECEIPT_SIGNING_DOMAIN: &[u8] = b"waylode-referral-receipt/v1\n";

/// OS credential store service name for the installation referral signing key.
pub const KEYCHAIN_SERVICE: &str = "com.waylode.referral";

/// OS credential store account name for the installation referral signing key.
pub const KEYCHAIN_ACCOUNT: &str = "install-signing-key-v1";

/// Minimum and maximum length of an opaque referral code.
pub const MIN_CODE_LEN: usize = 4;
pub const MAX_CODE_LEN: usize = 64;

/// Nonce byte length (128 bits of OS randomness).
const NONCE_BYTES: usize = 16;

/// Private fallback filename on non-macOS hosts where `Security.framework` is absent.
#[cfg(not(target_os = "macos"))]
const FALLBACK_KEY_FILE: &str = "referral-install-key.v1";

/// Read-only status of the local referral receipt subsystem.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReferralReceiptStatus {
    /// Whether local Waylode installation / first-launch state is present.
    pub local_activation_verified: bool,
    /// Whether an installation Ed25519 keypair already exists in the credential store.
    pub has_installation_key: bool,
    /// Current Waylode Primary version that will be embedded in generated receipts.
    pub app_version: String,
}

/// Canonical payload embedded inside every `wlr1.` offline referral receipt.
///
/// Contains strictly non-identifying installation confirmation fields:
/// no PII, no repository paths, no Git identities, and no hardware fingerprints.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReferralReceiptPayload {
    pub app_version: String,
    pub installation_public_key: String,
    pub nonce: String,
    pub referral_code: String,
    pub timestamp_utc: String,
}

/// Result returned to the frontend when the user explicitly generates a receipt.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GeneratedReferralReceipt {
    /// Compact copyable receipt string: `wlr1.<payload_b64url>.<sig_b64url>`.
    pub receipt: String,
    /// Exact structured fields signed inside `receipt`.
    pub payload: ReferralReceiptPayload,
    /// Canonical JSON bytes (UTF-8) that were base64url-encoded and signed.
    pub canonical_payload_json: String,
}

/// Validates and trims an opaque alphanumeric referral code.
///
/// Accepts ASCII letters, digits, `-`, and `_` (length 4..=64), starting and ending
/// with an ASCII alphanumeric character and containing at least 4 alphanumeric characters.
pub fn validate_referral_code(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.len() < MIN_CODE_LEN || trimmed.len() > MAX_CODE_LEN {
        return Err(format!(
            "Referral code must be between {MIN_CODE_LEN} and {MAX_CODE_LEN} characters."
        ));
    }
    let bytes = trimmed.as_bytes();
    if !bytes.first().is_some_and(|b| b.is_ascii_alphanumeric())
        || !bytes.last().is_some_and(|b| b.is_ascii_alphanumeric())
    {
        return Err("Referral code must start and end with a letter or digit.".into());
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(
            "Referral code may contain only ASCII letters, digits, hyphens (-), and underscores (_)."
                .into(),
        );
    }
    let alnum_count = bytes.iter().filter(|b| b.is_ascii_alphanumeric()).count();
    if alnum_count < MIN_CODE_LEN {
        return Err(format!(
            "Referral code must contain at least {MIN_CODE_LEN} letters or digits."
        ));
    }
    Ok(trimmed.to_string())
}

/// Read-only check for local first-launch activation state inside `config_dir`.
///
/// Returns `true` when the local Waylode config directory or `tools.json` exists as
/// a real directory/file (not a broken path). Never creates directories or files.
pub fn verify_local_activation_state(config_dir: Option<&Path>) -> bool {
    let Some(dir) = config_dir else {
        return false;
    };
    if dir.join("tools.json").is_file() {
        return true;
    }
    dir.is_dir()
}

/// Computes the domain-separated SHA-256 digest over canonical JSON payload bytes.
pub fn receipt_signing_digest(canonical_payload: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(RECEIPT_SIGNING_DOMAIN);
    hasher.update(canonical_payload);
    hasher.finalize().into()
}

/// Formats `time` as an ISO-8601 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn format_utc_iso8601(time: SystemTime) -> String {
    let secs = time
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Howard Hinnant's civil-from-days algorithm converting Unix epoch days to `(Y, M, D)`.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

/// Generates a random 16-byte nonce encoded as 32 lowercase hex characters.
fn generate_nonce_hex() -> Result<String, String> {
    let mut bytes = [0u8; NONCE_BYTES];
    getrandom::fill(&mut bytes).map_err(|e| format!("Could not read OS randomness: {e}"))?;
    Ok(hex_encode(&bytes))
}

/// Loads the installation Ed25519 signing key from `store`, or lazily generates and
/// persists a new random keypair if none exists yet.
fn load_or_create_signing_key(store: &dyn GenericPasswords) -> Result<SigningKey, String> {
    if let Some(mut raw) = store.read(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT)? {
        let decoded = decode_stored_key(&raw);
        raw.zeroize();
        return decoded;
    }

    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|e| format!("Could not generate installation key: {e}"))?;
    let mut encoded = URL_SAFE_NO_PAD.encode(seed).into_bytes();
    let add_res = store.add(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT, &encoded);
    encoded.zeroize();
    let signing_key = SigningKey::from_bytes(&seed);
    seed.zeroize();

    if let Err(add_err) = add_res {
        // Handle a concurrent creation race by reading back if the item now exists.
        if let Ok(Some(mut existing)) = store.read(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT) {
            let decoded = decode_stored_key(&existing);
            existing.zeroize();
            return decoded;
        }
        return Err(format!(
            "Could not persist installation signing key: {add_err}"
        ));
    }

    Ok(signing_key)
}

fn decode_stored_key(raw: &[u8]) -> Result<SigningKey, String> {
    let text = std::str::from_utf8(raw)
        .map_err(|_| "Stored referral installation key is not valid UTF-8.".to_string())?
        .trim();
    let mut bytes = URL_SAFE_NO_PAD
        .decode(text)
        .map_err(|_| "Stored referral installation key is not valid base64url.".to_string())?;
    if bytes.len() != 32 {
        bytes.zeroize();
        return Err("Stored referral installation key has unexpected length.".into());
    }
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&bytes);
    bytes.zeroize();
    let key = SigningKey::from_bytes(&arr);
    arr.zeroize();
    Ok(key)
}

/// Reads status without generating a keypair or mutating disk/keychain state.
pub(crate) fn read_status_with(
    store: &dyn GenericPasswords,
    config_dir: Option<&Path>,
    app_version: &str,
) -> Result<ReferralReceiptStatus, String> {
    let has_installation_key = store.exists(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT)?;
    Ok(ReferralReceiptStatus {
        local_activation_verified: verify_local_activation_state(config_dir),
        has_installation_key,
        app_version: app_version.to_string(),
    })
}

/// Generates an offline signed `wlr1.` activation receipt using `store` for key persistence.
pub(crate) fn generate_receipt_with(
    store: &dyn GenericPasswords,
    config_dir: Option<&Path>,
    referral_code: &str,
    app_version: &str,
    now: SystemTime,
) -> Result<GeneratedReferralReceipt, String> {
    let code = validate_referral_code(referral_code)?;
    // Ensure local config directory exists if a fresh install has not written tools.json yet.
    if let Some(dir) = config_dir {
        if !dir.exists() {
            fs::create_dir_all(dir)
                .map_err(|e| format!("Could not initialize local activation directory: {e}"))?;
        }
    }
    if !verify_local_activation_state(config_dir) {
        return Err("Local Waylode installation state could not be verified.".into());
    }

    let signing_key = load_or_create_signing_key(store)?;
    let verifying_key = signing_key.verifying_key();
    let installation_public_key = URL_SAFE_NO_PAD.encode(verifying_key.to_bytes());
    let nonce = generate_nonce_hex()?;
    let timestamp_utc = format_utc_iso8601(now);

    let payload = ReferralReceiptPayload {
        app_version: app_version.to_string(),
        installation_public_key,
        nonce,
        referral_code: code,
        timestamp_utc,
    };

    sign_payload(&signing_key, payload)
}

/// Canonically serializes and signs `payload` with `signing_key`, encoding as `wlr1.<payload>.<sig>`.
pub fn sign_payload(
    signing_key: &SigningKey,
    payload: ReferralReceiptPayload,
) -> Result<GeneratedReferralReceipt, String> {
    let value = serde_json::to_value(&payload)
        .map_err(|e| format!("Could not serialize receipt payload: {e}"))?;
    let canonical_bytes = canonical_json_bytes(&value)
        .map_err(|e| format!("Could not canonicalize receipt payload: {e}"))?;
    let canonical_payload_json = String::from_utf8(canonical_bytes.clone())
        .map_err(|e| format!("Canonical payload is not UTF-8: {e}"))?;

    let digest = receipt_signing_digest(&canonical_bytes);
    let signature = signing_key.sign(&digest);

    let payload_b64 = URL_SAFE_NO_PAD.encode(&canonical_bytes);
    let sig_b64 = URL_SAFE_NO_PAD.encode(signature.to_bytes());
    let receipt = format!("{RECEIPT_PREFIX}.{payload_b64}.{sig_b64}");

    Ok(GeneratedReferralReceipt {
        receipt,
        payload,
        canonical_payload_json,
    })
}

/// Parses and cryptographically verifies a `wlr1.<payload>.<signature>` offline receipt
/// against its embedded `installation_public_key`.
pub fn verify_receipt(token: &str) -> Result<ReferralReceiptPayload, String> {
    let mut parts = token.trim().split('.');
    let prefix = parts.next().ok_or("Receipt is empty.")?;
    let payload_b64 = parts
        .next()
        .ok_or("Receipt is missing its payload segment.")?;
    let sig_b64 = parts
        .next()
        .ok_or("Receipt is missing its signature segment.")?;
    if parts.next().is_some() {
        return Err("Receipt contains unexpected extra segments.".into());
    }
    if prefix != RECEIPT_PREFIX {
        return Err(format!(
            "Unsupported receipt prefix '{prefix}' (expected '{RECEIPT_PREFIX}')."
        ));
    }

    let payload_bytes = URL_SAFE_NO_PAD
        .decode(payload_b64)
        .map_err(|_| "Receipt payload is not valid base64url.".to_string())?;
    let sig_bytes = URL_SAFE_NO_PAD
        .decode(sig_b64)
        .map_err(|_| "Receipt signature is not valid base64url.".to_string())?;

    let sig_arr: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| "Receipt signature must be exactly 64 bytes.".to_string())?;
    let signature = Signature::from_bytes(&sig_arr);

    let payload: ReferralReceiptPayload = serde_json::from_slice(&payload_bytes)
        .map_err(|e| format!("Receipt payload JSON is invalid: {e}"))?;

    // Verify canonical encoding matches exact signed bytes.
    let reserialized = serde_json::to_value(&payload)
        .map_err(|e| format!("Could not serialize parsed payload: {e}"))?;
    let canonical_bytes = canonical_json_bytes(&reserialized)
        .map_err(|e| format!("Parsed payload is not canonical JSON: {e}"))?;
    if canonical_bytes != payload_bytes {
        return Err("Receipt payload is not in canonical JSON form.".into());
    }

    // Validate referral code inside the signed payload.
    validate_referral_code(&payload.referral_code)?;

    let pk_bytes = URL_SAFE_NO_PAD
        .decode(&payload.installation_public_key)
        .map_err(|_| "Embedded installation_public_key is not valid base64url.".to_string())?;
    let pk_arr: [u8; 32] = pk_bytes
        .try_into()
        .map_err(|_| "Embedded installation_public_key must be 32 bytes.".to_string())?;
    let verifying_key = VerifyingKey::from_bytes(&pk_arr).map_err(|_| {
        "Embedded installation_public_key is not a valid Ed25519 point.".to_string()
    })?;

    let digest = receipt_signing_digest(&payload_bytes);
    verifying_key
        .verify(&digest, &signature)
        .map_err(|_| "Receipt Ed25519 signature verification failed.".to_string())?;

    Ok(payload)
}

/// Non-macOS private file store implementing [`GenericPasswords`] with owner-only permissions.
#[cfg(not(target_os = "macos"))]
struct FileGenericPasswords {
    path: PathBuf,
}

#[cfg(not(target_os = "macos"))]
impl FileGenericPasswords {
    fn new(config_dir: &Path) -> Self {
        Self {
            path: config_dir.join(FALLBACK_KEY_FILE),
        }
    }
}

#[cfg(not(target_os = "macos"))]
impl GenericPasswords for FileGenericPasswords {
    fn read(&self, _service: &str, _account: &str) -> Result<Option<Vec<u8>>, String> {
        match fs::read(&self.path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("Could not read installation key file: {e}")),
        }
    }

    fn exists(&self, _service: &str, _account: &str) -> Result<bool, String> {
        Ok(self.path.is_file())
    }

    fn add(&self, _service: &str, _account: &str, secret: &[u8]) -> Result<(), String> {
        if self.path.exists() {
            return Err("Installation key already exists.".into());
        }
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Could not create key directory: {e}"))?;
        }
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&self.path)
                .map_err(|e| format!("Could not create installation key file: {e}"))?;
            file.write_all(secret)
                .map_err(|e| format!("Could not write installation key file: {e}"))?;
            file.sync_all()
                .map_err(|e| format!("Could not sync installation key file: {e}"))?;
        }
        #[cfg(not(unix))]
        {
            fs::write(&self.path, secret)
                .map_err(|e| format!("Could not write installation key file: {e}"))?;
        }
        Ok(())
    }

    fn delete(&self, _service: &str, _account: &str) -> Result<(), String> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("Could not delete installation key file: {e}")),
        }
    }
}

fn default_key_store(config_dir: Option<&Path>) -> Result<Arc<dyn GenericPasswords>, String> {
    #[cfg(target_os = "macos")]
    {
        let _ = config_dir;
        Ok(Arc::new(crate::secitem::SecItems))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let dir = config_dir.ok_or("Could not resolve Waylode configuration directory.")?;
        Ok(Arc::new(FileGenericPasswords::new(dir)))
    }
}

fn resolve_config_dir() -> Option<PathBuf> {
    crate::tool_config::default_config_dir()
}

/// Returns read-only status of the offline referral receipt subsystem.
///
/// Never creates an Ed25519 keypair and never performs network I/O.
#[cfg_attr(feature = "gui", tauri::command)]
pub fn cmd_referral_receipt_status() -> Result<ReferralReceiptStatus, String> {
    let config_dir = resolve_config_dir();
    let store = default_key_store(config_dir.as_deref())?;
    read_status_with(
        store.as_ref(),
        config_dir.as_deref(),
        env!("CARGO_PKG_VERSION"),
    )
}

/// Validates an opaque referral code and generates an offline Ed25519-signed `wlr1.` receipt.
///
/// Lazily generates and persists an installation Ed25519 signing key only when invoked.
/// Performs zero network requests.
#[cfg_attr(feature = "gui", tauri::command)]
pub fn cmd_referral_generate_receipt(
    referral_code: String,
) -> Result<GeneratedReferralReceipt, String> {
    let config_dir = resolve_config_dir();
    let store = default_key_store(config_dir.as_deref())?;
    generate_receipt_with(
        store.as_ref(),
        config_dir.as_deref(),
        &referral_code,
        env!("CARGO_PKG_VERSION"),
        SystemTime::now(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secitem::MemGenericPasswords;
    use tempfile::tempdir;

    #[test]
    fn validates_opaque_alphanumeric_referral_codes() {
        assert_eq!(
            validate_referral_code("WLD-9K4M-72QX").unwrap(),
            "WLD-9K4M-72QX"
        );
        assert_eq!(validate_referral_code("  abc_1234  ").unwrap(), "abc_1234");
        assert_eq!(validate_referral_code("A1B2").unwrap(), "A1B2");

        // Reject invalid codes
        assert!(validate_referral_code("").is_err());
        assert!(validate_referral_code("   ").is_err());
        assert!(validate_referral_code("ab1").is_err());
        assert!(validate_referral_code("-WLD-9K4M").is_err());
        assert!(validate_referral_code("WLD-9K4M-").is_err());
        assert!(validate_referral_code("WLD 9K4M").is_err());
        assert!(validate_referral_code("user@example.com").is_err());
        assert!(validate_referral_code("/etc/passwd").is_err());
        assert!(validate_referral_code("----").is_err());
        assert!(validate_referral_code(&"A".repeat(65)).is_err());
    }

    #[test]
    fn status_never_creates_key_or_writes_files() {
        let dir = tempdir().expect("tempdir");
        let missing_config = dir.path().join("uninitialized");
        let store = MemGenericPasswords::default();

        let status = read_status_with(&store, Some(&missing_config), "0.2.0-beta.2").unwrap();
        assert!(!status.local_activation_verified);
        assert!(!status.has_installation_key);
        assert_eq!(status.app_version, "0.2.0-beta.2");
        assert!(!missing_config.exists());
        assert!(store.get(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT).is_none());
        assert_eq!(store.ops(), vec![format!("exists {KEYCHAIN_SERVICE}")]);
    }

    #[test]
    fn generate_receipt_lazily_creates_key_and_verifies_ed25519_signature() {
        let dir = tempdir().expect("tempdir");
        let store = MemGenericPasswords::default();
        let fixed_time = UNIX_EPOCH + std::time::Duration::from_secs(1_797_107_400);

        let generated = generate_receipt_with(
            &store,
            Some(dir.path()),
            "WLD-9K4M-72QX",
            "0.2.0-beta.2",
            fixed_time,
        )
        .expect("generate receipt");

        assert!(generated.receipt.starts_with("wlr1."));
        let segments: Vec<&str> = generated.receipt.split('.').collect();
        assert_eq!(segments.len(), 3);

        // Key is now persisted in credential store
        let status = read_status_with(&store, Some(dir.path()), "0.2.0-beta.2").unwrap();
        assert!(status.has_installation_key);
        assert!(status.local_activation_verified);

        // Signature verifies against embedded installation_public_key
        let verified = verify_receipt(&generated.receipt).expect("receipt must verify");
        assert_eq!(verified, generated.payload);
        assert_eq!(verified.referral_code, "WLD-9K4M-72QX");
        assert_eq!(verified.app_version, "0.2.0-beta.2");
        assert_eq!(verified.nonce.len(), NONCE_BYTES * 2);
        assert!(verified.timestamp_utc.ends_with('Z'));

        // Payload JSON contains strictly the 5 non-PII fields
        let parsed: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&generated.canonical_payload_json).expect("json object");
        let keys: Vec<&str> = parsed.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec![
                "app_version",
                "installation_public_key",
                "nonce",
                "referral_code",
                "timestamp_utc"
            ]
        );
    }

    #[test]
    fn subsequent_receipts_reuse_installation_key_with_fresh_nonce() {
        let dir = tempdir().expect("tempdir");
        let store = MemGenericPasswords::default();
        let t1 = UNIX_EPOCH + std::time::Duration::from_secs(1_797_107_400);
        let t2 = UNIX_EPOCH + std::time::Duration::from_secs(1_797_107_460);

        let r1 = generate_receipt_with(&store, Some(dir.path()), "WLD-1111-AAAA", "0.2.0", t1)
            .expect("first receipt");
        let r2 = generate_receipt_with(&store, Some(dir.path()), "WLD-2222-BBBB", "0.2.0", t2)
            .expect("second receipt");

        assert_eq!(
            r1.payload.installation_public_key,
            r2.payload.installation_public_key
        );
        assert_ne!(r1.payload.nonce, r2.payload.nonce);
        assert_ne!(r1.receipt, r2.receipt);
        verify_receipt(&r1.receipt).expect("r1 verifies");
        verify_receipt(&r2.receipt).expect("r2 verifies");
    }

    #[test]
    fn rejects_tampered_payload_or_signature() {
        let dir = tempdir().expect("tempdir");
        let store = MemGenericPasswords::default();
        let generated = generate_receipt_with(
            &store,
            Some(dir.path()),
            "WLD-9K4M-72QX",
            "0.2.0-beta.2",
            SystemTime::now(),
        )
        .expect("generate receipt");

        let parts: Vec<&str> = generated.receipt.split('.').collect();

        // Tamper payload with a different referral code
        let mut tampered_payload = generated.payload.clone();
        tampered_payload.referral_code = "WLD-0000-EVIL".into();
        let tampered_bytes =
            canonical_json_bytes(&serde_json::to_value(&tampered_payload).unwrap()).unwrap();
        let tampered_token = format!(
            "{}.{}.{}",
            parts[0],
            URL_SAFE_NO_PAD.encode(tampered_bytes),
            parts[2]
        );
        assert!(verify_receipt(&tampered_token).is_err());

        // Tamper signature byte
        let mut sig_bytes = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
        sig_bytes[0] ^= 0xff;
        let bad_sig_token = format!(
            "{}.{}.{}",
            parts[0],
            parts[1],
            URL_SAFE_NO_PAD.encode(sig_bytes)
        );
        assert!(verify_receipt(&bad_sig_token).is_err());

        // Wrong prefix
        let bad_prefix = format!("wlr2.{}.{}", parts[1], parts[2]);
        assert!(verify_receipt(&bad_prefix).is_err());
    }
}
