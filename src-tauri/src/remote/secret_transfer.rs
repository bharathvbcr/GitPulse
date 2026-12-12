//! Zero-knowledge peer-to-peer `.env` secret transfer over `waylode-protocol`
//! `GPTF` v1 Noise `IK` sessions, backed by native OS keychain custody.
//!
//! # Security Invariants
//!
//! 1. **Crypto-Audit Gate (`[T-11]`, Constitution Rule 4):**
//!    [`CRYPTO_AUDIT_APPROVED`] is `false` until external cryptography review
//!    signs off on `[T-11]` in `specs/003-primary-and-labs-editions/tasks.md`.
//!    Every send/receive path fails closed with
//!    [`SecretTransferError::CryptoAuditGateActive`] under the default
//!    [`SecretTransferPolicy`].
//! 2. **Mutual Device Certificate & Enforced Revocation Verification:**
//!    Both sender and receiver `DeviceCertificate`s are verified against the
//!    pinned Account `IdentityKey` with `RevocationPolicy::Enforced` before any
//!    secret payload is encrypted, staged, or surfaced for confirmation.
//! 3. **Zero Relay Plaintext & No Relay Persistence:**
//!    Payloads are split into `<= 32 KiB` chunks (capped at 256 KiB total),
//!    encrypted inside `GPTF` v1 Noise `IK` `ControlPlaneEvent::SecretTransfer`
//!    frames with `ttl_sec = 0` so the relay never buffers encrypted blobs or
//!    sees plaintext.
//! 4. **Explicit Receiver Confirmation & Zeroizing Memory:**
//!    Staged plaintext lives strictly inside `Zeroizing` memory and is never
//!    written to the OS keychain or disk until the receiver explicitly confirms
//!    the sender's verified `DeviceCertificate` and `repo_fingerprint`.
//! 5. **No Secret Leakage:**
//!    Error messages, logs, `Debug` impls, and IPC summary types NEVER contain
//!    secret values. Accepted secrets inject directly from OS keychain into
//!    child process environments without writing plaintext files to disk.

use crate::remote::revocations::RevocationCache;
use crate::remote::tunnel::{
    ControlPlaneEvent, DeviceCertificate, FrameClass, HostNoiseManager, OuterFrame,
    SecretTransferFrame, MAX_SECRET_TRANSFER_BYTES, MAX_SECRET_TRANSFER_CHUNKS,
    MAX_SECRET_TRANSFER_CHUNK_BYTES,
};
use crate::secitem::GenericPasswords;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::Path;
use waylode_protocol::wire::CLOCK_SKEW_SECS;
use zeroize::{Zeroize, Zeroizing};

/// Compile-time crypto-audit gate matching `[T-11]` in
/// `specs/003-primary-and-labs-editions/tasks.md` and rule 4 of
/// `specs/003-primary-and-labs-editions/constitution.md`.
///
/// MUST remain `false` until external cryptography review signs off.
pub const CRYPTO_AUDIT_APPROVED: bool = false;

/// OS keychain service name storing accepted repository `.env` secrets,
/// keyed by the repository's 64-char hex SHA-256 fingerprint.
pub const WORKSPACE_SECRETS_SERVICE: &str = "dev.vbcr.waylode.workspace-secrets";

/// Maximum transfer lifetime in seconds (5 minutes; both peers must be online).
pub const MAX_TRANSFER_TTL_SECS: i64 = 300;

/// Maximum concurrent in-flight transfers buffered per receiver to bound memory.
const MAX_PENDING_TRANSFERS: usize = 8;

/// Policy governing whether `SecretTransfer` frames are accepted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretTransferPolicy {
    /// Explicit override for audit/testing harnesses only. Defaults to `false`,
    /// failing closed while [`CRYPTO_AUDIT_APPROVED`] is `false`.
    #[serde(default)]
    pub allow_unreviewed_crypto: bool,
}

impl SecretTransferPolicy {
    /// Returns `true` only when external audit has signed off or an explicit
    /// non-default override is enabled.
    pub fn is_allowed(&self) -> bool {
        CRYPTO_AUDIT_APPROVED || self.allow_unreviewed_crypto
    }

    /// Fails closed with [`SecretTransferError::CryptoAuditGateActive`] when
    /// the audit gate is active.
    pub fn require_allowed(&self) -> Result<(), SecretTransferError> {
        if self.is_allowed() {
            Ok(())
        } else {
            Err(SecretTransferError::CryptoAuditGateActive)
        }
    }
}

