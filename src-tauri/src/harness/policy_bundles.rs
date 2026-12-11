//! Organization policy bundles — signed, lifecycle-enforced policy bundles
//! verified against OS Keychain pinned Ed25519 keys on every load.
//!
//! Primary `GitPulse` shares the exact same `RelaySignedPolicyBundle` wire/storage
//! contract, canonical signing message, and OS Keychain schema as `GitPulse-labs`,
//! and aligns its lifecycle fields (`issued_at`, `expires_at` with 365-day ceiling
//! and 300-second clock skew, `key_id` for multi-key rotation, and signed revocation
//! status) with `OrgPolicyBundle` in `crate::remote::config`.
//!
//! Storage invariants:
//! - When an organization signer is enrolled in the OS Keychain, `policy-bundles.json`
//!   must carry a `signed_org: RelaySignedPolicyBundle` envelope whose Ed25519
//!   signature, SHA-256 digest, lifecycle window, revocation status, and Keychain
//!   anti-rollback version watermark are re-verified on every load. Missing,
//!   corrupted, unsigned, expired, revoked, or rolled-back bundles return
//!   `ActiveBundleResolution::OrgError` so hooks fail closed.
//! - When no organization signer is enrolled, local single-developer unsigned
//!   bundles (`active: PolicyBundleSpec`) remain usable in Primary Free without
//!   sign-in or fail-closed lockouts when `manvi` is not installed.

use base64::Engine as _;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::insights::spend::effective_config_dir;

pub const BUNDLES_FILE: &str = "policy-bundles.json";
pub const BUNDLE_STATE_FILE: &str = "policy-bundle-state.json";
pub const MAX_BUNDLE_FILE_BYTES: usize = 128 * 1024;
pub const MAX_RULE_ENTRIES: usize = 128;
pub const MAX_ENTRY_LEN: usize = 512;
pub const MAX_ORG_POLICY_SIGNERS: usize = 8;

/// Maximum allowed bundle lifetime: 365 days (aligned with `OrgPolicyBundle`).
pub const MAX_ORG_BUNDLE_TTL_SECS: i64 = 365 * 24 * 60 * 60;
/// Allowed clock skew for `issued_at` checks (aligned with `OrgPolicyBundle`).
pub const CLOCK_SKEW_SECS: i64 = 300;
pub const DEFAULT_ORG_KEY_ID: &str = "default";

/// Keychain service name shared with `GitPulse-labs` (`account::keychain`).
pub const ORG_POLICY_KEY_SERVICE: &str = "dev.vbcr.waylode.org-policy-key";
const ENROLLED_SPACES_ACCOUNT: &str = "org-policy-enrolled-spaces";
const KEY_ACCOUNT_PREFIX: &str = "org-policy-key:";
const WATERMARK_ACCOUNT_PREFIX: &str = "org-policy-watermark:";

fn default_key_id() -> String {
    DEFAULT_ORG_KEY_ID.to_string()
}

/// A named policy bundle declaring file and command rules enforced by `manvi serve`.
/// Matches `GitPulse-labs` `PolicyBundleSpec` wire/storage schema.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyBundleSpec {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub allowed_commands: Vec<String>,
    #[serde(default)]
    pub forbidden_changes: Vec<String>,
    #[serde(default)]
    pub sample_commands: Vec<String>,
    #[serde(default)]
    pub sample_paths: Vec<String>,
}

/// Wire and on-disk representation of a signed organization policy bundle.
///
/// Unified with `GitPulse-labs` `RelaySignedPolicyBundle` and `OrgPolicyBundle`
/// lifecycle fields (`issued_at`, `expires_at`, `key_id`) and signed revocation
/// (`revoked`, `revoked_key_ids`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelaySignedPolicyBundle {
    pub space_id: String,
    pub version: i64,
    pub bundle_json: String,
    pub signature_b64: String,
    pub signer_device_id: String,
    pub sha256: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub issued_at: i64,
    #[serde(default)]
    pub expires_at: i64,
    #[serde(default)]
    pub key_id: String,
    #[serde(default)]
    pub revoked: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revoked_key_ids: Vec<String>,
}

/// Verified organization policy bundle returned after Ed25519 + digest +
/// lifecycle + revocation verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedOrgPolicyBundle {
    pub space_id: String,
    pub version: i64,
    pub signer_device_id: String,
    pub sha256: String,
    pub created_at: String,
    pub issued_at: i64,
    pub expires_at: i64,
    pub key_id: String,
    pub bundle: PolicyBundleSpec,
}

/// A single pinned Ed25519 signer entry stored in the OS Keychain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedOrgPolicySigner {
    pub space_id: String,
    #[serde(default = "default_key_id")]
    pub key_id: String,
    pub signer_device_id: String,
    pub public_key_b64: String,
    #[serde(default)]
    pub fingerprint_sha256: String,
}

/// Keychain-stored set of pinned signers for a space (supports zero-downtime key rotation).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedOrgPolicyKeySet {
    pub space_id: String,
    pub keys: BTreeMap<String, PinnedOrgPolicySigner>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revoked_key_ids: Vec<String>,
}

/// Monotonic anti-rollback watermark stored in the OS Keychain per space.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedVersionRecord {
    pub version: i64,
    pub sha256: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoredBundleFile {
    /// Local unsigned bundle (honored ONLY when no org signer is enrolled in Keychain).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active: Option<PolicyBundleSpec>,
    /// Full signed org bundle envelope (required and re-verified on every load when an org signer is enrolled).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    signed_org: Option<RelaySignedPolicyBundle>,
}

/// Result of resolving the active policy bundle in a config directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveBundleResolution {
    /// No active bundle and no org signer enrolled (Primary Free local mode).
    None,
    /// Valid active bundle resolved (`org_enrolled` distinguishes verified org
    /// bundles from local single-developer bundles).
    Active {
        spec: PolicyBundleSpec,
        org_enrolled: bool,
    },
    /// An org signer is enrolled in the OS Keychain, and verification failed
    /// (missing file, tampered bytes, invalid/unknown key, expired, revoked, or
    /// rolled-back version). Callers MUST fail closed.
    OrgError(String),
}

