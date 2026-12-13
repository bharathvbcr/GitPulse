//! Local-first, zero-knowledge Git-native encrypted `.env` secret bundles.
//!
//! Combines cross-platform OS keychain custody ([`crate::secitem::GenericPasswords`])
//! with `waylode_protocol::secret_bundle` (per-recipient X25519 + HKDF-SHA256 +
//! ChaCha20-Poly1305 + Ed25519 envelope signatures) to share `.env` bundles via
//! `.waylode/secrets/<name>.enc` and `.waylode/recipients.json` with zero hosted
//! relay dependency (`requires_sign_in: false`).
//!
//! # Security Invariants
//! 1. **Fail-closed crypto-audit gate**: All bundle creation, decryption, and
//!    re-key operations call [`crate::remote::config::evaluate_secret_bundle_crypto_audit_gate`]
//!    and fail closed by default until external audit sign-off closes `[T-11]`.
//! 2. **Zero plaintext keys or `.env` files written to disk**: Device X25519 and
//!    Ed25519 private keys live strictly in the native OS keychain; decrypted
//!    variables are injected directly into child process environments via
//!    [`ResolvedSecretEnv::apply_to_command`].
//! 3. **Explicit recipient fingerprint verification**: Recipient public keys in
//!    `.waylode/recipients.json` are never trusted automatically from an
//!    untrusted branch without prior local user confirmation in
//!    [`LocalRecipientTrustStore`].
//! 4. **Zero secret leakage**: [`ResolvedSecretEnv`] redacts all values in
//!    `Debug` output, and errors never include secret values or private keys.

// No command reaches this module yet: every entry point fails closed behind the
// crypto-audit gate until `[T-11]` is signed off, and wiring them to the app is
// held for that. The tests below exercise each of them, so only a non-test
// build sees them as unused.
#![cfg_attr(not(test), allow(dead_code))]

use crate::remote::config::{evaluate_secret_bundle_crypto_audit_gate, CryptoAuditGateError};
use crate::secitem::GenericPasswords;
use ed25519_dalek::SigningKey as EdSigningKey;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;
use waylode_protocol::secret_bundle::{
    open_secret_bundle, rekey_secret_bundle, seal_secret_bundle, validate_bundle_name,
    EncryptedSecretBundle, RecipientEntry, RecipientsManifest,
};
use waylode_protocol::ProtocolError;
use zeroize::{Zeroize, Zeroizing};

/// OS keychain service for the device's X25519 secret-bundle decryption key.
pub const SECRET_BUNDLE_X25519_SERVICE: &str = "dev.vbcr.waylode.secret-bundle.x25519";

/// OS keychain service for the device's Ed25519 secret-bundle signing seed.
pub const SECRET_BUNDLE_ED25519_SERVICE: &str = "dev.vbcr.waylode.secret-bundle.ed25519";

/// Relative path of the version-controlled recipients manifest inside a repository.
pub const RECIPIENTS_REL_PATH: &str = ".waylode/recipients.json";

/// Relative directory containing encrypted `.enc` secret bundles inside a repository.
pub const SECRETS_DIR_REL_PATH: &str = ".waylode/secrets";

/// Maximum file size (1 MiB) accepted when reading `.waylode/recipients.json` or `.enc` files.
const MAX_BUNDLE_FILE_BYTES: u64 = 1024 * 1024;

/// Errors produced by local secret bundle operations. Never embeds secret values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretBundleError {
    /// Fail-closed crypto-audit gate is active (`[T-11]` not yet signed off).
    AuditGateActive(String),
    /// Native OS keychain is locked, unavailable, or missing the device key.
    Keychain(String),
    /// A recipient in `.waylode/recipients.json` has not been confirmed locally.
    UnverifiedRecipient {
        recipient_id: String,
        x25519_fingerprint: String,
        ed25519_fingerprint: String,
    },
    /// A previously confirmed recipient's public key changed (possible untrusted branch swap).
    RecipientKeyChanged {
        recipient_id: String,
        expected_x25519_fingerprint: String,
        actual_x25519_fingerprint: String,
        expected_ed25519_fingerprint: String,
        actual_ed25519_fingerprint: String,
    },
    /// Cryptographic, signature, tamper, or format verification failure.
    Protocol(String),
    /// Invalid `.env` syntax, missing file, or filesystem I/O error.
    Io(String),
}

