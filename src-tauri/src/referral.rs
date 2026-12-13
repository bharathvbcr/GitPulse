//! Opt-in Ed25519 installation referral claim.
//!
//! Privacy & local-first invariants:
//! - Zero network requests leave the device until the user explicitly confirms.
//! - The Ed25519 installation keypair is random (generated via `getrandom::fill`,
//!   never derived from hardware IDs) and created only when the user initiates
//!   a claim.
//! - The private key seed is stored in the OS credential store via
//!   [`crate::secitem::GenericPasswords`] (macOS Keychain `SecItems`; `0600`
//!   app-config key file off macOS) and zeroized immediately after signing.
//! - The signed canonical JSON proof contains only five fields: `app_version`,
//!   `code`, `install_pubkey`, `nonce`, and `timestamp`. No PII, email,
//!   repository path, Git remote, or hardware identifier is ever included.
//! - Each installation submits at most one claim per referral code, with no
//!   background retries.

use crate::desktop::deep_link::validate_referral_code;
use crate::ipc_error::IpcError;
use crate::secitem::GenericPasswords;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use url::Url;
use zeroize::Zeroizing;

/// Default HTTPS endpoint for one-time referral claim verification.
pub const DEFAULT_REFERRAL_CLAIM_ENDPOINT: &str = "https://waylode.dev/api/v1/referrals/claim";

/// Keychain service name for the installation Ed25519 referral key.
pub const REFERRAL_KEYCHAIN_SERVICE: &str = "dev.vbcr.waylode.referral";
/// Keychain account name for the installation Ed25519 referral key.
pub const REFERRAL_KEYCHAIN_ACCOUNT: &str = "install-ed25519-key";

/// Local state file tracking claimed and dismissed referral codes (public data only).
pub const REFERRAL_STATE_FILE: &str = "referral-claim.json";

const CLAIM_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const CLAIM_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Canonical JSON proof payload signed by the installation's Ed25519 key.
///
/// Field order is strictly alphabetical so `serde_json::to_vec` produces
/// deterministic canonical JSON bytes across platforms.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReferralProofPayload {
    pub app_version: String,
    pub code: String,
    pub install_pubkey: String,
    pub nonce: String,
    pub timestamp: String,
}

impl ReferralProofPayload {
    /// Serializes the proof into deterministic compact canonical JSON bytes.
    pub fn canonical_json_bytes(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec(self)
            .map_err(|e| format!("failed to serialize canonical referral proof: {e}"))
    }
}

/// Signed envelope sent once over HTTPS after explicit user confirmation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignedReferralClaim {
    pub proof: ReferralProofPayload,
    /// Lowercase hex-encoded 64-byte Ed25519 signature over `proof.canonical_json_bytes()`.
    pub signature: String,
}

/// Persisted record of a successfully submitted referral claim.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClaimedReferralRecord {
    pub code: String,
    pub claimed_at: String,
    pub install_pubkey: String,
}

/// Local persisted referral state (never stores private keys).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
struct PersistedReferralState {
    #[serde(default)]
    claimed: Vec<ClaimedReferralRecord>,
    #[serde(default)]
    dismissed_codes: Vec<String>,
    #[serde(default)]
    dismissed_permanently: bool,
    #[serde(default)]
    install_pubkey: Option<String>,
}

/// Wire-safe referral status returned to the frontend.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReferralStatus {
    pub claimed: Vec<ClaimedReferralRecord>,
    pub dismissed_codes: Vec<String>,
    pub dismissed_permanently: bool,
    pub install_pubkey: Option<String>,
    pub app_version: String,
    pub endpoint: String,
}

/// Result of an explicit referral claim submission.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReferralClaimResult {
    pub accepted: bool,
    pub already_claimed: bool,
    pub record: ClaimedReferralRecord,
    pub proof: ReferralProofPayload,
    pub signature: String,
}

/// Transport seam for submitting signed referral claims over HTTPS.
pub(crate) trait ReferralTransport: Send + Sync {
    fn submit(&self, endpoint: &str, claim: &SignedReferralClaim) -> Result<(), String>;
}

struct HttpsReferralTransport;