/// Seam over the OS Keychain for pinned org policy signer keys, enrolled-space
/// index, and anti-rollback version watermarks.
pub trait OrgPolicyKeyStore: Send + Sync {
    fn save_key_set(&self, space_id: &str, keys: &PinnedOrgPolicyKeySet) -> Result<(), String>;
    fn load_key_set(&self, space_id: &str) -> Result<Option<PinnedOrgPolicyKeySet>, String>;
    fn delete_key_set(&self, space_id: &str) -> Result<(), String>;
    fn save_watermark(&self, space_id: &str, record: &VerifiedVersionRecord) -> Result<(), String>;
    fn load_watermark(&self, space_id: &str) -> Result<Option<VerifiedVersionRecord>, String>;
    fn list_enrolled_spaces(&self) -> Result<Vec<String>, String>;
}

/// OS Keychain implementation of [`OrgPolicyKeyStore`].
pub struct KeychainOrgPolicyKeyStore;

#[cfg(target_os = "linux")]
const SECRET_TOOL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
#[cfg(target_os = "linux")]
const SECRET_TOOL_OUTPUT_CAP: usize = 64 * 1024;

#[cfg(target_os = "linux")]
fn run_secret_tool(
    args: &[&str],
    stdin_bytes: Option<&[u8]>,
) -> Result<crate::engine::process::BoundedRun, String> {
    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME");
    let cmd = crate::engine::process::build_capture_command(
        "secret-tool",
        args,
        None,
        &[],
        path_var.as_deref(),
        home.as_deref(),
    );
    crate::engine::process::run_bounded_capped(
        cmd,
        "secret-tool",
        SECRET_TOOL_TIMEOUT,
        stdin_bytes,
        SECRET_TOOL_OUTPUT_CAP,
    )
    .map_err(|e| e.into_message())
}

impl KeychainOrgPolicyKeyStore {
    pub fn system_non_interactive() -> Result<Self, String> {
        Ok(Self)
    }

    fn read_raw(&self, account: &str) -> Result<Option<String>, String> {
        #[cfg(target_os = "macos")]
        {
            use crate::secitem::{GenericPasswords, SecItems};
            match SecItems.read(ORG_POLICY_KEY_SERVICE, account)? {
                Some(bytes) => {
                    let s = String::from_utf8(bytes).map_err(|_| {
                        "Keychain org policy record is not valid UTF-8.".to_string()
                    })?;
                    Ok(Some(s))
                }
                None => Ok(None),
            }
        }
        #[cfg(target_os = "linux")]
        {
            match run_secret_tool(
                &[
                    "lookup",
                    "service",
                    ORG_POLICY_KEY_SERVICE,
                    "account",
                    account,
                ],
                None,
            ) {
                Ok(out) if out.success => {
                    if out.incomplete.is_some() {
                        return Err("Keychain org policy record exceeded output cap.".into());
                    }
                    let s = String::from_utf8(out.stdout).map_err(|_| {
                        "Keychain org policy record is not valid UTF-8.".to_string()
                    })?;
                    let trimmed = s.trim();
                    if trimmed.is_empty() {
                        Ok(None)
                    } else {
                        Ok(Some(trimmed.to_string()))
                    }
                }
                // Exit code 1 from secret-tool means item not found (or no secret service).
                Ok(out) if out.status_code == 1 => Ok(None),
                Ok(out) => Err(format!(
                    "secret-tool lookup failed (exit {})",
                    out.status_code
                )),
                Err(e) if crate::engine::process::is_spawn_not_found(&e) => Ok(None),
                Err(e) => Err(format!("Could not invoke secret-tool: {e}")),
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = account;
            Ok(None)
        }
    }

    fn write_raw(&self, account: &str, value: &str) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            use crate::secitem::{GenericPasswords, SecItems};
            let _ = SecItems.delete(ORG_POLICY_KEY_SERVICE, account);
            SecItems.add(ORG_POLICY_KEY_SERVICE, account, value.as_bytes())
        }
        #[cfg(target_os = "linux")]
        {
            let out = run_secret_tool(
                &[
                    "store",
                    "--label",
                    "Waylode Org Policy",
                    "service",
                    ORG_POLICY_KEY_SERVICE,
                    "account",
                    account,
                ],
                Some(value.as_bytes()),
            )
            .map_err(|e| format!("Could not invoke secret-tool store: {e}"))?;
            if out.success {
                Ok(())
            } else {
                Err(format!(
                    "secret-tool store failed (exit {})",
                    out.status_code
                ))
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = (account, value);
            Err("OS Keychain org policy storage is not supported on this platform.".into())
        }
    }

    fn delete_raw(&self, account: &str) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            use crate::secitem::{GenericPasswords, SecItems};
            SecItems.delete(ORG_POLICY_KEY_SERVICE, account)
        }
        #[cfg(target_os = "linux")]
        {
            let _ = run_secret_tool(
                &[
                    "clear",
                    "service",
                    ORG_POLICY_KEY_SERVICE,
                    "account",
                    account,
                ],
                None,
            );
            Ok(())
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = account;
            Ok(())
        }
    }

    fn update_enrolled_spaces(&self, space_id: &str, add: bool) -> Result<(), String> {
        let mut spaces = self.list_enrolled_spaces()?;
        spaces.retain(|s| s != space_id);
        if add {
            spaces.push(space_id.to_string());
        }
        spaces.sort();
        spaces.dedup();
        if spaces.is_empty() {
            self.delete_raw(ENROLLED_SPACES_ACCOUNT)
        } else {
            let json = serde_json::to_string(&spaces)
                .map_err(|e| format!("Could not encode enrolled spaces index: {e}"))?;
            self.write_raw(ENROLLED_SPACES_ACCOUNT, &json)
        }
    }
}