impl fmt::Display for SecretBundleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SecretBundleError::AuditGateActive(msg) => f.write_str(msg),
            SecretBundleError::Keychain(msg) => write!(f, "keychain error: {msg}"),
            SecretBundleError::UnverifiedRecipient {
                recipient_id,
                x25519_fingerprint,
                ed25519_fingerprint,
            } => write!(
                f,
                "recipient '{recipient_id}' is not locally trusted; verify fingerprints before use \
                 (x25519={x25519_fingerprint}, ed25519={ed25519_fingerprint})"
            ),
            SecretBundleError::RecipientKeyChanged {
                recipient_id,
                expected_x25519_fingerprint,
                actual_x25519_fingerprint,
                expected_ed25519_fingerprint,
                actual_ed25519_fingerprint,
            } => write!(
                f,
                "recipient '{recipient_id}' public key changed on branch; refusing automatic trust \
                 (expected x25519={expected_x25519_fingerprint}/ed25519={expected_ed25519_fingerprint}, \
                 got x25519={actual_x25519_fingerprint}/ed25519={actual_ed25519_fingerprint})"
            ),
            SecretBundleError::Protocol(msg) => write!(f, "bundle protocol error: {msg}"),
            SecretBundleError::Io(msg) => write!(f, "bundle io error: {msg}"),
        }
    }
}

impl std::error::Error for SecretBundleError {}

impl From<CryptoAuditGateError> for SecretBundleError {
    fn from(err: CryptoAuditGateError) -> Self {
        SecretBundleError::AuditGateActive(err.message)
    }
}

impl From<ProtocolError> for SecretBundleError {
    fn from(err: ProtocolError) -> Self {
        SecretBundleError::Protocol(err.to_string())
    }
}

/// Decrypted environment variables held strictly in memory with zeroize-on-drop.
///
/// `Debug` redacts every value as `"[REDACTED]"` so decrypted secrets can never
/// leak into diagnostic logs or IPC output.
#[derive(Clone, Default)]
pub struct ResolvedSecretEnv {
    vars: BTreeMap<String, Zeroizing<String>>,
}

impl fmt::Debug for ResolvedSecretEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut map = f.debug_map();
        for key in self.vars.keys() {
            map.entry(key, &"[REDACTED]");
        }
        map.finish()
    }
}

impl ResolvedSecretEnv {
    /// Returns the decrypted variable names (never values).
    pub fn keys(&self) -> Vec<&str> {
        self.vars.keys().map(String::as_str).collect()
    }

    /// Number of decrypted variables.
    pub fn len(&self) -> usize {
        self.vars.len()
    }

    /// Whether the bundle contains zero variables.
    pub fn is_empty(&self) -> bool {
        self.vars.is_empty()
    }

    /// Injects all decrypted variables directly into a child [`Command`]'s
    /// environment without writing any plaintext `.env` file to disk.
    pub fn apply_to_command(&self, cmd: &mut Command) {
        for (key, value) in &self.vars {
            cmd.env(key, value.as_str());
        }
    }

    #[cfg(test)]
    pub(crate) fn get(&self, key: &str) -> Option<&str> {
        self.vars.get(key).map(|v| v.as_str())
    }
}

/// Locally confirmed fingerprints for one recipient in a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfirmedFingerprints {
    pub x25519_fingerprint: String,
    pub ed25519_fingerprint: String,
}

/// Local, non-version-controlled trust store pinning user-confirmed recipient
/// fingerprints per repository scope.
///
/// Ensures recipient public keys committed on an untrusted Git branch are never
/// trusted automatically without explicit local user confirmation.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LocalRecipientTrustStore {
    /// Map of `repo_scope -> (recipient_id -> ConfirmedFingerprints)`.
    #[serde(default)]
    pub repos: BTreeMap<String, BTreeMap<String, ConfirmedFingerprints>>,
}