/// Errors returned by peer secret transfer, keychain sealing, and env injection.
///
/// Invariant: NONE of these variants ever embed secret values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretTransferError {
    /// Blocked by `[T-11]` crypto-audit gate (`CRYPTO_AUDIT_APPROVED == false`).
    CryptoAuditGateActive,
    /// Mutual `DeviceCertificate` or `SignedRevocationList` verification failed.
    CertificateVerification(String),
    /// Payload exceeds 256 KiB cap or is empty.
    PayloadSizeInvalid(String),
    /// Malformed metadata, chunk index, base64, SHA-256 digest, or expiry.
    MalformedFrame(String),
    /// Transfer was not found or confirmation parameters did not match.
    ConfirmationMismatch(String),
    /// Invalid `.env` syntax or reserved environment variable name.
    InvalidDotenv(String),
    /// OS keychain operation failed or keychain is locked.
    KeychainError(String),
    /// Underlying Noise `IK` transport error.
    Transport(String),
}

impl std::fmt::Display for SecretTransferError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CryptoAuditGateActive => write!(
                f,
                "crypto_audit_gate_active: SecretTransfer is disabled until external cryptography review signs off on [T-11]"
            ),
            Self::CertificateVerification(msg) => {
                write!(f, "certificate verification failed: {msg}")
            }
            Self::PayloadSizeInvalid(msg) => write!(f, "invalid secret payload size: {msg}"),
            Self::MalformedFrame(msg) => write!(f, "malformed secret transfer frame: {msg}"),
            Self::ConfirmationMismatch(msg) => {
                write!(f, "secret transfer confirmation mismatch: {msg}")
            }
            Self::InvalidDotenv(msg) => write!(f, "invalid dotenv payload: {msg}"),
            Self::KeychainError(msg) => write!(f, "OS keychain error: {msg}"),
            Self::Transport(msg) => write!(f, "Noise IK transport error: {msg}"),
        }
    }
}

impl std::error::Error for SecretTransferError {}

/// One parsed `.env` variable. Its value is wiped from memory on drop and
/// redacted in [`std::fmt::Debug`].
pub struct SecretEnvVar {
    pub name: String,
    pub value: Zeroizing<String>,
}

impl std::fmt::Debug for SecretEnvVar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretEnvVar")
            .field("name", &self.name)
            .field("value", &"<redacted>")
            .finish()
    }
}

/// Safe metadata-only summary of a verified incoming secret transfer awaiting
/// explicit receiver confirmation. Contains ZERO secret bytes and is safe for
/// UI / webview IPC payloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingSecretTransferSummary {
    pub transfer_id: String,
    pub sender_device_id: String,
    pub sender_device_name: String,
    pub repo_fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_label: Option<String>,
    pub filename: String,
    pub total_bytes: u32,
    pub payload_sha256: String,
    pub variable_count: usize,
}

/// Metadata-only confirmation receipt returned after sealing accepted secrets
/// into the local OS keychain. Contains ZERO secret values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedSecretSummary {
    pub transfer_id: String,
    pub sender_device_id: String,
    pub repo_fingerprint: String,
    pub filename: String,
    pub variable_names: Vec<String>,
}

/// Outcome of ingesting one `SecretTransferFrame` chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngestOutcome {
    /// Additional chunks are still required before confirmation.
    AwaitingMoreChunks {
        transfer_id: String,
        received_chunks: usize,
        total_chunks: u16,
    },
    /// All chunks received, verified, and staged in `Zeroizing` memory awaiting
    /// explicit receiver confirmation.
    ReadyForConfirmation(PendingSecretTransferSummary),
}

/// Computes a deterministic 64-char lowercase hex SHA-256 repository fingerprint
/// used to key local OS keychain entries for workspace secrets.
pub fn repo_fingerprint(repo_path: &Path) -> String {
    let canonical = std::fs::canonicalize(repo_path).unwrap_or_else(|_| repo_path.to_path_buf());
    let mut hasher = Sha256::new();
    hasher.update(b"waylode-repo-fingerprint/v1\0");
    hasher.update(canonical.to_string_lossy().as_bytes());
    hex_lower(&hasher.finalize())
}

fn sha256_hex_bytes(bytes: &[u8]) -> String {
    hex_lower(&Sha256::digest(bytes))
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn validate_hex_sha256(s: &str, field: &str) -> Result<(), SecretTransferError> {
    if s.len() != 64 || !s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(SecretTransferError::MalformedFrame(format!(
            "{field} must be a 64-character lowercase hex SHA-256 digest"
        )));
    }
    Ok(())
}