fn decode_key_set_record(space_id: &str, raw: &str) -> Result<PinnedOrgPolicyKeySet, String> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') {
        let parsed: PinnedOrgPolicyKeySet = serde_json::from_str(trimmed)
            .map_err(|e| format!("Invalid Keychain org policy key set JSON: {e}"))?;
        if parsed.space_id != space_id
            || parsed.keys.is_empty()
            || parsed.keys.len() > MAX_ORG_POLICY_SIGNERS
        {
            return Err("Keychain org policy key set has invalid space_id or signer count.".into());
        }
        return Ok(parsed);
    }
    // Legacy format: `<signer_device_id>|<public_key_b64>`.
    let Some((device_id, pub_b64)) = trimmed.split_once('|') else {
        return Err("Corrupt Keychain org policy key record.".into());
    };
    if device_id.trim().is_empty() || pub_b64.trim().is_empty() {
        return Err("Corrupt Keychain org policy key record.".into());
    }
    let mut keys = BTreeMap::new();
    keys.insert(
        DEFAULT_ORG_KEY_ID.to_string(),
        PinnedOrgPolicySigner {
            space_id: space_id.to_string(),
            key_id: DEFAULT_ORG_KEY_ID.to_string(),
            signer_device_id: device_id.trim().to_string(),
            public_key_b64: pub_b64.trim().to_string(),
            fingerprint_sha256: String::new(),
        },
    );
    Ok(PinnedOrgPolicyKeySet {
        space_id: space_id.to_string(),
        keys,
        revoked_key_ids: Vec::new(),
    })
}

impl OrgPolicyKeyStore for KeychainOrgPolicyKeyStore {
    fn save_key_set(&self, space_id: &str, keys: &PinnedOrgPolicyKeySet) -> Result<(), String> {
        let json = serde_json::to_string(keys)
            .map_err(|e| format!("Could not serialize org policy key set: {e}"))?;
        self.write_raw(&format!("{KEY_ACCOUNT_PREFIX}{space_id}"), &json)?;
        self.update_enrolled_spaces(space_id, !keys.keys.is_empty())
    }

    fn load_key_set(&self, space_id: &str) -> Result<Option<PinnedOrgPolicyKeySet>, String> {
        let Some(raw) = self.read_raw(&format!("{KEY_ACCOUNT_PREFIX}{space_id}"))? else {
            return Ok(None);
        };
        Ok(Some(decode_key_set_record(space_id, &raw)?))
    }

    fn delete_key_set(&self, space_id: &str) -> Result<(), String> {
        self.delete_raw(&format!("{KEY_ACCOUNT_PREFIX}{space_id}"))?;
        let _ = self.delete_raw(&format!("{WATERMARK_ACCOUNT_PREFIX}{space_id}"));
        self.update_enrolled_spaces(space_id, false)
    }

    fn save_watermark(&self, space_id: &str, record: &VerifiedVersionRecord) -> Result<(), String> {
        let json = serde_json::to_string(record)
            .map_err(|e| format!("Could not serialize org policy watermark: {e}"))?;
        self.write_raw(&format!("{WATERMARK_ACCOUNT_PREFIX}{space_id}"), &json)
    }

    fn load_watermark(&self, space_id: &str) -> Result<Option<VerifiedVersionRecord>, String> {
        let Some(raw) = self.read_raw(&format!("{WATERMARK_ACCOUNT_PREFIX}{space_id}"))? else {
            return Ok(None);
        };
        let parsed: VerifiedVersionRecord = serde_json::from_str(raw.trim())
            .map_err(|e| format!("Invalid Keychain org policy watermark JSON: {e}"))?;
        Ok(Some(parsed))
    }

    fn list_enrolled_spaces(&self) -> Result<Vec<String>, String> {
        let Some(raw) = self.read_raw(ENROLLED_SPACES_ACCOUNT)? else {
            return Ok(Vec::new());
        };
        let spaces: Vec<String> = serde_json::from_str(raw.trim())
            .map_err(|e| format!("Invalid Keychain enrolled spaces index JSON: {e}"))?;
        Ok(spaces)
    }
}

/// Validates a `PolicyBundleSpec` for structural bounds and safe entries.
pub fn validate_bundle_spec(spec: &PolicyBundleSpec) -> Result<(), String> {
    if spec.id.trim().is_empty() || spec.id.len() > 128 {
        return Err("Policy bundle id must be 1..=128 non-empty characters.".into());
    }
    if spec.name.trim().is_empty() || spec.name.len() > 128 {
        return Err("Policy bundle name must be 1..=128 non-empty characters.".into());
    }
    for (label, list) in [
        ("forbidden_changes", &spec.forbidden_changes),
        ("allowed_commands", &spec.allowed_commands),
        ("sample_commands", &spec.sample_commands),
        ("sample_paths", &spec.sample_paths),
    ] {
        if list.len() > MAX_RULE_ENTRIES {
            return Err(format!(
                "Policy bundle `{label}` exceeds maximum of {MAX_RULE_ENTRIES} entries."
            ));
        }
        for entry in list {
            if entry.trim().is_empty()
                || entry.len() > MAX_ENTRY_LEN
                || entry.contains('\0')
                || entry.contains('\n')
                || entry.contains('\r')
            {
                return Err(format!(
                    "Policy bundle `{label}` contains an invalid entry."
                ));
            }
        }
    }
    Ok(())
}

/// Computes the canonical lowercase hex SHA-256 digest of a serialized `PolicyBundleSpec`.
pub fn bundle_digest(spec: &PolicyBundleSpec) -> Result<String, String> {
    let bytes = serde_json::to_vec(spec)
        .map_err(|e| format!("Could not serialize policy bundle for digest: {e}"))?;
    Ok(hex_encode(&Sha256::digest(&bytes)))
}