impl ReferralTransport for HttpsReferralTransport {
    fn submit(&self, endpoint: &str, claim: &SignedReferralClaim) -> Result<(), String> {
        let parsed = parse_https_endpoint(endpoint)?;
        let body = serde_json::to_vec(claim)
            .map_err(|e| format!("failed to encode referral claim: {e}"))?;
        let client = build_referral_http_client()?;
        let run = async move {
            let response = client
                .post(parsed)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body)
                .send()
                .await
                .map_err(|e| format!("referral claim request failed: {e}"))?;
            let status = response.status();
            if status.is_success() {
                Ok(())
            } else {
                Err(format!(
                    "referral claim server returned HTTP {}",
                    status.as_u16()
                ))
            }
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            tokio::task::block_in_place(|| handle.block_on(run))
        } else {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| format!("cannot create async runtime: {e}"))?;
            rt.block_on(run)
        }
    }
}

fn parse_https_endpoint(endpoint: &str) -> Result<Url, String> {
    let url = Url::parse(endpoint).map_err(|e| format!("invalid referral endpoint URL: {e}"))?;
    if !url.scheme().eq_ignore_ascii_case("https") {
        return Err("referral claim endpoint must use https://".to_string());
    }
    if url.host_str().is_none() {
        return Err("referral claim endpoint must include a host".to_string());
    }
    Ok(url)
}

