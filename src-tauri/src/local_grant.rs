//! Unified local Ed25519 capability grant authority, OS Keychain / Secret Service
//! key storage, verifying-key distribution, revocation store, and security audit logging.
//!
//! Security invariants:
//! - The Ed25519 private signing seed lives ONLY in tamper-resistant OS Keychain
//!   (macOS) or Freedesktop Secret Service (Linux) and in the issuing authority's
//!   zeroized memory — never in an agent-writable file.
//! - Child daemons (`waylode-ptyd`, `waylode-mcp`) receive ONLY the 32-byte Ed25519
//!   public verifying key via [`LOCAL_GRANT_PUBKEY_ENV`] at startup.
//! - Every denial is logged to `target: "security_audit"` with `grant_id`,
//!   `caller_id`, `control_plane`, and structured error code.

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use waylode_protocol::crypto::{
    ed25519_public_from_secret, sign_local_capability_grant, verify_local_capability_grant,
    LocalGrantRevocationSet,
};
use waylode_protocol::error::ProtocolError;
use waylode_protocol::wire::{
    LocalCapabilityGrant, LocalGrantRole, DEFAULT_LOCAL_GRANT_TTL_SECS, MAX_LOCAL_GRANT_TTL_SECS,
};
use zeroize::Zeroizing;

/// OS Keychain / Secret Service service name for the local grant-issuing Ed25519 seed.
pub const LOCAL_GRANT_KEYCHAIN_SERVICE: &str = "dev.vbcr.waylode.local-grant-signing-key";

/// OS Keychain / Secret Service account name for the local grant-issuing Ed25519 seed.
pub const LOCAL_GRANT_KEYCHAIN_ACCOUNT: &str = "ed25519-seed-v1";

/// Environment variable distributing ONLY the base64-encoded 32-byte Ed25519 public
/// verifying key to `waylode-ptyd` and `waylode-mcp` at startup.
pub const LOCAL_GRANT_PUBKEY_ENV: &str = "WAYLODE_LOCAL_GRANT_PUBKEY";

/// Environment variable carrying a signed [`LocalCapabilityGrant`] (JSON or base64 JSON)
/// for a scoped `waylode-mcp`, `waylode-ptyd`, or `waylode-hook` process.
pub const LOCAL_GRANT_ENV: &str = "WAYLODE_LOCAL_GRANT";

/// Strict migration flag: when truthy (`1`/`true`/`yes`), missing grants fail closed
/// with an explicit client upgrade message rather than silently bypassing verification.
pub const LOCAL_GRANT_STRICT_ENV: &str = "WAYLODE_LOCAL_GRANT_STRICT";

const KEYCHAIN_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_KEYCHAIN_OUTPUT_BYTES: usize = 8 * 1024;

/// Structured authorization error returned by `waylode-ptyd`, `waylode-mcp`, and desktop IPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantAuthError {
    /// Machine-readable authorization error code (e.g. `"grant_missing"`, `"grant_expired"`,
    /// `"grant_revoked"`, `"grant_bad_signature"`, `"grant_scope_denied"`, `"grant_role_denied"`,
    /// `"repo_untrusted"`).
    pub code: String,
    /// Control plane that rejected the request (`"waylode-ptyd"`, `"waylode-mcp"`, `"desktop-ipc"`).
    pub control_plane: String,
    /// Grant identifier if a grant was presented (for security audit correlation).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_id: Option<String>,
    /// Human-readable reason and upgrade/remediation guidance.
    pub message: String,
}

impl GrantAuthError {
    /// Constructs a new structured authorization error and records it in `security_audit`.
    pub fn denied(
        control_plane: impl Into<String>,
        code: impl Into<String>,
        grant_id: Option<&str>,
        caller_id: Option<&str>,
        message: impl Into<String>,
    ) -> Self {
        let err = Self {
            code: code.into(),
            control_plane: control_plane.into(),
            grant_id: grant_id.map(str::to_string),
            message: message.into(),
        };
        log::warn!(
            target: "security_audit",
            "local_capability_grant denied: control_plane={} code={} grant_id={} caller_id={} reason={}",
            err.control_plane,
            err.code,
            err.grant_id.as_deref().unwrap_or("<none>"),
            caller_id.unwrap_or("<none>"),
            err.message,
        );
        err
    }