impl LocalRecipientTrustStore {
    /// Loads the trust store from `path`, returning an empty store if absent.
    pub fn load(path: &Path) -> Result<Self, SecretBundleError> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(SecretBundleError::Io(format!(
                        "refusing non-regular trust store {}",
                        path.display()
                    )));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => {
                return Err(SecretBundleError::Io(format!(
                    "failed to stat {}: {e}",
                    path.display()
                )))
            }
        }
        let bytes = std::fs::read(path).map_err(|e| {
            SecretBundleError::Io(format!("failed to read {}: {e}", path.display()))
        })?;
        serde_json::from_slice(&bytes)
            .map_err(|e| SecretBundleError::Io(format!("failed to parse {}: {e}", path.display())))
    }

    /// Saves the trust store atomically to `path`.
    pub fn save(&self, path: &Path) -> Result<(), SecretBundleError> {
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|e| SecretBundleError::Io(format!("serialize trust store: {e}")))?;
        write_file_atomic(path, &bytes)
    }

    /// Explicitly confirms a recipient's X25519 and Ed25519 fingerprints after
    /// local user verification.
    pub fn confirm_recipient(
        &mut self,
        repo_scope: &str,
        entry: &RecipientEntry,
    ) -> Result<(), SecretBundleError> {
        entry.validate()?;
        self.repos
            .entry(repo_scope.to_string())
            .or_default()
            .insert(
                entry.id.clone(),
                ConfirmedFingerprints {
                    x25519_fingerprint: entry.x25519_fingerprint.clone(),
                    ed25519_fingerprint: entry.ed25519_fingerprint.clone(),
                },
            );
        Ok(())
    }

    /// Verifies that `entry` has been explicitly confirmed locally and that its
    /// public keys have not changed.
    pub fn require_trusted(
        &self,
        repo_scope: &str,
        entry: &RecipientEntry,
    ) -> Result<(), SecretBundleError> {
        entry.validate()?;
        let Some(confirmed) = self
            .repos
            .get(repo_scope)
            .and_then(|entries| entries.get(&entry.id))
        else {
            return Err(SecretBundleError::UnverifiedRecipient {
                recipient_id: entry.id.clone(),
                x25519_fingerprint: entry.x25519_fingerprint.clone(),
                ed25519_fingerprint: entry.ed25519_fingerprint.clone(),
            });
        };
        if confirmed.x25519_fingerprint != entry.x25519_fingerprint
            || confirmed.ed25519_fingerprint != entry.ed25519_fingerprint
        {
            return Err(SecretBundleError::RecipientKeyChanged {
                recipient_id: entry.id.clone(),
                expected_x25519_fingerprint: confirmed.x25519_fingerprint.clone(),
                actual_x25519_fingerprint: entry.x25519_fingerprint.clone(),
                expected_ed25519_fingerprint: confirmed.ed25519_fingerprint.clone(),
                actual_ed25519_fingerprint: entry.ed25519_fingerprint.clone(),
            });
        }
        Ok(())
    }
}

/// Ensures this device has an X25519 decryption key and Ed25519 signing seed in
/// the native OS keychain (`GenericPasswords`), generating them on first use
/// with zero plaintext key files written to disk, and returns its public
/// [`RecipientEntry`].
pub(crate) fn ensure_device_identity(
    store: &dyn GenericPasswords,
    device_id: &str,
    label: &str,
    now_secs: i64,
) -> Result<RecipientEntry, SecretBundleError> {
    let x25519_secret = match read_key_32(store, SECRET_BUNDLE_X25519_SERVICE, device_id)? {
        Some(existing) => existing,
        None => {
            let mut key = Zeroizing::new([0u8; 32]);
            getrandom::fill(&mut key[..])
                .map_err(|e| SecretBundleError::Keychain(format!("rng failed: {e}")))?;
            store
                .add(SECRET_BUNDLE_X25519_SERVICE, device_id, &key[..])
                .map_err(SecretBundleError::Keychain)?;
            key
        }
    };
    let ed25519_seed = match read_key_32(store, SECRET_BUNDLE_ED25519_SERVICE, device_id)? {
        Some(existing) => existing,
        None => {
            let mut seed = Zeroizing::new([0u8; 32]);
            getrandom::fill(&mut seed[..])
                .map_err(|e| SecretBundleError::Keychain(format!("rng failed: {e}")))?;
            store
                .add(SECRET_BUNDLE_ED25519_SERVICE, device_id, &seed[..])
                .map_err(SecretBundleError::Keychain)?;
            seed
        }
    };

    let x25519_pub = waylode_protocol::crypto::x25519_public_from_secret(&x25519_secret);
    let ed25519_pub = EdSigningKey::from_bytes(&ed25519_seed)
        .verifying_key()
        .to_bytes();

    Ok(RecipientEntry::from_keys(
        device_id,
        label,
        &x25519_pub,
        &ed25519_pub,
        now_secs,
    )?)
}