fn validate_filename(name: &str) -> Result<(), SecretTransferError> {
    if name.is_empty()
        || name.len() > 64
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.chars().any(char::is_control)
    {
        return Err(SecretTransferError::MalformedFrame(
            "filename must be a simple basename without path separators or control characters"
                .into(),
        ));
    }
    Ok(())
}

/// Environment variable names that Waylode refuses to inject from transferred
/// `.env` payloads because they alter process loading, shell execution, or
/// Waylode's own control channels.
pub fn is_reserved_env_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    const EXACT: &[&str] = &[
        "PATH",
        "HOME",
        "SHELL",
        "PWD",
        "OLDPWD",
        "USER",
        "LOGNAME",
        "IFS",
        "ENV",
        "BASH_ENV",
        "ZDOTDIR",
        "PS4",
        "PROMPT_COMMAND",
        "CDPATH",
        "TMPDIR",
        "CLAUDECODE",
        "CLAUDE_CODE_ENTRYPOINT",
        "DEVCOUNCIL_ROOT",
    ];
    EXACT.contains(&upper.as_str())
        || [
            "LD_",
            "DYLD_",
            "GITPULSE_",
            "WAYLODE_",
            "GIT_",
            "BASH_FUNC_",
        ]
        .iter()
        .any(|prefix| upper.starts_with(prefix))
}

fn valid_env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && name.len() <= 128
}

fn parse_dotenv_value(raw: &str) -> Result<Zeroizing<String>, &'static str> {
    let val = parse_dotenv_value_inner(raw)?;
    if val.contains('\0') {
        return Err("value must not contain NUL bytes");
    }
    Ok(val)
}

fn parse_dotenv_value_inner(raw: &str) -> Result<Zeroizing<String>, &'static str> {
    if let Some(rest) = raw.strip_prefix('\'') {
        let end = rest.find('\'').ok_or("unterminated single-quoted value")?;
        let trailing = rest[end + 1..].trim();
        if !trailing.is_empty() && !trailing.starts_with('#') {
            return Err("unexpected trailing characters after closing quote");
        }
        return Ok(Zeroizing::new(rest[..end].to_string()));
    }
    if let Some(rest) = raw.strip_prefix('"') {
        let mut out = Zeroizing::new(String::new());
        let mut chars = rest.chars();
        let mut closed = false;
        while let Some(ch) = chars.next() {
            match ch {
                '"' => {
                    closed = true;
                    break;
                }
                '\\' => match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    _ => return Err("unsupported escape sequence in double-quoted value"),
                },
                other => out.push(other),
            }
        }
        if !closed {
            return Err("unterminated double-quoted value");
        }
        let trailing = chars.as_str().trim();
        if !trailing.is_empty() && !trailing.starts_with('#') {
            return Err("unexpected trailing characters after closing quote");
        }
        return Ok(out);
    }
    // Unquoted value: strip inline comment preceded by whitespace.
    let value = match raw.find(" #") {
        Some(idx) => raw[..idx].trim_end(),
        None => raw.trim_end(),
    };
    Ok(Zeroizing::new(value.to_string()))
}

/// Parses a `.env` payload strictly into [`SecretEnvVar`]s.
///
/// Error messages name only line numbers or variable names — never values.
pub fn parse_dotenv(payload: &[u8]) -> Result<Vec<SecretEnvVar>, SecretTransferError> {
    if payload.is_empty() {
        return Err(SecretTransferError::PayloadSizeInvalid(
            "secret payload must not be empty".into(),
        ));
    }
    if payload.len() > MAX_SECRET_TRANSFER_BYTES {
        return Err(SecretTransferError::PayloadSizeInvalid(format!(
            "secret payload {} bytes exceeds {} byte cap",
            payload.len(),
            MAX_SECRET_TRANSFER_BYTES
        )));
    }
    let text = std::str::from_utf8(payload)
        .map_err(|_| SecretTransferError::InvalidDotenv("payload must be valid UTF-8".into()))?;

    let mut entries: Vec<SecretEnvVar> = Vec::new();
    for (idx, raw_line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").map_or(line, str::trim_start);
        let Some((name_raw, rest)) = line.split_once('=') else {
            return Err(SecretTransferError::InvalidDotenv(format!(
                "line {line_no}: expected KEY=value"
            )));
        };
        let name = name_raw.trim();
        if !valid_env_name(name) {
            return Err(SecretTransferError::InvalidDotenv(format!(
                "line {line_no}: invalid environment variable name"
            )));
        }
        if is_reserved_env_name(name) {
            return Err(SecretTransferError::InvalidDotenv(format!(
                "line {line_no}: reserved environment variable '{name}' is forbidden"
            )));
        }
        let value = parse_dotenv_value(rest.trim_start())
            .map_err(|why| SecretTransferError::InvalidDotenv(format!("line {line_no}: {why}")))?;
        let entry = SecretEnvVar {
            name: name.to_string(),
            value,
        };
        if let Some(existing) = entries.iter_mut().find(|e| e.name == entry.name) {
            *existing = entry;
        } else {
            entries.push(entry);
        }
    }
    Ok(entries)
}