/// Canonical domain-separated signing message matching `GitPulse-labs` v2 format:
/// `"gitpulse-policy-bundle/v2\0" || space_id || "\0" || version || "\0" || sha256_hex || "\0" || key_id || "\0" || issued_at || "\0" || expires_at || "\0" || revoked || "\0" || revoked_key_ids_csv`.
#[allow(clippy::too_many_arguments)]
pub fn policy_bundle_signing_message(
    space_id: &str,
    version: i64,
    sha256_hex: &str,
    key_id: &str,
    issued_at: i64,
    expires_at: i64,
    revoked: bool,
    revoked_key_ids: &[String],
) -> Vec<u8> {
    let revoked_csv = revoked_key_ids.join(",");
    format!(
        "gitpulse-policy-bundle/v2\0{space_id}\0{version}\0{sha256_hex}\0{key_id}\0{issued_at}\0{expires_at}\0{revoked}\0{revoked_csv}"
    )
    .into_bytes()
}

fn select_pinned_signer<'a>(
    key_set: &'a PinnedOrgPolicyKeySet,
    wire: &RelaySignedPolicyBundle,
) -> Result<(&'a PinnedOrgPolicySigner, VerifyingKey), String> {
    if key_set.keys.is_empty() {
        return Err("No pinned org policy signer keys found in OS Keychain.".into());
    }
    let requested_key_id = wire.key_id.trim();
    if requested_key_id.is_empty()
        || requested_key_id.len() > 128
        || requested_key_id
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == ',' || c == '\0')
    {
        return Err("Signed org policy bundle key_id is missing or invalid.".into());
    }
    if key_set
        .revoked_key_ids
        .iter()
        .any(|rk| rk.trim() == requested_key_id)
    {
        return Err(format!(
            "Signed org policy bundle signing key `{requested_key_id}` is revoked in OS Keychain."
        ));
    }
    let signer = key_set.keys.get(requested_key_id).ok_or_else(|| {
        format!(
            "Signed org policy bundle references unknown key_id `{requested_key_id}` not pinned in OS Keychain."
        )
    })?;
    let pub_bytes = base64::engine::general_purpose::STANDARD
        .decode(signer.public_key_b64.trim())
        .map_err(|e| format!("Pinned org policy public key is not valid base64: {e}"))?;
    let pub_arr: [u8; 32] = pub_bytes
        .try_into()
        .map_err(|_| "Pinned org policy public key must be 32 bytes.".to_string())?;
    let verifying_key = VerifyingKey::from_bytes(&pub_arr)
        .map_err(|e| format!("Pinned org policy public key is invalid Ed25519 key: {e}"))?;
    Ok((signer, verifying_key))
}

/// Verifies a `RelaySignedPolicyBundle` against a pinned Ed25519 verifying key
/// at `now_secs` (Unix seconds): checks space/signer/key binding, revocation,
/// lifecycle window (365-day max TTL, 300s clock skew), strict Ed25519 signature,
/// SHA-256 digest, and `PolicyBundleSpec` validity.
pub fn verify_signed_policy_bundle_at(
    expected_space_id: &str,
    expected_signer_device_id: &str,
    wire: &RelaySignedPolicyBundle,
    verifying_key: &VerifyingKey,
    now_secs: i64,
) -> Result<VerifiedOrgPolicyBundle, String> {
    if wire.space_id.trim() != expected_space_id.trim() {
        return Err("Signed org policy bundle space_id mismatch.".into());
    }
    if wire.version < 1 {
        return Err("Signed org policy bundle version must be >= 1.".into());
    }
    if wire.signer_device_id.trim() != expected_signer_device_id.trim() {
        return Err(
            "Signed org policy bundle signer_device_id does not match pinned signer.".into(),
        );
    }
    if wire.bundle_json.len() > MAX_BUNDLE_FILE_BYTES {
        return Err("Signed org policy bundle payload exceeds size limit.".into());
    }

    // Lifecycle validation (aligned with `OrgPolicyBundle`).
    if wire.key_id.trim().is_empty()
        || wire.key_id.len() > 128
        || wire
            .key_id
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == ',' || c == '\0')
    {
        return Err("Signed org policy bundle key_id is missing or invalid.".into());
    }
    if wire.issued_at <= 0 || wire.expires_at <= 0 {
        return Err("Signed org policy bundle must carry valid issued_at and expires_at.".into());
    }
    if wire.expires_at <= wire.issued_at {
        return Err("Signed org policy bundle expires_at must be after issued_at.".into());
    }
    if wire.expires_at - wire.issued_at > MAX_ORG_BUNDLE_TTL_SECS {
        return Err("Signed org policy bundle lifetime exceeds maximum 365-day ceiling.".into());
    }
    if wire.issued_at > now_secs + CLOCK_SKEW_SECS {
        return Err("Signed org policy bundle issued_at is in the future.".into());
    }
    if now_secs >= wire.expires_at {
        return Err("Signed org policy bundle is expired.".into());
    }

    // SHA-256 digest verification over `bundle_json`.
    let computed_sha = hex_encode(&Sha256::digest(wire.bundle_json.as_bytes()));
    if !constant_time_eq(computed_sha.as_bytes(), wire.sha256.trim().as_bytes()) {
        return Err("Signed org policy bundle SHA-256 digest mismatch.".into());
    }

    // Strict Ed25519 signature verification over canonical v2 signing message.
    let sig_bytes = base64::engine::general_purpose::STANDARD
        .decode(wire.signature_b64.trim())
        .map_err(|e| format!("Signed org policy bundle signature is not valid base64: {e}"))?;
    let sig_arr: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| "Signed org policy bundle signature must be 64 bytes.".to_string())?;
    let signature = Signature::from_bytes(&sig_arr);
    let msg = policy_bundle_signing_message(
        &wire.space_id,
        wire.version,
        &computed_sha,
        &wire.key_id,
        wire.issued_at,
        wire.expires_at,
        wire.revoked,
        &wire.revoked_key_ids,
    );
    verifying_key.verify_strict(&msg, &signature).map_err(|_| {
        "Signed org policy bundle Ed25519 signature verification failed.".to_string()
    })?;

    // Signed revocation checks (after signature is verified so error is authentic).
    if wire.revoked {
        return Err("Signed org policy bundle has been revoked.".into());
    }
    if wire
        .revoked_key_ids
        .iter()
        .any(|rk| rk.trim() == wire.key_id.trim())
    {
        return Err(format!(
            "Signed org policy bundle signing key `{}` has been revoked.",
            wire.key_id
        ));
    }

    let spec: PolicyBundleSpec = serde_json::from_str(&wire.bundle_json).map_err(|e| {
        format!("Signed org policy bundle payload is not a valid PolicyBundleSpec JSON: {e}")
    })?;
    validate_bundle_spec(&spec)?;

    Ok(VerifiedOrgPolicyBundle {
        space_id: wire.space_id.clone(),
        version: wire.version,
        signer_device_id: wire.signer_device_id.clone(),
        sha256: computed_sha,
        created_at: wire.created_at.clone(),
        issued_at: wire.issued_at,
        expires_at: wire.expires_at,
        key_id: wire.key_id.clone(),
        bundle: spec,
    })
}