    /// Serializes this error as structured JSON for JSON-RPC `error.data` or IPC logs.
    pub fn to_json_value(&self) -> Value {
        json!({
            "code": self.code,
            "control_plane": self.control_plane,
            "grant_id": self.grant_id,
            "message": self.message,
        })
    }

    /// Formats a wire-safe single-line error message including the structured error code.
    pub fn to_wire_message(&self) -> String {
        match &self.grant_id {
            Some(gid) => format!(
                "authorization_error[{}] (grant={gid}): {}",
                self.code, self.message
            ),
            None => format!("authorization_error[{}]: {}", self.code, self.message),
        }
    }
}

impl std::fmt::Display for GrantAuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_wire_message())
    }
}

impl std::error::Error for GrantAuthError {}

/// Current Unix epoch seconds.
pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Encodes a 32-byte Ed25519 verifying public key as standard base64.
pub fn encode_verifying_key_b64(pubkey: &[u8; 32]) -> String {
    STANDARD.encode(pubkey)
}

/// Decodes a standard base64 32-byte Ed25519 verifying public key.
pub fn decode_verifying_key_b64(raw: &str) -> Result<[u8; 32], String> {
    let bytes = STANDARD
        .decode(raw.trim())
        .map_err(|_| "invalid base64 for local grant verifying key".to_string())?;
    bytes
        .try_into()
        .map_err(|_| "local grant verifying key must be exactly 32 bytes".to_string())
}

/// Parses a [`LocalCapabilityGrant`] from either raw JSON or base64-encoded JSON.
pub fn parse_grant_str(raw: &str) -> Result<LocalCapabilityGrant, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty local capability grant".to_string());
    }
    if trimmed.starts_with('{') {
        serde_json::from_str::<LocalCapabilityGrant>(trimmed)
            .map_err(|e| format!("malformed local capability grant JSON: {e}"))
    } else {
        let decoded = STANDARD.decode(trimmed).map_err(|_| {
            "local capability grant must be JSON or standard base64 JSON".to_string()
        })?;
        serde_json::from_slice::<LocalCapabilityGrant>(&decoded)
            .map_err(|e| format!("malformed base64 local capability grant JSON: {e}"))
    }
}

/// Encodes a signed [`LocalCapabilityGrant`] as compact JSON suitable for [`LOCAL_GRANT_ENV`].
pub fn encode_grant_json(grant: &LocalCapabilityGrant) -> Result<String, String> {
    serde_json::to_string(grant)
        .map_err(|e| format!("failed to encode local capability grant: {e}"))
}

/// Reads [`LOCAL_GRANT_ENV`] from the environment, if set.
pub fn grant_from_env() -> Result<Option<LocalCapabilityGrant>, String> {
    match std::env::var(LOCAL_GRANT_ENV) {
        Ok(raw) if !raw.trim().is_empty() => parse_grant_str(&raw).map(Some),
        _ => Ok(None),
    }
}