fn read_key_32(
    store: &dyn GenericPasswords,
    service: &str,
    device_id: &str,
) -> Result<Option<Zeroizing<[u8; 32]>>, SecretBundleError> {
    match store.read(service, device_id) {
        Ok(Some(mut bytes)) => {
            if bytes.len() != 32 {
                let len = bytes.len();
                bytes.zeroize();
                return Err(SecretBundleError::Keychain(format!(
                    "expected 32-byte key in '{service}' for '{device_id}', got {len} bytes"
                )));
            }
            let mut key = Zeroizing::new([0u8; 32]);
            key.copy_from_slice(&bytes);
            bytes.zeroize();
            Ok(Some(key))
        }
        Ok(None) => Ok(None),
        Err(e) => Err(SecretBundleError::Keychain(e)),
    }
}

fn require_key_32(
    store: &dyn GenericPasswords,
    service: &str,
    device_id: &str,
) -> Result<Zeroizing<[u8; 32]>, SecretBundleError> {
    read_key_32(store, service, device_id)?.ok_or_else(|| {
        SecretBundleError::Keychain(format!(
            "device key '{device_id}' not found in OS keychain service '{service}'"
        ))
    })
}

/// Returns the path `.waylode/secrets/<name>.enc` after validating `<name>`.
pub fn bundle_path(repo_root: &Path, bundle_name: &str) -> Result<PathBuf, SecretBundleError> {
    let valid = validate_bundle_name(bundle_name)?;
    Ok(repo_root
        .join(SECRETS_DIR_REL_PATH)
        .join(format!("{valid}.enc")))
}

/// Loads and validates `.waylode/recipients.json` from `repo_root`.
pub fn load_recipients_manifest(repo_root: &Path) -> Result<RecipientsManifest, SecretBundleError> {
    let path = repo_root.join(RECIPIENTS_REL_PATH);
    let bytes = read_bounded_regular_file(&path)?;
    let manifest: RecipientsManifest = serde_json::from_slice(&bytes)
        .map_err(|e| SecretBundleError::Io(format!("parse {}: {e}", path.display())))?;
    manifest.validate()?;
    Ok(manifest)
}

/// Validates and writes `.waylode/recipients.json` atomically to `repo_root`.
pub fn save_recipients_manifest(
    repo_root: &Path,
    manifest: &RecipientsManifest,
) -> Result<(), SecretBundleError> {
    manifest.validate()?;
    let path = repo_root.join(RECIPIENTS_REL_PATH);
    let bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|e| SecretBundleError::Io(format!("serialize recipients manifest: {e}")))?;
    write_file_atomic(&path, &bytes)
}

/// Parses `.env` text strictly in memory into a `BTreeMap<String, String>`.
pub fn parse_dotenv(content: &str) -> Result<BTreeMap<String, String>, SecretBundleError> {
    let mut vars = BTreeMap::new();
    for (idx, raw_line) in content.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").map(str::trim).unwrap_or(line);
        let Some((raw_key, raw_val)) = line.split_once('=') else {
            return Err(SecretBundleError::Io(format!(
                "invalid .env syntax on line {} (missing '=')",
                idx + 1
            )));
        };
        let key = raw_key.trim();
        if key.is_empty()
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || key.as_bytes()[0].is_ascii_digit()
        {
            return Err(SecretBundleError::Io(format!(
                "invalid environment variable name on line {}",
                idx + 1
            )));
        }
        let val = unquote_dotenv_value(raw_val.trim());
        vars.insert(key.to_string(), val);
    }
    Ok(vars)
}

fn unquote_dotenv_value(raw: &str) -> String {
    if let Some(inner) = raw.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
        inner
            .replace("\\n", "\n")
            .replace("\\r", "\r")
            .replace("\\t", "\t")
            .replace("\\\"", "\"")
            .replace("\\\\", "\\")
    } else if let Some(inner) = raw.strip_prefix('\'').and_then(|r| r.strip_suffix('\'')) {
        inner.to_string()
    } else {
        raw.to_string()
    }
}