fn check_anti_rollback_record(
    previous: Option<&VerifiedVersionRecord>,
    version: i64,
    sha256: &str,
    source: &str,
) -> Result<(), String> {
    if let Some(prev) = previous {
        if version < prev.version {
            return Err(format!(
                "Org policy bundle version rollback rejected by {source} watermark ({version} < {}).",
                prev.version
            ));
        }
        if version == prev.version && !constant_time_eq(prev.sha256.as_bytes(), sha256.as_bytes()) {
            return Err(format!(
                "Org policy bundle digest mismatch at version {version} against {source} watermark."
            ));
        }
    }
    Ok(())
}

fn bundles_path(config_dir: &Path) -> PathBuf {
    config_dir.join(BUNDLES_FILE)
}

/// Persists a verified signed organization policy bundle envelope to
/// `policy-bundles.json` (never unsigned plaintext) and advances the OS Keychain
/// anti-rollback watermark.
pub fn save_stored_signed_bundle(
    config_dir: Option<&Path>,
    wire: &RelaySignedPolicyBundle,
    verified: &VerifiedOrgPolicyBundle,
    store: &dyn OrgPolicyKeyStore,
) -> Result<(), String> {
    let dir = config_dir.ok_or_else(|| "No config directory available.".to_string())?;
    if let Some(prev) = store.load_watermark(&wire.space_id)? {
        check_anti_rollback_record(Some(&prev), verified.version, &verified.sha256, "keychain")?;
    }
    store.save_watermark(
        &wire.space_id,
        &VerifiedVersionRecord {
            version: verified.version,
            sha256: verified.sha256.clone(),
        },
    )?;
    let stored = StoredBundleFile {
        active: None,
        signed_org: Some(wire.clone()),
    };
    let bytes = serde_json::to_vec_pretty(&stored)
        .map_err(|e| format!("Could not serialize policy-bundles.json: {e}"))?;
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not create config directory: {e}"))?;
    crate::runner::provision::write_private_file_atomic(
        &bundles_path(dir),
        &bytes,
        "policy-bundles.json",
    )
    .map_err(|e| format!("Could not write policy-bundles.json: {e}"))?;
    Ok(())
}

/// Returns `true` when at least one organization policy signer space is enrolled
/// in the OS Keychain (or fails closed to `true` if the Keychain index cannot be read).
pub fn is_org_policy_enrolled_with_store(store: Option<&dyn OrgPolicyKeyStore>) -> bool {
    let Some(store) = store else {
        return false;
    };
    match store.list_enrolled_spaces() {
        Ok(spaces) => !spaces.is_empty(),
        Err(_) => true,
    }
}

/// Returns `true` when an organization policy signer is enrolled in the OS Keychain.
pub fn is_org_policy_enrolled() -> bool {
    #[cfg(test)]
    if let Some(store) = test_store_override::current() {
        return is_org_policy_enrolled_with_store(Some(store.as_ref()));
    }
    let store = KeychainOrgPolicyKeyStore::system_non_interactive().ok();
    is_org_policy_enrolled_with_store(store.as_ref().map(|s| s as &dyn OrgPolicyKeyStore))
}