/// Returns `true` when [`LOCAL_GRANT_STRICT_ENV`] is explicitly set to a truthy value.
pub fn strict_migration_enabled() -> bool {
    std::env::var(LOCAL_GRANT_STRICT_ENV)
        .ok()
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

/// Public-key-only verifier distributed to `waylode-ptyd`, `waylode-mcp`, and desktop IPC.
///
/// Holds NO private key material. Enforces Ed25519 signature verification, short TTL bounds,
/// expiration, and immediate in-memory revocation.
#[derive(Debug)]
pub struct LocalGrantVerifier {
    verifying_key: [u8; 32],
    revoked: Mutex<LocalGrantRevocationSet>,
}

impl LocalGrantVerifier {
    /// Creates a verifier from a 32-byte Ed25519 public verifying key.
    pub fn new(verifying_key: [u8; 32]) -> Self {
        Self {
            verifying_key,
            revoked: Mutex::new(LocalGrantRevocationSet::new()),
        }
    }

    /// Loads a verifier from [`LOCAL_GRANT_PUBKEY_ENV`] if configured.
    pub fn from_env() -> Result<Option<Arc<Self>>, String> {
        match std::env::var(LOCAL_GRANT_PUBKEY_ENV) {
            Ok(raw) if !raw.trim().is_empty() => {
                let pubkey = decode_verifying_key_b64(&raw)?;
                Ok(Some(Arc::new(Self::new(pubkey))))
            }
            _ => Ok(None),
        }
    }

    /// Returns the 32-byte Ed25519 public verifying key.
    pub fn verifying_key(&self) -> [u8; 32] {
        self.verifying_key
    }

    /// Returns the base64-encoded Ed25519 public verifying key.
    pub fn verifying_key_b64(&self) -> String {
        encode_verifying_key_b64(&self.verifying_key)
    }

    /// Immediately revokes `grant_id` so the next request using it fails within one request cycle.
    pub fn revoke(&self, grant_id: &str, expires_at: i64) {
        let mut guard = self.revoked.lock().unwrap_or_else(PoisonError::into_inner);
        guard.revoke(grant_id, expires_at);
        guard.prune_expired(now_unix_secs());
        log::info!(
            target: "security_audit",
            "local_capability_grant revoked: grant_id={grant_id} expires_at={expires_at}"
        );
    }

    /// Returns `true` if `grant_id` is currently revoked.
    pub fn is_revoked(&self, grant_id: &str) -> bool {
        self.revoked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_revoked(grant_id)
    }

    /// Verifies an optional incoming grant at the current wall-clock time.
    pub fn verify_for(
        &self,
        control_plane: &str,
        grant: Option<&LocalCapabilityGrant>,
    ) -> Result<LocalCapabilityGrant, GrantAuthError> {
        self.verify_at(control_plane, grant, now_unix_secs())
    }

    /// Verifies an optional incoming grant at an explicit Unix epoch timestamp (`now_secs`).
    pub fn verify_at(
        &self,
        control_plane: &str,
        grant: Option<&LocalCapabilityGrant>,
        now_secs: i64,
    ) -> Result<LocalCapabilityGrant, GrantAuthError> {
        let Some(grant) = grant else {
            return Err(GrantAuthError::denied(
                control_plane,
                "grant_missing",
                None,
                None,
                "missing signed LocalCapabilityGrant; upgrade client/hook binary to supply a signed capability grant",
            ));
        };
        let guard = self.revoked.lock().unwrap_or_else(PoisonError::into_inner);
        match verify_local_capability_grant(&self.verifying_key, grant, now_secs, &guard) {
            Ok(()) => Ok(grant.clone()),
            Err(err) => Err(map_protocol_err(control_plane, grant, err)),
        }
    }
}

fn map_protocol_err(
    control_plane: &str,
    grant: &LocalCapabilityGrant,
    err: ProtocolError,
) -> GrantAuthError {
    let code = match &err {
        ProtocolError::Revoked(_) => "grant_revoked",
        ProtocolError::Expired(_) => "grant_expired",
        ProtocolError::NotYetValid(_) => "grant_not_yet_valid",
        ProtocolError::BadSignature(_) => "grant_bad_signature",
        ProtocolError::Malformed(_)
        | ProtocolError::InvalidInput(_)
        | ProtocolError::TooLarge(_) => "grant_malformed",
        _ => "grant_invalid",
    };
    GrantAuthError::denied(
        control_plane,
        code,
        Some(&grant.grant_id),
        Some(&grant.caller_id),
        err.to_string(),
    )
}

/// Parameters for minting a new signed [`LocalCapabilityGrant`].
#[derive(Debug, Clone)]
pub struct IssueGrantParams {
    /// Logical caller identifier (e.g. `"agent:claude:session-1"`).
    pub caller_id: String,
    /// Role governing `waylode-ptyd` elevation.
    pub role: LocalGrantRole,
    /// Allowed `waylode-mcp` profiles (e.g. `["core"]`).
    pub allowed_mcp_profiles: Vec<String>,
    /// Allowed absolute repository roots.
    pub allowed_repos: Vec<String>,
    /// Allowed desktop IPC operations (e.g. `["agent_deliver", "browse"]`).
    pub allowed_ipc_ops: Vec<String>,
    /// Requested TTL in seconds (clamped/validated against [`MAX_LOCAL_GRANT_TTL_SECS`]).
    pub ttl_secs: i64,
}

/// Local Ed25519 capability grant issuing authority owned by the desktop owner or headless `wayloded`.
///
/// The private seed is held in zeroized memory and persisted ONLY in the OS Keychain / Secret Service.
pub struct LocalGrantAuthority {
    signing_seed: Zeroizing<[u8; 32]>,
    verifier: Arc<LocalGrantVerifier>,
}

impl LocalGrantAuthority {
    /// Constructs an authority from an explicit 32-byte Ed25519 signing seed.
    pub fn from_seed(seed: [u8; 32]) -> Self {
        let pubkey = ed25519_public_from_secret(&seed);
        Self {
            signing_seed: Zeroizing::new(seed),
            verifier: Arc::new(LocalGrantVerifier::new(pubkey)),
        }
    }

    /// Loads the local Ed25519 signing seed from OS Keychain (macOS) or Freedesktop
    /// Secret Service (Linux), generating and storing a fresh key if none exists yet.
    ///
    /// Fails closed if the OS keystore is unavailable or locked — never falls back
    /// to an agent-writable plaintext file.
    pub fn load_or_create_from_keychain() -> Result<Self, String> {
        if let Some(seed) = load_seed_from_os_keystore()? {
            return Ok(Self::from_seed(*seed));
        }
        let mut seed = Zeroizing::new([0u8; 32]);
        getrandom::fill(seed.as_mut())
            .map_err(|e| format!("OS randomness unavailable for local grant key: {e}"))?;
        store_seed_in_os_keystore(&seed)?;
        Ok(Self::from_seed(*seed))
    }

    /// Returns a shared handle to the public-key-only [`LocalGrantVerifier`].
    pub fn verifier(&self) -> Arc<LocalGrantVerifier> {
        self.verifier.clone()
    }

    /// Returns the 32-byte Ed25519 public verifying key.
    pub fn verifying_key(&self) -> [u8; 32] {
        self.verifier.verifying_key()
    }

    /// Returns the base64-encoded Ed25519 public verifying key for [`LOCAL_GRANT_PUBKEY_ENV`].
    pub fn verifying_key_b64(&self) -> String {
        self.verifier.verifying_key_b64()
    }

    /// Mints and signs a short-lived [`LocalCapabilityGrant`].
    pub fn issue_grant(&self, params: IssueGrantParams) -> Result<LocalCapabilityGrant, String> {
        let ttl = if params.ttl_secs <= 0 {
            DEFAULT_LOCAL_GRANT_TTL_SECS
        } else if params.ttl_secs > MAX_LOCAL_GRANT_TTL_SECS {
            return Err(format!(
                "requested local capability grant TTL {}s exceeds maximum {}s",
                params.ttl_secs, MAX_LOCAL_GRANT_TTL_SECS
            ));
        } else {
            params.ttl_secs
        };
        let issued_at = now_unix_secs();
        let expires_at = issued_at.saturating_add(ttl);
        let mut rand_bytes = [0u8; 16];
        getrandom::fill(&mut rand_bytes)
            .map_err(|e| format!("OS randomness unavailable for grant_id: {e}"))?;
        let grant_id = format!(
            "lcg-{}",
            waylode_protocol::canonical::hex_encode(&rand_bytes)
        );
        let unsigned = LocalCapabilityGrant {
            grant_id,
            caller_id: params.caller_id,
            role: params.role,
            allowed_mcp_profiles: params.allowed_mcp_profiles,
            allowed_repos: params.allowed_repos,
            allowed_ipc_ops: params.allowed_ipc_ops,
            issued_at,
            expires_at,
            signature_b64: String::new(),
        };
        sign_local_capability_grant(&self.signing_seed, &unsigned).map_err(|e| e.to_string())
    }

    /// Immediately revokes `grant_id` on this authority's verifier.
    pub fn revoke_grant(&self, grant_id: &str, expires_at: i64) {
        self.verifier.revoke(grant_id, expires_at);
    }
}

/// Active `waylode-mcp` session grant verification context.
#[derive(Debug, Clone)]
pub struct McpGrantContext {
    verifier: Arc<LocalGrantVerifier>,
    grant: Option<LocalCapabilityGrant>,
}

impl McpGrantContext {
    /// Creates a new MCP grant context with a verifier and optional session grant.
    pub fn new(verifier: Arc<LocalGrantVerifier>, grant: Option<LocalCapabilityGrant>) -> Self {
        Self { verifier, grant }
    }

    /// Loads an MCP grant context from [`LOCAL_GRANT_PUBKEY_ENV`] and [`LOCAL_GRANT_ENV`].
    /// Returns `Ok(None)` when neither verifying key nor strict migration flag is set.
    pub fn from_env() -> Result<Option<Arc<Self>>, String> {
        let Some(verifier) = LocalGrantVerifier::from_env()? else {
            if strict_migration_enabled() {
                return Err(format!(
                    "{LOCAL_GRANT_STRICT_ENV} is enabled but {LOCAL_GRANT_PUBKEY_ENV} is not set"
                ));
            }
            return Ok(None);
        };
        let grant = grant_from_env()?;
        Ok(Some(Arc::new(Self::new(verifier, grant))))
    }

    /// Returns the underlying verifier (e.g. for immediate revocation).
    pub fn verifier(&self) -> &Arc<LocalGrantVerifier> {
        &self.verifier
    }

    /// Authorizes an MCP `tools/call` invocation against the session's signed grant,
    /// enforcing signature, expiry, revocation, `allowed_mcp_profiles`, and `allowed_repos`.
    pub fn authorize_tool_call<F>(
        &self,
        canonical_tool_name: &str,
        repo_paths: &[&str],
        profile_contains_tool: F,
    ) -> Result<LocalCapabilityGrant, GrantAuthError>
    where
        F: Fn(&[String], &str) -> Result<bool, String>,
    {
        let verified = self
            .verifier
            .verify_for("waylode-mcp", self.grant.as_ref())?;
        if verified.allowed_mcp_profiles.is_empty() {
            return Err(GrantAuthError::denied(
                "waylode-mcp",
                "grant_scope_denied",
                Some(&verified.grant_id),
                Some(&verified.caller_id),
                format!("grant allows no MCP profiles; tool '{canonical_tool_name}' is denied"),
            ));
        }
        match profile_contains_tool(&verified.allowed_mcp_profiles, canonical_tool_name) {
            Ok(true) => {}
            Ok(false) => {
                return Err(GrantAuthError::denied(
                    "waylode-mcp",
                    "grant_scope_denied",
                    Some(&verified.grant_id),
                    Some(&verified.caller_id),
                    format!(
                        "tool '{canonical_tool_name}' is outside allowed MCP profiles [{}]",
                        verified.allowed_mcp_profiles.join(", ")
                    ),
                ));
            }
            Err(reason) => {
                return Err(GrantAuthError::denied(
                    "waylode-mcp",
                    "grant_malformed",
                    Some(&verified.grant_id),
                    Some(&verified.caller_id),
                    format!("invalid allowed_mcp_profiles claim: {reason}"),
                ));
            }
        }
        for path in repo_paths {
            if !verified.allows_repo(path) {
                return Err(GrantAuthError::denied(
                    "waylode-mcp",
                    "grant_repo_denied",
                    Some(&verified.grant_id),
                    Some(&verified.caller_id),
                    format!("path '{path}' is outside allowed_repos in capability grant"),
                ));
            }
        }
        Ok(verified)
    }
}

/// Core MCP tool names for `core` profile scoping when `mcp::profiles` is not present.
pub const CORE_MCP_TOOLS: &[&str] = &[
    "waylode_insights",
    "waylode_collision_risk",
    "waylode_active_changes",
    "waylode_sessions",
    "waylode_list_tasks",
    "waylode_add_task",
    "waylode_complete_task",
    "waylode_agent_explain",
    "devmap_status",
    "devmap_search",
    "devmap_explore",
    "devmap_affected_tests",
];

/// Evaluates whether `canonical_tool_name` is permitted by `allowed_profiles`.
pub fn default_profile_contains_tool(
    allowed_profiles: &[String],
    canonical_tool_name: &str,
) -> Result<bool, String> {
    if allowed_profiles.is_empty() {
        return Ok(false);
    }
    for raw in allowed_profiles {
        match raw.trim().to_ascii_lowercase().as_str() {
            "full" => return Ok(true),
            "core" => {
                if CORE_MCP_TOOLS.contains(&canonical_tool_name) {
                    return Ok(true);
                }
            }
            "devmap" => {
                if canonical_tool_name.starts_with("devmap_") {
                    return Ok(true);
                }
            }
            "worktrees" => {
                if canonical_tool_name.starts_with("waylode_worktree_")
                    || matches!(
                        canonical_tool_name,
                        "waylode_campaign_audit"
                            | "waylode_land_proposals"
                            | "waylode_stack_info"
                            | "waylode_stack_restack"
                            | "waylode_checkpoint_restore"
                    )
                {
                    return Ok(true);
                }
            }
            "tasks" => {
                if matches!(
                    canonical_tool_name,
                    "waylode_task_view"
                        | "waylode_add_task"
                        | "waylode_import_tasks"
                        | "waylode_list_tasks"
                        | "waylode_get_task"
                        | "waylode_complete_task"
                        | "waylode_delete_task"
                        | "waylode_merge_tasks"
                        | "waylode_sync_email"
                        | "waylode_propose_task_triage"
                ) {
                    return Ok(true);
                }
            }
            "terminal" => {
                if canonical_tool_name == "waylode_browser_open"
                    || canonical_tool_name.starts_with("waylode_terminal_")
                {
                    return Ok(true);
                }
            }
            "agents" => {
                if canonical_tool_name.starts_with("waylode_agent_")
                    || canonical_tool_name.starts_with("waylode_inbox_")
                    || canonical_tool_name.starts_with("waylode_awake_")
                    || matches!(
                        canonical_tool_name,
                        "waylode_open_repos"
                            | "waylode_sessions"
                            | "waylode_kickoff_agent"
                            | "waylode_claim_transfer"
                            | "waylode_host_load"
                            | "waylode_terminal_adopt_pool"
                            | "waylode_session_teardown"
                    )
                {
                    return Ok(true);
                }
            }
            "git" => {
                if matches!(
                    canonical_tool_name,
                    "waylode_insights"
                        | "waylode_features"
                        | "waylode_open_repos"
                        | "waylode_status"
                        | "waylode_active_changes"
                        | "waylode_collision_risk"
                        | "waylode_merge_conflicts"
                        | "waylode_change_context"
                        | "waylode_ledger_events"
                        | "waylode_turn_checkpoints"
                        | "waylode_provenance"
                        | "waylode_landed"
                        | "waylode_codeintel_blast"
                ) {
                    return Ok(true);
                }
            }
            other => return Err(format!("unknown MCP profile {other:?}")),
        }
    }
    Ok(false)
}

// ---------------------------------------------------------------------------
// OS Keychain (macOS) / Secret Service (Linux) Seed Storage
// ---------------------------------------------------------------------------

fn decode_seed_b64(raw: &str) -> Result<Zeroizing<[u8; 32]>, String> {
    let decoded = Zeroizing::new(
        STANDARD
            .decode(raw.trim())
            .map_err(|_| "stored local grant signing seed is invalid base64".to_string())?,
    );
    let arr: [u8; 32] = decoded
        .as_slice()
        .try_into()
        .map_err(|_| "stored local grant signing seed must be 32 bytes".to_string())?;
    Ok(Zeroizing::new(arr))
}

fn load_seed_from_os_keystore() -> Result<Option<Zeroizing<[u8; 32]>>, String> {
    #[cfg(target_os = "macos")]
    {
        if let Some(why) = crate::harness::login_keychain::refusal() {
            return Err(format!(
                "macOS Keychain unavailable for local grant key: {why}"
            ));
        }
        let sec = "/usr/bin/security";
        if !Path::new(sec).is_file() {
            return Err("macOS /usr/bin/security is unavailable".to_string());
        }
        let cmd = crate::engine::process::build_capture_command(
            sec,
            &[
                "find-generic-password",
                "-s",
                LOCAL_GRANT_KEYCHAIN_SERVICE,
                "-a",
                LOCAL_GRANT_KEYCHAIN_ACCOUNT,
                "-w",
            ],
            None,
            &[],
            None,
            None,
        );
        let out = crate::engine::process::run_bounded_capped(
            cmd,
            "security",
            KEYCHAIN_TIMEOUT,
            None,
            MAX_KEYCHAIN_OUTPUT_BYTES,
        )
        .map_err(|e| format!("macOS Keychain read failed: {}", e.into_message()))?;
        if !out.success {
            return Ok(None);
        }
        let secret = Zeroizing::new(
            String::from_utf8(out.stdout)
                .map_err(|_| "stored local grant signing seed is not valid UTF-8".to_string())?,
        );
        if secret.trim().is_empty() {
            return Ok(None);
        }
        return decode_seed_b64(&secret).map(Some);
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let Some(tool) = crate::engine::process::find_external_tool("secret-tool") else {
            return Err(
                "Linux Secret Service (`secret-tool`) is unavailable; cannot load local grant signing key"
                    .to_string(),
            );
        };
        let _ = Path::new(&tool);
        let cmd = crate::engine::process::build_capture_command(
            &tool,
            &[
                "lookup",
                "service",
                LOCAL_GRANT_KEYCHAIN_SERVICE,
                "account",
                LOCAL_GRANT_KEYCHAIN_ACCOUNT,
            ],
            None,
            &[],
            None,
            None,
        );
        let out = crate::engine::process::run_bounded_capped(
            cmd,
            "secret-tool",
            KEYCHAIN_TIMEOUT,
            None,
            MAX_KEYCHAIN_OUTPUT_BYTES,
        )
        .map_err(|e| format!("Linux Secret Service read failed: {}", e.into_message()))?;
        if !out.success {
            return Ok(None);
        }
        let secret = Zeroizing::new(
            String::from_utf8(out.stdout)
                .map_err(|_| "stored local grant signing seed is not valid UTF-8".to_string())?,
        );
        if secret.trim().is_empty() {
            return Ok(None);
        }
        return decode_seed_b64(&secret).map(Some);
    }

    #[cfg(not(unix))]
    {
        let _ = (KEYCHAIN_TIMEOUT, MAX_KEYCHAIN_OUTPUT_BYTES, Path::new(""));
        Err(
            "OS keystore for local capability grant signing key is unsupported on this platform"
                .to_string(),
        )
    }
}

fn store_seed_in_os_keystore(seed: &[u8; 32]) -> Result<(), String> {
    let encoded = Zeroizing::new(STANDARD.encode(seed));

    #[cfg(target_os = "macos")]
    {
        if let Some(why) = crate::harness::login_keychain::refusal() {
            return Err(format!(
                "macOS Keychain unavailable for local grant key: {why}"
            ));
        }
        let sec = "/usr/bin/security";
        if !Path::new(sec).is_file() {
            return Err("macOS /usr/bin/security is unavailable".to_string());
        }
        // Pass secret strictly on stdin via `security -i` (never in argv).
        let stdin_line = Zeroizing::new(format!(
            "add-generic-password -U -s \"{}\" -a \"{}\" -w \"{}\"\n",
            LOCAL_GRANT_KEYCHAIN_SERVICE, LOCAL_GRANT_KEYCHAIN_ACCOUNT, &*encoded
        ));
        let cmd =
            crate::engine::process::build_capture_command(sec, &["-i"], None, &[], None, None);
        let out = crate::engine::process::run_bounded_capped(
            cmd,
            "security",
            KEYCHAIN_TIMEOUT,
            Some(stdin_line.as_bytes()),
            MAX_KEYCHAIN_OUTPUT_BYTES,
        )
        .map_err(|e| format!("macOS Keychain store failed: {}", e.into_message()))?;
        if !out.success {
            return Err("macOS Keychain store returned non-zero exit status".to_string());
        }
        return Ok(());
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let Some(tool) = crate::engine::process::find_external_tool("secret-tool") else {
            return Err(
                "Linux Secret Service (`secret-tool`) is unavailable; cannot store local grant signing key"
                    .to_string(),
            );
        };
        let cmd = crate::engine::process::build_capture_command(
            &tool,
            &[
                "store",
                "--label=Waylode Local Capability Grant Signing Key",
                "service",
                LOCAL_GRANT_KEYCHAIN_SERVICE,
                "account",
                LOCAL_GRANT_KEYCHAIN_ACCOUNT,
            ],
            None,
            &[],
            None,
            None,
        );
        let out = crate::engine::process::run_bounded_capped(
            cmd,
            "secret-tool",
            KEYCHAIN_TIMEOUT,
            Some(encoded.as_bytes()),
            MAX_KEYCHAIN_OUTPUT_BYTES,
        )
        .map_err(|e| format!("Linux Secret Service store failed: {}", e.into_message()))?;
        if !out.success {
            return Err("Linux Secret Service store returned non-zero exit status".to_string());
        }
        return Ok(());
    }

    #[cfg(not(unix))]
    {
        let _ = encoded;
        Err(
            "OS keystore for local capability grant signing key is unsupported on this platform"
                .to_string(),
        )
    }
}