fn build_referral_http_client() -> Result<reqwest::Client, String> {
    let tls = crate::remote::tunnel::relay_tls_client_config()
        .map_err(|e| format!("cannot set up TLS for referral claim: {e}"))?;
    reqwest::Client::builder()
        .use_preconfigured_tls(rustls::ClientConfig::clone(&tls))
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .timeout(CLAIM_REQUEST_TIMEOUT)
        .connect_timeout(CLAIM_CONNECT_TIMEOUT)
        .user_agent(concat!("Waylode/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|_| "failed to build referral HTTP client".to_string())
}

/// File-backed [`GenericPasswords`] fallback for non-macOS hosts where
/// `Security.framework` is unavailable. Stores key material with `0600`
/// permissions inside the Waylode config directory.
#[cfg(not(target_os = "macos"))]
struct FileKeyStore {
    root: PathBuf,
}

#[cfg(not(target_os = "macos"))]
impl FileKeyStore {
    fn key_path(&self, service: &str, account: &str) -> PathBuf {
        let safe_service: String = service
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let safe_account: String = account
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        self.root.join(format!("{safe_service}.{safe_account}.key"))
    }
}

#[cfg(not(target_os = "macos"))]
impl GenericPasswords for FileKeyStore {
    fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
        let path = self.key_path(service, account);
        match fs::read(&path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(format!("could not read referral key file: {err}")),
        }
    }

    fn exists(&self, service: &str, account: &str) -> Result<bool, String> {
        Ok(self.key_path(service, account).exists())
    }

    fn add(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
        let path = self.key_path(service, account);
        if path.exists() {
            return Err("referral key already exists".to_string());
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("could not create referral key directory: {e}"))?;
        }
        fs::write(&path, secret).map_err(|e| format!("could not write referral key file: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), String> {
        let path = self.key_path(service, account);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(format!("could not delete referral key file: {err}")),
        }
    }
}

fn default_config_dir() -> Result<PathBuf, String> {
    #[cfg(test)]
    {
        Ok(crate::test_support::hermetic_config_dir())
    }
    #[cfg(not(test))]
    {
        crate::tool_config::default_config_dir()
            .ok_or_else(|| "could not determine Waylode configuration directory".to_string())
    }
}

fn default_key_store(config_dir: &Path) -> Arc<dyn GenericPasswords> {
    #[cfg(target_os = "macos")]
    {
        let _ = config_dir;
        Arc::new(crate::secitem::SecItems)
    }
    #[cfg(not(target_os = "macos"))]
    {
        Arc::new(FileKeyStore {
            root: config_dir.to_path_buf(),
        })
    }
}

fn state_path(config_dir: &Path) -> PathBuf {
    config_dir.join(REFERRAL_STATE_FILE)
}

fn load_state(config_dir: &Path) -> PersistedReferralState {
    let path = state_path(config_dir);
    let Ok(raw) = fs::read_to_string(&path) else {
        return PersistedReferralState::default();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

fn save_state(config_dir: &Path, state: &PersistedReferralState) -> Result<(), String> {
    fs::create_dir_all(config_dir)
        .map_err(|e| format!("could not create referral state directory: {e}"))?;
    let path = state_path(config_dir);
    let data = serde_json::to_string_pretty(state)
        .map_err(|e| format!("could not serialize referral state: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, data).map_err(|e| format!("could not write referral state: {e}"))?;
    fs::rename(&tmp, &path).map_err(|e| format!("could not persist referral state: {e}"))?;
    Ok(())
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn generate_random_nonce_hex() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| format!("OS randomness unavailable: {e}"))?;
    Ok(encode_hex_lower(&bytes))
}

/// Formats a `SystemTime` as a UTC RFC 3339 timestamp (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn format_utc_rfc3339(time: SystemTime) -> String {
    let secs = time
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    // Howard Hinnant's civil_from_days algorithm (exact proleptic Gregorian).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Loads or lazily generates the random Ed25519 installation signing key in
/// `key_store`, signs `payload`, and zeroizes all private key bytes before
/// returning.
fn load_or_create_and_sign(
    key_store: &dyn GenericPasswords,
    code: &str,
    app_version: &str,
    timestamp: String,
) -> Result<SignedReferralClaim, String> {
    let seed: Zeroizing<[u8; 32]> =
        match key_store.read(REFERRAL_KEYCHAIN_SERVICE, REFERRAL_KEYCHAIN_ACCOUNT)? {
            Some(raw) => {
                let raw = Zeroizing::new(raw);
                if raw.len() != 32 {
                    return Err("stored referral installation key has invalid length".to_string());
                }
                let mut arr = Zeroizing::new([0u8; 32]);
                arr.copy_from_slice(&raw);
                arr
            }
            None => {
                let mut arr = Zeroizing::new([0u8; 32]);
                getrandom::fill(arr.as_mut())
                    .map_err(|e| format!("OS randomness unavailable for key generation: {e}"))?;
                key_store.add(
                    REFERRAL_KEYCHAIN_SERVICE,
                    REFERRAL_KEYCHAIN_ACCOUNT,
                    arr.as_slice(),
                )?;
                arr
            }
        };

    let signing_key = SigningKey::from_bytes(&seed);
    let verifying_key: VerifyingKey = signing_key.verifying_key();
    let install_pubkey = format!("ed25519:{}", encode_hex_lower(verifying_key.as_bytes()));
    let nonce = generate_random_nonce_hex()?;

    let proof = ReferralProofPayload {
        app_version: app_version.to_string(),
        code: code.to_string(),
        install_pubkey,
        nonce,
        timestamp,
    };
    let canonical = proof.canonical_json_bytes()?;
    let signature: Signature = signing_key.sign(&canonical);
    let signature_hex = encode_hex_lower(&signature.to_bytes());

    // `signing_key` (with `ed25519-dalek/zeroize`) and `seed` (`Zeroizing`)
    // zeroize their key material on drop right here.
    drop(signing_key);
    drop(seed);

    Ok(SignedReferralClaim {
        proof,
        signature: signature_hex,
    })
}

/// Returns the current local referral status without generating keys or
/// performing any network I/O.
pub(crate) fn status_in_dir(config_dir: &Path, endpoint: &str) -> ReferralStatus {
    let state = load_state(config_dir);
    ReferralStatus {
        claimed: state.claimed,
        dismissed_codes: state.dismissed_codes,
        dismissed_permanently: state.dismissed_permanently,
        install_pubkey: state.install_pubkey,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        endpoint: endpoint.to_string(),
    }
}

/// Dismisses a referral prompt (either for a single code or permanently)
/// without generating keys or sending any network traffic.
pub(crate) fn dismiss_in_dir(
    config_dir: &Path,
    code: Option<&str>,
    permanent: bool,
    endpoint: &str,
) -> Result<ReferralStatus, String> {
    let mut state = load_state(config_dir);
    if permanent {
        state.dismissed_permanently = true;
    }
    if let Some(raw_code) = code {
        let trimmed = raw_code.trim();
        if !trimmed.is_empty() {
            let validated = validate_referral_code(trimmed).map_err(|e| e.to_string())?;
            if !state
                .dismissed_codes
                .iter()
                .any(|c| c.eq_ignore_ascii_case(&validated))
            {
                state.dismissed_codes.push(validated);
            }
        }
    }
    save_state(config_dir, &state)?;
    Ok(ReferralStatus {
        claimed: state.claimed,
        dismissed_codes: state.dismissed_codes,
        dismissed_permanently: state.dismissed_permanently,
        install_pubkey: state.install_pubkey,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        endpoint: endpoint.to_string(),
    })
}

/// Explicitly submits a one-time Ed25519-signed referral claim for `code`.
///
/// Enforces at-most-once submission per code per installation, generates the
/// random installation keypair lazily on first claim, signs the canonical JSON
/// proof, submits once over HTTPS, and records the claimed code locally.
pub(crate) fn submit_claim_with(
    config_dir: &Path,
    key_store: &dyn GenericPasswords,
    transport: &dyn ReferralTransport,
    endpoint: &str,
    raw_code: &str,
    now: SystemTime,
) -> Result<ReferralClaimResult, String> {
    let code = validate_referral_code(raw_code.trim()).map_err(|e| e.to_string())?;
    let mut state = load_state(config_dir);

    if let Some(existing) = state
        .claimed
        .iter()
        .find(|record| record.code.eq_ignore_ascii_case(&code))
        .cloned()
    {
        return Ok(ReferralClaimResult {
            accepted: true,
            already_claimed: true,
            proof: ReferralProofPayload {
                app_version: env!("CARGO_PKG_VERSION").to_string(),
                code: existing.code.clone(),
                install_pubkey: existing.install_pubkey.clone(),
                nonce: String::new(),
                timestamp: existing.claimed_at.clone(),
            },
            record: existing,
            signature: String::new(),
        });
    }

    let timestamp = format_utc_rfc3339(now);
    let signed = load_or_create_and_sign(key_store, &code, env!("CARGO_PKG_VERSION"), timestamp)?;

    transport.submit(endpoint, &signed)?;

    let record = ClaimedReferralRecord {
        code: signed.proof.code.clone(),
        claimed_at: signed.proof.timestamp.clone(),
        install_pubkey: signed.proof.install_pubkey.clone(),
    };
    state.install_pubkey = Some(signed.proof.install_pubkey.clone());
    state.claimed.push(record.clone());
    state
        .dismissed_codes
        .retain(|c| !c.eq_ignore_ascii_case(&code));
    save_state(config_dir, &state)?;

    Ok(ReferralClaimResult {
        accepted: true,
        already_claimed: false,
        record,
        proof: signed.proof,
        signature: signed.signature,
    })
}

/// Returns current local referral status (no key generation, no network I/O).
#[cfg_attr(feature = "gui", tauri::command(async))]
pub fn cmd_referral_status() -> Result<ReferralStatus, IpcError> {
    let config_dir = default_config_dir()?;
    Ok(status_in_dir(&config_dir, DEFAULT_REFERRAL_CLAIM_ENDPOINT))
}

/// Submits a one-time Ed25519-signed referral claim after explicit user confirmation.
#[cfg_attr(feature = "gui", tauri::command(async))]
pub fn cmd_referral_claim_submit(code: String) -> Result<ReferralClaimResult, IpcError> {
    let config_dir = default_config_dir()?;
    let key_store = default_key_store(&config_dir);
    let transport = HttpsReferralTransport;
    submit_claim_with(
        &config_dir,
        key_store.as_ref(),
        &transport,
        DEFAULT_REFERRAL_CLAIM_ENDPOINT,
        &code,
        SystemTime::now(),
    )
    .map_err(IpcError::from)
}

/// Dismisses a pending referral code or permanently opts out of referral prompts.
/// Sends zero network traffic.
#[cfg_attr(feature = "gui", tauri::command(async))]
pub fn cmd_referral_claim_dismiss(
    code: Option<String>,
    permanent: Option<bool>,
) -> Result<ReferralStatus, IpcError> {
    let config_dir = default_config_dir()?;
    dismiss_in_dir(
        &config_dir,
        code.as_deref(),
        permanent.unwrap_or(false),
        DEFAULT_REFERRAL_CLAIM_ENDPOINT,
    )
    .map_err(IpcError::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::Verifier;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    struct RecordingTransport {
        calls: AtomicUsize,
        submitted: Mutex<Vec<(String, SignedReferralClaim)>>,
        fail_with: Option<String>,
    }

    impl RecordingTransport {
        fn ok() -> Self {
            Self {
                calls: AtomicUsize::new(0),
                submitted: Mutex::new(Vec::new()),
                fail_with: None,
            }
        }

        fn failing(message: &str) -> Self {
            Self {
                calls: AtomicUsize::new(0),
                submitted: Mutex::new(Vec::new()),
                fail_with: Some(message.to_string()),
            }
        }
    }

    impl ReferralTransport for RecordingTransport {
        fn submit(&self, endpoint: &str, claim: &SignedReferralClaim) -> Result<(), String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if let Some(err) = &self.fail_with {
                return Err(err.clone());
            }
            self.submitted
                .lock()
                .unwrap()
                .push((endpoint.to_string(), claim.clone()));
            Ok(())
        }
    }

    #[derive(Default)]
    struct TestKeyStore {
        items: Mutex<std::collections::HashMap<(String, String), Vec<u8>>>,
    }

    impl GenericPasswords for TestKeyStore {
        fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
            Ok(self
                .items
                .lock()
                .unwrap()
                .get(&(service.to_string(), account.to_string()))
                .cloned())
        }
        fn exists(&self, service: &str, account: &str) -> Result<bool, String> {
            Ok(self
                .items
                .lock()
                .unwrap()
                .contains_key(&(service.to_string(), account.to_string())))
        }
        fn add(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
            let mut map = self.items.lock().unwrap();
            let key = (service.to_string(), account.to_string());
            if map.contains_key(&key) {
                return Err("duplicate item".into());
            }
            map.insert(key, secret.to_vec());
            Ok(())
        }
        fn delete(&self, service: &str, account: &str) -> Result<(), String> {
            self.items
                .lock()
                .unwrap()
                .remove(&(service.to_string(), account.to_string()));
            Ok(())
        }
    }

    fn decode_hex(hex: &str) -> Vec<u8> {
        assert_eq!(hex.len() % 2, 0);
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("valid hex"))
            .collect()
    }

    fn unique_temp_dir(name: &str) -> PathBuf {
        let mut suffix = [0u8; 6];
        getrandom::fill(&mut suffix).expect("random suffix");
        let dir = std::env::temp_dir().join(format!(
            "waylode-referral-test-{name}-{}",
            encode_hex_lower(&suffix)
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn formats_utc_rfc3339_timestamps_accurately() {
        assert_eq!(format_utc_rfc3339(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        // 2026-12-13T04:00:00Z = 1797134400
        let sample = UNIX_EPOCH + Duration::from_secs(1_797_134_400);
        assert_eq!(format_utc_rfc3339(sample), "2026-12-13T04:00:00Z");
    }

    #[test]
    fn status_and_dismiss_never_create_key_or_touch_network() {
        let dir = unique_temp_dir("status-dismiss");
        let keys = TestKeyStore::default();

        let initial = status_in_dir(&dir, DEFAULT_REFERRAL_CLAIM_ENDPOINT);
        assert!(initial.claimed.is_empty());
        assert!(!initial.dismissed_permanently);
        assert!(initial.install_pubkey.is_none());
        assert!(!keys
            .exists(REFERRAL_KEYCHAIN_SERVICE, REFERRAL_KEYCHAIN_ACCOUNT)
            .unwrap());

        let after = dismiss_in_dir(
            &dir,
            Some("ABC12345"),
            true,
            DEFAULT_REFERRAL_CLAIM_ENDPOINT,
        )
        .expect("dismiss succeeds");
        assert!(after.dismissed_permanently);
        assert_eq!(after.dismissed_codes, vec!["ABC12345".to_string()]);
        assert!(!keys
            .exists(REFERRAL_KEYCHAIN_SERVICE, REFERRAL_KEYCHAIN_ACCOUNT)
            .unwrap());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn submit_generates_key_signs_canonical_json_and_verifies_ed25519_signature() {
        let dir = unique_temp_dir("submit-verify");
        let keys = TestKeyStore::default();
        let transport = RecordingTransport::ok();
        let fixed_time = UNIX_EPOCH + Duration::from_secs(1_797_134_400);

        let result = submit_claim_with(
            &dir,
            &keys,
            &transport,
            DEFAULT_REFERRAL_CLAIM_ENDPOINT,
            "WLD-9K4M-72QX",
            fixed_time,
        )
        .expect("claim submits");

        assert!(result.accepted);
        assert!(!result.already_claimed);
        assert_eq!(transport.calls.load(Ordering::SeqCst), 1);

        // Private key is stored in the credential store, never in the JSON state file.
        assert!(keys
            .exists(REFERRAL_KEYCHAIN_SERVICE, REFERRAL_KEYCHAIN_ACCOUNT)
            .unwrap());
        let state_raw = fs::read_to_string(state_path(&dir)).expect("state file written");
        let key_hex = encode_hex_lower(
            &keys
                .read(REFERRAL_KEYCHAIN_SERVICE, REFERRAL_KEYCHAIN_ACCOUNT)
                .unwrap()
                .unwrap(),
        );
        assert!(!state_raw.contains(&key_hex));

        // Verify exact 5-field canonical JSON payload and Ed25519 signature.
        let submitted = transport.submitted.lock().unwrap();
        assert_eq!(submitted.len(), 1);
        let (endpoint, signed) = &submitted[0];
        assert_eq!(endpoint, DEFAULT_REFERRAL_CLAIM_ENDPOINT);

        let canonical_bytes = signed
            .proof
            .canonical_json_bytes()
            .expect("canonical bytes");
        let parsed_value: serde_json::Value =
            serde_json::from_slice(&canonical_bytes).expect("valid json");
        let obj = parsed_value.as_object().expect("json object");
        let keys_list: Vec<&String> = obj.keys().collect();
        assert_eq!(
            keys_list,
            vec![
                "app_version",
                "code",
                "install_pubkey",
                "nonce",
                "timestamp"
            ]
        );
        assert_eq!(signed.proof.code, "WLD-9K4M-72QX");
        assert_eq!(signed.proof.timestamp, "2026-12-13T04:00:00Z");
        assert_eq!(signed.proof.nonce.len(), 32);

        let pubkey_hex = signed
            .proof
            .install_pubkey
            .strip_prefix("ed25519:")
            .expect("ed25519 prefix");
        let pubkey_bytes: [u8; 32] = decode_hex(pubkey_hex)
            .try_into()
            .expect("32-byte public key");
        let verifying_key = VerifyingKey::from_bytes(&pubkey_bytes).expect("valid verifying key");
        let sig_bytes: [u8; 64] = decode_hex(&signed.signature)
            .try_into()
            .expect("64-byte signature");
        let signature = Signature::from_bytes(&sig_bytes);
        verifying_key
            .verify(&canonical_bytes, &signature)
            .expect("Ed25519 signature must verify over canonical JSON proof");

        // Second submission for the same code is idempotent and makes zero network calls.
        let second = submit_claim_with(
            &dir,
            &keys,
            &transport,
            DEFAULT_REFERRAL_CLAIM_ENDPOINT,
            "wld-9k4m-72qx",
            fixed_time,
        )
        .expect("idempotent replay");
        assert!(second.already_claimed);
        assert_eq!(transport.calls.load(Ordering::SeqCst), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_submission_does_not_mark_code_claimed_and_rejects_plain_http() {
        let dir = unique_temp_dir("failed-submit");
        let keys = TestKeyStore::default();
        let transport = RecordingTransport::failing("network unreachable");

        let err = submit_claim_with(
            &dir,
            &keys,
            &transport,
            DEFAULT_REFERRAL_CLAIM_ENDPOINT,
            "ABC12345",
            UNIX_EPOCH,
        )
        .expect_err("transport error bubbles up");
        assert!(err.contains("network unreachable"));
        assert!(status_in_dir(&dir, DEFAULT_REFERRAL_CLAIM_ENDPOINT)
            .claimed
            .is_empty());

        // Plain HTTP endpoint is refused before connecting.
        assert!(parse_https_endpoint("http://waylode.dev/api/v1/referrals/claim").is_err());
        assert!(parse_https_endpoint("https://waylode.dev/api/v1/referrals/claim").is_ok());

        let _ = fs::remove_dir_all(&dir);
    }
}