/// Validates and stores a `.env` payload directly in the local OS keychain
/// keyed by `repo_fingerprint`. Returns only the variable count.
pub fn store_workspace_secrets(
    store: &dyn GenericPasswords,
    repo_fingerprint: &str,
    payload: &[u8],
) -> Result<usize, SecretTransferError> {
    validate_hex_sha256(repo_fingerprint, "repo_fingerprint")?;
    let parsed = parse_dotenv(payload)?;
    let count = parsed.len();
    // Atomic upsert so an existing workspace secret is preserved if the write fails.
    store
        .upsert(WORKSPACE_SECRETS_SERVICE, repo_fingerprint, payload)
        .map_err(SecretTransferError::KeychainError)?;
    Ok(count)
}

/// Loads and parses workspace secrets for `repo_fingerprint` from the local OS
/// keychain into `Zeroizing` memory.
pub fn load_workspace_secrets(
    store: &dyn GenericPasswords,
    repo_fingerprint: &str,
) -> Result<Vec<SecretEnvVar>, SecretTransferError> {
    validate_hex_sha256(repo_fingerprint, "repo_fingerprint")?;
    let Some(raw) = store
        .read(WORKSPACE_SECRETS_SERVICE, repo_fingerprint)
        .map_err(SecretTransferError::KeychainError)?
    else {
        return Ok(Vec::new());
    };
    let raw = Zeroizing::new(raw);
    parse_dotenv(&raw)
}

/// Injects accepted workspace secrets from the local OS keychain directly into
/// a child process environment map without writing any plaintext file to disk.
///
/// Returns ONLY the injected variable names (never values).
pub fn inject_workspace_secrets_into_env(
    store: &dyn GenericPasswords,
    repo_fingerprint: &str,
    env: &mut HashMap<String, String>,
) -> Result<Vec<String>, SecretTransferError> {
    let vars = load_workspace_secrets(store, repo_fingerprint)?;
    let mut injected_names = Vec::with_capacity(vars.len());
    for var in vars {
        env.insert(var.name.clone(), (*var.value).clone());
        injected_names.push(var.name);
    }
    Ok(injected_names)
}

/// Removes stored workspace secrets for `repo_fingerprint` from the OS keychain.
pub fn delete_workspace_secrets(
    store: &dyn GenericPasswords,
    repo_fingerprint: &str,
) -> Result<(), SecretTransferError> {
    validate_hex_sha256(repo_fingerprint, "repo_fingerprint")?;
    store
        .delete(WORKSPACE_SECRETS_SERVICE, repo_fingerprint)
        .map_err(SecretTransferError::KeychainError)
}

/// Parameters for initiating a peer-to-peer secret transfer over Noise `IK`.
pub struct SecretTransferSendParams<'a> {
    pub transfer_id: &'a str,
    pub repo_fingerprint: &'a str,
    pub repo_label: Option<&'a str>,
    pub filename: &'a str,
    pub payload: &'a Zeroizing<Vec<u8>>,
    pub now_secs: i64,
    pub ttl_secs: i64,
}