/// Encrypts a `.env` payload for all locally confirmed recipients in
/// `.waylode/recipients.json` and writes ONLY ciphertext to
/// `.waylode/secrets/<name>.enc`.
///
/// Fails closed while the crypto-audit gate (`[T-11]`) is active unless
/// `allow_unreviewed_crypto` is explicitly set.
#[allow(clippy::too_many_arguments)]
pub(crate) fn encrypt_dotenv_bundle(
    repo_root: &Path,
    repo_scope: &str,
    bundle_name: &str,
    dotenv_content: &str,
    sender_device_id: &str,
    now_secs: i64,
    store: &dyn GenericPasswords,
    trust_store: &LocalRecipientTrustStore,
    allow_unreviewed_crypto: bool,
) -> Result<PathBuf, SecretBundleError> {
    evaluate_secret_bundle_crypto_audit_gate(allow_unreviewed_crypto)?;
    let manifest = load_recipients_manifest(repo_root)?;
    if manifest.recipients.is_empty() {
        return Err(SecretBundleError::Protocol(
            "recipients manifest has no recipients".into(),
        ));
    }
    for entry in &manifest.recipients {
        trust_store.require_trusted(repo_scope, entry)?;
    }

    let env_vars = parse_dotenv(dotenv_content)?;
    let sender_seed = require_key_32(store, SECRET_BUNDLE_ED25519_SERVICE, sender_device_id)?;
    let bundle = seal_secret_bundle(
        bundle_name,
        now_secs,
        sender_device_id,
        &sender_seed,
        &manifest.recipients,
        &env_vars,
    );
    for mut v in env_vars.into_values() {
        v.zeroize();
    }
    let bundle = bundle?;

    let out_path = bundle_path(repo_root, bundle_name)?;
    let encoded = serde_json::to_vec_pretty(&bundle)
        .map_err(|e| SecretBundleError::Io(format!("serialize bundle: {e}")))?;
    write_file_atomic(&out_path, &encoded)?;
    Ok(out_path)
}

/// Verifies the sender's Ed25519 signature (against a locally confirmed entry
/// in `.waylode/recipients.json`), unwraps the file key using this device's
/// X25519 private key from the OS keychain, and returns decrypted variables
/// strictly in memory for child-process injection (never writing `.env` to disk).
#[allow(clippy::too_many_arguments)]
pub(crate) fn decrypt_bundle_for_session(
    repo_root: &Path,
    repo_scope: &str,
    bundle_name: &str,
    device_id: &str,
    store: &dyn GenericPasswords,
    trust_store: &LocalRecipientTrustStore,
    allow_unreviewed_crypto: bool,
) -> Result<ResolvedSecretEnv, SecretBundleError> {
    evaluate_secret_bundle_crypto_audit_gate(allow_unreviewed_crypto)?;
    let manifest = load_recipients_manifest(repo_root)?;
    let path = bundle_path(repo_root, bundle_name)?;
    let bytes = read_bounded_regular_file(&path)?;
    let bundle: EncryptedSecretBundle = serde_json::from_slice(&bytes)
        .map_err(|e| SecretBundleError::Io(format!("parse {}: {e}", path.display())))?;

    let sender_entry = manifest.find(&bundle.sender_device_id).ok_or_else(|| {
        SecretBundleError::Protocol(format!(
            "bundle sender '{}' is not listed in {}",
            bundle.sender_device_id, RECIPIENTS_REL_PATH
        ))
    })?;
    trust_store.require_trusted(repo_scope, sender_entry)?;
    let trusted_sender_ed25519_pub = sender_entry.ed25519_pub()?;

    let my_x25519_secret = require_key_32(store, SECRET_BUNDLE_X25519_SERVICE, device_id)?;
    let vars = open_secret_bundle(
        &bundle,
        device_id,
        &my_x25519_secret,
        &trusted_sender_ed25519_pub,
    )?;
    Ok(ResolvedSecretEnv { vars })
}