/// Resolves the active policy bundle in `config_dir` using an explicit store and timestamp.
pub fn resolve_active_bundle_with_store(
    config_dir: Option<&Path>,
    org_store: Option<&dyn OrgPolicyKeyStore>,
    now_secs: i64,
) -> ActiveBundleResolution {
    let enrolled_spaces = match org_store {
        Some(store) => match store.list_enrolled_spaces() {
            Ok(spaces) => spaces,
            Err(err) => {
                return ActiveBundleResolution::OrgError(format!(
                    "Could not read Keychain org policy enrollment index: {err}"
                ));
            }
        },
        None => Vec::new(),
    };
    let org_enrolled = !enrolled_spaces.is_empty();

    let Some(dir) = config_dir else {
        return if org_enrolled {
            ActiveBundleResolution::OrgError(
                "Organization policy is enrolled, but no config directory is available.".into(),
            )
        } else {
            ActiveBundleResolution::None
        };
    };

    let path = bundles_path(dir);
    let raw = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return if org_enrolled {
                ActiveBundleResolution::OrgError(
                    "Organization policy is enrolled, but policy-bundles.json is missing.".into(),
                )
            } else {
                ActiveBundleResolution::None
            };
        }
        Err(err) => {
            return if org_enrolled {
                ActiveBundleResolution::OrgError(format!(
                    "Organization policy is enrolled, but policy-bundles.json could not be read: {err}"
                ))
            } else {
                ActiveBundleResolution::None
            };
        }
    };
    if raw.len() > MAX_BUNDLE_FILE_BYTES {
        return if org_enrolled {
            ActiveBundleResolution::OrgError("policy-bundles.json exceeds size limit.".into())
        } else {
            ActiveBundleResolution::None
        };
    }

    let parsed: StoredBundleFile = match serde_json::from_slice(&raw) {
        Ok(p) => p,
        Err(err) => {
            return if org_enrolled {
                ActiveBundleResolution::OrgError(format!(
                    "Organization policy is enrolled, but policy-bundles.json is corrupt: {err}"
                ))
            } else {
                ActiveBundleResolution::None
            };
        }
    };

    if org_enrolled {
        let Some(store) = org_store else {
            return ActiveBundleResolution::OrgError(
                "Organization policy is enrolled, but OS Keychain store is unavailable.".into(),
            );
        };
        let Some(wire) = parsed.signed_org else {
            return ActiveBundleResolution::OrgError(
                "Organization policy is enrolled, but policy-bundles.json does not contain a signed_org envelope."
                    .into(),
            );
        };
        if !enrolled_spaces.iter().any(|s| s == &wire.space_id) {
            return ActiveBundleResolution::OrgError(format!(
                "Stored signed org policy bundle space `{}` is not in enrolled Keychain spaces.",
                wire.space_id
            ));
        }
        let key_set = match store.load_key_set(&wire.space_id) {
            Ok(Some(ks)) => ks,
            Ok(None) => {
                return ActiveBundleResolution::OrgError(format!(
                    "No pinned org policy signer keys found in OS Keychain for space `{}`.",
                    wire.space_id
                ));
            }
            Err(err) => {
                return ActiveBundleResolution::OrgError(format!(
                    "Could not load pinned org policy signer keys from OS Keychain: {err}"
                ));
            }
        };
        let (pinned, verifying_key) = match select_pinned_signer(&key_set, &wire) {
            Ok(pair) => pair,
            Err(err) => return ActiveBundleResolution::OrgError(err),
        };
        let verified = match verify_signed_policy_bundle_at(
            &wire.space_id,
            &pinned.signer_device_id,
            &wire,
            &verifying_key,
            now_secs,
        ) {
            Ok(v) => v,
            Err(err) => return ActiveBundleResolution::OrgError(err),
        };
        match store.load_watermark(&wire.space_id) {
            Ok(wm) => {
                if let Err(err) = check_anti_rollback_record(
                    wm.as_ref(),
                    verified.version,
                    &verified.sha256,
                    "keychain",
                ) {
                    return ActiveBundleResolution::OrgError(err);
                }
            }
            Err(err) => {
                return ActiveBundleResolution::OrgError(format!(
                    "Could not read Keychain anti-rollback watermark: {err}"
                ));
            }
        }
        return ActiveBundleResolution::Active {
            spec: verified.bundle,
            org_enrolled: true,
        };
    }

    // No org signer enrolled: allow local single-developer unsigned bundle in Primary Free.
    if let Some(spec) = parsed.active {
        if validate_bundle_spec(&spec).is_ok() {
            return ActiveBundleResolution::Active {
                spec,
                org_enrolled: false,
            };
        }
    }
    ActiveBundleResolution::None
}

/// Resolves the active policy bundle in `config_dir` using the OS Keychain (or
/// test store override in unit tests) to re-verify signed org bundles on every load.
pub(crate) fn resolve_active_bundle_in_dir(config_dir: Option<&Path>) -> ActiveBundleResolution {
    #[cfg(test)]
    if let Some(store) = test_store_override::current() {
        return resolve_active_bundle_with_store(
            config_dir,
            Some(store.as_ref()),
            current_unix_secs(),
        );
    }
    let store = KeychainOrgPolicyKeyStore::system_non_interactive().ok();
    resolve_active_bundle_with_store(
        config_dir,
        store.as_ref().map(|s| s as &dyn OrgPolicyKeyStore),
        current_unix_secs(),
    )
}

/// Resolves the active policy bundle in the effective config directory.
#[allow(dead_code)]
pub(crate) fn resolve_active_bundle() -> ActiveBundleResolution {
    resolve_active_bundle_in_dir(effective_config_dir().as_deref())
}

/// Returns the active stored policy bundle when valid (and verified against the
/// OS Keychain whenever an org signer is enrolled).
#[allow(dead_code)]
pub(crate) fn read_stored_bundle(config_dir: Option<&Path>) -> Option<PolicyBundleSpec> {
    match resolve_active_bundle_in_dir(config_dir) {
        ActiveBundleResolution::Active { spec, .. } => Some(spec),
        ActiveBundleResolution::None | ActiveBundleResolution::OrgError(_) => None,
    }
}

fn current_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
pub(crate) mod test_store_override {
    use super::*;
    use std::cell::RefCell;
    use std::sync::Arc;

    thread_local! {
        static OVERRIDE: RefCell<Option<Arc<dyn OrgPolicyKeyStore>>> = const { RefCell::new(None) };
    }