/// Builds and encrypts `GPTF` v1 Noise `IK` [`OuterFrame`]s (`ttl_sec == 0`,
/// never buffered by the relay) for a `.env` secret transfer to a verified peer.
///
/// Enforces:
/// - `[T-11]` crypto-audit gate (`policy.require_allowed()`)
/// - Mutual `DeviceCertificate` + `SignedRevocationList` verification with
///   `RevocationPolicy::Enforced` for BOTH `sender_cert` and `receiver_cert`
/// - `<= 256 KiB` size cap and valid `.env` syntax
/// - Zero relay-readable plaintext (all chunks encrypted inside Noise `IK`)
#[allow(clippy::too_many_arguments)]
pub fn prepare_secret_transfer_frames(
    policy: &SecretTransferPolicy,
    noise_mgr: &mut HostNoiseManager,
    sender_cert: &DeviceCertificate,
    receiver_cert: &DeviceCertificate,
    revocations: &RevocationCache,
    params: &SecretTransferSendParams<'_>,
) -> Result<Vec<OuterFrame>, SecretTransferError> {
    policy.require_allowed()?;

    // Mutual DeviceCertificate + SignedRevocationList verification (RevocationPolicy::Enforced).
    revocations
        .verify_device_certificate(sender_cert, params.now_secs)
        .map_err(|e| SecretTransferError::CertificateVerification(format!("sender cert: {e}")))?;
    revocations
        .verify_device_certificate(receiver_cert, params.now_secs)
        .map_err(|e| SecretTransferError::CertificateVerification(format!("receiver cert: {e}")))?;

    if params.transfer_id.trim().is_empty() || params.transfer_id.len() > 128 {
        return Err(SecretTransferError::MalformedFrame(
            "transfer_id must be 1..=128 non-empty bytes".into(),
        ));
    }
    validate_hex_sha256(params.repo_fingerprint, "repo_fingerprint")?;
    validate_filename(params.filename)?;
    if params.ttl_secs <= 0 || params.ttl_secs > MAX_TRANSFER_TTL_SECS {
        return Err(SecretTransferError::MalformedFrame(format!(
            "ttl_secs must be in 1..={MAX_TRANSFER_TTL_SECS}"
        )));
    }

    // Validate size cap (<= 256 KiB) and dotenv safety before sending.
    let _ = parse_dotenv(params.payload)?;

    let total_bytes = u32::try_from(params.payload.len())
        .map_err(|_| SecretTransferError::PayloadSizeInvalid("payload length overflow".into()))?;
    let payload_sha256 = sha256_hex_bytes(params.payload);
    let chunks: Vec<&[u8]> = params
        .payload
        .chunks(MAX_SECRET_TRANSFER_CHUNK_BYTES)
        .collect();
    let total_chunks = u16::try_from(chunks.len())
        .map_err(|_| SecretTransferError::PayloadSizeInvalid("chunk count overflow".into()))?;
    if total_chunks == 0 || total_chunks > MAX_SECRET_TRANSFER_CHUNKS {
        return Err(SecretTransferError::PayloadSizeInvalid(format!(
            "chunk count {total_chunks} exceeds max {MAX_SECRET_TRANSFER_CHUNKS}"
        )));
    }

    let expires_at = params.now_secs.saturating_add(params.ttl_secs);
    let mut frames = Vec::with_capacity(chunks.len());
    for (idx, chunk) in chunks.iter().enumerate() {
        let transfer = SecretTransferFrame {
            transfer_id: params.transfer_id.to_string(),
            sender_device_id: sender_cert.device_id.clone(),
            repo_fingerprint: params.repo_fingerprint.to_string(),
            repo_label: params.repo_label.map(str::to_string),
            filename: params.filename.to_string(),
            payload_sha256: payload_sha256.clone(),
            total_bytes,
            chunk_index: idx as u16,
            total_chunks,
            chunk_b64: base64::engine::general_purpose::STANDARD.encode(chunk),
            issued_at: params.now_secs,
            expires_at,
        };
        let event = ControlPlaneEvent::SecretTransfer { transfer };
        // ttl_sec = 0 guarantees the relay never persists/buffers encrypted secret blobs.
        let outer = noise_mgr
            .send_event_to_peer(&receiver_cert.device_id, FrameClass::Control, 0, &event)
            .map_err(|e| SecretTransferError::Transport(e.to_string()))?;
        frames.push(outer);
    }
    Ok(frames)
}

struct InFlightTransfer {
    sender_device_id: String,
    sender_device_name: String,
    repo_fingerprint: String,
    repo_label: Option<String>,
    filename: String,
    payload_sha256: String,
    total_bytes: u32,
    total_chunks: u16,
    expires_at: i64,
    chunks: Vec<Option<Zeroizing<Vec<u8>>>>,
}

struct StagedTransfer {
    summary: PendingSecretTransferSummary,
    expires_at: i64,
    payload: Zeroizing<Vec<u8>>,
}