/// Re-keys `.waylode/secrets/<name>.enc` with a fresh random 32-byte file key
/// for the current locally confirmed recipients in `.waylode/recipients.json`.
///
/// Use after adding or removing a teammate so removed devices can no longer
/// decrypt the bundle and newly added devices receive a wrapped key slot.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rekey_bundle(
    repo_root: &Path,
    repo_scope: &str,
    bundle_name: &str,
    device_id: &str,
    now_secs: i64,
    store: &dyn GenericPasswords,
    trust_store: &LocalRecipientTrustStore,
    allow_unreviewed_crypto: bool,
) -> Result<PathBuf, SecretBundleError> {
    evaluate_secret_bundle_crypto_audit_gate(allow_unreviewed_crypto)?;
    let manifest = load_recipients_manifest(repo_root)?;
    if manifest.recipients.is_empty() {
        return Err(SecretBundleError::Protocol(
            "recipients manifest has no recipients".into(),
        ));
    }
    for entry in &manifest.recipients {
        trust_store.require_trusted(repo_scope, entry)?;
    }

    let path = bundle_path(repo_root, bundle_name)?;
    let bytes = read_bounded_regular_file(&path)?;
    let existing: EncryptedSecretBundle = serde_json::from_slice(&bytes)
        .map_err(|e| SecretBundleError::Io(format!("parse {}: {e}", path.display())))?;

    let existing_sender = manifest.find(&existing.sender_device_id).ok_or_else(|| {
        SecretBundleError::Protocol(format!(
            "existing bundle sender '{}' is not listed in {}",
            existing.sender_device_id, RECIPIENTS_REL_PATH
        ))
    })?;
    trust_store.require_trusted(repo_scope, existing_sender)?;
    let existing_sender_pub = existing_sender.ed25519_pub()?;

    let my_x25519_secret = require_key_32(store, SECRET_BUNDLE_X25519_SERVICE, device_id)?;
    let my_ed25519_seed = require_key_32(store, SECRET_BUNDLE_ED25519_SERVICE, device_id)?;

    let rekeyed = rekey_secret_bundle(
        &existing,
        device_id,
        &my_x25519_secret,
        &existing_sender_pub,
        now_secs,
        device_id,
        &my_ed25519_seed,
        &manifest.recipients,
    )?;

    let encoded = serde_json::to_vec_pretty(&rekeyed)
        .map_err(|e| SecretBundleError::Io(format!("serialize rekeyed bundle: {e}")))?;
    write_file_atomic(&path, &encoded)?;
    Ok(path)
}

/// Re-keys every `.enc` bundle under `.waylode/secrets/` for the current
/// recipients in `.waylode/recipients.json`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rekey_all_bundles(
    repo_root: &Path,
    repo_scope: &str,
    device_id: &str,
    now_secs: i64,
    store: &dyn GenericPasswords,
    trust_store: &LocalRecipientTrustStore,
    allow_unreviewed_crypto: bool,
) -> Result<Vec<PathBuf>, SecretBundleError> {
    evaluate_secret_bundle_crypto_audit_gate(allow_unreviewed_crypto)?;
    let secrets_dir = repo_root.join(SECRETS_DIR_REL_PATH);
    let entries = match std::fs::read_dir(&secrets_dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(SecretBundleError::Io(format!(
                "failed to list {}: {e}",
                secrets_dir.display()
            )))
        }
    };

    let mut names = Vec::new();
    for entry in entries {
        let entry =
            entry.map_err(|e| SecretBundleError::Io(format!("read_dir entry failed: {e}")))?;
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) == Some("enc") {
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                names.push(stem.to_string());
            }
        }
    }
    names.sort();

    let mut updated = Vec::with_capacity(names.len());
    for name in names {
        let p = rekey_bundle(
            repo_root,
            repo_scope,
            &name,
            device_id,
            now_secs,
            store,
            trust_store,
            allow_unreviewed_crypto,
        )?;
        updated.push(p);
    }
    Ok(updated)
}

fn read_bounded_regular_file(path: &Path) -> Result<Vec<u8>, SecretBundleError> {
    use std::io::Read as _;
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| SecretBundleError::Io(format!("failed to stat {}: {e}", path.display())))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(SecretBundleError::Io(format!(
            "refusing symlinked or non-regular file {}",
            path.display()
        )));
    }
    if meta.len() > MAX_BUNDLE_FILE_BYTES {
        return Err(SecretBundleError::Io(format!(
            "file {} exceeds {} byte cap",
            path.display(),
            MAX_BUNDLE_FILE_BYTES
        )));
    }
    let file = std::fs::File::open(path)
        .map_err(|e| SecretBundleError::Io(format!("failed to open {}: {e}", path.display())))?;
    let mut buf = Vec::new();
    file.take(MAX_BUNDLE_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| SecretBundleError::Io(format!("failed to read {}: {e}", path.display())))?;
    if buf.len() as u64 > MAX_BUNDLE_FILE_BYTES {
        return Err(SecretBundleError::Io(format!(
            "file {} exceeds {} byte cap",
            path.display(),
            MAX_BUNDLE_FILE_BYTES
        )));
    }
    Ok(buf)
}

fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), SecretBundleError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            SecretBundleError::Io(format!("failed to create {}: {e}", parent.display()))
        })?;
    }
    let tmp_name = format!(
        ".{}.tmp-{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("bundle"),
        std::process::id()
    );
    let tmp_path = path.with_file_name(tmp_name);
    std::fs::write(&tmp_path, bytes).map_err(|e| {
        SecretBundleError::Io(format!("failed to write {}: {e}", tmp_path.display()))
    })?;
    std::fs::rename(&tmp_path, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        SecretBundleError::Io(format!(
            "failed to rename {} to {}: {e}",
            tmp_path.display(),
            path.display()
        ))
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    // Only the Unix-gated cases below spawn a child.
    #[cfg_attr(not(unix), allow(unused_imports))]
    use crate::procguard::LockedSpawn;
    use crate::secitem::MemGenericPasswords;

    #[test]
    fn bundle_operations_fail_closed_by_default_until_t11_audit_signoff() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemGenericPasswords::default();
        let mut trust = LocalRecipientTrustStore::default();
        let alice = ensure_device_identity(&store, "alice", "Alice", 1_700_000_000).unwrap();
        trust.confirm_recipient("repo", &alice).unwrap();

        let mut manifest = RecipientsManifest::default();
        manifest.upsert(alice).unwrap();
        save_recipients_manifest(dir.path(), &manifest).unwrap();

        // Default: allow_unreviewed_crypto = false -> MUST fail closed with AuditGateActive.
        let err = encrypt_dotenv_bundle(
            dir.path(),
            "repo",
            "env.local",
            "SECRET_TOKEN=top-secret-123\n",
            "alice",
            1_700_000_001,
            &store,
            &trust,
            false,
        )
        .unwrap_err();
        assert!(
            matches!(err, SecretBundleError::AuditGateActive(_)),
            "expected AuditGateActive, got {err:?}"
        );
        assert!(err.to_string().contains("T-11"), "{err}");

        // Decrypt and re-key also fail closed by default.
        let dec_err = decrypt_bundle_for_session(
            dir.path(),
            "repo",
            "env.local",
            "alice",
            &store,
            &trust,
            false,
        )
        .unwrap_err();
        assert!(matches!(dec_err, SecretBundleError::AuditGateActive(_)));

        let rekey_err = rekey_bundle(
            dir.path(),
            "repo",
            "env.local",
            "alice",
            1_700_000_002,
            &store,
            &trust,
            false,
        )
        .unwrap_err();
        assert!(matches!(rekey_err, SecretBundleError::AuditGateActive(_)));
    }

    #[test]
    fn untrusted_recipients_and_swapped_branch_keys_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemGenericPasswords::default();
        let mut trust = LocalRecipientTrustStore::default();

        let alice = ensure_device_identity(&store, "alice", "Alice", 1_700_000_000).unwrap();
        let bob = ensure_device_identity(&store, "bob", "Bob", 1_700_000_000).unwrap();

        let mut manifest = RecipientsManifest::default();
        manifest.upsert(alice.clone()).unwrap();
        manifest.upsert(bob.clone()).unwrap();
        save_recipients_manifest(dir.path(), &manifest).unwrap();

        // Confirm Alice, but NOT Bob -> encryption refuses untrusted Bob.
        trust.confirm_recipient("repo", &alice).unwrap();
        let err = encrypt_dotenv_bundle(
            dir.path(),
            "repo",
            "env.local",
            "DB_PASS=secret\n",
            "alice",
            1_700_000_001,
            &store,
            &trust,
            true,
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                SecretBundleError::UnverifiedRecipient { ref recipient_id, .. } if recipient_id == "bob"
            ),
            "expected UnverifiedRecipient for bob, got {err:?}"
        );

        // Confirm Bob -> succeeds.
        trust.confirm_recipient("repo", &bob).unwrap();
        encrypt_dotenv_bundle(
            dir.path(),
            "repo",
            "env.local",
            "DB_PASS=secret\n",
            "alice",
            1_700_000_001,
            &store,
            &trust,
            true,
        )
        .unwrap();

        // Simulate an untrusted branch swapping Bob's key in .waylode/recipients.json.
        let evil_store = MemGenericPasswords::default();
        let evil_bob =
            ensure_device_identity(&evil_store, "bob", "Evil Bob", 1_700_000_002).unwrap();
        manifest.upsert(evil_bob).unwrap();
        save_recipients_manifest(dir.path(), &manifest).unwrap();

        let swap_err = encrypt_dotenv_bundle(
            dir.path(),
            "repo",
            "env.local",
            "DB_PASS=secret\n",
            "alice",
            1_700_000_003,
            &store,
            &trust,
            true,
        )
        .unwrap_err();
        assert!(
            matches!(
                swap_err,
                SecretBundleError::RecipientKeyChanged { ref recipient_id, .. } if recipient_id == "bob"
            ),
            "expected RecipientKeyChanged for bob, got {swap_err:?}"
        );
    }

    #[test]
    fn full_lifecycle_encrypt_inject_without_disk_dotenv_rekey_and_redact_debug() {
        let dir = tempfile::tempdir().unwrap();
        let alice_store = MemGenericPasswords::default();
        let bob_store = MemGenericPasswords::default();
        let carol_store = MemGenericPasswords::default();

        let alice = ensure_device_identity(&alice_store, "alice", "Alice", 1_700_000_000).unwrap();
        let bob = ensure_device_identity(&bob_store, "bob", "Bob", 1_700_000_000).unwrap();
        let carol = ensure_device_identity(&carol_store, "carol", "Carol", 1_700_000_000).unwrap();

        let mut manifest = RecipientsManifest::default();
        manifest.upsert(alice.clone()).unwrap();
        manifest.upsert(bob.clone()).unwrap();
        manifest.upsert(carol.clone()).unwrap();
        save_recipients_manifest(dir.path(), &manifest).unwrap();

        let mut trust = LocalRecipientTrustStore::default();
        trust.confirm_recipient("repo", &alice).unwrap();
        trust.confirm_recipient("repo", &bob).unwrap();
        trust.confirm_recipient("repo", &carol).unwrap();

        let dotenv = "# team secrets\nexport API_SECRET=\"ultra_secret_999\"\nDB_HOST=db.local\n";
        let enc_path = encrypt_dotenv_bundle(
            dir.path(),
            "repo",
            "env.local",
            dotenv,
            "alice",
            1_700_000_100,
            &alice_store,
            &trust,
            true,
        )
        .unwrap();

        // Ciphertext file on disk must contain zero plaintext secret names or values.
        let on_disk = std::fs::read_to_string(&enc_path).unwrap();
        assert!(!on_disk.contains("API_SECRET"));
        assert!(!on_disk.contains("ultra_secret_999"));
        assert!(!on_disk.contains("DB_HOST"));
        assert!(!on_disk.contains("db.local"));

        // Bob decrypts and injects into child process without writing any .env file.
        let resolved = decrypt_bundle_for_session(
            dir.path(),
            "repo",
            "env.local",
            "bob",
            &bob_store,
            &trust,
            true,
        )
        .unwrap();
        assert_eq!(resolved.get("API_SECRET"), Some("ultra_secret_999"));
        assert_eq!(resolved.get("DB_HOST"), Some("db.local"));

        // Debug output must never leak secret values.
        let debug_str = format!("{resolved:?}");
        assert!(debug_str.contains("API_SECRET"));
        assert!(debug_str.contains("[REDACTED]"));
        assert!(!debug_str.contains("ultra_secret_999"));
        assert!(!debug_str.contains("db.local"));

        // No plaintext .env file was created in the working tree.
        assert!(!dir.path().join(".env").exists());
        assert!(!dir.path().join(".env.local").exists());

        // Inject into a real child process on Unix and confirm it receives the secret.
        #[cfg(unix)]
        {
            let mut cmd = Command::new("/bin/sh");
            cmd.args(["-c", "printf '%s|%s' \"$API_SECRET\" \"$DB_HOST\""]);
            resolved.apply_to_command(&mut cmd);
            let output = cmd.output_locked().unwrap();
            assert!(output.status.success());
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                "ultra_secret_999|db.local"
            );
        }

        // Remove Carol from .waylode/recipients.json and re-key.
        assert!(manifest.remove("carol"));
        save_recipients_manifest(dir.path(), &manifest).unwrap();

        let rekeyed_paths = rekey_all_bundles(
            dir.path(),
            "repo",
            "alice",
            1_700_000_200,
            &alice_store,
            &trust,
            true,
        )
        .unwrap();
        assert_eq!(rekeyed_paths, vec![enc_path]);

        // Carol can no longer decrypt; Bob still can.
        assert!(decrypt_bundle_for_session(
            dir.path(),
            "repo",
            "env.local",
            "carol",
            &carol_store,
            &trust,
            true,
        )
        .is_err());

        let bob_after = decrypt_bundle_for_session(
            dir.path(),
            "repo",
            "env.local",
            "bob",
            &bob_store,
            &trust,
            true,
        )
        .unwrap();
        assert_eq!(bob_after.get("API_SECRET"), Some("ultra_secret_999"));
    }
}