    pub(crate) struct Guard {
        prev: Option<Arc<dyn OrgPolicyKeyStore>>,
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            OVERRIDE.with(|cell| {
                *cell.borrow_mut() = self.prev.take();
            });
        }
    }

    pub(crate) fn install(store: Arc<dyn OrgPolicyKeyStore>) -> Guard {
        let prev = OVERRIDE.with(|cell| cell.borrow_mut().replace(store));
        Guard { prev }
    }

    pub(crate) fn current() -> Option<Arc<dyn OrgPolicyKeyStore>> {
        OVERRIDE.with(|cell| cell.borrow().clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer as _, SigningKey};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    pub(super) struct MemOrgPolicyKeyStore {
        keys: Mutex<HashMap<String, PinnedOrgPolicyKeySet>>,
        watermarks: Mutex<HashMap<String, VerifiedVersionRecord>>,
    }

    impl OrgPolicyKeyStore for MemOrgPolicyKeyStore {
        fn save_key_set(&self, space_id: &str, keys: &PinnedOrgPolicyKeySet) -> Result<(), String> {
            self.keys
                .lock()
                .unwrap()
                .insert(space_id.to_string(), keys.clone());
            Ok(())
        }
        fn load_key_set(&self, space_id: &str) -> Result<Option<PinnedOrgPolicyKeySet>, String> {
            Ok(self.keys.lock().unwrap().get(space_id).cloned())
        }
        fn delete_key_set(&self, space_id: &str) -> Result<(), String> {
            self.keys.lock().unwrap().remove(space_id);
            self.watermarks.lock().unwrap().remove(space_id);
            Ok(())
        }
        fn save_watermark(
            &self,
            space_id: &str,
            record: &VerifiedVersionRecord,
        ) -> Result<(), String> {
            self.watermarks
                .lock()
                .unwrap()
                .insert(space_id.to_string(), record.clone());
            Ok(())
        }
        fn load_watermark(&self, space_id: &str) -> Result<Option<VerifiedVersionRecord>, String> {
            Ok(self.watermarks.lock().unwrap().get(space_id).cloned())
        }
        fn list_enrolled_spaces(&self) -> Result<Vec<String>, String> {
            let mut spaces: Vec<String> = self.keys.lock().unwrap().keys().cloned().collect();
            spaces.sort();
            Ok(spaces)
        }
    }

    fn test_spec() -> PolicyBundleSpec {
        PolicyBundleSpec {
            id: "org-strict".into(),
            name: "Org Strict".into(),
            version: "1.0.0".into(),
            allowed_commands: vec!["cargo test*".into(), "git status*".into()],
            forbidden_changes: vec![".env*".into(), "infra/**".into()],
            sample_commands: vec![],
            sample_paths: vec![],
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn sign_wire(
        signing_key: &SigningKey,
        space_id: &str,
        version: i64,
        signer_device_id: &str,
        key_id: &str,
        issued_at: i64,
        expires_at: i64,
        revoked: bool,
        revoked_key_ids: Vec<String>,
        spec: &PolicyBundleSpec,
    ) -> RelaySignedPolicyBundle {
        let bundle_json = serde_json::to_string(spec).unwrap();
        let sha256 = hex_encode(&Sha256::digest(bundle_json.as_bytes()));
        let msg = policy_bundle_signing_message(
            space_id,
            version,
            &sha256,
            key_id,
            issued_at,
            expires_at,
            revoked,
            &revoked_key_ids,
        );
        let sig = signing_key.sign(&msg);
        RelaySignedPolicyBundle {
            space_id: space_id.into(),
            version,
            bundle_json,
            signature_b64: base64::engine::general_purpose::STANDARD.encode(sig.to_bytes()),
            signer_device_id: signer_device_id.into(),
            sha256,
            created_at: "2026-01-01T00:00:00Z".into(),
            issued_at,
            expires_at,
            key_id: key_id.into(),
            revoked,
            revoked_key_ids,
        }
    }

    fn key_from_seed(seed: u8) -> SigningKey {
        SigningKey::from_bytes(&[seed; 32])
    }

    fn pin_key(
        store: &MemOrgPolicyKeyStore,
        space_id: &str,
        device_id: &str,
        key_id: &str,
        signing_key: &SigningKey,
    ) {
        let mut ks =
            store
                .load_key_set(space_id)
                .unwrap()
                .unwrap_or_else(|| PinnedOrgPolicyKeySet {
                    space_id: space_id.into(),
                    keys: BTreeMap::new(),
                    revoked_key_ids: Vec::new(),
                });
        ks.keys.insert(
            key_id.into(),
            PinnedOrgPolicySigner {
                space_id: space_id.into(),
                key_id: key_id.into(),
                signer_device_id: device_id.into(),
                public_key_b64: base64::engine::general_purpose::STANDARD
                    .encode(signing_key.verifying_key().to_bytes()),
                fingerprint_sha256: String::new(),
            },
        );
        store.save_key_set(space_id, &ks).unwrap();
    }

    #[test]
    fn signed_org_bundle_roundtrip_and_tamper_detection() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemOrgPolicyKeyStore::default();
        let sk = key_from_seed(11);
        pin_key(&store, "space-1", "admin-1", "k1", &sk);

        let now = 1_700_000_000i64;
        let spec = test_spec();
        let wire = sign_wire(
            &sk,
            "space-1",
            1,
            "admin-1",
            "k1",
            now - 60,
            now + 3600,
            false,
            vec![],
            &spec,
        );
        let verified =
            verify_signed_policy_bundle_at("space-1", "admin-1", &wire, &sk.verifying_key(), now)
                .unwrap();
        save_stored_signed_bundle(Some(dir.path()), &wire, &verified, &store).unwrap();

        assert_eq!(
            resolve_active_bundle_with_store(Some(dir.path()), Some(&store), now),
            ActiveBundleResolution::Active {
                spec: spec.clone(),
                org_enrolled: true,
            }
        );

        // Tampering with policy-bundles.json bytes fails closed.
        let mut tampered = wire.clone();
        tampered.bundle_json = tampered.bundle_json.replace("cargo test*", "rm -rf /");
        let stored = StoredBundleFile {
            active: None,
            signed_org: Some(tampered),
        };
        std::fs::write(
            dir.path().join(BUNDLES_FILE),
            serde_json::to_vec(&stored).unwrap(),
        )
        .unwrap();
        assert!(matches!(
            resolve_active_bundle_with_store(Some(dir.path()), Some(&store), now),
            ActiveBundleResolution::OrgError(_)
        ));

        // Deleting policy-bundles.json fails closed when org is enrolled.
        std::fs::remove_file(dir.path().join(BUNDLES_FILE)).unwrap();
        assert!(matches!(
            resolve_active_bundle_with_store(Some(dir.path()), Some(&store), now),
            ActiveBundleResolution::OrgError(_)
        ));
    }

    #[test]
    fn lifecycle_expiry_future_skew_ttl_and_revocation_fail_closed() {
        let sk = key_from_seed(22);
        let vk = sk.verifying_key();
        let now = 1_700_000_000i64;
        let spec = test_spec();

        // Expired bundle fails.
        let expired = sign_wire(
            &sk,
            "space-1",
            1,
            "admin-1",
            "k1",
            now - 7200,
            now - 1,
            false,
            vec![],
            &spec,
        );
        assert!(verify_signed_policy_bundle_at("space-1", "admin-1", &expired, &vk, now).is_err());

        // Lifetime > 365 days fails.
        let too_long = sign_wire(
            &sk,
            "space-1",
            1,
            "admin-1",
            "k1",
            now,
            now + MAX_ORG_BUNDLE_TTL_SECS + 1,
            false,
            vec![],
            &spec,
        );
        assert!(verify_signed_policy_bundle_at("space-1", "admin-1", &too_long, &vk, now).is_err());

        // issued_at beyond 300s clock skew fails.
        let future = sign_wire(
            &sk,
            "space-1",
            1,
            "admin-1",
            "k1",
            now + CLOCK_SKEW_SECS + 1,
            now + 7200,
            false,
            vec![],
            &spec,
        );
        assert!(verify_signed_policy_bundle_at("space-1", "admin-1", &future, &vk, now).is_err());

        // Revoked bundle fails.
        let revoked = sign_wire(
            &sk,
            "space-1",
            1,
            "admin-1",
            "k1",
            now - 60,
            now + 3600,
            true,
            vec![],
            &spec,
        );
        assert!(verify_signed_policy_bundle_at("space-1", "admin-1", &revoked, &vk, now).is_err());

        // Revoked key_id fails.
        let revoked_key = sign_wire(
            &sk,
            "space-1",
            1,
            "admin-1",
            "k1",
            now - 60,
            now + 3600,
            false,
            vec!["k1".into()],
            &spec,
        );
        assert!(
            verify_signed_policy_bundle_at("space-1", "admin-1", &revoked_key, &vk, now).is_err()
        );
    }

    #[test]
    fn key_rotation_and_unknown_key_id() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemOrgPolicyKeyStore::default();
        let sk1 = key_from_seed(31);
        let sk2 = key_from_seed(32);
        let sk_unknown = key_from_seed(33);
        pin_key(&store, "space-1", "admin-1", "k1", &sk1);
        pin_key(&store, "space-1", "admin-2", "k2", &sk2);

        let now = 1_700_000_000i64;
        let spec = test_spec();

        // Bundle signed by newly rotated k2 succeeds.
        let wire2 = sign_wire(
            &sk2,
            "space-1",
            2,
            "admin-2",
            "k2",
            now - 10,
            now + 3600,
            false,
            vec![],
            &spec,
        );
        let v2 =
            verify_signed_policy_bundle_at("space-1", "admin-2", &wire2, &sk2.verifying_key(), now)
                .unwrap();
        save_stored_signed_bundle(Some(dir.path()), &wire2, &v2, &store).unwrap();
        assert!(matches!(
            resolve_active_bundle_with_store(Some(dir.path()), Some(&store), now),
            ActiveBundleResolution::Active {
                org_enrolled: true,
                ..
            }
        ));

        // Bundle signed by unknown key_id k3 fails closed.
        let wire3 = sign_wire(
            &sk_unknown,
            "space-1",
            3,
            "admin-3",
            "k3",
            now - 10,
            now + 3600,
            false,
            vec![],
            &spec,
        );
        let stored = StoredBundleFile {
            active: None,
            signed_org: Some(wire3),
        };
        std::fs::write(
            dir.path().join(BUNDLES_FILE),
            serde_json::to_vec(&stored).unwrap(),
        )
        .unwrap();
        assert!(matches!(
            resolve_active_bundle_with_store(Some(dir.path()), Some(&store), now),
            ActiveBundleResolution::OrgError(_)
        ));
    }

    #[test]
    fn keychain_watermark_blocks_rollback_even_if_state_file_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemOrgPolicyKeyStore::default();
        let sk = key_from_seed(41);
        pin_key(&store, "space-1", "admin-1", "k1", &sk);

        let now = 1_700_000_000i64;
        let spec = test_spec();
        let wire_v2 = sign_wire(
            &sk,
            "space-1",
            2,
            "admin-1",
            "k1",
            now - 10,
            now + 3600,
            false,
            vec![],
            &spec,
        );
        let verified_v2 = verify_signed_policy_bundle_at(
            "space-1",
            "admin-1",
            &wire_v2,
            &sk.verifying_key(),
            now,
        )
        .unwrap();
        save_stored_signed_bundle(Some(dir.path()), &wire_v2, &verified_v2, &store).unwrap();

        // Even if policy-bundle-state.json does not exist, replacing policy-bundles.json
        // with a legitimately signed older v1 bundle is rejected by the Keychain watermark.
        let wire_v1 = sign_wire(
            &sk,
            "space-1",
            1,
            "admin-1",
            "k1",
            now - 20,
            now + 3600,
            false,
            vec![],
            &spec,
        );
        let stored = StoredBundleFile {
            active: None,
            signed_org: Some(wire_v1),
        };
        std::fs::write(
            dir.path().join(BUNDLES_FILE),
            serde_json::to_vec(&stored).unwrap(),
        )
        .unwrap();
        assert!(matches!(
            resolve_active_bundle_with_store(Some(dir.path()), Some(&store), now),
            ActiveBundleResolution::OrgError(ref msg) if msg.contains("rollback")
        ));
    }

    #[test]
    fn primary_free_local_unsigned_bundle_remains_usable_without_org_key() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemOrgPolicyKeyStore::default());
        let spec = test_spec();
        let stored = StoredBundleFile {
            active: Some(spec.clone()),
            signed_org: None,
        };
        std::fs::write(
            dir.path().join(BUNDLES_FILE),
            serde_json::to_vec(&stored).unwrap(),
        )
        .unwrap();

        assert!(!is_org_policy_enrolled_with_store(Some(store.as_ref())));
        assert_eq!(
            resolve_active_bundle_with_store(Some(dir.path()), Some(store.as_ref()), 1_700_000_000),
            ActiveBundleResolution::Active {
                spec,
                org_enrolled: false,
            }
        );

        let _guard = test_store_override::install(store.clone());
        assert!(!is_org_policy_enrolled());
        let sk = key_from_seed(55);
        pin_key(&store, "space-override", "admin-1", "k1", &sk);
        assert!(is_org_policy_enrolled());
    }
}