/// Receiver-side state machine for peer-to-peer `.env` secret transfers.
///
/// Verifies the crypto-audit gate and mutual `DeviceCertificate` +
/// `SignedRevocationList` (`RevocationPolicy::Enforced`) BEFORE staging any
/// bytes, keeps all plaintext inside `Zeroizing` memory, and requires explicit
/// receiver confirmation before sealing into the local OS keychain.
pub struct SecretTransferReceiver {
    policy: SecretTransferPolicy,
    in_flight: HashMap<String, InFlightTransfer>,
    staged: HashMap<String, StagedTransfer>,
}

impl SecretTransferReceiver {
    /// Creates a receiver with the default fail-closed [`SecretTransferPolicy`].
    pub fn new() -> Self {
        Self::with_policy(SecretTransferPolicy::default())
    }

    pub fn with_policy(policy: SecretTransferPolicy) -> Self {
        Self {
            policy,
            in_flight: HashMap::new(),
            staged: HashMap::new(),
        }
    }

    /// Lists metadata-only summaries of verified transfers awaiting explicit
    /// receiver confirmation (zero secret bytes).
    pub fn pending_summaries(&self) -> Vec<PendingSecretTransferSummary> {
        self.staged.values().map(|s| s.summary.clone()).collect()
    }

    /// Ingests one decrypted [`SecretTransferFrame`] received from `from_device`.
    ///
    /// Rejects transfers when:
    /// - `[T-11]` crypto-audit gate is active
    /// - Either `receiver_cert` or `sender_cert` is revoked, expired, or unverified
    ///   under `RevocationPolicy::Enforced`
    /// - `from_device != sender_cert.device_id != frame.sender_device_id`
    /// - Size cap (`256 KiB`), expiry, chunk bounds, or SHA-256 digest fails
    pub fn ingest_frame(
        &mut self,
        from_device: &str,
        frame: &SecretTransferFrame,
        receiver_cert: &DeviceCertificate,
        sender_cert: &DeviceCertificate,
        revocations: &RevocationCache,
        now_secs: i64,
    ) -> Result<IngestOutcome, SecretTransferError> {
        self.policy.require_allowed()?;

        // Mutual DeviceCertificate + SignedRevocationList verification (RevocationPolicy::Enforced).
        revocations
            .verify_device_certificate(receiver_cert, now_secs)
            .map_err(|e| {
                SecretTransferError::CertificateVerification(format!("receiver cert: {e}"))
            })?;
        revocations
            .verify_device_certificate(sender_cert, now_secs)
            .map_err(|e| {
                SecretTransferError::CertificateVerification(format!("sender cert: {e}"))
            })?;

        if from_device != sender_cert.device_id || frame.sender_device_id != sender_cert.device_id {
            return Err(SecretTransferError::CertificateVerification(
                "sender device_id does not match verified DeviceCertificate".into(),
            ));
        }

        if frame.transfer_id.trim().is_empty() || frame.transfer_id.len() > 128 {
            return Err(SecretTransferError::MalformedFrame(
                "invalid transfer_id".into(),
            ));
        }
        validate_hex_sha256(&frame.repo_fingerprint, "repo_fingerprint")?;
        validate_hex_sha256(&frame.payload_sha256, "payload_sha256")?;
        validate_filename(&frame.filename)?;

        if frame.expires_at <= frame.issued_at || now_secs >= frame.expires_at {
            return Err(SecretTransferError::MalformedFrame(
                "secret transfer expired".into(),
            ));
        }
        if frame.issued_at > now_secs.saturating_add(CLOCK_SKEW_SECS) {
            return Err(SecretTransferError::MalformedFrame(
                "secret transfer issued_at is in the future".into(),
            ));
        }

        let total_bytes = frame.total_bytes as usize;
        if total_bytes == 0 || total_bytes > MAX_SECRET_TRANSFER_BYTES {
            return Err(SecretTransferError::PayloadSizeInvalid(format!(
                "total_bytes {total_bytes} outside 1..={MAX_SECRET_TRANSFER_BYTES}"
            )));
        }
        if frame.total_chunks == 0
            || frame.total_chunks > MAX_SECRET_TRANSFER_CHUNKS
            || frame.chunk_index >= frame.total_chunks
        {
            return Err(SecretTransferError::MalformedFrame(format!(
                "invalid chunk index {}/{}",
                frame.chunk_index, frame.total_chunks
            )));
        }

        let chunk_bytes = Zeroizing::new(
            base64::engine::general_purpose::STANDARD
                .decode(frame.chunk_b64.trim())
                .map_err(|_| {
                    SecretTransferError::MalformedFrame("invalid chunk_b64 encoding".into())
                })?,
        );
        if chunk_bytes.len() > MAX_SECRET_TRANSFER_CHUNK_BYTES {
            return Err(SecretTransferError::PayloadSizeInvalid(format!(
                "chunk size {} exceeds {} byte cap",
                chunk_bytes.len(),
                MAX_SECRET_TRANSFER_CHUNK_BYTES
            )));
        }

        // Purge expired in-flight and staged transfers before inserting.
        self.in_flight.retain(|_, v| v.expires_at > now_secs);
        self.staged.retain(|_, v| v.expires_at > now_secs);

        // Bind consent to an immutable staged transfer: reject overwriting an
        // already-staged transfer_id while awaiting user confirmation.
        if self.staged.contains_key(&frame.transfer_id) {
            return Err(SecretTransferError::MalformedFrame(
                "transfer_id is already staged awaiting confirmation".into(),
            ));
        }

        if !self.in_flight.contains_key(&frame.transfer_id) {
            if self.in_flight.len() >= MAX_PENDING_TRANSFERS {
                return Err(SecretTransferError::MalformedFrame(
                    "too many concurrent pending secret transfers".into(),
                ));
            }
            self.in_flight.insert(
                frame.transfer_id.clone(),
                InFlightTransfer {
                    sender_device_id: sender_cert.device_id.clone(),
                    sender_device_name: sender_cert.name.clone(),
                    repo_fingerprint: frame.repo_fingerprint.clone(),
                    repo_label: frame.repo_label.clone(),
                    filename: frame.filename.clone(),
                    payload_sha256: frame.payload_sha256.clone(),
                    total_bytes: frame.total_bytes,
                    total_chunks: frame.total_chunks,
                    expires_at: frame.expires_at,
                    chunks: vec![None; usize::from(frame.total_chunks)],
                },
            );
        }

        let entry = self
            .in_flight
            .get_mut(&frame.transfer_id)
            .ok_or_else(|| SecretTransferError::MalformedFrame("missing in-flight state".into()))?;

        // Ensure all chunks of the same transfer agree on immutable metadata.
        if entry.sender_device_id != frame.sender_device_id
            || entry.repo_fingerprint != frame.repo_fingerprint
            || entry.filename != frame.filename
            || entry.payload_sha256 != frame.payload_sha256
            || entry.total_bytes != frame.total_bytes
            || entry.total_chunks != frame.total_chunks
        {
            return Err(SecretTransferError::MalformedFrame(
                "chunk metadata mismatch within transfer".into(),
            ));
        }

        entry.chunks[usize::from(frame.chunk_index)] = Some(chunk_bytes);
        let received = entry.chunks.iter().filter(|c| c.is_some()).count();
        if received < usize::from(entry.total_chunks) {
            return Ok(IngestOutcome::AwaitingMoreChunks {
                transfer_id: frame.transfer_id.clone(),
                received_chunks: received,
                total_chunks: entry.total_chunks,
            });
        }

        // All chunks received: assemble in Zeroizing memory and verify length + SHA-256 + dotenv.
        let completed = self.in_flight.remove(&frame.transfer_id).ok_or_else(|| {
            SecretTransferError::MalformedFrame("completed transfer missing".into())
        })?;
        let mut assembled = Zeroizing::new(Vec::with_capacity(completed.total_bytes as usize));
        for part in completed.chunks {
            let part = part.ok_or_else(|| {
                SecretTransferError::MalformedFrame("missing chunk during assembly".into())
            })?;
            if assembled.len().saturating_add(part.len()) > MAX_SECRET_TRANSFER_BYTES {
                return Err(SecretTransferError::PayloadSizeInvalid(
                    "assembled secret payload exceeds 256 KiB cap".into(),
                ));
            }
            assembled.extend_from_slice(&part);
        }
        if assembled.len() != completed.total_bytes as usize {
            return Err(SecretTransferError::MalformedFrame(format!(
                "assembled byte length {} != declared {}",
                assembled.len(),
                completed.total_bytes
            )));
        }
        let actual_sha256 = sha256_hex_bytes(&assembled);
        if actual_sha256 != completed.payload_sha256 {
            return Err(SecretTransferError::MalformedFrame(
                "assembled payload SHA-256 does not match declared digest".into(),
            ));
        }
        let parsed = parse_dotenv(&assembled)?;
        let summary = PendingSecretTransferSummary {
            transfer_id: frame.transfer_id.clone(),
            sender_device_id: completed.sender_device_id,
            sender_device_name: completed.sender_device_name,
            repo_fingerprint: completed.repo_fingerprint,
            repo_label: completed.repo_label,
            filename: completed.filename,
            total_bytes: completed.total_bytes,
            payload_sha256: completed.payload_sha256,
            variable_count: parsed.len(),
        };
        self.staged.insert(
            frame.transfer_id.clone(),
            StagedTransfer {
                summary: summary.clone(),
                expires_at: completed.expires_at,
                payload: assembled,
            },
        );
        Ok(IngestOutcome::ReadyForConfirmation(summary))
    }

    /// Explicitly confirms a staged transfer after the receiver verifies the
    /// sender's `DeviceCertificate`, `repo_fingerprint`, and `payload_sha256`,
    /// re-checking transfer expiry and enforced revocation status immediately
    /// before sealing the secret directly into the local OS keychain.
    ///
    /// If the OS keychain write fails (e.g. locked), the staged transfer is
    /// retained so the receiver can retry once unlocked.
    #[allow(clippy::too_many_arguments)]
    pub fn confirm_and_seal(
        &mut self,
        transfer_id: &str,
        expected_sender_device_id: &str,
        expected_repo_fingerprint: &str,
        expected_payload_sha256: &str,
        receiver_cert: &DeviceCertificate,
        sender_cert: &DeviceCertificate,
        revocations: &RevocationCache,
        now_secs: i64,
        keychain: &dyn GenericPasswords,
    ) -> Result<SealedSecretSummary, SecretTransferError> {
        self.policy.require_allowed()?;
        let Some(staged) = self.staged.get(transfer_id) else {
            return Err(SecretTransferError::ConfirmationMismatch(format!(
                "no staged secret transfer '{transfer_id}'"
            )));
        };
        if now_secs >= staged.expires_at {
            let _ = self.staged.remove(transfer_id);
            return Err(SecretTransferError::MalformedFrame(
                "staged secret transfer expired before confirmation".into(),
            ));
        }
        // Re-verify mutual DeviceCertificates + SignedRevocationList right before sealing.
        if let Err(e) = revocations.verify_device_certificate(receiver_cert, now_secs) {
            let _ = self.staged.remove(transfer_id);
            return Err(SecretTransferError::CertificateVerification(format!(
                "receiver cert: {e}"
            )));
        }
        if let Err(e) = revocations.verify_device_certificate(sender_cert, now_secs) {
            let _ = self.staged.remove(transfer_id);
            return Err(SecretTransferError::CertificateVerification(format!(
                "sender cert: {e}"
            )));
        }
        if staged.summary.sender_device_id != expected_sender_device_id
            || sender_cert.device_id != expected_sender_device_id
            || staged.summary.repo_fingerprint != expected_repo_fingerprint
            || staged.summary.payload_sha256 != expected_payload_sha256
        {
            return Err(SecretTransferError::ConfirmationMismatch(
                "confirmed sender_device_id, repo_fingerprint, or payload_sha256 did not match staged transfer"
                    .into(),
            ));
        }
        let vars = parse_dotenv(&staged.payload)?;
        let variable_names: Vec<String> = vars.iter().map(|v| v.name.clone()).collect();
        // Persist BEFORE removing from `self.staged` so keychain errors remain retryable.
        store_workspace_secrets(keychain, &staged.summary.repo_fingerprint, &staged.payload)?;
        let sealed = self.staged.remove(transfer_id).ok_or_else(|| {
            SecretTransferError::ConfirmationMismatch(format!(
                "no staged secret transfer '{transfer_id}'"
            ))
        })?;
        Ok(SealedSecretSummary {
            transfer_id: sealed.summary.transfer_id,
            sender_device_id: sealed.summary.sender_device_id,
            repo_fingerprint: sealed.summary.repo_fingerprint,
            filename: sealed.summary.filename,
            variable_names,
        })
    }

    /// Explicitly rejects a staged or in-flight transfer, immediately wiping
    /// any buffered secret bytes from memory.
    pub fn reject(&mut self, transfer_id: &str) -> bool {
        let removed_staged = self.staged.remove(transfer_id).is_some();
        let removed_inflight = self.in_flight.remove(transfer_id).is_some();
        removed_staged || removed_inflight
    }
}

impl Default for SecretTransferReceiver {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for SecretTransferReceiver {
    fn drop(&mut self) {
        for (_, mut staged) in self.staged.drain() {
            staged.payload.zeroize();
        }
        for (_, mut inflight) in self.in_flight.drain() {
            for chunk in inflight.chunks.iter_mut().flatten() {
                chunk.zeroize();
            }
        }
    }
}
